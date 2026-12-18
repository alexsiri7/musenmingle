//! Human-facing HTML pages, server-rendered by the API process itself:
//! `GET /events/{id}`, `GET /sources` and `POST /suggest` (the "Suggest a
//! venue site" form); the home page (`GET /`, filterable upcoming events)
//! is in `web/home.rs` with its filters in `web/filters.rs`, and the
//! calendar views and `.ics` feed are in `web/calendar_page.rs`.
//!
//! Templating is `maud`: templates are Rust code checked at compile time, and
//! every interpolated value is HTML-escaped unless explicitly wrapped in
//! `PreEscaped` (which this module never does with data). Pages use no
//! JavaScript and no third-party assets; the stylesheet is served from
//! `/static/style.css`, so the Content-Security-Policy needs no
//! `'unsafe-inline'`. Images are only our own thumbnails (`/thumbs/...`,
//! see `crate::thumbs`), each credited to its source, so `img-src` is
//! `'self'`.
//!
//! Links to venues and sources use `rel="noopener"` but deliberately NOT
//! `noreferrer`: we want venues to see (via the Referer, which our
//! `Referrer-Policy: strict-origin-when-cross-origin` limits to our origin)
//! that visitors came from Muse & Mingle. Cards lead to our own detail page
//! (title, image and "Details" button), with the source's page as the link
//! under them; on the detail page the primary call to action is the source's
//! own page ("See it on Barbican →"). Everything shown comes from the same helpers as the
//! JSON API (`api::event_page`, `api::event_by_id`, `api::source_values`,
//! `api::submit_suggestion`), and filters go through `listing::parse_query`,
//! so validation is identical.

use std::net::SocketAddr;
use std::sync::LazyLock;

use axum::Router;
use axum::extract::rejection::FormRejection;
use axum::extract::{ConnectInfo, Form, Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, NaiveTime, Utc};
use chrono_tz::Europe::London;
use maud::{DOCTYPE, Markup, html};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::api::{self, AppState, CountsJson, EventJson, SourceLinkJson};
use crate::listing;
use crate::model::{Session, SourceKind};
use crate::repo;
use crate::share::{self, ShareEvent};
use crate::suggestions::{MAX_NOTE_CHARS, Outcome};

mod calendar_page;
pub use calendar_page::SITE_ORIGIN;
mod filters;
mod home;
pub(crate) use home::QuickPickCache;
pub mod map;

/// Content-Security-Policy for every HTML response.
/// Images are our own thumbnails only (`/thumbs/...`), never hotlinked.
pub const CSP: &str = "default-src 'self'; script-src 'self'; img-src 'self'; \
     style-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

/// Site name shown in page titles and the header (the crate is `musenmingle`).
pub const BRAND: &str = "Muse & Mingle";

const TAGLINE: &str = "What's on in London for creative people";

/// Events per page on `/`.
pub const PAGE_SIZE: i64 = 24;

const STYLESHEET_SRC: &str = include_str!("web.css");

/// Self-hosted fonts (SIL OFL 1.1, licences in `static/fonts/`), subset to
/// Latin + Latin-1 + common punctuation: Hanken Grotesk as one variable
/// file (weights 400–700) and JetBrains Mono 400. Served from our origin
/// (`font-src` falls back to `default-src 'self'`).
pub const FONTS: [(&str, &[u8]); 2] = [
    (
        "hanken-grotesk-latin-var.woff2",
        include_bytes!("../static/fonts/hanken-grotesk-latin-var.woff2"),
    ),
    (
        "jetbrains-mono-latin-400.woff2",
        include_bytes!("../static/fonts/jetbrains-mono-latin-400.woff2"),
    ),
];

/// `/static/fonts/<name>?v=<content hash>` (cached for a year, like the script).
fn font_url(name: &str, bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    let v: String = hash[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("/static/fonts/{name}?v={v}")
}

static FONT_URLS: LazyLock<Vec<String>> =
    LazyLock::new(|| FONTS.iter().map(|(n, b)| font_url(n, b)).collect());

/// `/static/style.css?v=<content hash>`, so a deploy never pairs new markup
/// with a cached old stylesheet.
static STYLESHEET_URL: LazyLock<String> = LazyLock::new(|| {
    let hash = Sha256::digest(STYLESHEET.as_bytes());
    let v: String = hash[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("/static/style.css?v={v}")
});

/// The stylesheet with each font's URL versioned by its content.
static STYLESHEET: LazyLock<String> = LazyLock::new(|| {
    FONTS
        .iter()
        .zip(FONT_URLS.iter())
        .fold(STYLESHEET_SRC.to_string(), |css, ((name, _), url)| {
            css.replace(&format!("/static/fonts/{name}\""), &format!("{url}\""))
        })
});

/// The one first-party script ("Saved" events; progressive enhancement).
const APP_JS: &str = include_str!("web.js");

/// `/static/app.js?v=<content hash>`: the URL changes with the content, so
/// the script can be cached for a year.
static APP_JS_URL: LazyLock<String> = LazyLock::new(|| {
    let hash = Sha256::digest(APP_JS.as_bytes());
    let v: String = hash[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("/static/app.js?v={v}")
});

/// A preset area: a shortcut for a group of boroughs in the home-page
/// filter (`near=<key>`, issue #79), and a map view on `/map` (its centre
/// and radius).
pub struct Area {
    pub key: &'static str,
    pub label: &'static str,
    pub lat: f64,
    pub lng: f64,
    pub radius_km: f64,
    /// The boroughs (`crate::borough::BOROUGHS` keys) the home page lists
    /// for it. Whole boroughs only, so a group is wider than its label.
    pub boroughs: &'static [&'static str],
}

pub const AREAS: [Area; 4] = [
    Area {
        key: "central",
        label: "Central & South Bank",
        lat: 51.5074,
        lng: -0.1225,
        radius_km: 2.5,
        boroughs: &["westminster", "city-of-london", "lambeth", "southwark"],
    },
    Area {
        key: "east",
        label: "East (City, Shoreditch, Whitechapel)",
        lat: 51.5200,
        lng: -0.0750,
        radius_km: 3.0,
        boroughs: &["city-of-london", "hackney", "tower-hamlets"],
    },
    Area {
        key: "kings-cross",
        label: "King's Cross",
        lat: 51.5320,
        lng: -0.1240,
        radius_km: 1.5,
        boroughs: &["camden", "islington"],
    },
    Area {
        key: "south-kensington",
        label: "South Kensington & Hyde Park",
        lat: 51.4990,
        lng: -0.1750,
        radius_km: 2.0,
        boroughs: &["kensington-and-chelsea", "westminster"],
    },
];

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(home::home))
        .route("/events/{id}", get(event_detail))
        .route("/venues/{slug}", get(venue_page))
        .route("/sources", get(sources))
        .route("/about", get(about))
        .route(
            "/contact",
            get(contact_page)
                .post(contact_submit)
                .layer(axum::extract::DefaultBodyLimit::max(CONTACT_BODY_LIMIT)),
        )
        .route("/suggest", post(suggest))
        .route("/static/style.css", get(stylesheet))
        .route("/favicon.ico", get(favicon_ico))
        .route("/favicon.svg", get(favicon_svg))
        .route("/apple-touch-icon.png", get(apple_touch_icon))
        .route("/static/app.js", get(app_js))
        .route("/static/fonts/{name}", get(font))
        .route("/saved", get(saved))
        .route("/calendar", get(calendar_page::calendar_page))
        .route("/calendar.ics", get(calendar_page::calendar_feed))
        .route("/saved/calendar", get(calendar_page::saved_calendar))
        .route("/thumbs/{name}", get(thumbnail))
        .merge(map::routes())
}

/// `GET /thumbs/{event_id}-{hash}.jpg` (immutable: the hash changes with the
/// bytes) or `GET /thumbs/{event_id}` (current thumbnail, revalidated).
/// A stale hash or unknown id is 404.
async fn thumbnail(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let not_found = || (StatusCode::NOT_FOUND, "not found").into_response();
    let Some((id, want_hash)) = crate::thumbs::parse_thumb_name(&name) else {
        return not_found();
    };
    let t = match repo::get_thumbnail(&state.pool, id).await {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(),
        Err(e) => {
            tracing::error!(error = %e, "thumbnail query failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response();
        }
    };
    if want_hash.is_some_and(|h| h != t.content_hash) {
        return not_found();
    }
    let etag = format!("\"{}\"", t.content_hash);
    let cache = if want_hash.is_some() {
        "public, max-age=604800, immutable"
    } else {
        "public, max-age=604800"
    };
    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|e| e.trim() == etag || e.trim() == "*"));
    let mut resp = if matches {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (StatusCode::OK, t.bytes).into_response()
    };
    let h = resp.headers_mut();
    if !matches {
        if let Ok(v) = HeaderValue::from_str(&t.content_type) {
            h.insert(header::CONTENT_TYPE, v);
        }
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

/// Site icons, served from our own origin (`img-src 'self'`).
const FAVICON_SVG: &str = include_str!("icons/favicon.svg");
const FAVICON_ICO: &[u8] = include_bytes!("icons/favicon.ico");
const APPLE_TOUCH_ICON: &[u8] = include_bytes!("icons/apple-touch-icon.png");

fn icon(content_type: &'static str, body: impl IntoResponse) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
        .into_response()
}

async fn favicon_svg() -> Response {
    icon("image/svg+xml", FAVICON_SVG)
}

async fn favicon_ico() -> Response {
    icon("image/x-icon", FAVICON_ICO)
}

async fn apple_touch_icon() -> Response {
    icon("image/png", APPLE_TOUCH_ICON)
}

async fn stylesheet(RawQuery(q): RawQuery) -> Response {
    // Versioned URLs (what pages link to) are immutable; a bare URL revalidates hourly.
    let cache = if q.is_some_and(|q| q.starts_with("v=")) {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    };
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, cache),
        ],
        STYLESHEET.as_str(),
    )
        .into_response()
}

async fn font(Path(name): Path<String>) -> Response {
    let Some((_, bytes)) = FONTS.iter().find(|(n, _)| *n == name) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "font/woff2"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        *bytes,
    )
        .into_response()
}

async fn app_js() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        APP_JS,
    )
        .into_response()
}

// ---------------------------------------------------------------- layout

/// Which main-navigation item a page belongs to (`aria-current="page"`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Nav {
    Events,
    Calendar,
    Map,
    Saved,
    Sources,
    About,
    Other,
}

