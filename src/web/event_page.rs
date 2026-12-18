//! `GET /events/{id}`: an event's detail page, and `GET /events/{id}.ics`,
//! the event as a calendar file. The page leads to the source's page ("See
//! it on <source> →"), credits its thumbnail and labels AI notes as such
//! (CLAUDE.md invariants 3, 10): each section below is one function.

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, NaiveTime, Utc};
use maud::{Markup, html};
use uuid::Uuid;

use super::{
    AppState, BRAND, EventJson, ICON_CALENDAR, ICON_PIN, Nav, SourceLinkJson, ai_mark, error_page,
    event_url, event_when, event_when_text, fmt_date, fmt_date_time, fmt_session, icon_svg,
    internal_error, label_of, london, map, maps_link, membership_text, page_with_head, paragraphs,
    price, primary_source, safe_link, save_button, share_button, share_event, thumbnail_figure,
    time_tag, title_case, venue_name_link, when,
};
use crate::api::{self, SimilarJson};
use crate::model::{EventStatus, Session, next_session};
use crate::share::{self, MapLinks, ShareEvent};

/// `GET /events/{id}`. The page may ask for the visitor's location (for the
/// public-transport time: only on a tap, or when already granted).
pub(super) async fn event_detail(state: State<AppState>, id: Path<String>) -> Response {
    let mut resp = event_detail_page(state, id).await;
    resp.headers_mut().insert(
        "permissions-policy",
        HeaderValue::from_static(map::MAP_PERMISSIONS_POLICY),
    );
    resp
}

async fn event_detail_page(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Some((id, want_ics)) = parse_id(&id) else {
        return not_found();
    };
    let e = match api::event_by_id(&state.pool, id).await {
        Ok(Some(e)) => e,
        Ok(None) => return not_found(),
        Err(err) => return internal_error(err),
    };
    let now = Utc::now();
    if want_ics {
        let page_url = event_url(e.id);
        return ics_response(&share_event(&e, &page_url), &e.sessions, now);
    }
    let similar = similar_events(&state, &e, now).await;
    render(&e, &similar, now)
}

/// The path's event id, and whether it asks for the `.ics` file.
fn parse_id(id: &str) -> Option<(Uuid, bool)> {
    let (id, want_ics) = match id.strip_suffix(".ics") {
        Some(id) => (id, true),
        None => (id, false),
    };
    Uuid::parse_str(id).ok().map(|id| (id, want_ics))
}

fn not_found() -> Response {
    error_page(
        StatusCode::NOT_FOUND,
        "Event not found",
        "This event does not exist or is no longer listed.",
    )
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

/// The "More like this" events. A failed query is logged and leaves the
/// panel out rather than failing the page.
async fn similar_events(state: &AppState, e: &EventJson, now: DateTime<Utc>) -> Vec<SimilarJson> {
    api::similar_events(&state.pool, e, now)
        .await
        .unwrap_or_else(|err| {
            tracing::error!(error = %err, "similar events query failed");
            Vec::new()
        })
}

/// What goes to Google Calendar: a multi-session event (#207) as its next
/// session, the rest as listed.
fn calendar_handoff<'a>(
    handoff: &ShareEvent<'a>,
    sessions: &[Session],
    now: DateTime<Utc>,
) -> ShareEvent<'a> {
    match next_session(sessions, now) {
        Some((s, _)) => {
            let untimed = london(s.starts_at).time() == NaiveTime::MIN;
            ShareEvent {
                starts_at: s.starts_at,
                ends_at: if untimed { None } else { s.ends_at },
                all_day: untimed,
                ..handoff.clone()
            }
        }
        None => handoff.clone(),
    }
}

/// The page's description for link previews: the listing's excerpt, else
/// where and when.
fn og_description(e: &EventJson, now: DateTime<Utc>) -> String {
    e.description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(crate::normalise::excerpt)
        .unwrap_or_else(|| {
            let when = event_when_text(e, now);
            match &e.venue_name {
                Some(v) => format!("{v} · {when}"),
                None => when,
            }
        })
}

