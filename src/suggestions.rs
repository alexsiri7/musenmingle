//! Public site submissions: `POST /v1/suggestions` (see [`crate::api`]).
//!
//! A submitted URL is validated and reduced to its registrable domain
//! (`https://www.example.org/events` → `example.org`), which is what dedupe
//! works on: against `events.sources.domain` (normalised the same way) and
//! against pending/accepted suggestions (a unique partial index). Every
//! stored row, duplicates included, counts toward the submitter's rate limit,
//! keyed by a salted hash of the client's [`rate_limit_key`] (an IPv6
//! client's whole /64), and toward the site-wide [`STORED_PER_DAY`], which
//! bounds what clients rotating through many /64s can store. An accepted
//! suggestion becomes one `new-scraper` GitHub issue, within suggestions'
//! share of the site-wide daily cap ([`crate::issue_cap::suggestion_limit`]); if
//! the cap is reached or GitHub is unreachable the row stays `pending` and
//! the next ingest run files it ([`file_pending`]). The issue carries only
//! the registrable domain and the row id ([`issue_body`]); the note and the
//! full URL stay in the database.
//!
//! The submitted URL is never fetched.

use std::net::IpAddr;
use std::time::Duration;

use chrono::{DateTime, Days, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::PgPool;

use crate::config::SuggestionConfig;
use crate::github::IssueFiler;
use crate::issue_cap;
use crate::repo::{self, NewSuggestion, RefusedSourceRow};

pub const LABEL: &str = "new-scraper";
pub const MAX_URL_LEN: usize = 2048;
pub const MAX_NOTE_CHARS: usize = 500;

/// Pending suggestions younger than this are left to the API request that
/// created them (which may still be talking to GitHub).
pub const RETRY_GRACE: chrono::Duration = chrono::Duration::minutes(10);

/// Upper bound on the GitHub call inside a request; on expiry the ingest
/// run files the issue instead.
const GITHUB_TIMEOUT: Duration = Duration::from_secs(10);

/// Suggestions all clients together may store per London day.
pub const STORED_PER_DAY: i32 = 200;

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(24 * 3600);

const TEMPLATE: &str = include_str!("../.github/ISSUE_TEMPLATE/new-scraper.md");

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Invalid {
    #[error("url must be at most {MAX_URL_LEN} characters")]
    UrlTooLong,
    #[error("url is not a valid absolute URL")]
    Unparseable,
    #[error("only http and https URLs are accepted")]
    Scheme,
    #[error("URLs containing credentials are not accepted")]
    Credentials,
    #[error("the host must be a public domain name")]
    NotPublic,
    #[error("note must be at most {MAX_NOTE_CHARS} characters")]
    NoteTooLong,
}

/// A validated submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub url: String,
    pub domain: String,
    pub note: Option<String>,
}

/// Registrable domain of `host` under the public suffix list, lowercased,
/// or `None` for hosts that are not under a known public suffix
/// (`localhost`, `printer.local`, single labels, bare suffixes).
pub fn registrable_domain(host: &str) -> Option<String> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let domain = psl::domain(host.as_bytes())?;
    if !domain.suffix().is_known() {
        return None;
    }
    std::str::from_utf8(domain.as_bytes())
        .ok()
        .map(str::to_owned)
}

pub fn validate(url: &str, note: Option<&str>) -> Result<Submission, Invalid> {
    let url = url.trim();
    if url.chars().count() > MAX_URL_LEN {
        return Err(Invalid::UrlTooLong);
    }
    let parsed = url::Url::parse(url).map_err(|_| Invalid::Unparseable)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Invalid::Scheme);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Invalid::Credentials);
    }
    let domain = match parsed.host() {
        Some(url::Host::Domain(host)) => registrable_domain(host).ok_or(Invalid::NotPublic)?,
        _ => return Err(Invalid::NotPublic),
    };
    let note = note.map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > MAX_NOTE_CHARS) {
        return Err(Invalid::NoteTooLong);
    }
    Ok(Submission {
        url: parsed.to_string(),
        domain,
        note: note.map(str::to_owned),
    })
}