/// The wordmark: a square frame with a cobalt dot (inline SVG, decorative;
/// the link's text is the site name). Colours come from the stylesheet.
fn brand_mark() -> Markup {
    html! {
        svg class="brand-mark" aria-hidden="true" focusable="false" viewBox="0 0 28 28" width="28" height="28" {
            rect class="frame" x="1" y="1" width="26" height="26" {}
            circle class="spot" cx="14" cy="14" r="4.5" {}
        }
    }
}

/// `title` is the page's own name ("Sources" → "Sources · Muse & Mingle"); empty
/// for the home page ("Muse & Mingle — What's on in London for creative people").
/// `main` brings its own full-width sections (see [`head_band`]).
fn page(status: StatusCode, title: &str, nav: Nav, main: Markup) -> Response {
    page_with_head(status, title, nav, html! {}, main)
}

/// [`page`] with extra `<head>` elements (an event's Open Graph tags).
fn page_with_head(
    status: StatusCode,
    title: &str,
    nav: Nav,
    head: Markup,
    main: Markup,
) -> Response {
    let item = |href: &str, label: &str, me: Nav| {
        html! {
            a href=(href) aria-current=[(nav == me).then_some("page")] { (label) }
        }
    };
    let doc = html! {
        (DOCTYPE)
        html lang="en-GB" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title {
                    @if title.is_empty() { (BRAND) " — " (TAGLINE) } @else { (title) " · " (BRAND) }
                }
                link rel="icon" href="/favicon.ico" sizes="32x32";
                link rel="icon" href="/favicon.svg" type="image/svg+xml";
                link rel="apple-touch-icon" href="/apple-touch-icon.png";
                (head)
                @for url in FONT_URLS.iter() {
                    link rel="preload" href=(url) as="font" type="font/woff2" crossorigin;
                }
                link rel="stylesheet" href=(STYLESHEET_URL.as_str());
                script src=(APP_JS_URL.as_str()) defer {}
            }
            body {
                a class="skip" href="#main" { "Skip to content" }
                header class="site" {
                    div class="wrap-x" {
                        div class="brand-block" {
                            a class="brand" href="/" { (brand_mark()) span { (BRAND) } }
                            span class="tagline" { (TAGLINE) }
                        }
                        nav class="primary" aria-label="Site" {
                            (item("/", "Events", Nav::Events))
                            (item("/calendar", "Calendar", Nav::Calendar))
                            (item("/map", "Map", Nav::Map))
                            a href="/saved" aria-current=[(nav == Nav::Saved).then_some("page")] {
                                "Saved"
                                span class="count" data-saved-count hidden { "0" }
                            }
                            (item("/sources", "Sources", Nav::Sources))
                            (item("/about", "About", Nav::About))
                        }
                        div class="utility" {
                            a href="#suggest" { "+ Suggest a venue" }
                        }
                    }
                }
                main id="main" {
                    (main)
                    p id="save-status" class="vh" role="status" aria-live="polite" {}
                    p id="toast" class="toast" role="status" aria-live="polite" hidden {}
                }
                footer class="site" {
                    div class="wrap-x" {
                        (suggest_form())
                        div class="footer-meta" {
                            p class="eyebrow" { span class="dot" {} "London" }
                            p class="small" {
                                (BRAND) " is a free, non-commercial guide. Data from venue sites and "
                                "ticketing APIs, credited and linked."
                            }
                            ul class="footer-links" {
                                li { a href="/about" { "About & our approach" } }
                                li { a href="/sources" { "Sources" } }
                                li { a href="/contact" { "Contact" } }
                                li { a href="/v1/events" { "JSON" } }
                            }
                        }
                    }
                }
            }
        }
    };
    let mut resp = (status, doc.into_string()).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    resp
}

/// The white heading band at the top of a page: a mono eyebrow, the `h1`
/// and an optional lede.
fn head_band(eyebrow: &str, title: Markup, lede: Option<Markup>) -> Markup {
    html! {
        section class="page-head" {
            div class="wrap-x" {
                p class="eyebrow" { span class="dot" {} (eyebrow) }
                h1 { (title) }
                @if let Some(l) = lede { p class="lede" { (l) } }
            }
        }
    }
}

/// A plain page: heading band, then `body` on the wall wash.
fn simple_page(
    status: StatusCode,
    title: &str,
    nav: Nav,
    eyebrow: &str,
    lede: Option<Markup>,
    body: Markup,
) -> Response {
    page(
        status,
        title,
        nav,
        html! {
            (head_band(eyebrow, html! { (title) }, lede))
            div class="page-body" { div class="wrap-x" { (body) } }
        },
    )
}

fn suggest_form() -> Markup {
    html! {
        form class="suggest" id="suggest" method="post" action="/suggest" {
            h2 { "Suggest a venue site" }
            p class="small" { "Know a gallery, studio or venue we should list? Send us its website." }
            label for="suggest-url" { "Website URL" }
            input id="suggest-url" name="url" type="url" required
                placeholder="https://" maxlength="2048" autocomplete="url";
            label for="suggest-note" { "Note (optional)" }
            textarea id="suggest-note" name="note" rows="2" maxlength=(MAX_NOTE_CHARS) {}
            button type="submit" { "Suggest" }
        }
    }
}

fn error_page(status: StatusCode, title: &str, message: &str) -> Response {
    simple_page(
        status,
        title,
        Nav::Other,
        &format!("Error {}", status.as_u16()),
        Some(html! { (message) }),
        html! { p { a class="arrow-link" href="/" { "← Back to events" } } },
    )
}

fn internal_error(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "HTML page query failed");
    error_page(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong",
        "Please try again in a moment.",
    )
}

// ---------------------------------------------------------------- helpers

/// `s` if it is an absolute http(s) URL, so data can never become a
/// `javascript:` (or other scheme) link.
fn safe_link(s: Option<&str>) -> Option<String> {
    let u = url::Url::parse(s?).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.to_string())
}

/// The source page to send visitors to: the first venue site (scraper)
/// listing with a link, else the first listing with a link.
fn primary_source(e: &EventJson) -> Option<(&SourceLinkJson, String)> {
    let linked = |s: &'_ SourceLinkJson| safe_link(s.url.as_deref());
    // The venue's own site first, then APIs, then aggregators.
    [SourceKind::Scraper, SourceKind::Api, SourceKind::Aggregator]
        .iter()
        .flat_map(|k| e.sources.iter().filter(move |s| s.kind == *k))
        .find_map(|s| linked(s).map(|u| (s, u)))
}

/// Our thumbnail with its visible credit ("Image: Barbican", linking to the
/// event's page on that source, never to the image file).
///
/// With `link` (cards), the image or blank also links to that URL (our own
/// detail page). The link is a duplicate of the title's, so it is hidden from
/// assistive tech and the tab order; it wraps only the `img` (never the
/// credit, which is a link of its own).
fn thumbnail_figure(e: &EventJson, class: &str, link: Option<&str>) -> Markup {
    let (Some(src), Some(credit)) = (&e.thumbnail_url, &e.image_credit) else {
        return match link {
            Some(l) => html! {
                a class="thumb-link" href=(l) tabindex="-1" aria-hidden="true" { (blank(e, class)) }
            },
            None => blank(e, class),
        };
    };
    let (w, h) = e.thumbnail_size.unwrap_or((480, 270));
    let image =
        html! { img src=(src) alt="" loading="lazy" decoding="async" width=(w) height=(h); };
    html! {
        figure class=(class) {
            @if let Some(l) = link {
                a class="thumb-link" href=(l) tabindex="-1" aria-hidden="true" { (image) }
            } @else {
                (image)
            }
            figcaption class="credit" {
                "Image: "
                @if let Some(u) = safe_link(Some(&credit.url)) {
                    a href=(u) rel="noopener" { (credit.name) }
                } @else {
                    (credit.name)
                }
            }
        }
    }
}

/// The "Monograph Blank" shown where an event has no thumbnail: the same box,
/// decorative only (`aria-hidden`, no credit), and always the same for the
/// same event. It shows only real facts (category, venue, start day), never
/// anything that looks like catalogue or provenance data.
fn blank(e: &EventJson, class: &str) -> Markup {
    html! {
        div class={ "blank " (class) } aria-hidden="true" {
            span class="blank-top" {
                span { "No image" }
                span class="blank-kind" { (title_case(&e.category)) }
            }
            span class="blank-venue" { (e.venue_name.as_deref().unwrap_or("London")) }
            span class="blank-numeral" { (london(e.starts_at).format("%d").to_string()) }
        }
    }
}

fn london(t: DateTime<Utc>) -> DateTime<chrono_tz::Tz> {
    t.with_timezone(&London)
}

fn fmt_date(t: DateTime<Utc>) -> String {
    london(t).format("%a %-d %b %Y").to_string()
}

fn fmt_date_time(t: DateTime<Utc>) -> String {
    let l = london(t);
    if l.time() == NaiveTime::MIN {
        fmt_date(t)
    } else {
        l.format("%a %-d %b %Y, %H:%M").to_string()
    }
}

fn time_tag(t: DateTime<Utc>, text: String) -> Markup {
    html! { time datetime=(t.to_rfc3339()) { (text) } }
}

/// "Sat 3 Oct 2026, 18:30–20:00", "Sat 3 Oct 2026, all day", "Until Sun 3 Jan
/// 2027" (a multi-day event already running) or "Sat 3 Oct 2026 – Sun 3 Jan
/// 2027".
fn when(
    start: DateTime<Utc>,
    end: Option<DateTime<Utc>>,
    all_day: bool,
    now: DateTime<Utc>,
) -> Markup {
    match end {
        Some(end) if london(end).date_naive() != london(start).date_naive() && end > start => {
            if start <= now {
                html! { "Until " (time_tag(end, fmt_date(end))) }
            } else {
                html! { (time_tag(start, fmt_date(start))) " – " (time_tag(end, fmt_date(end))) }
            }
        }
        _ if all_day => html! { (time_tag(start, fmt_date(start))) ", all day" },
        Some(end) if end > start && london(start).time() != NaiveTime::MIN => html! {
            (time_tag(start, fmt_date_time(start))) "–" (london(end).format("%H:%M").to_string())
        },
        _ => time_tag(start, fmt_date_time(start)),
    }
}

/// A session's start, "Tue 20 Oct, 16:30" (#207); with `year`, "Tue 20
/// Oct 2026, 16:30", and with its end the same day, "…, 16:30–18:30". An
/// all-day session (from London midnight) is just its date.
fn fmt_session(s: &Session, year: bool) -> String {
    let l = london(s.starts_at);
    let fmt = match (year, l.time() == NaiveTime::MIN) {
        (true, true) => "%a %-d %b %Y",
        (true, false) => "%a %-d %b %Y, %H:%M",
        (false, true) => "%a %-d %b",
        (false, false) => "%a %-d %b, %H:%M",
    };
    let mut out = l.format(fmt).to_string();
    if year
        && let Some(end) = s.ends_at.map(london)
        && end.date_naive() == l.date_naive()
    {
        out.push_str(&format!("–{}", end.format("%H:%M")));
    }
    out
}

