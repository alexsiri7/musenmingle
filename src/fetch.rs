//! Polite HTTP fetching for sources.
//!
//! [`FetchContext`] is the ONLY way a [`crate::sources::Source`] may talk to
//! the network. It enforces, for every request:
//!
//! * a descriptive bot User-Agent ([`user_agent`]);
//! * robots.txt, fetched once per origin and cached for the lifetime of the
//!   context (one ingest run). Per RFC 9309: 2xx → parse the rules, 4xx →
//!   everything allowed, 5xx / network error → everything disallowed.
//!   A `Crawl-delay` longer than the configured interval is honoured,
//!   counting the robots.txt fetch itself as a request;
//! * a per-domain rate limit (default one request every 2 s per host);
//! * public addresses only ([`crate::netguard`]): http(s) URLs whose host
//!   resolves only to public IPs;
//! * at most [`MAX_REDIRECTS`] redirects, followed here rather than by the
//!   client: each hop is a request of its own, checked against its
//!   origin's robots.txt, its host's rate limit and the address rules
//!   before it is sent;
//! * bodies of at most [`MAX_BODY_BYTES`] (or a caller's lower limit);
//! * a 202, or an HTML page where JSON was expected, is a
//!   [`FetchError::Challenge`] (most likely a host's anti-bot check; never
//!   retried), and every failed response is logged with its status, content
//!   type and the start of its body (credential-like query values redacted).
//!
//! The underlying `reqwest::Client` is private on purpose; do not add an
//! accessor for it.
//!
//! While capture is on ([`FetchContext::start_capture`]), the bodies of
//! [`FetchContext::get_text`] and [`FetchContext::get_json`] responses are
//! also kept for the scraper QA check (`crate::qa`), which compares them with
//! what the run extracted: bodies only, the client stays private.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use texting_robots::Robot;
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;

use crate::config::RateLimitConfig;
use crate::netguard::{self, GuardedResolver};

/// Robots.txt product token.
pub const ROBOTS_AGENT: &str = "MuseNMingleBot";

/// Where site owners learn what the bot does and how to reach us (the
/// "For venues" section of the public About page).
pub const BOT_INFO_URL: &str = "https://musenmingle.interstellarai.net/about#for-venues";

/// The User-Agent sent with every request.
pub fn user_agent() -> String {
    format!("{ROBOTS_AGENT}/{} (+{BOT_INFO_URL})", crate::VERSION)
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("robots.txt disallows {0}")]
    RobotsDisallowed(String),
    #[error("HTTP {status} from {url}")]
    Status { status: StatusCode, url: String },
    #[error("request to {url} failed: {source}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("invalid URL {0:?}")]
    InvalidUrl(String),
    #[error("could not decode response from {url}: {message}")]
    Decode { url: String, message: String },
    /// A 202, or an HTML page where JSON was expected: most likely a host's
    /// anti-bot challenge (#401). Never retried.
    #[error("possible anti-bot challenge from {url}: {detail}")]
    Challenge { url: String, detail: String },
    #[error("response from {url} is larger than {limit} bytes")]
    TooLarge { url: String, limit: usize },
    #[error("{reason}: {url}")]
    Blocked { reason: String, url: String },
}

/// A body fetched by [`FetchContext::get_bytes_limited`].
#[derive(Debug, Clone)]
pub struct FetchedBytes {
    /// The URL the request landed on, after redirects.
    pub url: Url,
    pub status: StatusCode,
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// A response body kept while capture is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedPage {
    /// Redacted ([`redact`]): query strings may hold API keys.
    pub url: String,
    pub body: String,
    /// Fetched with [`FetchContext::get_json`] (an API response, not HTML).
    pub json: bool,
}

/// Redirects followed per request; each target passes the address,
/// robots.txt and rate-limit checks again.
pub const MAX_REDIRECTS: usize = 3;
/// The largest text or JSON body [`FetchContext`] reads.
pub const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
/// The most of a robots.txt read; RFC 9309 asks crawlers to parse at
/// least 500 KiB.
const MAX_ROBOTS_BYTES: usize = 512 * 1024;

/// The [`netguard::Blocked`] reason anywhere in a request error's chain.
fn blocked_reason(e: &reqwest::Error) -> Option<String> {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = source {
        if let Some(blocked) = err.downcast_ref::<netguard::Blocked>() {
            return Some(blocked.to_string());
        }
        source = err.source();
    }
    None
}

/// How much of a failed response's body is read for the log.
const FAILED_BODY_PREFIX_BYTES: usize = 1024;
/// The longest body snippet a failed fetch logs.
const FAILED_BODY_SNIPPET_CHARS: usize = 300;

/// The first [`FAILED_BODY_PREFIX_BYTES`] (or a little more) of a body;
/// read errors just end it.
async fn body_prefix(resp: &mut reqwest::Response) -> Vec<u8> {
    let mut body = Vec::new();
    while body.len() < FAILED_BODY_PREFIX_BYTES {
        match resp.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            _ => break,
        }
    }
    body
}

/// A robots.txt body, cut back to whole lines within [`MAX_ROBOTS_BYTES`]
/// when longer (a cut `Allow` line would allow more). A read error leaves
/// it empty, as if unread.
async fn robots_body(resp: &mut reqwest::Response) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => return body,
            Err(_) => return Vec::new(),
        }
        if body.len() > MAX_ROBOTS_BYTES {
            body.truncate(MAX_ROBOTS_BYTES);
            let whole_lines = body.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            body.truncate(whole_lines);
            return body;
        }
    }
}