/// The detail page.
fn render(e: &EventJson, similar: &[SimilarJson], now: DateTime<Utc>) -> Response {
    let page_url = event_url(e.id);
    let handoff = share_event(e, &page_url);
    let maps = share::map_links(&handoff);
    let gcal = share::google_calendar_url(&calendar_handoff(&handoff, &e.sessions, now));
    let primary = primary_source(e);
    page_with_head(
        StatusCode::OK,
        &e.title,
        Nav::Events,
        head(e, &page_url, &og_description(e, now)),
        html! {
            (crumbs(e, now))
            article class="detail" {
                section class="page-head" {
                    div class="wrap-x" {
                        (title_block(e, primary.as_ref(), now))
                        (handoffs(e, maps.as_ref(), &gcal))
                        (facts_list(e, maps.as_ref(), now))
                        div class="hero-wrap" { (thumbnail_figure(e, "hero", None)) }
                    }
                }
                div class="wrap-x" {
                    div class="detail-grid" {
                        div {
                            (ai_note(e))
                            (listing_excerpt(e, primary.as_ref()))
                            (tag_chips(e))
                            (details(e))
                        }
                        aside {
                            (found_on(e))
                            (more_like_this(similar, now))
                        }
                    }
                }
            }
        },
    )
}

/// Canonical link and link-preview metadata.
fn head(e: &EventJson, page_url: &str, og_description: &str) -> Markup {
    html! {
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
    }
}

/// The breadcrumb back to all events, the event's kinds and where it
/// stands today.
fn crumbs(e: &EventJson, now: DateTime<Utc>) -> Markup {
    let kinds: Vec<String> = std::iter::once(title_case(&e.category))
        .chain(e.medium_tags.iter().map(|t| title_case(label_of(t))))
        .collect();
    html! {
        nav class="crumbs" aria-label="Breadcrumb" {
            div class="wrap-x" {
                div class="trail" {
                    a href="/" { "← All events" }
                    span class="kind" { "[" (kinds.join(" // ")) "]" }
                }
                (status_badge(&EventStatus::at(e.starts_at, e.ends_at, e.hours.as_ref(), now)))
            }
        }
    }
}

/// An [`EventStatus`] as the crumbs' badge: running events that are open
/// (and ended ones) get a dot.
fn status_badge(status: &EventStatus) -> Markup {
    let (class, dot) = match status {
        EventStatus::Ended => ("past", true),
        EventStatus::Live(_) => ("live", true),
        EventStatus::Closed(_) | EventStatus::Upcoming(_) => ("soon", false),
    };
    html! {
        span class={ "status-live " (class) } {
            @if dot { span class="dot" {} }
            (status.text())
        }
    }
}

/// Category and venue, the title with its AI one-liner, and the actions:
/// the source's page first, then save and share.
fn title_block(
    e: &EventJson,
    primary: Option<&(&SourceLinkJson, String)>,
    now: DateTime<Utc>,
) -> Markup {
    html! {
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
                @if let Some((p, u)) = primary {
                    p class="cta" {
                        a class="button" href=(u) rel="noopener" { "See it on " (p.display_name) " →" }
                    }
                }
                (save_button(e))
                (share_button(e, now, true))
            }
        }
    }
}