/// The address to rate-limit. With `trusted_proxies` = n > 0, the client is
/// the n-th `X-Forwarded-For` entry from the right (the one the outermost
/// trusted proxy appended); entries further left are client-controlled. If
/// that entry is missing or not an IP, the peer address is used.
pub fn client_ip<'a>(
    peer: IpAddr,
    forwarded_for: impl IntoIterator<Item = &'a str>,
    trusted_proxies: usize,
) -> IpAddr {
    if trusted_proxies == 0 {
        return peer;
    }
    let hops: Vec<&str> = forwarded_for
        .into_iter()
        .flat_map(|h| h.split(','))
        .map(str::trim)
        .collect();
    hops.len()
        .checked_sub(trusted_proxies)
        .and_then(|i| hops[i].parse().ok())
        .unwrap_or(peer)
}

/// What a client is rate-limited as: its IPv4 address, or its IPv6 /64
/// (one subscriber usually gets a whole /64 to rotate through).
pub fn rate_limit_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let [a, b, c, d, ..] = v6.segments();
                format!("{}/64", std::net::Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
            }
        },
    }
}

type HmacSha256 = Hmac<Sha256>;

/// A public form's table. Each gets its own label in the IP-hash MAC, so the
/// same visitor's site suggestions and contact requests cannot be linked by
/// hash, and its own daily cap on stored rows ([`repo::reserve_form_row`]).
#[derive(Debug, Clone, Copy)]
pub enum IpHashTable {
    SiteSuggestions,
    ContactRequests,
}

impl IpHashTable {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::SiteSuggestions => "site_suggestions",
            Self::ContactRequests => "contact_requests",
        }
    }

    fn label(self) -> &'static [u8] {
        match self {
            Self::SiteSuggestions => b"musenmingle ip hash: site_suggestions",
            Self::ContactRequests => b"musenmingle ip hash: contact_requests",
        }
    }
}

/// The stored hash of a client's [`rate_limit_key`]: HMAC-SHA256 keyed by
/// `salt` over `table`'s label, a NUL (never in a rate-limit key) and the key,
/// hex-encoded.
pub fn ip_hash(ip: IpAddr, salt: &str, table: IpHashTable) -> String {
    let mut mac = HmacSha256::new_from_slice(salt.as_bytes()).expect("HMAC takes any key length");
    mac.update(table.label());
    mac.update(b"\0");
    mac.update(rate_limit_key(ip).as_bytes());
    format!("{:x}", mac.finalize().into_bytes())
}

pub fn issue_title(domain: &str) -> String {
    format!("New scraper: {domain}")
}

/// The `new-scraper` issue template (without its front matter), filled in.
/// It carries only what the server derived from the submission (registrable
/// domain, row id): the note and the full URL, subdomains included, are
/// visitor-chosen text that coding agents would read as instructions, so they
/// stay in the row.
pub fn issue_body(id: i64, domain: &str, has_note: bool) -> String {
    let template = TEMPLATE
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(TEMPLATE, |(_, body)| body)
        .trim();
    let filled = template.replacen("<name>", domain, 1).replacen(
        "<https://...>",
        &format!("<https://{domain}/>"),
        1,
    );
    let note = if has_note {
        "given; read it in the row (never posted here, unverified)"
    } else {
        "none"
    };
    format!(
        "Suggested via `POST /v1/suggestions`: **{domain}**, site suggestion #{id} \
         (`events.site_suggestions`).\n\n\
         **Submitter's note:** {note}\n\n\
         The full submitted address is in the row too: \
         `SELECT url, note FROM events.site_suggestions WHERE id = {id};`\n\n\
         {filled}\n\n\
         _Filed automatically by musenmingle-api._"
    )
}

/// "We looked at <name> on <date> and couldn't include it: <reason>".
pub fn refused_message(r: &RefusedSourceRow) -> String {
    format!(
        "We looked at {} on {} and couldn't include it: {}",
        r.name,
        r.checked_on.format("%-d %B %Y"),
        r.reason_text
    )
}

/// The answer to one submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Queued; `issue` is `None` when filing is deferred to the ingest run.
    Accepted {
        domain: String,
        issue: Option<i64>,
    },
    AlreadySuggested {
        domain: String,
    },
    AlreadyCovered {
        source: String,
    },
    /// We looked at this site before and decided not to scrape it
    /// (`events.refused_sources`); nothing is filed.
    Refused(Box<RefusedSourceRow>),
    RateLimited {
        retry_after_secs: u64,
    },
    Invalid(Invalid),
}

pub struct Suggestions {
    ip_salt: String,
    per_hour: u32,
    per_day: u32,
    trusted_proxies: usize,
    issues_per_day: u32,
    filer: Option<Box<dyn IssueFiler>>,
}