/// Query parameters whose values may be credentials, by name fragment
/// (lower case, `-`/`_` removed): `apikey`, `access_token`, `sig`, ….
const CREDENTIAL_PARAMS: &[&str] = &["key", "token", "secret", "sig", "auth", "pass"];

/// The values of `url`'s credential-like query parameters, raw and decoded,
/// longest first so a value containing another is replaced whole. Other
/// values (`page=1`, dates) stay: redacting them would garble the snippet.
fn query_secrets(url: &Url) -> Vec<String> {
    let is_credential = |name: &str| {
        let name: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        CREDENTIAL_PARAMS.iter().any(|p| name.contains(p))
    };
    let raw = url
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(name, _)| is_credential(name))
        .map(|(_, v)| v.to_string());
    let decoded = url
        .query_pairs()
        .filter(|(name, _)| is_credential(name))
        .map(|(_, v)| v.into_owned());
    let mut secrets: Vec<String> = raw.chain(decoded).filter(|v| !v.is_empty()).collect();
    secrets.sort_by_key(|v| std::cmp::Reverse(v.len()));
    secrets
}

/// The start of a failed response's body as one short line, with the
/// values of `url`'s credential-like query parameters redacted: an error
/// page may echo an API key. Redaction runs over the whole body before any
/// truncation, and a body that ends partway through a secret loses that
/// fragment (a failed `get` reads only the body's start).
fn body_snippet(url: &Url, body: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(body).into_owned();
    let secrets = query_secrets(url);
    for secret in &secrets {
        text = text.replace(secret.as_str(), "[redacted]");
    }
    for secret in &secrets {
        if let Some(n) = (1..secret.len())
            .rev()
            .find(|&n| secret.is_char_boundary(n) && text.ends_with(&secret[..n]))
        {
            text.truncate(text.len() - n);
        }
    }
    let mut snippet = String::new();
    for word in text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
    {
        if snippet.len() >= FAILED_BODY_SNIPPET_CHARS {
            break;
        }
        if !snippet.is_empty() {
            snippet.push(' ');
        }
        snippet.push_str(word);
    }
    snippet.chars().take(FAILED_BODY_SNIPPET_CHARS).collect()
}

fn log_failed_fetch(url: &Url, status: StatusCode, content_type: Option<&str>, body: &[u8]) {
    tracing::warn!(
        url = %redact(url),
        %status,
        content_type = content_type.unwrap_or("none"),
        body = %body_snippet(url, body),
        "fetch failed"
    );
}

/// Where a redirect response points, resolved against the URL it came
/// from; `None` for any other response or an unusable `Location`, which is
/// then the final response.
fn redirect_target(from: &Url, resp: &reqwest::Response) -> Option<Url> {
    let redirect = matches!(
        resp.status(),
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    );
    if !redirect {
        return None;
    }
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()?;
    from.join(location).ok()
}

fn header_str(resp: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Whether a Content-Type's media type is `text/html`.
fn is_html(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|ct| {
        ct.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("text/html")
    })
}

/// Bodies larger than this are not captured.
pub const MAX_CAPTURE_BYTES: usize = 2_000_000;
/// At most this many pages are captured per capture.
pub const MAX_CAPTURED_PAGES: usize = 60;

/// Strip the query string (which may contain API keys) for logs and errors.
pub fn redact(url: &Url) -> String {
    let mut u = url.clone();
    u.set_query(None);
    u.set_fragment(None);
    u.to_string()
}

/// A parsed robots.txt policy for one origin.
#[derive(Debug)]
pub enum RobotsPolicy {
    AllowAll,
    DisallowAll,
    Rules(Box<Robot>),
}

impl RobotsPolicy {
    /// Build a policy from a robots.txt HTTP status and body.
    pub fn from_response(status: StatusCode, body: &[u8]) -> Self {
        if status.is_success() {
            match Robot::new(ROBOTS_AGENT, body) {
                Ok(r) => RobotsPolicy::Rules(Box::new(r)),
                // Unparseable robots.txt: be conservative.
                Err(_) => RobotsPolicy::DisallowAll,
            }
        } else if status.is_client_error() {
            RobotsPolicy::AllowAll
        } else {
            RobotsPolicy::DisallowAll
        }
    }

    pub fn allowed(&self, url: &Url) -> bool {
        match self {
            RobotsPolicy::AllowAll => true,
            RobotsPolicy::DisallowAll => false,
            RobotsPolicy::Rules(r) => r.allowed(url.as_str()),
        }
    }

    pub fn crawl_delay(&self) -> Option<Duration> {
        match self {
            RobotsPolicy::Rules(r) => r
                .delay
                .filter(|d| d.is_finite() && *d > 0.0)
                .map(|d| Duration::from_secs_f32(d.min(60.0))),
            _ => None,
        }
    }
}

/// Per-host rate limiter using slot reservation, so concurrent callers are
/// serialised correctly. Uses `tokio::time` so it can be tested with paused
/// time.
#[derive(Debug)]
pub struct RateLimiter {
    config: RateLimitConfig,
    next_slot: StdMutex<HashMap<String, Instant>>,
}