/// Directions and calendar hand-offs.
fn handoffs(e: &EventJson, maps: Option<&MapLinks>, gcal: &str) -> Markup {
    html! {
        p class="handoffs" aria-label="Directions and calendar" {
            @if let Some(m) = maps {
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
    }
}

/// When, hours, price, venue, getting there and the map.
fn facts_list(e: &EventJson, maps: Option<&MapLinks>, now: DateTime<Utc>) -> Markup {
    html! {
        dl class="facts" {
            (when_fact(e, now))
            (hours_fact(e))
            div {
                dt { "Price" }
                dd class=[e.is_free.then_some("free")] {
                    (price(e).unwrap_or_else(|| "Not listed".into()))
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
            (transit_fact(e))
            (map_fact(e, maps))
        }
    }
}

/// The dates, with each session of a multi-session event (#207) or a
/// run's start and end.
fn when_fact(e: &EventJson, now: DateTime<Utc>) -> Markup {
    html! {
        div {
            dt { "When" }
            dd {
                (event_when(e, now))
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
    }
}

fn hours_fact(e: &EventJson) -> Markup {
    html! {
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
    }
}

/// Filled in by web.js from `/v1/transit` (it needs the visitor's
/// location), so hidden without JavaScript.
fn transit_fact(e: &EventJson) -> Markup {
    html! {
        @if let (Some(lat), Some(lng)) = (e.lat, e.lng) {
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
    }
}

fn map_fact(e: &EventJson, maps: Option<&MapLinks>) -> Markup {
    html! {
        @if let Some(links) = maps {
            div {
                dt { "Map" }
                dd {
                    (maps_link(&links.google_view, &links.apple_view, "", html! { "Open in Maps ↗" }))
                    @if let (Some(lat), Some(lng)) = (e.lat, e.lng) {
                        span class="sub" {
                            (format!("{lat:.4}, {lng:.4}")) " · "
                            a href=(format!("https://www.openstreetmap.org/?mlat={lat}&mlon={lng}#map=17/{lat}/{lng}")) rel="noopener noreferrer" {
                                "View on OpenStreetMap"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The AI's "What's cool" note, labelled as AI-written and never the
/// venue's words.
fn ai_note(e: &EventJson) -> Markup {
    html! {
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
    }
}

/// The stored excerpt of the listing's description, with a link to read
/// the rest on the source.
fn listing_excerpt(e: &EventJson, primary: Option<&(&SourceLinkJson, String)>) -> Markup {
    html! {
        @if let Some(d) = e.description.as_deref().filter(|d| !d.trim().is_empty()) {
            section class="description" aria-labelledby="description-h" {
                div class="section-title" {
                    span class="sq" {}
                    h2 id="description-h" { "From the listing" }
                }
                (paragraphs(d))
                @if let Some((p, u)) = primary {
                    p class="small" {
                        "An excerpt. Read more "
                        a href=(u) rel="noopener" { "on " (p.display_name) }
                        "."
                    }
                }
            }
        }
    }
}

/// Memberships, music subtags, and medium and format tags, each linking
/// to the home page filtered by it.
fn tag_chips(e: &EventJson) -> Markup {
    html! {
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
    }
}

fn details(e: &EventJson) -> Markup {
    html! {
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
}

/// The sources the listing was found on, with when we first and last saw it.
fn found_on(e: &EventJson) -> Markup {
    html! {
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
    }
}

fn more_like_this(similar: &[SimilarJson], now: DateTime<Utc>) -> Markup {
    html! {
        @if !similar.is_empty() {
            section class="panel similar" aria-labelledby="similar-h" {
                div class="panel-head" {
                    h2 id="similar-h" { "More like this" }
                }
                ul {
                    @for s in similar {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_badge_marks_live_and_ended_events_with_a_dot() {
        let badge = |s: EventStatus| status_badge(&s).into_string();
        assert_eq!(
            badge(EventStatus::Live("On now".into())),
            r#"<span class="status-live live"><span class="dot"></span>On now</span>"#
        );
        assert_eq!(
            badge(EventStatus::Ended),
            r#"<span class="status-live past"><span class="dot"></span>Ended</span>"#
        );
        assert_eq!(
            badge(EventStatus::Closed("Closed now".into())),
            r#"<span class="status-live soon">Closed now</span>"#
        );
        assert_eq!(
            badge(EventStatus::Upcoming("Starts today".into())),
            r#"<span class="status-live soon">Starts today</span>"#
        );
    }
}