/// A multi-session event's next session (#207): "Next session: Tue 20
/// Oct, 16:30 · 6 sessions", as (the session, the text after "Next
/// session: "). `None` without sessions or once they are all over.
fn next_session_line(sessions: &[Session], now: DateTime<Utc>) -> Option<(Session, String)> {
    crate::model::next_session(sessions, now)
        .map(|(s, n)| (s, format!("{} · {n} sessions", fmt_session(&s, false))))
}

/// [`when`] for an event: a multi-session event shows its next session.
fn event_when(e: &EventJson, now: DateTime<Utc>) -> Markup {
    match next_session_line(&e.sessions, now) {
        Some((s, text)) => {
            let (date, rest) = text.split_once(" · ").unwrap_or((&text, ""));
            html! { "Next session: " (time_tag(s.starts_at, date.to_string())) " · " (rest) }
        }
        None => when(e.starts_at, e.ends_at, e.all_day, now),
    }
}

/// [`when_text`] for an event: a multi-session event gives its next session.
fn event_when_text(e: &EventJson, now: DateTime<Utc>) -> String {
    match next_session_line(&e.sessions, now) {
        Some((_, text)) => format!("Next session: {text}"),
        None => when_text(e.starts_at, e.ends_at, e.all_day, now),
    }
}

/// "£5", "£12.50" (whole amounts without pence).
fn money(amount: Decimal, currency: Option<&str>) -> String {
    let amount = if amount.fract().is_zero() {
        amount.trunc().to_string()
    } else {
        format!("{amount:.2}")
    };
    match currency {
        None | Some("GBP") => format!("£{amount}"),
        Some("EUR") => format!("€{amount}"),
        Some("USD") => format!("${amount}"),
        Some(other) => format!("{amount} {other}"),
    }
}

fn price(e: &EventJson) -> Option<String> {
    if e.is_free {
        return Some("Free".into());
    }
    let c = e.currency.as_deref();
    match (e.price_min, e.price_max) {
        (Some(a), Some(b)) if a != b => Some(format!("{}–{}", money(a, c), money(b, c))),
        (Some(a), _) => Some(money(a, c)),
        (None, Some(b)) => Some(format!("Up to {}", money(b, c))),
        (None, None) => None,
    }
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn label_of(tag: &str) -> &str {
    crate::enrich::output::label(tag)
}

/// Plain-text description as paragraphs: blank lines split paragraphs,
/// single newlines become line breaks. Everything is escaped by maud.
fn paragraphs(text: &str) -> Markup {
    let text = text.replace("\r\n", "\n");
    html! {
        @for para in text.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
            p {
                @for (i, line) in para.lines().enumerate() {
                    @if i > 0 { br; }
                    (line)
                }
            }
        }
    }
}

/// Bookmark icon for the save toggle (decorative; the button has a text label).
fn bookmark() -> Markup {
    html! {
        svg class="save-icon" aria-hidden="true" focusable="false" viewBox="0 0 24 24" width="16" height="16" {
            path d="M6 3.5h12v17l-6-4.5-6 4.5z" {}
        }
    }
}

/// Save/unsave toggle. Rendered `hidden`; `/static/app.js` shows it and keeps
/// `aria-pressed` in sync with localStorage. The data attributes are the
/// snapshot kept with a save.
fn save_button(e: &EventJson) -> Markup {
    html! {
        button type="button" class="save" hidden aria-pressed="false"
            data-save-id=(e.id) data-title=(e.title)
            data-venue=(e.venue_name.as_deref().unwrap_or(""))
            data-starts=(e.starts_at.to_rfc3339())
            data-ends=(e.ends_at.map(|t| t.to_rfc3339()).unwrap_or_default())
            data-all-day=(if e.all_day { "true" } else { "false" })
            data-sessions=[(e.sessions.len() >= 2).then(|| serde_json::to_string(&e.sessions).unwrap_or_default())] {
            (bookmark())
            span class="save-label" { "Save" }
            span class="vh" { ": " (e.title) }
        }
    }
}

/// Hide toggle for home-page cards (#318). Rendered `hidden`; web.js shows
/// it and keeps the hidden ids in localStorage (never sent to us).
fn hide_button(e: &EventJson) -> Markup {
    html! {
        button type="button" class="hide" hidden aria-pressed="false" data-hide-id=(e.id) {
            span class="hide-label" { "Hide" }
            span class="vh" { ": " (e.title) }
        }
    }
}

/// Our origin for absolute links (share URLs, Open Graph): `https://` +
/// `CANONICAL_HOST`, else the production host.
static SHARE_ORIGIN: LazyLock<String> = LazyLock::new(|| {
    let host = std::env::var(crate::host_redirect::CANONICAL_HOST_ENV)
        .ok()
        .map(|h| h.trim().trim_end_matches('/').to_ascii_lowercase())
        .filter(|h| {
            !h.is_empty()
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-.:".contains(&b))
        })
        .unwrap_or_else(|| DEFAULT_SITE_HOST.to_string());
    format!("https://{host}")
});

const DEFAULT_SITE_HOST: &str = "musenmingle.interstellarai.net";

/// The event's canonical page on this site.
fn event_url(id: Uuid) -> String {
    format!("{}/events/{id}", SHARE_ORIGIN.as_str())
}

/// The event as the share/maps/calendar hand-offs see it.
fn share_event<'a>(e: &'a EventJson, page_url: &'a str) -> ShareEvent<'a> {
    ShareEvent {
        id: e.id,
        title: &e.title,
        venue: e.venue_name.as_deref(),
        address: e.address.as_deref(),
        lat: e.lat,
        lng: e.lng,
        starts_at: e.starts_at,
        ends_at: e.ends_at,
        all_day: e.all_day,
        excerpt: e.description.as_deref(),
        source_url: primary_source(e).map(|(_, u)| u),
        page_url,
    }
}

/// [`when`] as plain text (the share sheet's text).
fn when_text(
    start: DateTime<Utc>,
    end: Option<DateTime<Utc>>,
    all_day: bool,
    now: DateTime<Utc>,
) -> String {
    match end {
        Some(end) if london(end).date_naive() != london(start).date_naive() && end > start => {
            if start <= now {
                format!("Until {}", fmt_date(end))
            } else {
                format!("{} – {}", fmt_date(start), fmt_date(end))
            }
        }
        _ if all_day => format!("{}, all day", fmt_date(start)),
        Some(end) if end > start && london(start).time() != NaiveTime::MIN => {
            format!("{}–{}", fmt_date_time(start), london(end).format("%H:%M"))
        }
        _ => fmt_date_time(start),
    }
}

/// Share button: rendered `hidden`; `/static/app.js` shows it when the
/// browser can share (`navigator.share`) or copy the link, and uses the
/// data attributes. `label` = visible text (cards show only the icon).
fn share_button(e: &EventJson, now: DateTime<Utc>, label: bool) -> Markup {
    let text = match &e.venue_name {
        Some(v) => format!("{v} · {}", event_when_text(e, now)),
        None => event_when_text(e, now),
    };
    html! {
        button type="button" class={ "share" @if !label { " icon-action" } } hidden
            data-share-url=(event_url(e.id)) data-share-title=(e.title) data-share-text=(text) {
            (icon_svg(ICON_SHARE))
            @if label { span { "Share" } } @else { span class="vh" { "Share: " (e.title) } }
        }
    }
}

const ICON_SHARE: &str = "M12 3v12M7.5 7.5 12 3l4.5 4.5M5 12v8.5h14V12";
const ICON_PIN: &str = "M12 21s-6.5-6.2-6.5-11.2a6.5 6.5 0 0 1 13 0C18.5 14.8 12 21 12 21zM12 7.3a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5z";
const ICON_CALENDAR: &str = "M4 5.5h16v15H4zM4 10h16M8.5 3v4M15.5 3v4";

/// A small line icon (decorative; its control has a text label).
fn icon_svg(d: &'static str) -> Markup {
    html! {
        svg class="action-icon" aria-hidden="true" focusable="false" viewBox="0 0 24 24" width="16" height="16" {
            path d=(d) {}
        }
    }
}

/// A maps link that `/static/app.js` points at Apple Maps on Apple devices
/// (`data-apple-href`); Google Maps otherwise and without JavaScript.
fn maps_link(google: &str, apple: &str, class: &str, body: Markup) -> Markup {
    html! {
        a class=(class) href=(google) data-apple-href=(apple) rel="noopener noreferrer" { (body) }
    }
}

/// The "✨ AI" mark in front of AI-written text on cards.
fn ai_mark() -> Markup {
    html! { span class="ai-mark" { "\u{2728} AI" span class="vh" { "-written summary:" } } }
}

/// The card markup for the Saved page, filled in by `/static/app.js` (via
/// the `data-slot`s). Keep it in step with [`card`] and [`blank`].
fn card_template() -> Markup {
    html! {
        template id="card-template" {
            article class="card" {
                figure class="thumb" data-slot="figure" hidden {
                    a class="thumb-link" data-slot="image-link" tabindex="-1" aria-hidden="true" {
                        img data-slot="image" alt="" loading="lazy" decoding="async" width="480" height="270";
                    }
                    figcaption class="credit" { "Image: " a data-slot="credit" rel="noopener" {} }
                }
                a class="thumb-link" data-slot="blank-link" tabindex="-1" aria-hidden="true" {
                    div class="blank thumb" data-slot="blank" aria-hidden="true" hidden {
                        span class="blank-top" {
                            span { "No image" }
                            span class="blank-kind" data-slot="blank-kind" {}
                        }
                        span class="blank-venue" data-slot="blank-venue" {}
                        span class="blank-numeral" data-slot="blank-numeral" {}
                    }
                }
                div class="card-body" {
                    p class="card-meta" {
                        span class="when" data-slot="when" {}
                        span class="badge price" data-slot="price" {}
                    }
                    h2 { a data-slot="title" href="/" {} }
                    p class="venue" data-slot="venue" {}
                    p class="tags" {
                        span class="badge" data-slot="category" {}
                        span class="badge gone" data-slot="gone" hidden { "No longer listed" }
                    }
                    div class="card-actions" {
                        p class="cta" data-slot="details-wrap" {
                            a class="button" data-slot="details" href="/" { "Details" span class="vh" data-slot="details-title" {} }
                        }
                        button type="button" class="save" aria-pressed="true" data-save-id="" data-title="" {
                            (bookmark())
                            span class="save-label" { "Save" }
                            span class="vh" data-slot="save-title" {}
                        }
                        span class="card-tools" {
                            a class="icon-action" data-slot="ics" href="/" hidden {
                                (icon_svg(ICON_CALENDAR)) span class="vh" data-slot="ics-title" {}
                            }
                        }
                    }
                    p class="links" data-slot="links" hidden {
                        a class="venue-link" data-slot="cta" rel="noopener" {}
                        span data-slot="sources" {}
                    }
                }
            }
        }
    }
}