impl RateLimiter {
    pub fn new(config: RateLimitConfig) -> Self {
        Self {
            config,
            next_slot: StdMutex::new(HashMap::new()),
        }
    }

    /// Wait until a request to `host` is permitted and return the slot it
    /// was given. `min_interval` (e.g. a robots.txt Crawl-delay) raises the
    /// configured interval if larger.
    pub async fn acquire(&self, host: &str, min_interval: Option<Duration>) -> Instant {
        let interval = self
            .config
            .interval_for(host)
            .max(min_interval.unwrap_or(Duration::ZERO));
        let slot = {
            let mut map = self.next_slot.lock().expect("rate limiter poisoned");
            let now = Instant::now();
            let slot = map.get(host).copied().map_or(now, |n| n.max(now));
            map.insert(host.to_string(), slot + interval);
            slot
        };
        tokio::time::sleep_until(slot).await;
        slot
    }

    /// Hold the next request to `host` until at least `interval` after the
    /// request made at `slot`, for an interval learned only after that
    /// request was sent (a Crawl-delay read from robots.txt).
    pub fn space_after(&self, host: &str, slot: Instant, interval: Duration) {
        let mut map = self.next_slot.lock().expect("rate limiter poisoned");
        let next = map.entry(host.to_string()).or_insert(slot);
        *next = (*next).max(slot + interval);
    }
}

/// Everything a source needs to fetch data politely.
pub struct FetchContext {
    client: reqwest::Client,
    limiter: RateLimiter,
    robots: Mutex<HashMap<String, Arc<RobotsPolicy>>>,
    soft_errors: StdMutex<Vec<String>>,
    capture: StdMutex<Option<Vec<CapturedPage>>>,
    allow_loopback: bool,
}

impl FetchContext {
    pub fn new(rate_limit: RateLimitConfig) -> Result<Self, reqwest::Error> {
        Self::build(rate_limit, false)
    }

    /// For tests against local mock servers only: loopback addresses are
    /// allowed; every other rule still applies.
    pub fn new_allowing_loopback(rate_limit: RateLimitConfig) -> Result<Self, reqwest::Error> {
        Self::build(rate_limit, true)
    }