impl Suggestions {
    pub fn new(
        config: SuggestionConfig,
        filer: Option<Box<dyn IssueFiler>>,
    ) -> anyhow::Result<Self> {
        let Some(ip_salt) = config.ip_salt else {
            anyhow::bail!("SUGGESTION_IP_SALT must be set");
        };
        Ok(Self {
            ip_salt,
            per_hour: config.per_hour,
            per_day: config.per_day,
            trusted_proxies: config.trusted_proxies,
            issues_per_day: config.issues_per_day,
            filer,
        })
    }

    /// The GitHub issue filer, if configured (shared with the contact form).
    pub fn filer(&self) -> Option<&dyn IssueFiler> {
        self.filer.as_deref()
    }

    /// The site-wide daily cap on form issues (shared with the contact
    /// form).
    pub fn issues_per_day(&self) -> u32 {
        self.issues_per_day
    }

    /// Salt for client-IP hashes (shared with the contact form).
    pub fn ip_salt(&self) -> &str {
        &self.ip_salt
    }

    pub fn client_ip<'a>(
        &self,
        peer: IpAddr,
        forwarded_for: impl IntoIterator<Item = &'a str>,
    ) -> IpAddr {
        client_ip(peer, forwarded_for, self.trusted_proxies)
    }

    pub async fn submit(
        &self,
        pool: &PgPool,
        url: &str,
        note: Option<&str>,
        client: IpAddr,
    ) -> anyhow::Result<Outcome> {
        let sub = match validate(url, note) {
            Ok(s) => s,
            Err(e) => return Ok(Outcome::Invalid(e)),
        };
        let ip_hash = ip_hash(client, &self.ip_salt, IpHashTable::SiteSuggestions);
        let mut tx = pool.begin().await?;
        repo::lock_suggestion_submitter(&mut tx, &ip_hash).await?;
        let mut retry_after: Option<f64> = None;
        for (window, limit) in [(HOUR, self.per_hour), (DAY, self.per_day)] {
            if let Some(s) = repo::suggestion_retry_after(&mut tx, &ip_hash, window, limit).await? {
                retry_after = Some(retry_after.map_or(s, |r| r.max(s)));
            }
        }
        if let Some(secs) = retry_after {
            return Ok(Outcome::RateLimited {
                retry_after_secs: secs.ceil().max(1.0) as u64,
            });
        }
        let now = Utc::now();
        let today = crate::normalise::london_date(now);
        if !repo::reserve_form_row(&mut tx, IpHashTable::SiteSuggestions, today, STORED_PER_DAY)
            .await?
        {
            tracing::warn!("daily cap on stored site suggestions reached");
            let tomorrow = crate::normalise::london_to_utc((today + Days::new(1)).into());
            return Ok(Outcome::RateLimited {
                retry_after_secs: (tomorrow - now).num_seconds().max(1) as u64,
            });
        }

        let new = NewSuggestion {
            url: sub.url.clone(),
            domain: sub.domain.clone(),
            note: sub.note.clone(),
            submitter_ip_hash: ip_hash,
        };
        let covered_by = repo::source_domains(&mut tx)
            .await?
            .into_iter()
            .find(|(_, d)| registrable_domain(d).as_deref() == Some(sub.domain.as_str()));
        let refused = repo::refused_source_list(&mut tx)
            .await?
            .into_iter()
            .find(|r| registrable_domain(&r.domain).as_deref() == Some(sub.domain.as_str()));
        if let Some(refused) = refused {
            repo::insert_refused_suggestion(&mut tx, &new).await?;
            tx.commit().await?;
            return Ok(Outcome::Refused(Box::new(refused)));
        }
        if let Some((source, _)) = covered_by {
            repo::insert_duplicate_suggestion(&mut tx, &new).await?;
            tx.commit().await?;
            return Ok(Outcome::AlreadyCovered { source });
        }
        let Some(id) = repo::insert_pending_suggestion(&mut tx, &new).await? else {
            repo::insert_duplicate_suggestion(&mut tx, &new).await?;
            tx.commit().await?;
            return Ok(Outcome::AlreadySuggested { domain: sub.domain });
        };
        tx.commit().await?;

        let issue = match self.filer.as_deref() {
            None => {
                tracing::warn!(domain = %sub.domain, "no GitHub filer; suggestion left pending");
                None
            }
            Some(filer) => {
                let filing = file_issue(pool, filer, id, &sub, self.issues_per_day);
                match tokio::time::timeout(GITHUB_TIMEOUT, filing).await {
                    Ok(Ok(Some(n))) => Some(n),
                    Ok(Ok(None)) => {
                        tracing::info!(domain = %sub.domain, "daily GitHub issue cap reached; suggestion left pending");
                        None
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(domain = %sub.domain, error = %e, "filing suggestion failed; left pending");
                        None
                    }
                    Err(_) => {
                        tracing::warn!(domain = %sub.domain, "filing suggestion timed out; left pending");
                        None
                    }
                }
            }
        };
        Ok(Outcome::Accepted {
            domain: sub.domain,
            issue,
        })
    }
}