/// The event's opening hours while its run is on (started, not over).
fn running_hours(e: &EventJson, now: DateTime<Utc>) -> Option<&crate::hours::OpeningHours> {
    let h = e.hours.as_ref()?;
    // Hours are only kept for all-day runs, whose `ends_at` is London
    // midnight of the last day (inclusive).
    let last_day = london(e.ends_at.unwrap_or(e.starts_at)).date_naive();
    (e.starts_at <= now && london(now).date_naive() <= last_day).then_some(h)
}

/// An event card; `hideable` adds the Hide button (home page only).
fn card(e: &EventJson, now: DateTime<Utc>, hideable: bool) -> Markup {
    let detail = format!("/events/{}", e.id);
    let primary = primary_source(e);
    let page_url = event_url(e.id);
    let maps = share::map_links(&share_event(e, &page_url));
    html! {
        article class="card" {
            (thumbnail_figure(e, "thumb", Some(&detail)))
            div class="card-body" {
                p class="card-meta" {
                    span class="when" { (event_when(e, now)) }
                    @if let Some(h) = running_hours(e, now) {
                        span class={ "badge hours" @if h.is_open_at(now) { " open" } } {
                            (h.today_status(now))
                        }
                    }
                    @if let Some(p) = price(e) {
                        span class={ "badge price" @if e.is_free { " free" } } { (p) }
                    }
                }
                h2 { a href=(detail) { (e.title) } }
                @if let Some(v) = &e.venue_name { p class="venue" { (venue_name_link(v, e.venue_slug.as_deref())) } }
                @if let Some(o) = e.ai.as_ref().and_then(|a| a.one_liner.as_deref()) {
                    p class="one-liner" title="AI-written summary" { (ai_mark()) (o) }
                }
                @for m in &e.memberships {
                    p class="membership" { (membership_text(m)) }
                }
                p class="tags" {
                    span class="badge" { (title_case(&e.category)) }
                    @if e.is_opening == Some(true) {
                        " " span class="badge opening" { "Opening" }
                    }
                    @if let Some(d) = e.distance_km {
                        " " span class="badge distance" { (format!("{d:.1} km")) }
                        // Public-transport time, filled by web.js for cards in
                        // view when the list is sorted closest first (closer
                        // than transit::MIN_TRANSIT_KM, walking wins).
                        @if d >= crate::transit::MIN_TRANSIT_KM {
                            " " span class="badge transit" data-transit-card=(e.id) hidden {}
                        }
                    }
                }
                div class="card-actions" {
                    p class="cta" {
                        a class="button" href=(detail) { "Details" span class="vh" { ": " (e.title) } }
                    }
                    (save_button(e))
                    @if hideable { (hide_button(e)) }
                    span class="card-tools" {
                        (share_button(e, now, false))
                        @if let Some(m) = &maps {
                            (maps_link(&m.google_directions, &m.apple_directions, "icon-action", html! {
                                (icon_svg(ICON_PIN)) span class="vh" { "Directions to " (e.title) }
                            }))
                        }
                        a class="icon-action" href={ (detail) ".ics" } {
                            (icon_svg(ICON_CALENDAR)) span class="vh" { "Add to calendar: " (e.title) }
                        }
                    }
                }
                @if let Some((p, primary_url)) = &primary {
                    p class="links" {
                        a class="venue-link" href=(primary_url) rel="noopener" {
                            "See it on " (p.display_name) " →"
                            span class="vh" { ": " (e.title) }
                        }
                        @for s in &e.sources {
                            @if let Some(u) = safe_link(s.url.as_deref()).filter(|u| u != primary_url) {
                                " · " a href=(u) rel="noopener" { "also on " (s.display_name) }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A membership an event matches, with its offer when the venue has one
/// ("National Art Pass: 50% off exhibitions").
fn membership_text(m: &api::MembershipJson) -> String {
    match &m.offer {
        Some(offer) => format!("{}: {offer}", m.name),
        None => m.name.to_string(),
    }
}

// ---------------------------------------------------------------- saved

async fn saved() -> Response {
    page(
        StatusCode::OK,
        "Saved events",
        Nav::Saved,
        html! {
            (head_band(
                "Saved // this browser only",
                html! { "Saved events" },
                Some(html! {
                    "Events you save are kept only in this browser on this device — no account, "
                    "nothing stored on our server. Clearing your browser data removes them."
                }),
            ))
            section class="band results" {
                div class="wrap-x" {
                    noscript {
                        p class="error" { "Saving events needs JavaScript. Everything else on this site works without it." }
                    }
                    p id="saved-status" class="results-status" role="status" aria-live="polite" {}
                    p id="saved-empty" class="empty" hidden {
                        "Nothing saved yet. Use the Save button on any event, then come back here."
                    }
                    section id="saved-list" class="cards" aria-label="Saved events" {}
                    p class="saved-tools" {
                        button id="export-ics" type="button" hidden { "Export saved as .ics" }
                        a class="button secondary" href="/saved/calendar" { "See them in a calendar" }
                    }
                    (card_template())
                }
            }
        },
    )
}

// ---------------------------------------------------------------- detail

/// Where an event stands today: ("On now", "live"), ("Starts in 3 days",
/// "soon") or ("Ended", "past"), in London dates.
fn status_line(
    start: DateTime<Utc>,
    end: Option<DateTime<Utc>>,
    hours: Option<&crate::hours::OpeningHours>,
    now: DateTime<Utc>,
) -> (String, &'static str) {
    let today = london(now).date_naive();
    let start_day = london(start).date_naive();
    let over = match end {
        Some(end) => end < now,
        None => start_day < today,
    };
    if over {
        return ("Ended".into(), "past");
    }
    if start <= now {
        // A run with opening hours is only "on" while it is open.
        if let Some(h) = hours {
            return if h.is_open_at(now) {
                (h.today_status(now), "live")
            } else {
                (h.today_status(now), "soon")
            };
        }
        // Without an end time we only know it is today, not that it's still on.
        return match end {
            Some(_) => ("On now".into(), "live"),
            None => ("Today".into(), "live"),
        };
    }
    let text = match (start_day - today).num_days() {
        0 => "Starts today".to_string(),
        1 => "Starts tomorrow".to_string(),
        n => format!("Starts in {n} days"),
    };
    (text, "soon")
}

/// `GET /events/{id}.ics`: the event as a one-event calendar file.
fn ics_response(e: &ShareEvent<'_>, sessions: &[Session], now: DateTime<Utc>) -> Response {
    let mut resp = share::ics_with_sessions(e, sessions, now).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/calendar; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"",
        share::ics_filename(e.title)
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

/// `GET /events/{id}`. The page may ask for the visitor's location (for the
/// public-transport time: only on a tap, or when already granted).
async fn event_detail(state: State<AppState>, id: Path<String>) -> Response {
    let mut resp = event_detail_page(state, id).await;
    resp.headers_mut().insert(
        "permissions-policy",
        HeaderValue::from_static(map::MAP_PERMISSIONS_POLICY),
    );
    resp
}

async fn event_detail_page(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let not_found = || {
        error_page(
            StatusCode::NOT_FOUND,
            "Event not found",
            "This event does not exist or is no longer listed.",
        )
    };
    let (id, want_ics) = match id.strip_suffix(".ics") {
        Some(id) => (id, true),
        None => (id.as_str(), false),
    };
    let Ok(id) = Uuid::parse_str(id) else {
        return not_found();
    };
    let e = match api::event_by_id(&state.pool, id).await {
        Ok(Some(e)) => e,
        Ok(None) => return not_found(),
        Err(err) => return internal_error(err),
    };
    let now = Utc::now();
    let page_url = event_url(e.id);
    let handoff = share_event(&e, &page_url);
    if want_ics {
        return ics_response(&handoff, &e.sessions, now);
    }
    let maps = share::map_links(&handoff);
    // A multi-session event (#207) goes to Google Calendar as its next session.
    let gcal = match crate::model::next_session(&e.sessions, now) {
        Some((s, _)) => {
            let untimed = london(s.starts_at).time() == NaiveTime::MIN;
            share::google_calendar_url(&ShareEvent {
                starts_at: s.starts_at,
                ends_at: if untimed { None } else { s.ends_at },
                all_day: untimed,
                ..handoff.clone()
            })
        }
        None => share::google_calendar_url(&handoff),
    };
    let og_description = e
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(crate::normalise::excerpt)
        .unwrap_or_else(|| {
            let when = event_when_text(&e, now);
            match &e.venue_name {
                Some(v) => format!("{v} · {when}"),
                None => when,
            }
        });
    let head = html! {
        link rel="canonical" href=(page_url);
        meta property="og:type" content="website";
        meta property="og:site_name" content=(BRAND);
        meta property="og:title" content=(e.title);
        meta property="og:description" content=(og_description);
        meta property="og:url" content=(page_url);
        meta name="twitter:card" content="summary";
        meta name="twitter:title" content=(e.title);
        meta name="twitter:description" content=(og_description);
        meta name="description" content=(og_description);
    };
    let similar = api::similar_events(&state.pool, &e, now)
        .await
        .unwrap_or_else(|err| {
            tracing::error!(error = %err, "similar events query failed");
            Vec::new()
        });
    let map = match (e.lat, e.lng) {
        (Some(lat), Some(lng)) => Some(format!(
            "https://www.openstreetmap.org/?mlat={lat}&mlon={lng}#map=17/{lat}/{lng}"
        )),
        _ => None,
    };
    let primary = primary_source(&e);
    let (status, status_class) = status_line(e.starts_at, e.ends_at, e.hours.as_ref(), now);
    let kinds: Vec<String> = std::iter::once(title_case(&e.category))
        .chain(e.medium_tags.iter().map(|t| title_case(label_of(t))))
        .collect();
    page_with_head(
        StatusCode::OK,
        &e.title,
        Nav::Events,
        head,
        html! {
            nav class="crumbs" aria-label="Breadcrumb" {
                div class="wrap-x" {
                    div class="trail" {
                        a href="/" { "← All events" }
                        span class="kind" { "[" (kinds.join(" // ")) "]" }
                    }
                    span class={ "status-live " (status_class) } {
                        @if status_class != "soon" { span class="dot" {} }
                        (status)
                    }
                }
            }
            article class="detail" {
                section class="page-head" {
                    div class="wrap-x" {
                        p class="eyebrow" {
                            span class="dot" {}
                            (title_case(&e.category))
                            @if let Some(v) = &e.venue_name { " // " (v) }
                        }
                        div class="detail-head" {
                            div {
                                h1 { (e.title) }
                                @if let Some(o) = e.ai.as_ref().and_then(|a| a.one_liner.as_deref()) {
                                    p class="lede one-liner" title="AI-written summary" { (ai_mark()) (o) }
                                }
                            }
                            div class="detail-actions" {
                                @if let Some((p, u)) = &primary {
                                    p class="cta" {
                                        a class="button" href=(u) rel="noopener" { "See it on " (p.display_name) " →" }
                                    }
                                }
                                (save_button(&e))
                                (share_button(&e, now, true))
                            }
                        }
                        p class="handoffs" aria-label="Directions and calendar" {
                            @if let Some(m) = &maps {
                                (maps_link(&m.google_directions, &m.apple_directions, "button secondary", html! {
                                    (icon_svg(ICON_PIN)) "Directions"
                                }))
                                " "
                            }
                            a class="button secondary" href={ "/events/" (e.id) ".ics" } {
                                (icon_svg(ICON_CALENDAR)) "Add to calendar"
                            }
                            " "
                            a class="button secondary" href=(gcal) rel="noopener noreferrer" { "Google Calendar" }
                        }
                        dl class="facts" {
                            div {
                                dt { "When" }
                                dd {
                                    (event_when(&e, now))
                                    @if e.sessions.len() >= 2 {
                                        ol class="sub sessions" {
                                            @for s in &e.sessions {
                                                @let past = s.effective_end() <= now;
                                                li class=[past.then_some("past")] {
                                                    (time_tag(s.starts_at, fmt_session(s, true)))
                                                    @if past { span class="vh" { " (over)" } }
                                                }
                                            }
                                        }
                                    } @else if let Some(end) = e.ends_at {
                                        span class="sub" {
                                            "Starts " (time_tag(e.starts_at, fmt_date_time(e.starts_at)))
                                            br;
                                            "Ends " (time_tag(end, fmt_date_time(end)))
                                        }
                                    }
                                }
                            }
                            @if let Some(h) = &e.hours {
                                div {
                                    dt { "Opening hours" }
                                    dd class="hours" {
                                        "Open " (h.display())
                                        span class="sub" {
                                            @if let Some(n) = &e.hours_note {
                                                "The listing says: \u{201c}" (n) "\u{201d}"
                                                br;
                                            }
                                            "London time. Check the venue's page before you go."
                                        }
                                    }
                                }
                            }
                            div {
                                dt { "Price" }
                                dd class=[e.is_free.then_some("free")] {
                                    (price(&e).unwrap_or_else(|| "Not listed".into()))
                                    span class="sub" { "Check the venue's page before you go" }
                                }
                            }
                            div {
                                dt { "Venue" }
                                dd {
                                    @match &e.venue_name {
                                        Some(v) => (venue_name_link(v, e.venue_slug.as_deref())),
                                        None => "Not listed",
                                    }
                                    @if let Some(a) = &e.address { span class="sub" { (a) } }
                                }
                            }
                            @if let (Some(lat), Some(lng)) = (e.lat, e.lng) {
                                // Filled in by web.js from `/v1/transit` (it
                                // needs the visitor's location), so hidden
                                // without JavaScript.
                                div class="getting-there" data-transit-event=(e.id) data-lat=(lat) data-lng=(lng) hidden {
                                    dt { "Getting there" }
                                    dd {
                                        span class="transit-walk" data-transit-walk {}
                                        span class="transit-time" data-transit-line hidden {}
                                        span class="sub" data-transit-detail hidden {}
                                        span class="transit-links" data-transit-links hidden {}
                                        button type="button" class="secondary transit-btn" data-transit-locate hidden {
                                            "Transit time"
                                        }
                                        span class="sub" data-transit-status role="status" {}
                                    }
                                }
                            }
                            @if let Some(links) = &maps {
                                div {
                                    dt { "Map" }
                                    dd {
                                        (maps_link(&links.google_view, &links.apple_view, "", html! { "Open in Maps ↗" }))
                                        @if let (Some(m), Some(lat), Some(lng)) = (&map, e.lat, e.lng) {
                                            span class="sub" {
                                                (format!("{lat:.4}, {lng:.4}")) " · "
                                                a href=(m) rel="noopener noreferrer" { "View on OpenStreetMap" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div class="hero-wrap" { (thumbnail_figure(&e, "hero", None)) }
                    }
                }
                div class="wrap-x" {
                    div class="detail-grid" {
                        div {
                            @if let Some(ai) = &e.ai {
                                @if let Some(w) = &ai.whats_cool {
                                    section class="ai-note" aria-labelledby="whats-cool-h" {
                                        h2 id="whats-cool-h" {
                                            "What's cool "
                                            a class="ai-label" href="/about#ai" { "\u{2728} AI note" }
                                        }
                                        p { (w) }
                                        p class="small" {
                                            "Written by AI from the listing"
                                            @if ai.grounding == "listing_plus_general_knowledge" {
                                                " and general knowledge about the people or venue named"
                                            }
                                            ". It is not the venue's description; check details on the venue's own page."
                                        }
                                    }
                                }
                            }
                            @if let Some(d) = e.description.as_deref().filter(|d| !d.trim().is_empty()) {
                                section class="description" aria-labelledby="description-h" {
                                    div class="section-title" {
                                        span class="sq" {}
                                        h2 id="description-h" { "From the listing" }
                                    }
                                    (paragraphs(d))
                                    @if let Some((p, u)) = &primary {
                                        p class="small" {
                                            "An excerpt. Read more "
                                            a href=(u) rel="noopener" { "on " (p.display_name) }
                                            "."
                                        }
                                    }
                                }
                            }
                            @if !e.memberships.is_empty() {
                                p class="tag-chips" aria-label="Memberships" {
                                    @for m in &e.memberships {
                                        a class="tag-chip" href={ "/?membership=" (m.key) } { (membership_text(m)) } " "
                                    }
                                }
                            }
                            @if !e.music_tags.is_empty() {
                                p class="tag-chips" aria-label="Music" {
                                    @for t in &e.music_tags {
                                        a class="tag-chip" href={ "/?category=music&music=" (t) } { (title_case(crate::music::label(t))) } " "
                                    }
                                }
                            }
                            @if !e.medium_tags.is_empty() || !e.format_tags.is_empty() {
                                p class="tag-chips" aria-label="Medium and format" {
                                    @for t in &e.medium_tags {
                                        a class="tag-chip" href={ "/?medium=" (t) } { (title_case(label_of(t))) } " "
                                    }
                                    @for t in &e.format_tags {
                                        a class="tag-chip format" href={ "/?format=" (t) } { (title_case(label_of(t))) } " "
                                    }
                                }
                            }
                            section aria-labelledby="details-h" {
                                div class="section-title" {
                                    span class="sq" {}
                                    h2 id="details-h" { "Details" }
                                }
                                dl class="more-facts" {
                                    dt { "Category" } dd { (title_case(&e.category)) }
                                    @if !e.tags.is_empty() { dt { "Tags" } dd { (e.tags.join(", ")) } }
                                    @if e.is_opening == Some(true) { dt { "Opening" } dd { "Private view / opening event" } }
                                    @if !e.good_for.is_empty() {
                                        dt { "Good for" }
                                        dd { (e.good_for.iter().map(|t| label_of(t)).collect::<Vec<_>>().join(", ")) }
                                    }
                                    @if let Some(u) = safe_link(e.url.as_deref()) {
                                        dt { "Event page" } dd { a href=(u) rel="noopener" { (u) } }
                                    }
                                }
                            }
                        }
                        aside {
                            section class="panel" aria-labelledby="found-on-h" {
                                div class="panel-head" {
                                    h2 id="found-on-h" { span class="dot" {} "Found on (" (e.sources.len()) ")" }
                                }
                                p class="small" { "Where we found this listing. The source's page has the full, current details." }
                                ul class="sources" {
                                    @for s in &e.sources {
                                        li {
                                            span class="name" {
                                                @if let Some(u) = safe_link(s.url.as_deref()) {
                                                    a href=(u) rel="noopener" { (s.display_name) }
                                                } @else {
                                                    (s.display_name)
                                                }
                                            }
                                            span class="mono" {
                                                "First seen " (time_tag(s.first_seen_at, fmt_date(s.first_seen_at)))
                                                " · last seen " (time_tag(s.last_seen_at, fmt_date(s.last_seen_at)))
                                            }
                                        }
                                    }
                                }
                            }
                            @if !similar.is_empty() {
                                section class="panel similar" aria-labelledby="similar-h" {
                                    div class="panel-head" {
                                        h2 id="similar-h" { "More like this" }
                                    }
                                    ul {
                                        @for s in &similar {
                                            li {
                                                a href={ "/events/" (s.id) } { (s.title) }
                                                span class="mono" {
                                                    @if let Some(v) = &s.venue_name { (v) " · " }
                                                    (when(s.starts_at, s.ends_at, s.all_day, now))
                                                }
                                                @if !s.shared_tags.is_empty() {
                                                    span class="why" {
                                                        "Similar because: shared "
                                                        (s.shared_tags.iter().map(|t| label_of(t)).collect::<Vec<_>>().join(", "))
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        },
    )
}

/// A venue name, linked to its page on this site when it has one (#204).
fn venue_name_link(name: &str, slug: Option<&str>) -> Markup {
    html! {
        @match slug {
            Some(slug) => a class="venue-page" href={ "/venues/" (slug) } { (name) },
            None => (name),
        }
    }
}

/// How many upcoming events a venue page lists.
const VENUE_EVENTS: i64 = 60;

/// `GET /venues/{slug}` (#204): the venue's address, area, type, usual
/// hours and map links, and its upcoming events.
async fn venue_page(State(state): State<AppState>, Path(slug): Path<String>) -> Response {
    let v = match repo::venue_by_slug(&state.pool, &slug).await {
        Ok(Some(v)) => v,
        Ok(None) => {
            return error_page(
                StatusCode::NOT_FOUND,
                "Venue not found",
                "We don't know a venue at this address.",
            );
        }
        Err(err) => return internal_error(err),
    };
    let now = Utc::now();
    let events = match api::venue_events(&state.pool, v.id, now, VENUE_EVENTS).await {
        Ok(e) => e,
        Err(err) => return internal_error(err),
    };
    let memberships = match repo::venue_memberships(&state.pool, v.id).await {
        Ok(m) => m,
        Err(err) => return internal_error(err),
    };
    let page_url = format!("{}/venues/{}", SHARE_ORIGIN.as_str(), v.slug);
    let place = ShareEvent {
        id: Uuid::nil(),
        title: &v.name,
        venue: Some(&v.name),
        address: v.address.as_deref(),
        lat: v.lat,
        lng: v.lng,
        starts_at: now,
        ends_at: None,
        all_day: false,
        excerpt: None,
        source_url: None,
        page_url: &page_url,
    };
    let maps = share::map_links(&place);
    let osm = match (v.lat, v.lng) {
        (Some(lat), Some(lng)) => Some(format!(
            "https://www.openstreetmap.org/?mlat={lat}&mlon={lng}#map=17/{lat}/{lng}"
        )),
        _ => None,
    };
    let kind = v.venue_type.as_deref().map(crate::venue_type::label);
    let description = match (&v.address, &v.borough) {
        (Some(a), _) => format!("{} · {a}", v.name),
        (None, Some(b)) => format!("{} · {}", v.name, crate::borough::name(b)),
        (None, None) => v.name.clone(),
    };
    let head = html! {
        link rel="canonical" href=(page_url);
        meta property="og:type" content="website";
        meta property="og:site_name" content=(BRAND);
        meta property="og:title" content=(v.name);
        meta property="og:description" content=(description);
        meta property="og:url" content=(page_url);
        meta name="description" content=(description);
    };
    let hours = v.opening_hours.as_ref().map(|h| &h.0);
    page_with_head(
        StatusCode::OK,
        &v.name,
        Nav::Other,
        head,
        html! {
            nav class="crumbs" aria-label="Breadcrumb" {
                div class="wrap-x" {
                    div class="trail" {
                        a href="/" { "← All events" }
                        span class="kind" { "[Venue]" }
                    }
                }
            }
            article class="detail venue-detail" {
                section class="page-head" {
                    div class="wrap-x" {
                        p class="eyebrow" {
                            span class="dot" {}
                            "Venue"
                            @if let Some(k) = kind { " // " (title_case(k)) }
                        }
                        div class="detail-head" { div { h1 { (v.name) } } }
                        @if let Some(m) = &maps {
                            p class="handoffs" aria-label="Directions" {
                                (maps_link(&m.google_directions, &m.apple_directions, "button secondary", html! {
                                    (icon_svg(ICON_PIN)) "Directions"
                                }))
                            }
                        }
                        dl class="facts" {
                            div {
                                dt { "Address" }
                                dd {
                                    (v.address.as_deref().unwrap_or("Not listed"))
                                    @if let Some(p) = v.postcode.as_deref().filter(|p| !v.address.as_deref().unwrap_or("").contains(*p)) {
                                        span class="sub" { (p) }
                                    }
                                }
                            }
                            @if let Some(b) = &v.borough {
                                div {
                                    dt { "Area" }
                                    dd { a href={ "/?borough=" (b) } { (crate::borough::name(b)) } }
                                }
                            }
                            @if let Some(k) = kind {
                                div { dt { "Type" } dd { (title_case(k)) } }
                            }
                            @for m in &memberships {
                                div {
                                    dt { "Membership" }
                                    dd {
                                        (crate::memberships::label(&m.membership)) ": " (m.offer)
                                        span class="sub" {
                                            "Source: " (m.source_note) " · "
                                            a href={ "/?membership=" (m.membership) } { "Events it covers" }
                                        }
                                    }
                                }
                            }
                            @if let Some(h) = hours {
                                div {
                                    dt { "Usual hours" }
                                    dd class="hours" {
                                        "Open " (h.display())
                                        span class="sub" { "London time. Check the venue's own site before you go." }
                                    }
                                }
                            }
                            @if let Some(links) = &maps {
                                div {
                                    dt { "Map" }
                                    dd {
                                        (maps_link(&links.google_view, &links.apple_view, "", html! { "Open in Maps ↗" }))
                                        @if let (Some(m), Some(lat), Some(lng)) = (&osm, v.lat, v.lng) {
                                            span class="sub" {
                                                (format!("{lat:.4}, {lng:.4}")) " · "
                                                a href=(m) rel="noopener noreferrer" { "View on OpenStreetMap" }
                                            }
                                        }
                                    }
                                }
                            }
                            @if let Some(u) = safe_link(v.website.as_deref()) {
                                div { dt { "Website" } dd { a href=(u) rel="noopener" { (u) } } }
                            }
                        }
                    }
                }
                div class="wrap-x venue-events" {
                    div class="section-title" {
                        span class="sq" {}
                        h2 id="venue-events-h" { "Coming up" }
                    }
                    @if events.is_empty() {
                        div class="empty" { p { "No upcoming events listed here right now." } }
                    } @else {
                        p class="results-status" {
                            span {
                                strong { (events.len()) @if events.len() == 1 { " event" } @else { " events" } }
                                @if events.len() as i64 == VENUE_EVENTS { " // the soonest" }
                            }
                            span { "Soonest first" }
                        }
                        section class="cards" aria-labelledby="venue-events-h" {
                            @for e in &events { (card(e, now, false)) }
                        }
                    }
                }
            }
        },
    )
}

// ---------------------------------------------------------------- sources

async fn sources(State(state): State<AppState>) -> Response {
    let sources = match api::source_values(&state).await {
        Ok(s) => s,
        Err(e) => return internal_error(e),
    };
    let refused = match repo::refused_sources(&state.pool).await {
        Ok(r) => r,
        Err(e) => return internal_error(e),
    };
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let body = html! {
            div class="table-wrap" {
                table class="sources-table" {
                    thead {
                        tr {
                            th scope="col" { "Source" }
                            th scope="col" { "Kind" }
                            th scope="col" { "Last run" }
                            th scope="col" { "Events found" }
                            th scope="col" { "Errors" }
                            th scope="col" { "Health" }
                            th scope="col" { "Checked" }
                        }
                    }
                    tbody {
                        // Retired (disabled) sources are listed only under
                        // "Sites we couldn't use" below.
                        @for s in sources.iter().filter(|s| s["enabled"] != Value::Bool(false)) {
                            @let run = &s["last_run"];
                            @let status = text(&s["status"]);
                            tr {
                                th scope="row" {
                                    @let key = text(&s["key"]);
                                    @let name = text(&s["display_name"]);
                                    a href={ "/?" (url::form_urlencoded::Serializer::new(String::new()).append_pair("source", &key).finish()) }
                                        aria-label={ "Events from " (name) } { (name) }
                                }
                                td { (text(&s["kind"])) }
                                td {
                                    @match run["started_at"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok()) {
                                        Some(t) => (time_tag(t, fmt_date_time(t))),
                                        None => "Never",
                                    }
                                }
                                td { (text(&run["events_found"])) }
                                td { (text(&run["errors"])) }
                                td {
                                    span class={ "status status-" (status) } { (status) }
                                    // The issue link points into the private repo (#57).
                                    @if !s["issue_url"].is_null() {
                                        " " span class="small" { "(we're on it)" }
                                    }
                                    // Present once sources record skips (#25).
                                    @if let Some(reason) = s["skip"]["reason"].as_str() {
                                        br; span class="small" { "Skipped: " (reason) }
                                    }
                                }
                                td {
                                    @let check = &s["qa"]["last_check"];
                                    @match check["checked_at"].as_str().and_then(|t| t.parse::<DateTime<Utc>>().ok()) {
                                        Some(t) => {
                                            (time_tag(t, fmt_date(t)))
                                            @match check["status"].as_str() {
                                                Some("ok") => ": OK",
                                                Some("issues") => {
                                                    ": " (text(&check["problems"])) " issue(s) found"
                                                }
                                                _ => ": inconclusive",
                                            }
                                        }
                                        None => "Not yet",
                                    }
                                    @if let Some(n) = s["qa"]["rule_flags"].as_i64().filter(|n| *n > 0) {
                                        br; span class="small" { (n) " automatic check(s) flagged the last run" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            h2 id="refused" { "Sites we couldn't use" }
            p class="lede small" {
                "We checked these sites and decided not to collect their events, so they "
                "won't appear here. We don't retry them."
            }
            p class="small" {
                "Run a venue listed here, or want yours removed or corrected? "
                a href="/contact" { "Contact us" } "."
            }
            @if refused.is_empty() {
                p { "None so far." }
            } @else {
                div class="table-wrap" {
                    table {
                        thead {
                            tr {
                                th scope="col" { "Site" }
                                th scope="col" { "Reason" }
                                th scope="col" { "Checked" }
                            }
                        }
                        tbody {
                            @for r in &refused {
                                tr {
                                    th scope="row" {
                                        @if let Some(u) = safe_link(Some(&r.url)) {
                                            a href=(u) rel="noopener noreferrer" { (r.name) }
                                        } @else {
                                            (r.name)
                                        }
                                        br; span class="small" { (r.domain) }
                                    }
                                    td class="wrap" { (r.reason_text) }
                                    td {
                                        time datetime=(r.checked_on.format("%Y-%m-%d").to_string()) {
                                            (r.checked_on.format("%-d %b %Y").to_string())
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
    };
    simple_page(
        StatusCode::OK,
        "Sources",
        Nav::Sources,
        "Sources // venues and APIs",
        Some(html! {
            "Where events come from, and how the last run of each went. Listings are "
            "gathered automatically from these venues' websites and ticketing APIs."
        }),
        body,
    )
}

// ---------------------------------------------------------------- about

/// `GET /about`: what the site is for and how it treats venues and their
/// content. Every statement must stay true for the code (crawler rules in
/// `fetch.rs`, content policy in `repo.rs`/`thumbs.rs`, suggestions in
/// `suggestions.rs`, contact form in `contact.rs`, saved events in
/// `web.js`); update it when they change.
async fn about() -> Response {
    let rate_secs = crate::config::DEFAULT_RATE_LIMIT_MS as f64 / 1000.0;
    page(
        StatusCode::OK,
        "About & our approach",
        Nav::About,
        html! {
            article class="about" {
                (head_band(
                    "About // our approach",
                    html! { "About " (BRAND) " & our approach" },
                    Some(html! {
                        "A free, non-commercial guide that sends you to the venues. Here's how we "
                        "collect listings, use AI, treat venues' content and handle your data."
                    }),
                ))
                div class="page-body" { div class="wrap-x prose" {
                section id="objective" aria-labelledby="objective-h" {
                    h2 id="objective-h" { "What we're for" }
                    p {
                        (BRAND) " is a free, non-commercial, just-for-fun guide to exhibitions, "
                        "talks, workshops, community events and the arty end of live music in London "
                        "for creative people."
                    }
                    p { "No ads, no ticket sales, no affiliate links. We want to send you to the venues, not keep you here." }
                }
                section id="how-we-collect" aria-labelledby="how-we-collect-h" {
                    h2 id="how-we-collect-h" { "How we collect listings" }
                    ul {
                        li { "We read public event listings on venue websites and ticketing APIs." }
                        li { "We check each site's robots.txt and obey it." }
                        li {
                            "Our crawler says who it is: it identifies itself as "
                            strong { (crate::fetch::ROBOTS_AGENT) } " with a link to this page."
                        }
                        li {
                            "We go slowly: by default one request every " (rate_secs)
                            " seconds per website, and slower where a site asks us to."
                        }
                        li { "We check each site on a schedule (usually once a day), not constantly." }
                        li {
                            "We never log in or get around blocks, CAPTCHAs or bot protection. "
                            "If a site blocks us, we stop and list it under "
                            a href="/sources#refused" { "Sites we couldn't use" } " with the reason."
                        }
                        li {
                            "We follow each site's terms. Where they restrict reuse, we keep only "
                            "the basic facts (title, dates, venue) and a link."
                        }
                        li {
                            "Collecting never uses AI: our crawler reads listings with ordinary, "
                            "predictable code. AI only adds tags and a short note afterwards, from "
                            "what we already keep ("
                            a href="#ai" { "how we use AI" } ")."
                        }
                    }
                }
                section id="ai" aria-labelledby="ai-h" {
                    h2 id="ai-h" { "How we use AI" }
                    ul {
                        li {
                            "After collecting, an AI language model tags each event (medium, format, "
                            "who it suits, whether it's an opening) and may write a short "
                            "\u{201c}What's cool\u{201d} note and a one-line summary."
                        }
                        li {
                            "It sees the facts we store (title, venue, dates, category, the listing's "
                            "own labels, price, the short excerpt we keep and which sites list the "
                            "event) and, while we collect, the text of the public listing page we "
                            "read anyway. The AI sees that text only in passing: we don't keep it for "
                            "the AI, and pages show just the short excerpt. We never fetch a page just "
                            "for these notes, and "
                            "for sites whose terms limit reuse the AI gets only the basic facts."
                        }
                        li {
                            "To check our collectors are reading sites correctly, about once a week per "
                            "site (and after we change a collector) we send the text of the public event "
                            "pages we collected, and what we extracted from them, to the same kind of "
                            "zero-retention model to compare. It only flags mistakes for us to fix in our "
                            "code: nothing it says is published or copied into listings, and we keep only "
                            "its verdict with short quotes, not the pages."
                        }
                        li {
                            "Notes are labelled \u{201c}\u{2728} AI note\u{201d} and link here. They are our "
                            "AI's summary, not the venue's words, and can be wrong: check details on the "
                            "venue's own page. When a listing says too little, the AI writes nothing "
                            "rather than guess, and a note is withdrawn at our next update when the facts it was "
                            "written from change."
                        }
                        li {
                            "We reach the model through Requesty, an AI gateway, and only use models "
                            "whose provider keeps no copy of what we send (zero data retention). "
                            "Requesty itself may keep a log of our requests (event facts, listing "
                            "text and the AI's answers) in our account. To "
                            "find similar events we also turn each event's facts and tags into an "
                            "embedding (a list of numbers) with OpenAI's embedding model through the "
                            "same gateway; OpenAI may keep API inputs for up to 30 days for abuse "
                            "monitoring."
                        }
                        li {
                            "Only event information is ever sent: nothing about you, your searches, "
                            "saved events, suggestions or messages."
                        }
                        li {
                            "A note or tag about your venue is wrong? "
                            a href="/contact" { "Tell us" } " and we'll fix or remove it."
                        }
                    }
                }
                section id="for-venues" aria-labelledby="for-venues-h" {
                    h2 id="for-venues-h" { "For venues" }
                    p { "For each event we show:" }
                    ul {
                        li { "the facts: title, dates, venue, price and category;" }
                        li {
                            "a short excerpt of the description, not the full text (our AI reads "
                            "the full public listing text in passing while we collect, to tag the "
                            "event and write its note);"
                        }
                        li {
                            "a small thumbnail, made once from your image and served from our own "
                            "server so we don't use your bandwidth. It's always credited "
                            "\u{201c}Image: <your venue>\u{201d} and linked to your own event page."
                        }
                    }
                    p {
                        "The main button on every event's page here is \u{201c}See it on <your venue>\u{201d}, "
                        "and every event card links to your page too. "
                        "Our links are ordinary links, so your analytics can see visits came from us."
                    }
                    p {
                        "If you'd rather we didn't list your events, or want something changed "
                        "(wrong details, or you'd prefer we didn't use your images), tell us and "
                        "we'll act on it. Before removing a venue's listings we check the request "
                        "really comes from the venue: by email from an address on the venue's own "
                        "domain, or through the contact address published on its website. Until "
                        "then nothing is removed; once confirmed, we remove them within 7 days. "
                        "Just " a href="/contact" { "use our contact form" } "."
                    }
                }
                section id="your-data" aria-labelledby="your-data-h" {
                    h2 id="your-data-h" { "Your data" }
                    ul {
                        li { "There are no accounts, and no tracking or analytics cookies." }
                        li {
                            "Saved events live only in your browser. We don't store them; the Saved "
                            "page and My calendar just ask us for those events' current details, like "
                            "any other page."
                        }
                        li {
                            "The " a href="/map" { "map" } " asks for your location only when you tap "
                            "\u{201c}Use my exact coordinates\u{201d}, and your exact position stays in your "
                            "browser: the page downloads what's on across London and works out distances "
                            "on your device, so we never receive your exact position (only the rounded one "
                            "used for public transport times, below). The map itself (tiles, library and "
                            "fonts) comes from our own server, built from OpenStreetMap data, not from "
                            "anyone else's map servers; like any map, it loads the tiles for the area "
                            "on screen."
                        }
                        li {
                            "The events list's \u{201c}Near me\u{201d} filter also asks for your location "
                            "only when you tap \u{201c}Use my location\u{201d}. It rounds your position to "
                            "about 100 metres in your browser and puts that in the page address, so our "
                            "server can list what's within walking distance; we don't log or store it."
                        }
                        li id="transit" {
                            "Public transport times (on an event's page, on the map, and on the list when it's "
                            "sorted closest first) use your position rounded to about 200 metres. An event page "
                            "asks for it only when you tap \u{201c}Transit time\u{201d}, or straight away if "
                            "you've already let this site use your location. Your browser sends that rounded "
                            "position to our server, which asks Transport for London's journey planner for the "
                            "trip to the venue. The rounded position and the answer are kept only in the server's "
                            "memory for about 15 minutes (so visitors nearby share the answer), and are never "
                            "logged or written anywhere."
                        }
                        li {
                            "If you suggest a venue, we store the website address and your note, "
                            "plus a salted hash of your IP address (not the address itself) to stop spam. "
                            "Only the site's name goes into our project's issue tracker so we can review "
                            "it; your note stays in our database. We delete your note and the IP hash "
                            (repo::FORM_DATA_RETENTION_DAYS) " days after you send them."
                        }
                        li {
                            "If you use the contact form, we keep what you send and a salted IP hash in our "
                            "database. Our issue tracker only gets the site's domain and what kind "
                            "of request it is, so we can act on it; your message and any email address "
                            "stay in our database, and an email address is only used to reply. We delete "
                            "the whole request, email address included, " (repo::FORM_DATA_RETENTION_DAYS)
                            " days after it reaches us."
                        }
                        li {
                            "Nothing about you is sent to AI services: the AI features only ever see "
                            "event listings (see " a href="#ai" { "How we use AI" } ")."
                        }
                        li {
                            "The Directions, Maps and Google Calendar buttons are plain links: they "
                            "take you to Google or Apple only when you tap them, carry just the "
                            "event's details, and we add no tracking parameters. Share opens your "
                            "device's share sheet, or copies the link where there isn't one."
                        }
                        li { "Nothing is sold or shared for advertising." }
                    }
                }
                section id="contact" aria-labelledby="contact-h" {
                    h2 id="contact-h" { "Contact" }
                    p {
                        "Venue requests, corrections or anything else: "
                        a href="/contact" { "use our contact form" }
                        ". No account needed; leave an email address only if you'd like a reply."
                    }
                }
                p class="small" id="boroughs" {
                    "Borough boundaries (the events list's areas): Source: Office for National "
                    "Statistics, licensed under the "
                    a href="https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/" rel="noopener" {
                        "Open Government Licence v3.0"
                    }
                    ". Contains OS data \u{a9} Crown copyright and database right 2024."
                }
                p class="small" id="postcodes" {
                    "Venue locations a listing doesn't give: the centre of the venue's postcode, "
                    "looked up on "
                    a href="https://postcodes.io" rel="noopener" { "postcodes.io" }
                    " (ONS Postcode Directory). Source: Office for National Statistics, "
                    "licensed under the "
                    a href="https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/" rel="noopener" {
                        "Open Government Licence v3.0"
                    }
                    ". Contains OS data \u{a9} Crown copyright and database right; contains "
                    "Royal Mail data \u{a9} Royal Mail copyright and database right."
                }
                p class="small" {
                    "Sources and credits: every venue and service we use, and the sites we "
                    "couldn't use, are listed on " a href="/sources" { "Sources" } "."
                }
                } }
            }
        },
    )
}

// ---------------------------------------------------------------- contact

/// Largest accepted `POST /contact` body (the fields' own limits are far
/// smaller; this just stops huge bodies early).
pub const CONTACT_BODY_LIMIT: usize = 16 * 1024;

fn contact_form(state: &AppState, f: &crate::contact::ContactForm, error: Option<&str>) -> Markup {
    use crate::contact::{MAX_DETAILS_CHARS, MAX_EMAIL_CHARS, RequestType, form_token};
    let token = form_token(state.suggestions.ip_salt(), Utc::now());
    html! {
        @if let Some(e) = error {
            p class="error" role="alert" { "Please check the form: " (e) "." }
        }
        form class="contact" method="post" action="/contact" {
            fieldset {
                legend { "What would you like us to do?" }
                @for t in RequestType::ALL {
                    div class="field check" {
                        input type="radio" id={ "type-" (t.as_str()) } name="request_type"
                            value=(t.as_str()) required checked[f.request_type == t.as_str()];
                        label for={ "type-" (t.as_str()) } { (t.label()) }
                    }
                }
            }
            label for="contact-url" { "Your venue or website address" }
            input id="contact-url" name="url" type="text" required maxlength="2048"
                inputmode="url" autocomplete="url" placeholder="https://" value=(f.url);
            label for="contact-details" { "Details" }
            p class="small" id="details-hint" {
                "Which events or pages, and what should change. Up to " (MAX_DETAILS_CHARS) " characters."
            }
            textarea id="contact-details" name="details" rows="6" required
                maxlength=(MAX_DETAILS_CHARS) aria-describedby="details-hint" { (f.details) }
            label for="contact-email" { "Your email (optional)" }
            p class="small" id="email-hint" {
                "Only if you'd like a reply. For a removal, an address on your venue's own domain "
                "lets us confirm the request is yours. We only use it to reply to you, and it is "
                "never published."
            }
            input id="contact-email" name="reply_email" type="email" maxlength=(MAX_EMAIL_CHARS)
                autocomplete="email" aria-describedby="email-hint" value=(f.reply_email);
            // Honeypot: hidden from people (CSS and aria), tempting to bots.
            div class="hp" aria-hidden="true" {
                label for="contact-website" { "Leave this empty" }
                input id="contact-website" name="website" type="text" tabindex="-1" autocomplete="off";
            }
            input type="hidden" name="token" value=(token);
            button type="submit" { "Send" }
        }
    }
}

/// The Contact page around `body` (the form, or the outcome of sending it).
fn contact_page_with(status: StatusCode, heading: &str, body: Markup) -> Response {
    page(
        status,
        "Contact",
        Nav::Other,
        html! {
            (head_band(
                "Contact // venues and site owners",
                html! { (heading) },
                Some(html! {
                    "For venues and site owners: ask us to remove your listings, correct an event, "
                    "or anything else. We remove a venue's listings within 7 days of confirming "
                    "the request comes from the venue (by email from its own domain, or through "
                    "the contact address on its website). No account needed."
                }),
            ))
            div class="page-body" { div class="wrap-x" { (body) } }
        },
    )
}

async fn contact_page(State(state): State<AppState>) -> Response {
    contact_page_with(
        StatusCode::OK,
        "Contact us",
        contact_form(&state, &crate::contact::ContactForm::default(), None),
    )
}

/// Whether a browser says this form POST came from a page outside our
/// origin (`Sec-Fetch-Site: cross-site`, or `same-site` for a sibling
/// subdomain). Our forms are only ever submitted from our own pages;
/// non-browser clients send no such header.
fn from_another_site(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.eq_ignore_ascii_case("cross-site") || v.eq_ignore_ascii_case("same-site")
        })
}

fn other_site_refused(title: &str) -> Response {
    error_page(
        StatusCode::FORBIDDEN,
        title,
        "Please use the form on this site.",
    )
}

async fn contact_submit(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    form: Result<Form<crate::contact::ContactForm>, FormRejection>,
) -> Response {
    if from_another_site(&headers) {
        return other_site_refused("Contact");
    }
    use crate::contact::Outcome as C;
    let thanks = || {
        contact_page_with(
            StatusCode::OK,
            "Thanks, we've got it",
            html! {
                div class="outcome" role="status" {
                    p {
                        "We read every request. Before removing a venue's listings we confirm the "
                        "request comes from the venue, by email from an address on its own domain "
                        "or through the contact address on its website, and we remove them within "
                        "7 days of that. We'll reply if you left an email address."
                    }
                }
                p { a class="arrow-link" href="/" { "← Back to events" } }
            },
        )
    };
    let Ok(Form(form)) = form else {
        return contact_page_with(
            StatusCode::BAD_REQUEST,
            "Contact us",
            contact_form(
                &state,
                &Default::default(),
                Some("some fields were missing"),
            ),
        );
    };
    let forwarded_for = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok());
    let client = state.suggestions.client_ip(peer.ip(), forwarded_for);
    match crate::contact::submit(&state.pool, &state.suggestions, client, &form, Utc::now()).await {
        Ok(C::Received { .. } | C::Dropped) => thanks(),
        Ok(C::Invalid(e)) => contact_page_with(
            StatusCode::BAD_REQUEST,
            "Contact us",
            contact_form(&state, &form, Some(&e.to_string())),
        ),
        Ok(C::RateLimited) => contact_page_with(
            StatusCode::TOO_MANY_REQUESTS,
            "Contact us",
            html! {
                div class="outcome error" role="status" {
                    p { "We can't take more requests right now. Please try again later; if you sent one earlier, we have it." }
                }
            },
        ),
        Err(e) => internal_error(e),
    }
}

// ---------------------------------------------------------------- suggest

#[derive(Deserialize)]
struct SuggestForm {
    url: String,
    #[serde(default)]
    note: Option<String>,
}

async fn suggest(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    form: Result<Form<SuggestForm>, FormRejection>,
) -> Response {
    let title = "Suggest a venue site";
    if from_another_site(&headers) {
        return other_site_refused(title);
    }
    let respond = |status: StatusCode, message: Markup| {
        simple_page(
            status,
            title,
            Nav::Other,
            "Suggestions // venue sites",
            None,
            html! {
                div class={ "outcome" @if !status.is_success() { " error" } } role="status" { (message) }
                p { a class="arrow-link" href="/" { "← Back to events" } }
            },
        )
    };
    let Ok(Form(form)) = form else {
        return respond(
            StatusCode::BAD_REQUEST,
            html! { p { "Please enter the website's URL." } },
        );
    };
    let note = form
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let outcome = api::submit_suggestion(&state, peer, &headers, form.url.trim(), note).await;
    match outcome {
        Ok(Outcome::Accepted { domain, issue }) => {
            if let Some(n) = issue {
                tracing::info!(%domain, issue = n, "suggestion filed");
            }
            respond(
                StatusCode::CREATED,
                html! {
                    p { "Thanks — we'll take a look at " strong { (domain) } "." }
                },
            )
        }
        Ok(Outcome::AlreadySuggested { domain }) => respond(
            StatusCode::OK,
            html! { p { strong { (domain) } " has already been suggested — thanks!" } },
        ),
        Ok(Outcome::AlreadyCovered { source }) => respond(
            StatusCode::CONFLICT,
            html! { p { "We already list that site (source " strong { (source) } ")." } },
        ),
        Ok(Outcome::Refused(r)) => respond(
            StatusCode::CONFLICT,
            html! {
                p { (crate::suggestions::refused_message(&r)) "." }
                p { a href="/sources#refused" { "Other sites we couldn't use" } }
            },
        ),
        Ok(Outcome::RateLimited { retry_after_secs }) => {
            let mut resp = respond(
                StatusCode::TOO_MANY_REQUESTS,
                html! {
                    p { "Too many suggestions right now. Please try again in "
                        (retry_after_secs.div_ceil(60)) " minute(s)." }
                },
            );
            if let Ok(v) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, v);
            }
            resp
        }
        Ok(Outcome::Invalid(e)) => respond(
            StatusCode::BAD_REQUEST,
            html! { p { "That doesn't look right: " (e.to_string()) "." } },
        ),
        Err(e) => {
            tracing::error!(error = %e, "suggestion failed");
            respond(
                StatusCode::INTERNAL_SERVER_ERROR,
                html! { p { "Something went wrong. Please try again later." } },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn only_http_links() {
        assert_eq!(safe_link(Some("javascript:alert(1)")), None);
        assert_eq!(safe_link(Some("data:text/html,x")), None);
        assert_eq!(safe_link(Some("/relative")), None);
        assert!(safe_link(Some("http://example.org/a")).is_some());
    }

    #[test]
    fn when_formats_in_london_time() {
        let now = t("2026-10-01T12:00:00Z");
        // BST: 17:00Z is 18:00 London.
        let one_off = when(
            t("2026-10-03T17:00:00Z"),
            Some(t("2026-10-03T19:00:00Z")),
            false,
            now,
        );
        assert!(
            one_off.0.contains(">Sat 3 Oct 2026, 18:00</time>–20:00"),
            "{}",
            one_off.0
        );
        let running = when(
            t("2026-09-01T00:00:00Z"),
            Some(t("2027-01-03T00:00:00Z")),
            false,
            now,
        );
        assert!(
            running.0.starts_with("Until <time") && running.0.contains("Sun 3 Jan 2027"),
            "{}",
            running.0
        );
        let future = when(
            t("2026-11-01T00:00:00Z"),
            Some(t("2027-01-03T00:00:00Z")),
            false,
            now,
        );
        assert!(
            future.0.contains("Sun 1 Nov 2026</time> – <time"),
            "{}",
            future.0
        );
        let midnight = Utc.with_ymd_and_hms(2026, 10, 2, 23, 0, 0).unwrap(); // 00:00 BST
        assert!(
            when(midnight, None, false, now)
                .0
                .ends_with(">Sat 3 Oct 2026</time>")
        );
    }

    #[test]
    fn all_day_events_show_dates_only() {
        let now = t("2026-10-01T12:00:00Z");
        let midnight = t("2026-10-02T23:00:00Z"); // 00:00 BST
        let one_day = when(midnight, None, true, now);
        assert!(
            one_day.0.ends_with(">Sat 3 Oct 2026</time>, all day"),
            "{}",
            one_day.0
        );
        let range = when(midnight, Some(t("2026-10-10T23:00:00Z")), true, now);
        assert!(
            range.0.contains("Sat 3 Oct 2026</time> – <time") && !range.0.contains("all day"),
            "{}",
            range.0
        );
    }

    #[test]
    fn description_paragraphs_are_escaped() {
        let m = paragraphs("One <b>\r\nline two\n\n\nPara & two");
        assert_eq!(m.0, "<p>One &lt;b&gt;<br>line two</p><p>Para &amp; two</p>");
    }

    #[test]
    fn status_line_says_where_an_event_stands() {
        let now = t("2026-10-01T12:00:00Z");
        let s = |a: &str, b: Option<&str>| status_line(t(a), b.map(t), None, now);
        assert_eq!(
            s("2026-09-01T00:00:00Z", Some("2027-01-03T00:00:00Z")).1,
            "live"
        );
        assert_eq!(
            s("2026-09-01T00:00:00Z", Some("2026-09-30T00:00:00Z")).0,
            "Ended"
        );
        assert_eq!(s("2026-10-01T18:00:00Z", None).0, "Starts today");
        assert_eq!(s("2026-10-01T10:00:00Z", None).0, "Today");
        assert_eq!(s("2026-10-02T18:00:00Z", None).0, "Starts tomorrow");
        assert_eq!(s("2026-10-05T18:00:00Z", None).0, "Starts in 4 days");
    }
}