    fn build(rate_limit: RateLimitConfig, allow_loopback: bool) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .user_agent(user_agent())
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .dns_resolver(GuardedResolver { allow_loopback })
            // Followed by `send_following`, which can await robots.txt and
            // the rate limiter for each hop.
            .redirect(reqwest::redirect::Policy::none())
            // A proxy would resolve names itself, past the resolver.
            .no_proxy()
            .build()?;
        Ok(Self {
            client,
            allow_loopback,
            limiter: RateLimiter::new(rate_limit),
            robots: Mutex::new(HashMap::new()),
            soft_errors: StdMutex::new(Vec::new()),
            capture: StdMutex::new(None),
        })
    }

    /// Record a non-fatal error (e.g. one detail page of many failed). The
    /// runner counts these into `source_runs.errors`.
    pub fn report_error(&self, message: impl Into<String>) {
        let message = message.into();
        tracing::warn!(%message, "source reported a non-fatal error");
        self.soft_errors
            .lock()
            .expect("soft errors poisoned")
            .push(message);
    }

    /// Drain the non-fatal errors reported since the last call.
    pub fn take_errors(&self) -> Vec<String> {
        std::mem::take(&mut *self.soft_errors.lock().expect("soft errors poisoned"))
    }

    /// Start keeping the bodies of `get_text` / `get_json` responses.
    pub fn start_capture(&self) {
        *self.capture.lock().expect("capture poisoned") = Some(Vec::new());
    }

    /// Stop capturing and return what was kept, in fetch order.
    pub fn finish_capture(&self) -> Vec<CapturedPage> {
        self.capture
            .lock()
            .expect("capture poisoned")
            .take()
            .unwrap_or_default()
    }

    fn keep(&self, url: &Url, body: &str, json: bool) {
        let mut capture = self.capture.lock().expect("capture poisoned");
        if let Some(pages) = capture.as_mut()
            && body.len() <= MAX_CAPTURE_BYTES
            && pages.len() < MAX_CAPTURED_PAGES
        {
            pages.push(CapturedPage {
                url: redact(url),
                body: body.to_string(),
                json,
            });
        }
    }

    fn origin_and_host(url: &Url) -> Result<(String, String), FetchError> {
        let host = url
            .host_str()
            .ok_or_else(|| FetchError::InvalidUrl(url.to_string()))?
            .to_ascii_lowercase();
        Ok((url.origin().ascii_serialization(), host))
    }

    async fn robots_for(&self, url: &Url) -> Result<Arc<RobotsPolicy>, FetchError> {
        let (origin, host) = Self::origin_and_host(url)?;
        let mut cache = self.robots.lock().await;
        if let Some(p) = cache.get(&origin) {
            return Ok(p.clone());
        }
        let robots_url = Url::parse(&format!("{origin}/robots.txt"))
            .map_err(|_| FetchError::InvalidUrl(origin.clone()))?;
        let policy = match self.send_following(&robots_url, false).await {
            Ok((mut resp, slot)) => {
                let status = resp.status();
                let body = robots_body(&mut resp).await;
                let policy = RobotsPolicy::from_response(status, &body);
                if let Some(delay) = policy.crawl_delay() {
                    self.limiter.space_after(&host, slot, delay);
                }
                policy
            }
            Err(e) => {
                tracing::warn!(url = %robots_url, error = %e, "robots.txt unreachable; disallowing origin");
                RobotsPolicy::DisallowAll
            }
        };
        tracing::debug!(%origin, ?policy, "loaded robots.txt");
        let policy = Arc::new(policy);
        cache.insert(origin, policy.clone());
        Ok(policy)
    }

    /// GET `url`, following redirects: every hop passes the address check,
    /// its origin's robots.txt (when `obey_robots`; robots.txt itself is
    /// exempt) and its host's rate limit before it is sent. Returns the
    /// last response, whatever its status, and the first request's slot.
    async fn send_following(
        &self,
        url: &Url,
        obey_robots: bool,
    ) -> Result<(reqwest::Response, Instant), FetchError> {
        let mut current = url.clone();
        let mut first_slot = None;
        for hop in 0..=MAX_REDIRECTS {
            netguard::check_url(&current, self.allow_loopback).map_err(|e| {
                FetchError::Blocked {
                    reason: e.to_string(),
                    url: redact(&current),
                }
            })?;
            let crawl_delay = if obey_robots {
                // Boxed: `robots_for` fetches through this function too.
                let robots = Box::pin(self.robots_for(&current)).await?;
                if !robots.allowed(&current) {
                    return Err(FetchError::RobotsDisallowed(redact(&current)));
                }
                robots.crawl_delay()
            } else {
                None
            };
            let (_, host) = Self::origin_and_host(&current)?;
            let slot = self.limiter.acquire(&host, crawl_delay).await;
            let first_slot = *first_slot.get_or_insert(slot);
            tracing::debug!(url = %redact(&current), "GET");
            let resp =
                self.client.get(current.clone()).send().await.map_err(
                    |e| match blocked_reason(&e) {
                        Some(reason) => FetchError::Blocked {
                            reason,
                            url: redact(url),
                        },
                        None => FetchError::Http {
                            url: redact(url),
                            source: e.without_url(),
                        },
                    },
                )?;
            match redirect_target(&current, &resp) {
                Some(next) if hop < MAX_REDIRECTS => current = next,
                Some(_) => break,
                None => return Ok((resp, first_slot)),
            }
        }
        Err(FetchError::Blocked {
            reason: "too many redirects".into(),
            url: redact(url),
        })
    }

    /// GET `url` through [`Self::send_following`]. Non-2xx statuses are
    /// errors; so is a 202 (a possible anti-bot challenge). Failed
    /// responses are logged with the start of their body.
    async fn get(&self, url: &Url) -> Result<reqwest::Response, FetchError> {
        let (mut resp, _) = self.send_following(url, true).await?;
        let status = resp.status();
        if status.is_success() && status != StatusCode::ACCEPTED {
            return Ok(resp);
        }
        let content_type = header_str(&resp, reqwest::header::CONTENT_TYPE);
        let body = body_prefix(&mut resp).await;
        log_failed_fetch(url, status, content_type.as_deref(), &body);
        if status == StatusCode::ACCEPTED {
            return Err(FetchError::Challenge {
                url: redact(url),
                detail: format!(
                    "HTTP 202 Accepted (Content-Type: {})",
                    content_type.as_deref().unwrap_or("none")
                ),
            });
        }
        Err(FetchError::Status {
            status,
            url: redact(url),
        })
    }

    /// GET and return the body as text (invalid UTF-8 replaced).
    pub async fn get_text(&self, url: &Url) -> Result<String, FetchError> {
        let fetched = self.get_bytes_limited(url, MAX_BODY_BYTES).await?;
        let body = String::from_utf8_lossy(&fetched.bytes).into_owned();
        self.keep(url, &body, false);
        Ok(body)
    }

    /// GET a body (e.g. an image for the thumbnailer), refusing bodies
    /// over `limit` bytes: by `Content-Length` before reading, and while
    /// streaming otherwise. Same checks and status errors as every fetch.
    pub async fn get_bytes_limited(
        &self,
        url: &Url,
        limit: usize,
    ) -> Result<FetchedBytes, FetchError> {
        let too_large = || FetchError::TooLarge {
            url: redact(url),
            limit,
        };
        let mut resp = self.get(url).await?;
        if resp
            .content_length()
            .is_some_and(|n| n > u64::try_from(limit).unwrap_or(u64::MAX))
        {
            return Err(too_large());
        }
        let landed = resp.url().clone();
        let status = resp.status();
        let content_type = header_str(&resp, reqwest::header::CONTENT_TYPE);
        let etag = header_str(&resp, reqwest::header::ETAG);
        let last_modified = header_str(&resp, reqwest::header::LAST_MODIFIED);
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| FetchError::Http {
            url: redact(url),
            source: e.without_url(),
        })? {
            if bytes.len() + chunk.len() > limit {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(FetchedBytes {
            url: landed,
            status,
            bytes,
            content_type,
            etag,
            last_modified,
        })
    }

    /// GET and decode the body as JSON. A body that doesn't decode is
    /// logged; served as `text/html` it is a [`FetchError::Challenge`] (an
    /// intermittent HTML page in place of an API's JSON), otherwise a
    /// [`FetchError::Decode`] naming the response's content type. HTML is
    /// judged only after decoding fails: some sites serve valid JSON as
    /// `text/html`, and PHP notices put `<br />` before JSON.
    pub async fn get_json<T: DeserializeOwned>(&self, url: &Url) -> Result<T, FetchError> {
        let fetched = self.get_bytes_limited(url, MAX_BODY_BYTES).await?;
        self.keep(url, &String::from_utf8_lossy(&fetched.bytes), true);
        serde_json::from_slice(&fetched.bytes).map_err(|e| {
            let content_type = fetched.content_type.as_deref();
            log_failed_fetch(url, fetched.status, content_type, &fetched.bytes);
            let content_type_label = content_type.unwrap_or("none");
            if is_html(content_type) {
                FetchError::Challenge {
                    url: redact(url),
                    detail: format!(
                        "an HTML page instead of JSON (Content-Type: {content_type_label})"
                    ),
                }
            } else {
                FetchError::Decode {
                    url: redact(url),
                    message: format!("{e} (Content-Type: {content_type_label})"),
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERPENTINE_ROBOTS: &[u8] =
        include_bytes!("../tests/fixtures/scrapers/serpentine-galleries/robots.txt");

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn user_agent_is_descriptive() {
        let ua = user_agent();
        assert_eq!(
            ua,
            format!(
                "MuseNMingleBot/{} (+https://musenmingle.interstellarai.net/about#for-venues)",
                crate::VERSION
            )
        );
    }

    #[test]
    fn robots_serpentine_fixture_allows_whats_on() {
        let p = RobotsPolicy::from_response(StatusCode::OK, SERPENTINE_ROBOTS);
        assert!(p.allowed(&u("https://www.serpentinegalleries.org/whats-on/")));
        assert!(p.allowed(&u(
            "https://www.serpentinegalleries.org/whats-on/amar-kanwar-exhibition/"
        )));
        assert!(!p.allowed(&u("https://www.serpentinegalleries.org/cms/wp-admin/")));
        assert!(p.allowed(&u(
            "https://www.serpentinegalleries.org/cms/wp-admin/admin-ajax.php"
        )));
    }

    #[test]
    fn robots_rules_for_our_agent_and_wildcard() {
        let txt = b"User-agent: *\nDisallow: /private\n\nUser-agent: MuseNMingleBot\nDisallow: /events/secret\nAllow: /events/secret/ok\nCrawl-delay: 5\n";
        let p = RobotsPolicy::from_response(StatusCode::OK, txt);
        // Our specific group wins over `*`, so /private is allowed for us.
        assert!(p.allowed(&u("https://x.test/private")));
        assert!(!p.allowed(&u("https://x.test/events/secret/a")));
        assert!(p.allowed(&u("https://x.test/events/secret/ok")));
        assert_eq!(p.crawl_delay(), Some(Duration::from_secs(5)));

        let all = RobotsPolicy::from_response(StatusCode::OK, b"User-agent: *\nDisallow: /\n");
        assert!(!all.allowed(&u("https://x.test/anything")));
        assert!(all.allowed(&u("https://x.test/robots.txt")));
    }

    #[test]
    fn robots_status_semantics() {
        assert!(
            RobotsPolicy::from_response(StatusCode::NOT_FOUND, b"").allowed(&u("https://x.test/a"))
        );
        assert!(
            !RobotsPolicy::from_response(StatusCode::SERVICE_UNAVAILABLE, b"")
                .allowed(&u("https://x.test/a"))
        );
    }

    #[test]
    fn redact_strips_query() {
        assert_eq!(
            redact(&u("https://api.test/x.json?apikey=SECRET&page=1")),
            "https://api.test/x.json"
        );
    }

    #[tokio::test]
    async fn capture_keeps_text_and_json_bodies_only_while_on() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/page"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<p>Hi</p>"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"a":1}"#))
            .mount(&server)
            .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let page = u(&format!("{}/page?key=SECRET", server.uri()));
        let api = u(&format!("{}/api?apikey=SECRET", server.uri()));

        ctx.get_text(&page).await.unwrap();
        assert!(ctx.finish_capture().is_empty(), "capture is off by default");

        ctx.start_capture();
        ctx.get_text(&page).await.unwrap();
        let _: serde_json::Value = ctx.get_json(&api).await.unwrap();
        let pages = ctx.finish_capture();
        assert_eq!(
            pages,
            vec![
                CapturedPage {
                    url: format!("{}/page", server.uri()),
                    body: "<p>Hi</p>".into(),
                    json: false,
                },
                CapturedPage {
                    url: format!("{}/api", server.uri()),
                    body: r#"{"a":1}"#.into(),
                    json: true,
                },
            ]
        );

        ctx.get_text(&page).await.unwrap();
        assert!(
            ctx.finish_capture().is_empty(),
            "finish_capture turns it off"
        );
    }

    #[tokio::test]
    async fn strict_context_refuses_loopback_without_any_request() {
        let server = wiremock::MockServer::start().await;
        let ctx = FetchContext::new(RateLimitConfig::disabled()).unwrap();
        let err = ctx
            .get_text(&u(&format!("{}/page?key=SECRET", server.uri())))
            .await
            .unwrap_err();
        assert!(matches!(err, FetchError::Blocked { .. }), "{err}");
        assert!(!err.to_string().contains("SECRET"), "{err}");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    async fn redirecting_server(hops: &[(&str, String)]) -> wiremock::MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(path("/robots.txt"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/ok"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;
        for (from, to) in hops {
            let to = to.replace("{base}", &server.uri()).replace(
                "{localhost}",
                &server.uri().replace("127.0.0.1", "localhost"),
            );
            Mock::given(method("GET"))
                .and(path(*from))
                .respond_with(ResponseTemplate::new(302).insert_header("location", to.as_str()))
                .mount(&server)
                .await;
        }
        server
    }

    #[tokio::test]
    async fn redirects_to_non_public_targets_are_refused() {
        let server = redirecting_server(&[
            ("/to-private", "http://10.0.0.1/x".into()),
            (
                "/to-metadata",
                "http://169.254.169.254/latest/meta-data/".into(),
            ),
            ("/to-railway", "http://api.railway.internal/".into()),
            ("/to-localhost-name", "{localhost}/ok".into()),
            ("/to-ftp", "ftp://example.org/".into()),
        ])
        .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        for from in [
            "/to-private",
            "/to-metadata",
            "/to-railway",
            "/to-localhost-name",
            "/to-ftp",
        ] {
            let err = ctx
                .get_text(&u(&format!("{}{from}", server.uri())))
                .await
                .unwrap_err();
            assert!(matches!(err, FetchError::Blocked { .. }), "{from}: {err}");
        }
    }

    #[tokio::test]
    async fn at_most_three_redirects_are_followed() {
        let hop = |to: &str| format!("{{base}}{to}");
        let server = redirecting_server(&[
            ("/a1", hop("/a2")),
            ("/a2", hop("/a3")),
            ("/a3", hop("/ok")),
            ("/b1", hop("/b2")),
            ("/b2", hop("/b3")),
            ("/b3", hop("/b4")),
            ("/b4", hop("/ok")),
        ])
        .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let three = ctx.get_text(&u(&format!("{}/a1", server.uri()))).await;
        assert_eq!(three.unwrap(), "ok");
        let four = ctx
            .get_text(&u(&format!("{}/b1", server.uri())))
            .await
            .unwrap_err();
        assert!(matches!(four, FetchError::Blocked { .. }), "{four}");
    }

    /// #510: a redirect hop is a request to its own site, so that site's
    /// robots.txt decides whether it is sent.
    #[tokio::test]
    async fn redirect_hops_obey_the_target_sites_robots_txt() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let target = MockServer::start().await;
        Mock::given(path("/robots.txt"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("User-agent: *\nDisallow: /private\n"),
            )
            .mount(&target)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("target"))
            .mount(&target)
            .await;
        let origin = redirecting_server(&[
            ("/to-private", format!("{}/private", target.uri())),
            ("/to-public", format!("{}/public", target.uri())),
        ])
        .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();

        let refused = ctx
            .get_text(&u(&format!("{}/to-private", origin.uri())))
            .await
            .unwrap_err();
        assert!(
            matches!(refused, FetchError::RobotsDisallowed(_)),
            "{refused}"
        );
        let followed = ctx
            .get_text(&u(&format!("{}/to-public", origin.uri())))
            .await
            .unwrap();
        assert_eq!(followed, "target");

        let paths: Vec<String> = target
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| r.url.path().to_string())
            .collect();
        assert_eq!(paths, ["/robots.txt", "/public"]);
    }

    /// #510: each redirect hop waits for its host's rate-limit slot.
    #[tokio::test]
    async fn redirect_hops_take_a_rate_limit_slot() {
        let server = redirecting_server(&[("/from", "{base}/ok".into())]).await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig {
            default_interval: Duration::from_millis(300),
            overrides: HashMap::new(),
        })
        .unwrap();
        let started = std::time::Instant::now();
        let body = ctx
            .get_text(&u(&format!("{}/from", server.uri())))
            .await
            .unwrap();
        assert_eq!(body, "ok");
        // robots.txt, then /from 300 ms later, then /ok 300 ms after that.
        assert!(
            started.elapsed() >= Duration::from_millis(600),
            "{:?}",
            started.elapsed()
        );
    }

    /// #510: a hop to another site is rate-limited as that site, not as
    /// the site the redirect came from.
    #[tokio::test]
    async fn a_redirect_hop_is_rate_limited_by_its_own_host() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // Rate limits are per host, not per port, so the target needs its
        // own loopback address (Linux routes all of 127.0.0.0/8 to lo).
        let listener = std::net::TcpListener::bind("127.0.0.2:0").expect("bind 127.0.0.2");
        let target = MockServer::builder().listener(listener).start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("target"))
            .mount(&target)
            .await;
        let origin = redirecting_server(&[("/from", format!("{}/ok", target.uri()))]).await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig {
            default_interval: Duration::ZERO,
            overrides: HashMap::from([("127.0.0.2".to_string(), Duration::from_millis(500))]),
        })
        .unwrap();
        let started = std::time::Instant::now();
        let body = ctx
            .get_text(&u(&format!("{}/from", origin.uri())))
            .await
            .unwrap();
        assert_eq!(body, "target");
        // The target's robots.txt, then its /ok 500 ms later.
        assert!(
            started.elapsed() >= Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
    }

    /// A robots.txt that redirects (http → https, apex → www) is followed,
    /// not read as a 3xx that would disallow the whole site.
    #[tokio::test]
    async fn a_redirecting_robots_txt_is_followed() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let target = MockServer::start().await;
        Mock::given(path("/robots.txt"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("User-agent: *\nDisallow: /x\n"),
            )
            .mount(&target)
            .await;
        let origin = MockServer::start().await;
        Mock::given(path("/robots.txt"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("location", format!("{}/robots.txt", target.uri()).as_str()),
            )
            .mount(&origin)
            .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let policy = ctx.robots_for(&u(&origin.uri())).await.unwrap();
        assert!(!policy.allowed(&u(&format!("{}/x", origin.uri()))));
        assert!(policy.allowed(&u(&format!("{}/y", origin.uri()))));
    }

    #[tokio::test]
    async fn text_and_json_bodies_over_the_cap_are_refused() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b' '; MAX_BODY_BYTES + 1]))
            .mount(&server)
            .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let url = u(&format!("{}/big", server.uri()));
        let text = ctx.get_text(&url).await.unwrap_err();
        assert!(matches!(text, FetchError::TooLarge { .. }), "{text}");
        let json = ctx.get_json::<serde_json::Value>(&url).await.unwrap_err();
        assert!(matches!(json, FetchError::TooLarge { .. }), "{json}");
    }

    /// #501: a robots.txt is read only to its cap, and a line the cap cuts
    /// is dropped rather than read as a shorter (wider) rule.
    #[tokio::test]
    async fn robots_txt_is_read_to_its_cap_in_whole_lines() {
        let head = "User-agent: *\nDisallow: /early\n";
        let cut_at = "Allow: /";
        let padding = MAX_ROBOTS_BYTES - head.len() - cut_at.len();
        let body = format!(
            "{head}{}\nAllow: /early\nDisallow: /late\n",
            "#".repeat(padding - 1)
        );
        let server = serving(wiremock::ResponseTemplate::new(200).set_body_string(body)).await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let policy = ctx.robots_for(&u(&server.uri())).await.unwrap();
        assert!(!policy.allowed(&u(&format!("{}/early", server.uri()))));
        assert!(policy.allowed(&u(&format!("{}/late", server.uri()))));
    }

    async fn serving(template: wiremock::ResponseTemplate) -> wiremock::MockServer {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(template)
            .mount(&server)
            .await;
        server
    }

    /// #401: SiteGround answers a suspected bot with a 202 HTML challenge.
    #[tokio::test]
    async fn a_202_challenge_page_is_a_challenge_error() {
        let server = serving(
            wiremock::ResponseTemplate::new(202)
                .insert_header("sg-captcha", "challenge")
                .set_body_raw(
                    r#"<html><head><meta http-equiv="refresh" content="0;/.well-known/sgcaptcha/?r=%2Fwp-json%2F"></head></html>"#,
                    "text/html",
                ),
        )
        .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let url = u(&format!("{}/wp-json/events?key=secret", server.uri()));
        let json = ctx.get_json::<serde_json::Value>(&url).await.unwrap_err();
        let text = ctx.get_text(&url).await.unwrap_err();
        for err in [json, text] {
            assert!(matches!(err, FetchError::Challenge { .. }), "{err}");
            let message = err.to_string();
            assert!(message.contains("possible anti-bot challenge"), "{message}");
            assert!(
                message.contains("HTTP 202 Accepted (Content-Type: text/html"),
                "{message}"
            );
            assert!(!message.contains("secret"), "{message}");
        }
    }

    /// #401: the Cinema Museum's API now and then answers 200 with an HTML
    /// page instead of JSON.
    #[tokio::test]
    async fn html_in_place_of_json_is_a_challenge_error() {
        let server = serving(
            wiremock::ResponseTemplate::new(200)
                .set_body_raw("<!DOCTYPE html><html></html>", "text/html; charset=UTF-8"),
        )
        .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let url = u(&format!("{}/wp-json/events?key=secret", server.uri()));
        let err = ctx.get_json::<serde_json::Value>(&url).await.unwrap_err();
        assert!(matches!(err, FetchError::Challenge { .. }), "{err}");
        assert!(
            err.to_string()
                .ends_with("an HTML page instead of JSON (Content-Type: text/html; charset=UTF-8)"),
            "{err}"
        );
        assert!(!err.to_string().contains("secret"), "{err}");
    }

    /// A PHP notice before an API's JSON is not a challenge.
    #[tokio::test]
    async fn other_json_decode_errors_stay_decode_errors() {
        let server = serving(
            wiremock::ResponseTemplate::new(200)
                .set_body_raw("<br />\n<b>Notice</b>: x\n{\"a\":1}", "application/json"),
        )
        .await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let url = u(&format!("{}/wp-json/events", server.uri()));
        let err = ctx.get_json::<serde_json::Value>(&url).await.unwrap_err();
        assert!(matches!(err, FetchError::Decode { .. }), "{err}");
        assert!(
            err.to_string()
                .ends_with("(Content-Type: application/json)"),
            "{err}"
        );
    }

    #[test]
    fn failed_fetch_snippets_redact_credentials_and_stay_short() {
        let url = u("https://example.org/api?apikey=SECRET%2Fx&access-token=TOK123&q=&page=1");
        let body = format!(
            "<h1>Error 1015</h1> page 1\tSECRET/x\n and SECRET%2Fx TOK123\n{}",
            "padding ".repeat(400)
        );
        let snippet = body_snippet(&url, body.as_bytes());
        assert!(!snippet.contains("SECRET"), "{snippet}");
        assert!(!snippet.contains("TOK123"), "{snippet}");
        assert!(
            snippet.starts_with("<h1>Error 1015</h1> page 1 [redacted]"),
            "{snippet}"
        );
        assert!(!snippet.contains(['\n', '\t']), "{snippet}");
        assert!(
            snippet.chars().count() <= FAILED_BODY_SNIPPET_CHARS,
            "{snippet}"
        );
    }

    /// A secret past the snippet's length, or cut off by a partial read,
    /// never leaks a fragment.
    #[test]
    fn failed_fetch_snippets_redact_before_truncating() {
        let url = u("https://example.org/api?apikey=ABCDEFGHIJKLMNOP");
        let echoed = format!("{}ABCDEFGHIJKLMNOP", "\n".repeat(2000));
        assert_eq!(body_snippet(&url, echoed.as_bytes()), "[redacted]");
        assert_eq!(body_snippet(&url, b"bad key ABCDEFGH"), "bad key");
    }

    #[test]
    fn html_is_judged_by_media_type() {
        assert!(is_html(Some("text/html")));
        assert!(is_html(Some("Text/HTML; charset=UTF-8")));
        assert!(!is_html(Some("application/json")));
        assert!(!is_html(Some("text/htmlx")));
        assert!(!is_html(None));
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limiter_spaces_requests_per_host() {
        let rl = RateLimiter::new(RateLimitConfig::default());
        let start = Instant::now();
        rl.acquire("a.test", None).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        rl.acquire("a.test", None).await;
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        // Another host is independent.
        let t = Instant::now();
        rl.acquire("b.test", None).await;
        assert_eq!(t.elapsed(), Duration::ZERO);
        // Crawl-delay larger than the configured interval wins.
        rl.acquire("a.test", Some(Duration::from_secs(10))).await;
        assert_eq!(start.elapsed(), Duration::from_secs(4));
        rl.acquire("a.test", None).await;
        assert_eq!(start.elapsed(), Duration::from_secs(14));
    }

    #[test]
    fn robots_crawl_delay_group_precedence_and_fractions() {
        let ours_wins =
            b"User-agent: *\nCrawl-delay: 30\n\nUser-agent: MuseNMingleBot\nCrawl-delay: 5\n";
        let p = RobotsPolicy::from_response(StatusCode::OK, ours_wins);
        assert_eq!(p.crawl_delay(), Some(Duration::from_secs(5)));
        let wildcard =
            RobotsPolicy::from_response(StatusCode::OK, b"User-agent: *\nCrawl-delay: 7\n");
        assert_eq!(wildcard.crawl_delay(), Some(Duration::from_secs(7)));
        let fractional =
            RobotsPolicy::from_response(StatusCode::OK, b"User-agent: *\nCrawl-delay: 2.5\n");
        assert_eq!(fractional.crawl_delay(), Some(Duration::from_millis(2500)));
    }

    #[tokio::test(start_paused = true)]
    async fn crawl_delay_spaces_the_first_request_after_robots_txt() {
        let rl = RateLimiter::new(RateLimitConfig::default());
        let delay = Duration::from_secs(20);
        let start = Instant::now();
        let robots_slot = rl.acquire("a.test", None).await;
        rl.space_after("a.test", robots_slot, delay);
        rl.acquire("a.test", Some(delay)).await;
        assert_eq!(start.elapsed(), delay);
        rl.acquire("a.test", Some(delay)).await;
        assert_eq!(start.elapsed(), 2 * delay);
    }

    #[tokio::test(start_paused = true)]
    async fn crawl_delay_below_the_interval_does_not_speed_us_up() {
        let rl = RateLimiter::new(RateLimitConfig::default());
        let delay = Duration::from_secs(1);
        let start = Instant::now();
        let robots_slot = rl.acquire("a.test", None).await;
        rl.space_after("a.test", robots_slot, delay);
        rl.acquire("a.test", Some(delay)).await;
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        rl.acquire("a.test", Some(delay)).await;
        assert_eq!(start.elapsed(), Duration::from_secs(4));
    }

    #[tokio::test(start_paused = true)]
    async fn crawl_delay_on_one_host_does_not_slow_another() {
        let rl = RateLimiter::new(RateLimitConfig::default());
        let robots_slot = rl.acquire("a.test", None).await;
        rl.acquire("b.test", None).await;
        rl.space_after("a.test", robots_slot, Duration::from_secs(60));
        let t = Instant::now();
        rl.acquire("b.test", None).await;
        assert_eq!(t.elapsed(), Duration::from_secs(2));
        rl.acquire("c.test", None).await;
        assert_eq!(t.elapsed(), Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limiter_serialises_concurrent_callers() {
        let rl = Arc::new(RateLimiter::new(RateLimitConfig::default()));
        let start = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..3 {
            let rl = rl.clone();
            handles.push(tokio::spawn(async move {
                rl.acquire("a.test", None).await;
                Instant::now()
            }));
        }
        let mut times: Vec<Duration> = Vec::new();
        for h in handles {
            times.push(h.await.unwrap() - start);
        }
        times.sort();
        assert_eq!(
            times,
            vec![
                Duration::ZERO,
                Duration::from_secs(2),
                Duration::from_secs(4)
            ]
        );
    }
}