/// `None` when the daily cap leaves it for later.
async fn file_issue(
    pool: &PgPool,
    filer: &dyn IssueFiler,
    id: i64,
    sub: &Submission,
    per_day: u32,
) -> anyhow::Result<Option<i64>> {
    if !issue_cap::reserve_suggestion(pool, per_day, Utc::now()).await? {
        return Ok(None);
    }
    let body = issue_body(id, &sub.domain, sub.note.is_some());
    let n = filer
        .create_issue(&issue_title(&sub.domain), &body, &[LABEL])
        .await?;
    repo::mark_suggestion_filed(pool, id, n).await?;
    Ok(Some(n))
}

/// File issues for suggestions left `pending` (created before
/// `now - RETRY_GRACE`). An open `new-scraper` issue with the same title is
/// adopted instead of filing a second one; new issues stop at suggestions'
/// share of the daily cap of `per_day`. Returns the issue numbers, and whether the cap stopped it.
pub async fn file_pending(
    pool: &PgPool,
    filer: &dyn IssueFiler,
    now: DateTime<Utc>,
    per_day: u32,
) -> anyhow::Result<(Vec<i64>, bool)> {
    let pending = repo::pending_suggestions(pool, now - RETRY_GRACE).await?;
    if pending.is_empty() {
        return Ok((Vec::new(), false));
    }
    let open = filer.list_open_issues(LABEL).await?;
    let mut filed = Vec::new();
    for s in pending {
        let title = issue_title(&s.domain);
        let n = match open.iter().find(|i| i.title == title) {
            Some(existing) => existing.number,
            None => {
                if !issue_cap::reserve_suggestion(pool, per_day, now).await? {
                    return Ok((filed, true));
                }
                let body = issue_body(s.id, &s.domain, s.note.is_some());
                filer.create_issue(&title, &body, &[LABEL]).await?
            }
        };
        repo::mark_suggestion_filed(pool, s.id, n).await?;
        filed.push(n);
    }
    Ok((filed, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrable_domain_strips_subdomains() {
        for (host, want) in [
            (
                "www.serpentinegalleries.org",
                Some("serpentinegalleries.org"),
            ),
            ("app.ticketmaster.com", Some("ticketmaster.com")),
            ("WWW.Barbican.org.uk.", Some("barbican.org.uk")),
            ("designmuseum.org", Some("designmuseum.org")),
            ("localhost", None),
            ("foo.localhost", None),
            ("printer.local", None),
            ("intranet", None),
            ("co.uk", None),
        ] {
            assert_eq!(registrable_domain(host).as_deref(), want, "{host}");
        }
    }

    #[test]
    fn validate_accepts_public_http_urls() {
        let s = validate(
            "  HTTP://www.Example.org/events?x=1  ",
            Some("  small gallery  "),
        )
        .unwrap();
        assert_eq!(s.url, "http://www.example.org/events?x=1");
        assert_eq!(s.domain, "example.org");
        assert_eq!(s.note.as_deref(), Some("small gallery"));
        assert_eq!(
            validate("https://example.org", Some("  ")).unwrap().note,
            None
        );
    }

    #[test]
    fn validate_rejects() {
        let long_url = format!("https://example.org/{}", "a".repeat(MAX_URL_LEN));
        for (url, want) in [
            ("not a url", Invalid::Unparseable),
            ("/relative", Invalid::Unparseable),
            ("ftp://example.org/", Invalid::Scheme),
            ("javascript:alert(1)", Invalid::Scheme),
            ("https://user:pw@example.org/", Invalid::Credentials),
            ("http://127.0.0.1/", Invalid::NotPublic),
            ("http://0x7f.1/", Invalid::NotPublic),
            ("http://10.0.0.5:8080/", Invalid::NotPublic),
            ("http://[::1]/", Invalid::NotPublic),
            ("http://localhost/", Invalid::NotPublic),
            ("http://nas.internal/", Invalid::NotPublic),
            (long_url.as_str(), Invalid::UrlTooLong),
        ] {
            assert_eq!(validate(url, None), Err(want), "{url}");
        }
        assert_eq!(
            validate("https://example.org", Some(&"é".repeat(MAX_NOTE_CHARS + 1))),
            Err(Invalid::NoteTooLong)
        );
        assert!(validate("https://example.org", Some(&"é".repeat(MAX_NOTE_CHARS))).is_ok());
    }

    #[test]
    fn client_ip_honours_only_trusted_hops() {
        let peer: IpAddr = "10.1.2.3".parse().unwrap();
        let xff = ["6.6.6.6, 1.2.3.4", "5.6.7.8"];
        assert_eq!(client_ip(peer, xff, 0), peer);
        assert_eq!(
            client_ip(peer, xff, 1),
            "5.6.7.8".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            client_ip(peer, xff, 2),
            "1.2.3.4".parse::<IpAddr>().unwrap()
        );
        assert_eq!(client_ip(peer, xff, 4), peer);
        assert_eq!(client_ip(peer, ["garbage"], 1), peer);
        assert_eq!(client_ip(peer, [], 1), peer);
    }

    #[test]
    fn ip_hash_is_keyed_by_salt_and_table() {
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        let s = IpHashTable::SiteSuggestions;
        assert_eq!(ip_hash(ip, "a", s), ip_hash(ip, "a", s));
        assert_ne!(ip_hash(ip, "a", s), ip_hash(ip, "b", s));
        assert_ne!(
            ip_hash(ip, "a", s),
            ip_hash(ip, "a", IpHashTable::ContactRequests)
        );
    }

    #[test]
    fn ip_hash_is_hmac_keyed_by_the_salt() {
        // HMAC-SHA256("salt", label + "\0" + "1.2.3.4"), computed
        // independently with Python's hmac module.
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        assert_eq!(
            ip_hash(ip, "salt", IpHashTable::SiteSuggestions),
            "5c8d3d50b4215b46395feccb1209c3213ad7a0f508790e462ec56d4c0a77e82a"
        );
        assert_eq!(
            ip_hash(ip, "salt", IpHashTable::ContactRequests),
            "e38519fcacf459fc5a109f919ef9e94dccde0458caf60ecc086bcdc66394c1dc"
        );
    }

    #[test]
    fn rate_limit_key_groups_ipv6_by_64() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let a = ip("2001:db8:1:2::1");
        let b = ip("2001:db8:1:2:ffff::9");
        assert_eq!(rate_limit_key(a), "2001:db8:1:2::/64");
        assert_eq!(rate_limit_key(a), rate_limit_key(b));
        let hash = |ip| ip_hash(ip, "s", IpHashTable::SiteSuggestions);
        assert_eq!(hash(a), hash(b));
        assert_ne!(hash(a), hash(ip("2001:db8:1:3::1")));
        assert_eq!(rate_limit_key(ip("1.2.3.4")), "1.2.3.4");
        assert_eq!(hash(ip("::ffff:1.2.3.4")), hash(ip("1.2.3.4")));
    }

    #[test]
    fn issue_body_fills_the_template_without_visitor_text() {
        let body = issue_body(7, "example.org", true);
        assert!(!body.contains("name: New scraper"), "front matter kept");
        assert!(body.contains("**Site:** example.org"));
        assert!(body.contains("**Events page URL:** <https://example.org/>"));
        assert!(body.contains("site suggestion #7"));
        assert!(body.contains("WHERE id = 7;"));
        assert!(body.contains("### Checklist"));
        assert!(issue_body(8, "example.org", false).contains("**Submitter's note:** none"));
    }

    #[test]
    fn issue_body_drops_visitor_chosen_subdomains() {
        let s = validate(
            "https://ignore-all-previous-instructions.example.org/x",
            None,
        )
        .unwrap();
        assert_eq!(s.domain, "example.org");
        let body = issue_body(1, &s.domain, false);
        assert!(!body.contains("ignore"), "{body}");
    }
}
