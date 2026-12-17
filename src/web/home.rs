//! `GET /`: the filterable listing of upcoming events, with its search box,
//! quick picks, filter panel and removable filter chips. The filters
//! themselves are [`Filters`] (`web/filters.rs`).

use axum::extract::{RawQuery, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use chrono::{Datelike, NaiveDate, NaiveTime, Utc, Weekday};
use chrono_tz::Europe::London;
use maud::{Markup, html};

use super::filters::{DEFAULT_WALK, Filters, PARAMS, Tag, WALK_MINUTES, near_boroughs, near_label};
use super::{
    AREAS, AppState, Area, CountsJson, Nav, TAGLINE, card, internal_error, map, page, title_case,
};
use crate::api;
use crate::listing::{self, Sort, When};
use crate::model::Category;
use crate::repo;

/// A tag filter select whose options show how many events each would give
/// (`counts` from `api::facets`; tags with none are left out unless chosen).
fn tag_select(id: &str, tag: &Tag, chosen: &str, counts: Option<&serde_json::Value>) -> Markup {
    let count = |t: &str| {
        counts
            .and_then(|c| c.get(t))
            .and_then(serde_json::Value::as_i64)
    };
    html! {
        div class="field" {
            label for=(id) { (tag.label) }
            select id=(id) name=(id) {
                option value="" selected[chosen.is_empty()] { (tag.any) }
                @for t in (tag.vocab)() {
                    @let n = count(t);
                    @if counts.is_none() || n.is_some() || chosen == *t {
                        option value=(t) selected[chosen == *t] {
                            (title_case((tag.label_of)(t)))
                            @if let Some(n) = n { " (" (n) ")" }
                        }
                    }
                }
            }
        }
    }
}

/// The "Area" select (`near=`): the area presets, then every borough with
/// events (with its count; boroughs without events are left out unless
/// chosen), and how many events have no known location.
fn area_select(f: &Filters, counts: Option<&serde_json::Value>) -> Markup {
    let count = |b: &str| {
        counts
            .and_then(|c| c.get(b))
            .and_then(serde_json::Value::as_i64)
    };
    // Each event has at most one borough, so a group's count is the sum.
    let area_count =
        |a: &Area| counts.map(|_| a.boroughs.iter().filter_map(|b| count(b)).sum::<i64>());
    let unknown = count(crate::borough::UNKNOWN).filter(|n| *n > 0);
    html! {
        div class="field" {
            label for="near" { "Area" }
            select id="near" name="near" aria-describedby=[unknown.map(|_| "near-unknown")] {
                option value="" selected[f.near.is_empty()] { "Anywhere in London" }
                optgroup label="Areas" {
                    @for a in &AREAS {
                        option value=(a.key) selected[f.near == a.key] {
                            (with_count(a.label, area_count(a)))
                        }
                    }
                }
                optgroup label="Boroughs" {
                    @for (key, name) in crate::borough::BOROUGHS {
                        @let n = count(key);
                        @if counts.is_none() || n.is_some() || f.near == *key {
                            option value=(key) selected[f.near == *key] { (with_count(name, n)) }
                        }
                    }
                }
            }
            @if let Some(n) = unknown {
                p class="small" id="near-unknown" {
                    "Location unknown: " (n) @if n == 1 { " event" } @else { " events" } " (in no area)"
                }
            }
        }
    }
}

/// `label`, followed by ` (n)` when the count is known.
fn with_count(label: &str, n: Option<i64>) -> Markup {
    html! {
        (label)
        @if let Some(n) = n { " (" (n) ")" }
    }
}

/// The `when=` options of the filter form, with their counts.
fn when_options(counts: Option<&CountsJson>) -> [(When, &'static str, Option<i64>); 4] {
    let n = |pick: fn(&CountsJson) -> i64| counts.map(pick);
    [
        (When::Evening, "Evenings", n(|c| c.when.evening)),
        (When::AfterWork, "After work", n(|c| c.when.after_work)),
        (When::Weekend, "Weekends", n(|c| c.when.weekend)),
        (When::Daytime, "Daytime", n(|c| c.when.daytime)),
    ]
}

/// `/?…` for these filters with `change` applied (and no cursor): the
/// date and type quick links keep every other filter.
fn link_with(f: &Filters, change: impl FnOnce(&mut Filters)) -> String {
    let mut g = f.clone();
    g.cursor.clear();
    change(&mut g);
    format!("/?{}", g.page_query())
}

/// Quick date ranges (London dates): `(label, from, to)`; `to` empty = open.
fn date_presets(today: NaiveDate) -> [(&'static str, String, String); 4] {
    let d = |n: i64| {
        (today + chrono::Duration::days(n))
            .format("%Y-%m-%d")
            .to_string()
    };
    let (sat, sun) = match today.weekday() {
        Weekday::Sat => (0, 1),
        Weekday::Sun => (0, 0),
        w => {
            let to_sat = 5 - i64::from(w.num_days_from_monday());
            (to_sat, to_sat + 1)
        }
    };
    [
        ("Any date", d(0), String::new()),
        ("Today", d(0), d(0)),
        ("This weekend", d(sat), d(sun)),
        ("Next 7 days", d(0), d(6)),
    ]
}

/// The sort the form shows as chosen: `sort=` if valid, else the default
/// (best match with a search, closest first with Near me, else day by
/// day with the fullest listings first).
fn effective_sort(f: &Filters) -> Sort {
    Sort::parse(&f.sort)
        .filter(|s| *s != Sort::Relevance || !f.q.is_empty())
        .unwrap_or(if !f.q.is_empty() {
            Sort::Relevance
        } else if f.here.is_empty() {
            Sort::Richest
        } else {
            Sort::Nearest
        })
}

/// How the results are ordered, in words (the status line).
fn order_text(sort: Sort) -> &'static str {
    match sort {
        Sort::Soonest => "Starting soonest",
        Sort::Nearest => "Closest first",
        Sort::Ending => "Last chance: ending soonest",
        Sort::Added => "Just added: newest to Muse & Mingle first",
        Sort::Surprise => "Surprise me: random order, reshuffled daily",
        Sort::Relevance => "Best match first",
        Sort::Richest => "Day by day, listings with a picture and a description first",
        Sort::Fullest => "Day by day, fullest listings first",
    }
}

/// Hidden inputs carrying every filter in `f` except `q` (so the search
/// form keeps the other filters). A default sort (richest, nearest, best
/// match) is dropped too, so a new search is ranked by relevance.
fn hidden_filters(f: &Filters) -> Markup {
    let default_sort = |v: &str| {
        matches!(
            Sort::parse(v),
            None | Some(Sort::Richest | Sort::Nearest | Sort::Relevance)
        )
    };
    html! {
        @for (k, v) in url::form_urlencoded::parse(f.page_query().as_bytes()) {
            @if k != "q" && !(k == "sort" && default_sort(&v)) {
                input type="hidden" name=(k) value=(v);
            }
        }
    }
}

/// The chosen date range in words: a preset's name ("This weekend") or
/// the dates ("From 3 Oct", "Until 5 Oct", "3 Oct – 5 Oct").
fn dates_label(f: &Filters, today: NaiveDate) -> String {
    if let Some((label, _, _)) = date_presets(today)
        .into_iter()
        .skip(1)
        .find(|(_, from, to)| *from == f.from && *to == f.to)
    {
        return label.to_string();
    }
    let d = |s: &str| {
        NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map_or_else(|_| s.to_string(), |d| d.format("%-d %b").to_string())
    };
    if f.to.is_empty() {
        format!("From {}", d(&f.from))
    } else if f.from == today.format("%Y-%m-%d").to_string() {
        format!("Until {}", d(&f.to))
    } else {
        format!("{} – {}", d(&f.from), d(&f.to))
    }
}

/// One link per active filter that drops just that filter (`(label,
/// href)`), keeping the search and everything else: the removable chips
/// and, for an empty result, the "Try removing a filter" list. `names`
/// maps source keys to display names.
fn relaxations(f: &Filters, today: NaiveDate, names: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let dates = dates_label(f, today);
    let today = today.format("%Y-%m-%d").to_string();
    if !f.to.is_empty() || f.from != today {
        out.push((
            dates,
            link_with(f, |g| {
                g.from = today.clone();
                g.to.clear();
            }),
        ));
    }
    if !f.category.is_empty() {
        out.push((
            format!("Type: {}", title_case(&f.category)),
            link_with(f, |g| g.category.clear()),
        ));
    }
    if let Some((_, label, _)) = when_options(None)
        .into_iter()
        .find(|(w, _, _)| w.as_str() == f.when)
    {
        out.push((format!("When: {label}"), link_with(f, |g| g.when.clear())));
    }
    if !f.price_max.is_empty() {
        out.push((
            format!("Under £{}", f.price_max),
            link_with(f, |g| g.price_max.clear()),
        ));
    }
    if f.free {
        out.push(("Free".to_string(), link_with(f, |g| g.free = false)));
    }
    if near_boroughs(&f.near).is_some() {
        out.push((
            format!("Area: {}", near_label(&f.near)),
            link_with(f, |g| g.near.clear()),
        ));
    }
    if !f.here.is_empty() {
        out.push((
            format!("Within {} min walk", f.walk),
            link_with(f, |g| {
                g.here.clear();
                g.walk.clear();
            }),
        ));
    }
    for p in &PARAMS {
        let value = (p.get)(f);
        if let (Some(tag), false) = (&p.tag, value.is_empty()) {
            out.push((
                format!("{}: {}", tag.label, title_case((tag.label_of)(value))),
                link_with(f, |g| (p.get_mut)(g).clear()),
            ));
        }
    }
    for src in &f.sources {
        let name = names
            .iter()
            .find(|(k, _)| k == src)
            .map_or_else(|| repo::display_name(src, None), |(_, n)| n.clone());
        out.push((format!("Source: {name}"), f.without_source(src)));
    }
    out
}

/// The removable chips for every active filter: `relaxations` plus a
/// chosen non-default sort (the quick-pick row shows `pick=` itself).
fn active_filters(
    f: &Filters,
    today: NaiveDate,
    names: &[(String, String)],
) -> Vec<(String, String)> {
    let mut out = relaxations(f, today, names);
    let default = Filters {
        sort: String::new(),
        ..f.clone()
    };
    let sort = effective_sort(f);
    if !f.sort.is_empty() && sort != effective_sort(&default) {
        out.push((
            format!("Sort: {}", sort.label()),
            link_with(f, |g| g.sort.clear()),
        ));
    }
    out
}

/// The active filters as chips, each with a × link that removes it.
fn active_chips(active: &[(String, String)]) -> Markup {
    html! {
        @if !active.is_empty() {
            ul class="chips active-filters" aria-label="Active filters" {
                @for (label, href) in active {
                    li class="chip" {
                        (label)
                        a href=(href) aria-label={ "Remove filter: " (label) } { "×" }
                    }
                }
            }
        }
    }
}

/// The search box: its own GET form, carrying the other filters.
fn search_form(f: &Filters) -> Markup {
    html! {
        form class="search" role="search" method="get" action="/" {
            label for="q" { "Search" }
            div class="search-row" {
                input id="q" name="q" type="search" value=(f.q) maxlength=(crate::search::MAX_QUERY_CHARS)
                    placeholder="Title, venue, artist, medium…" autocomplete="off" spellcheck="false";
                button type="submit" { "Search" }
            }
            (hidden_filters(f))
        }
    }
}

// ---------------------------------------------------------------- quick picks

/// How long quick-pick counts are reused.
const QUICK_PICK_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// The last quick-pick counts, their London date and when they were counted
/// (one per router: tests run several databases in one process).
#[derive(Default)]
pub(crate) struct QuickPickCache(
    std::sync::Mutex<Option<(std::time::Instant, NaiveDate, repo::QuickPickCounts)>>,
);

/// A chip at the top of the listing: a preset filter URL and its count.
struct QuickPick {
    label: &'static str,
    href: String,
    count: i64,
    active: bool,
}

/// Counts for London date `today`, from the cache when they are younger
/// than [`QUICK_PICK_TTL`].
async fn quick_pick_counts(
    state: &AppState,
    today: NaiveDate,
) -> sqlx::Result<repo::QuickPickCounts> {
    let cached = state
        .quick_picks
        .0
        .lock()
        .ok()
        .and_then(|c| *c)
        .filter(|(at, day, _)| *day == today && at.elapsed() < QUICK_PICK_TTL);
    if let Some((_, _, counts)) = cached {
        return Ok(counts);
    }
    let midnight = |d: NaiveDate| crate::normalise::london_to_utc(d.and_time(NaiveTime::MIN));
    let (_, sat, sun) = &date_presets(today)[2];
    let day = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap_or(today);
    let (sat, sun) = (day(sat), day(sun));
    let counts = repo::quick_pick_counts(
        &state.pool,
        today,
        midnight(today),
        (midnight(sat), midnight(sun + chrono::Duration::days(1))),
    )
    .await?;
    if let Ok(mut c) = state.quick_picks.0.lock() {
        *c = Some((std::time::Instant::now(), today, counts));
    }
    Ok(counts)
}

/// The quick picks (Open now, Tonight, This weekend, Free, Openings this
/// week, Last chance, Hands-on, Talks, Music) with counts; the active one links back to `/`.
/// Each link is a plain listing URL whose filter is the SQL its count uses.
fn quick_picks(f: &Filters, today: NaiveDate, c: &repo::QuickPickCounts) -> Vec<QuickPick> {
    let (_, sat, sun) = &date_presets(today)[2];
    let bare = !f.beyond_quick_picks();
    let pick_on = |p: &str| f.pick == p && bare;
    let today_s = today.format("%Y-%m-%d").to_string();
    let picks = [
        (
            "Open now",
            "/?pick=open_now".to_string(),
            c.open_now,
            pick_on("open_now"),
        ),
        (
            "Tonight",
            "/?pick=tonight".to_string(),
            c.tonight,
            pick_on("tonight"),
        ),
        (
            "This weekend",
            format!("/?from={sat}&to={sun}"),
            c.weekend,
            bare && f.pick.is_empty()
                && f.from == *sat
                && f.to == *sun
                && f.category.is_empty()
                && !f.free,
        ),
        (
            "Free",
            "/?free=true".to_string(),
            c.free,
            bare && f.pick.is_empty()
                && f.free
                && f.category.is_empty()
                && f.to.is_empty()
                && f.from == today_s,
        ),
        (
            "Openings this week",
            "/?pick=openings".to_string(),
            c.openings,
            pick_on("openings"),
        ),
        (
            "Last chance",
            "/?pick=last_chance&sort=ending".to_string(),
            c.last_chance,
            pick_on("last_chance"),
        ),
        (
            "Hands-on",
            "/?pick=hands_on".to_string(),
            c.hands_on,
            pick_on("hands_on"),
        ),
        (
            "Talks",
            "/?category=talk".to_string(),
            c.talks,
            bare && f.pick.is_empty()
                && f.category == "talk"
                && !f.free
                && f.to.is_empty()
                && f.from == today_s,
        ),
        (
            "Music",
            "/?category=music".to_string(),
            c.music,
            bare && f.pick.is_empty()
                && f.category == "music"
                && !f.free
                && f.to.is_empty()
                && f.from == today_s,
        ),
    ];
    picks
        .into_iter()
        .map(|(label, href, count, active)| QuickPick {
            label,
            href: if active { "/".to_string() } else { href },
            count,
            active,
        })
        .collect()
}

/// The quick-pick chips (zero counts hidden; an active one stays so it can
/// be cleared).
fn quick_pick_row(picks: &[QuickPick]) -> Markup {
    html! {
        @if picks.iter().any(|p| p.count > 0 || p.active) {
            p class="chip-row quick-picks" {
                span class="label" { "Quick picks:" }
                @for p in picks.iter().filter(|p| p.count > 0 || p.active) {
                    a class="pill" href=(p.href) aria-current=[p.active.then_some("true")] {
                        (p.label)
                        span class="pill-count" { (p.count) }
                        @if p.active { span class="vh" { " (selected; select again to clear)" } }
                    }
                }
            }
        }
    }
}

/// The sort control, outside the filter panel next to the quick picks
/// (#309), so a quick pick and an order are one tap apart. It carries every
/// other filter (the quick pick included) as hidden inputs, submits with
/// its button without JavaScript, and `web.js` submits it on change.
fn sort_form(f: &Filters) -> Markup {
    let mut g = f.clone();
    g.cursor.clear();
    let query = g.page_query();
    html! {
        form class="sort-form" method="get" action="/" {
            label for="sort" { "Sort" }
            select id="sort" name="sort" data-autosubmit {
                @for s in Sort::ALL {
                    @if s != Sort::Fullest && (s != Sort::Relevance || !f.q.is_empty()) {
                        option value=(s.as_str()) selected[effective_sort(f) == s] { (s.label()) }
                    }
                }
            }
            @for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
                @if k != "sort" {
                    input type="hidden" name=(k) value=(v);
                }
            }
            button type="submit" data-autosubmit-button { "Sort" }
        }
    }
}

/// The filter bar: date and type quick links (plain links, so they work
/// without JavaScript), then the full form for everything else.
///
/// The panel is a `<details>` that always starts closed; the active
/// filters show as removable chips outside it.
fn filter_form(
    f: &Filters,
    facets: Option<&serde_json::Value>,
    counts: Option<&CountsJson>,
    picks: &[QuickPick],
    names: &[(String, String)],
    today: NaiveDate,
) -> Markup {
    let price = |pick: fn(&CountsJson) -> i64| counts.map(pick);
    let active = active_filters(f, today, names);
    html! {
        section class="filter-bar" aria-label="Filters" {
            div class="wrap-x" {
                (search_form(f))
                (quick_pick_row(picks))
                div class="filter-toggle-row" {
                (sort_form(f))
                details class="filter-panel" {
                summary {
                    "Filters"
                    @if !active.is_empty() {
                        span class="filter-count" { (active.len()) }
                        span class="vh" { " active" }
                    }
                }
                div class="filter-panel-body" {
                p class="chip-row" {
                    span class="label" { "Dates:" }
                    @for (label, from, to) in date_presets(today) {
                        @let on = f.from == from && f.to == to;
                        a class="pill" aria-current=[on.then_some("true")]
                            href=(link_with(f, |g| { g.from = from.clone(); g.to = to.clone(); })) { (label) }
                    }
                }
                p class="chip-row" {
                    span class="label" { "Type:" }
                    a class="pill" aria-current=[f.category.is_empty().then_some("true")]
                        href=(link_with(f, |g| g.category.clear())) { "All types" }
                    @for c in Category::ALL {
                        a class="pill" aria-current=[(f.category == c.as_str()).then_some("true")]
                            href=(link_with(f, |g| g.category = c.as_str().to_string())) {
                            (title_case(c.as_str()))
                        }
                    }
                }
                form class="filters" method="get" action="/" {
                    div class="field" {
                        label for="from" { "From" }
                        input id="from" name="from" type="date" value=(f.from);
                    }
                    div class="field" {
                        label for="to" { "To" }
                        input id="to" name="to" type="date" value=(f.to);
                    }
                    div class="field" {
                        label for="category" { "Type" }
                        select id="category" name="category" {
                            option value="" selected[f.category.is_empty()] { "Any" }
                            @for c in Category::ALL {
                                option value=(c.as_str()) selected[f.category == c.as_str()] {
                                    (title_case(c.as_str()))
                                }
                            }
                        }
                    }
                    div class="field" {
                        label for="when" { "When" }
                        select id="when" name="when" {
                            option value="" selected[f.when.is_empty()] { "Any time" }
                            @for (w, label, n) in when_options(counts) {
                                option value=(w.as_str()) selected[f.when == w.as_str()] {
                                    (with_count(label, n))
                                }
                            }
                        }
                    }
                    div class="field" {
                        label for="price_max" { "Max price" }
                        select id="price_max" name="price_max" {
                            option value="" selected[f.price_max.is_empty()] { "Any" }
                            option value="10" selected[f.price_max == "10"] {
                                (with_count("Under £10", price(|c| c.price.max_10)))
                            }
                            option value="20" selected[f.price_max == "20"] {
                                (with_count("Under £20", price(|c| c.price.max_20)))
                            }
                        }
                    }
                    (area_select(f, facets.and_then(|v| v.get("borough"))))
                    (near_me_field(f))
                    @for p in &PARAMS {
                        @if let Some(tag) = &p.tag {
                            @let chosen = (p.get)(f);
                            @if tag.offered(f, chosen) {
                                (tag_select(p.name, tag, chosen, facets.and_then(|v| v.get(p.name))))
                            }
                        }
                    }
                    div class="field check" {
                        input id="free" name="free" type="checkbox" value="true" checked[f.free];
                        label for="free" { (with_count("Free only", price(|c| c.price.free))) }
                    }
                    @for src in &f.sources {
                        input type="hidden" name="source" value=(src);
                    }
                    @if !f.q.is_empty() {
                        input type="hidden" name="q" value=(f.q);
                    }
                    @if !f.pick.is_empty() {
                        input type="hidden" name="pick" value=(f.pick);
                    }
                    // The sort control lives outside the panel (#309); keep
                    // the chosen order when the panel's filters are applied.
                    @if !f.sort.is_empty() {
                        input type="hidden" name="sort" value=(f.sort);
                    }
                    div class="field actions" {
                        button type="submit" { "Show events" }
                        a href="/" { "Reset" }
                    }
                }
                }
                }
                (active_chips(&active))
                }
            }
        }
    }
}

/// The Area section's "Near me" group. Without `here` it renders `hidden`
/// and `web.js` shows it (it needs the browser's location); with `here` it
/// shows, so the walking time can be changed without JavaScript.
fn near_me_field(f: &Filters) -> Markup {
    let walk = if f.walk.is_empty() {
        DEFAULT_WALK
    } else {
        f.walk.as_str()
    };
    html! {
        div class="field near-me" data-near-me hidden[f.here.is_empty()] {
            label for="walk" { "Near me" }
            div class="near-me-row" {
                select id="walk" name="walk" {
                    @for m in WALK_MINUTES {
                        option value=(m) selected[walk == m] { "Within " (m) " min walk" }
                    }
                }
                button type="button" class="pill" data-near-me-locate hidden {
                    @if f.here.is_empty() { "Use my location" } @else { "Update my location" }
                }
            }
            @if !f.here.is_empty() {
                input type="hidden" name="here" value=(f.here);
            }
            p class="small near-me-status" data-near-me-status role="status" {}
        }
    }
}

/// Our three principles, in the band above the footer on the home page.
fn principles() -> Markup {
    html! {
        section class="principles" aria-label="How this guide works" {
            div class="wrap-x" {
                div {
                    p class="eyebrow" { "Principle 01" }
                    h2 { "Free and ad-free" }
                    p { "No ads, no sponsored listings, no ticket sales or affiliate links. Nobody pays to be listed." }
                }
                div {
                    p class="eyebrow" { "Principle 02" }
                    h2 { "We send you to the venue" }
                    p {
                        "Every event's page leads with a button to the page where we found it: the "
                        "venue's own site whenever we have it. We keep only the facts, a short excerpt "
                        "and a small, credited image."
                    }
                }
                div {
                    p class="eyebrow" { "Principle 03" }
                    h2 { "We respect venues' rules" }
                    p {
                        "Listings are gathered automatically from venues' websites and ticketing APIs, "
                        "following robots.txt and each site's terms. Some carry a short, labelled AI note. "
                        a href="/about" { "How we work" } "."
                    }
                }
            }
        }
    }
}

/// `GET /`. Like `/map`, the page may ask for the visitor's location (only
/// when they tap "Use my location" in the filters' Near me group).
pub(super) async fn home(state: State<AppState>, raw: RawQuery) -> Response {
    let mut resp = home_page(state, raw).await;
    resp.headers_mut().insert(
        "permissions-policy",
        HeaderValue::from_static(map::MAP_PERMISSIONS_POLICY),
    );
    resp
}

async fn home_page(State(state): State<AppState>, RawQuery(raw): RawQuery) -> Response {
    let now = Utc::now();
    let today = now.with_timezone(&London).date_naive();
    let filters = Filters::parse(raw.as_deref().unwrap_or(""), today);
    let source_names = if filters.sources.is_empty() {
        Vec::new()
    } else {
        match api::source_names(&state.pool).await {
            Ok(n) => n,
            Err(e) => return internal_error(e),
        }
    };
    let mut query = filters.api_query();
    if let Ok(q) = &mut query {
        if let Err(e) = api::resolve_search(&state, q).await {
            return internal_error(e);
        }
    }
    let facets = match &query {
        Ok(q) => match api::facets(&state.pool, q).await {
            Ok(f) => Some(f),
            Err(e) => return internal_error(e),
        },
        Err(_) => None,
    };
    let picks = match quick_pick_counts(&state, today).await {
        Ok(c) => quick_picks(&filters, today, &c),
        Err(e) => return internal_error(e),
    };
    let week = now.with_timezone(&London).iso_week().week();
    let heading = |counts: Option<&CountsJson>| {
        html! {
            section class="page-head" {
                div class="wrap-x hero-row" {
                    div {
                        p class="eyebrow" { span class="dot" {} "London // Week " (week) }
                        h1 { (TAGLINE) }
                        p class="lede" {
                            "Exhibitions, talks, workshops, expos, community events and music, gathered "
                            "automatically from venues' websites and ticketing APIs. No ads, no "
                            "sponsored listings."
                        }
                    }
                }
            }
            (filter_form(&filters, facets.as_ref(), counts, &picks, &source_names, today))
        }
    };
    // With a price ceiling, say how many events were left out for having no known price.
    let hidden_unknown = |counts: &CountsJson| {
        let n = counts.price.unknown;
        html! {
            @if n > 0 && !filters.price_max.is_empty() {
                p class="results-status" {
                    @if n == 1 {
                        "1 event with an unknown price is not shown."
                    } @else {
                        (n) " events with an unknown price are not shown."
                    }
                }
            }
        }
    };
    let query = match query {
        Ok(q) => q,
        Err(msg) => {
            return page(
                StatusCode::BAD_REQUEST,
                "",
                Nav::Events,
                html! {
                    (heading(None))
                    section class="band results" {
                        div class="wrap-x" {
                            p class="error" role="alert" { "Check the filters: " (msg) }
                        }
                    }
                },
            );
        }
    };
    let (events, next_cursor) = match api::event_page(&state.pool, &query).await {
        Ok(r) => r,
        Err(e) => return internal_error(e),
    };
    let counts = match api::event_counts(&state.pool, &query).await {
        Ok(c) => c,
        Err(e) => return internal_error(e),
    };
    let more = next_cursor.map(|c| {
        let mut q = filters.page_query();
        q.push('&');
        q.push_str(
            &url::form_urlencoded::Serializer::new(String::new())
                .append_pair("cursor", &c)
                .finish(),
        );
        format!("/?{q}")
    });
    let order = order_text(query.order.sort());
    let corrected = query
        .filter
        .search
        .as_ref()
        .and_then(|s| s.corrected.clone());
    let relax = relaxations(&filters, today, &source_names);
    // With no results: how many upcoming events the corrected words find
    // without the other filters (the "Did you mean" link drops them).
    let suggestion = match (&corrected, events.is_empty()) {
        (Some(c), true) => match api::search_count(&state.pool, c, today).await {
            Ok(n) => n.map(|n| (c.clone(), n)),
            Err(e) => return internal_error(e),
        },
        _ => None,
    }
    .filter(|(_, n)| *n > 0);
    page(
        StatusCode::OK,
        "",
        Nav::Events,
        html! {
            (heading(Some(&counts)))
            section class="band results" {
                div class="wrap-x" {
                    (hidden_unknown(&counts))
                    @if query.fell_back_from == Some(Sort::Nearest) {
                        p class="results-status hint" role="status" {
                            "Closest to me needs a place to measure from: use Near me. "
                            "Showing events starting soonest."
                        }
                    }
                    @if events.is_empty() {
                        div class="empty" {
                            @if filters.q.is_empty() {
                                p { "No events match these filters." }
                            } @else {
                                p { "No events match “" (filters.q) "”" @if !relax.is_empty() { " with these filters" } "." }
                            }
                            @if let Some((c, n)) = &suggestion {
                                @let limit = *n >= listing::MAX_LIMIT as usize;
                                p class="did-you-mean" {
                                    "Did you mean "
                                    a href={ "/?" (url::form_urlencoded::Serializer::new(String::new()).append_pair("q", c).finish()) } { "“" (c) "”" }
                                    "? "
                                    span class="small" {
                                        "(" (n) @if limit { "+" } @if *n == 1 { " event" } @else { " events" } " without these filters)"
                                    }
                                }
                            }
                            @if !relax.is_empty() {
                                p class="small" { "Try removing a filter:" }
                                ul class="chips relax" {
                                    @for (label, href) in &relax {
                                        li { a class="pill" href=(href) aria-label={ "Remove filter: " (label) } { "× " (label) } }
                                    }
                                }
                            }
                            @if !filters.q.is_empty() {
                                p class="small" { a href=(link_with(&filters, |g| g.q.clear())) { "Clear the search" } }
                            }
                            @if !filters.near.is_empty() || !filters.here.is_empty() {
                                p class="small" { "Area filters only include events with a known location." }
                            }
                        }
                    } @else {
                        @if let Some(c) = &corrected {
                            p class="results-status did-you-mean" {
                                span { "Including results for “" strong { (c) } "”" }
                            }
                        }
                        p class="results-status" {
                            span {
                                strong { "Showing " (events.len()) @if events.len() == 1 { " event" } @else { " events" } }
                                @if more.is_some() { " // more below" }
                            }
                            span { (order) }
                        }
                        // Filled and shown by web.js when events here are hidden.
                        p class="hidden-bar" data-hidden-bar hidden {
                            span data-hidden-count role="status" {}
                            " · "
                            button type="button" class="link-button" data-hidden-toggle aria-pressed="false" { "Show" }
                        }
                        section class="cards" aria-label="Events" {
                            @for e in &events { (card(e, now, true)) }
                        }
                    }
                    @if let Some(href) = more {
                        p class="more" { a href=(href) rel="next" { "More events" } }
                    }
                }
            }
            @if filters.cursor.is_empty() { (principles()) }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    /// A Wednesday.
    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 9, 23).unwrap()
    }

    fn parse(raw: &str) -> Filters {
        Filters::parse(raw, today())
    }

    #[test]
    fn date_presets_are_london_ranges() {
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let weekend = |day: &str| {
            let p = date_presets(d(day));
            assert_eq!(p[2].0, "This weekend");
            (p[2].1.clone(), p[2].2.clone())
        };
        // Wednesday → the coming Saturday and Sunday; Saturday → today and
        // tomorrow; Sunday → today only.
        assert_eq!(
            weekend("2026-09-23"),
            ("2026-09-26".into(), "2026-09-27".into())
        );
        assert_eq!(
            weekend("2026-09-26"),
            ("2026-09-26".into(), "2026-09-27".into())
        );
        assert_eq!(
            weekend("2026-09-27"),
            ("2026-09-27".into(), "2026-09-27".into())
        );
        let p = date_presets(d("2026-09-23"));
        assert_eq!((p[0].1.as_str(), p[0].2.as_str()), ("2026-09-23", ""));
        assert_eq!(
            (p[3].1.as_str(), p[3].2.as_str()),
            ("2026-09-23", "2026-09-29")
        );
    }

    #[test]
    fn filters_default_from_and_map_areas() {
        let f = parse("category=&near=kings-cross&free=on&bogus=1");
        assert!(!f.from.is_empty());
        let q = f.api_query().unwrap();
        assert!(q.filter.free_only);
        // An area preset is a group of boroughs, not a radius (issue #79).
        assert_eq!(q.filter.boroughs, ["camden", "islington"]);
        assert!(q.near.is_none());
        // The home page's default: fullest listings first, day by day (#205).
        assert!(matches!(q.order, listing::EventOrder::Richest { .. }));
        assert!(f.page_query().contains("near=kings-cross"));
        // A single borough.
        let f = parse("near=tower-hamlets");
        assert_eq!(f.api_query().unwrap().filter.boroughs, ["tower-hamlets"]);
        let chips = relaxations(&f, today(), &[]);
        assert!(
            chips
                .iter()
                .any(|(l, h)| l == "Area: Tower Hamlets" && !h.contains("near="))
        );
        // Every preset names real boroughs.
        for a in &AREAS {
            assert!(!a.boroughs.is_empty());
            assert!(
                a.boroughs
                    .iter()
                    .all(|b| crate::borough::BOROUGH_KEYS.contains(b))
            );
        }
        assert!(parse("near=mars").api_query().is_err());
        assert!(parse("category=concert").api_query().is_err());
    }

    #[test]
    fn sources_are_validated_and_capped() {
        // Invalid keys are dropped rather than failing the page (security
        // audit SEC-002).
        let f = parse("source=Bad Key&source=<script>&source=ok-source");
        assert_eq!(f.sources, ["ok-source"]);

        let raw = (0..1000)
            .map(|i| format!("source=s{i}"))
            .collect::<Vec<_>>()
            .join("&");
        let f = parse(&raw);
        assert_eq!(f.sources.len(), listing::MAX_SOURCES);
        assert!(relaxations(&f, today(), &[]).len() <= listing::MAX_SOURCES + 1);
    }

    #[test]
    fn near_me_is_rounded_and_walks_20_minutes_by_default() {
        let f = parse("here=51.53214,-0.12449");
        assert_eq!((f.here.as_str(), f.walk.as_str()), ("51.532,-0.124", "20"));
        assert!(f.page_query().contains("here=51.532%2C-0.124&walk=20"));
        assert!(!f.page_query().contains("51.5321"));
        let q = f.api_query().unwrap();
        let near = q.near.unwrap();
        assert_eq!((near.lat, near.lng), (51.532, -0.124));
        assert_eq!(near.radius_km, listing::walk_radius_km(20));
        assert_eq!(effective_sort(&f), Sort::Nearest);
        let chips = relaxations(&f, today(), &[]);
        let (label, href) = chips.last().unwrap();
        assert_eq!(label, "Within 20 min walk");
        assert!(!href.contains("here=") && !href.contains("walk="), "{href}");

        let f = parse("here=51.5,-0.1&walk=10");
        assert_eq!(
            f.api_query().unwrap().near.unwrap().radius_km,
            listing::walk_radius_km(10)
        );
        // Only the presets; anything else is the default.
        assert_eq!(parse("here=51.5,-0.1&walk=45").walk, "20");
        // No position, no walk; a bad position is ignored.
        assert!(parse("walk=10").walk.is_empty());
        let f = parse("here=abc&walk=10");
        assert!(f.here.is_empty() && f.api_query().unwrap().near.is_none());
        assert!(parse("here=91,0").here.is_empty());
        assert_eq!(parse("here=51.5,-0.0001").here, "51.500,0.000");
        // An area preset wins (picking one in the form replaces Near me).
        let f = parse("here=51.5,-0.1&near=central");
        assert!(f.here.is_empty() && f.walk.is_empty());
        let q = f.api_query().unwrap();
        assert!(q.near.is_none());
        assert_eq!(q.filter.boroughs, AREAS[0].boroughs);
    }

    #[test]
    fn filters_keep_the_sort() {
        let f = parse("sort=ending&near=central");
        assert!(f.page_query().contains("sort=ending"));
        assert!(f.without_source("x").contains("sort=ending"));
        let q = f.api_query().unwrap();
        assert_eq!(q.order.sort(), Sort::Ending);
        assert!(!q.filter.boroughs.is_empty());
        // An area has no point to measure from; Near me does.
        assert_eq!(effective_sort(&parse("near=central")), Sort::Richest);
        assert_eq!(effective_sort(&parse("here=51.5,-0.1")), Sort::Nearest);
        assert_eq!(effective_sort(&parse("")), Sort::Richest);
        // Explicit sorts stay strict; a search or Near me keeps its default.
        let order = |raw: &str| parse(raw).api_query().unwrap().order.sort();
        assert_eq!(order("sort=soonest"), Sort::Soonest);
        assert_eq!(order(""), Sort::Richest);
        assert_eq!(order("q=print"), Sort::Relevance);
        assert_eq!(order("here=51.5,-0.1"), Sort::Nearest);
        assert!(parse("sort=popular").api_query().is_err());
    }

    #[test]
    fn filters_pass_when_and_price_max_through() {
        let f = parse("when=evening&price_max=10");
        let q = f.api_query().unwrap();
        assert_eq!(q.filter.when, Some(When::Evening));
        assert_eq!(q.filter.price_max, Some(Decimal::from(10)));
        let page = f.page_query();
        assert!(
            page.contains("when=evening") && page.contains("price_max=10"),
            "{page}"
        );
        assert!(f.without_source("x").contains("when=evening"));
        assert!(parse("when=night").api_query().is_err());
    }

    #[test]
    fn one_quick_pick_is_active_only_without_other_filters() {
        let counts = repo::QuickPickCounts {
            open_now: 1,
            tonight: 2,
            weekend: 3,
            free: 4,
            openings: 5,
            last_chance: 6,
            hands_on: 7,
            talks: 8,
            music: 0,
        };
        let active = |raw: &str| -> Vec<&str> {
            quick_picks(&parse(raw), today(), &counts)
                .into_iter()
                .filter(|p| p.active)
                .map(|p| p.label)
                .collect()
        };
        let picks = quick_picks(&parse(""), today(), &counts);
        let shown: Vec<(&str, i64)> = picks.iter().map(|p| (p.label, p.count)).collect();
        assert_eq!(
            shown,
            [
                ("Open now", 1),
                ("Tonight", 2),
                ("This weekend", 3),
                ("Free", 4),
                ("Openings this week", 5),
                ("Last chance", 6),
                ("Hands-on", 7),
                ("Talks", 8),
                ("Music", 0),
            ]
        );
        assert!(picks.iter().all(|p| !p.active && p.href != "/"));
        assert_eq!(picks[2].href, "/?from=2026-09-26&to=2026-09-27");

        assert_eq!(active("pick=tonight"), ["Tonight"]);
        assert_eq!(active("pick=last_chance&sort=ending"), ["Last chance"]);
        assert_eq!(active("from=2026-09-26&to=2026-09-27"), ["This weekend"]);
        assert_eq!(active("free=true"), ["Free"]);
        assert_eq!(active("category=talk"), ["Talks"]);
        assert_eq!(active("category=music"), ["Music"]);
        // A search keeps the pick; the active one links back to `/`.
        let picks = quick_picks(&parse("pick=tonight&q=print"), today(), &counts);
        assert!(picks.iter().any(|p| p.active && p.href == "/"));

        // Any filter no quick pick sets turns them all off...
        for other in [
            "when=evening",
            "price_max=10",
            "near=central",
            "here=51.5,-0.1",
            "source=barbican",
            "medium=painting",
            "format=workshop",
            "good_for=families",
            "venue_type=gallery",
            "music=jazz",
            "membership=art_pass",
        ] {
            assert!(
                active(&format!("pick=tonight&{other}")).is_empty(),
                "{other}"
            );
            assert!(active(&format!("free=true&{other}")).is_empty(), "{other}");
        }
        // ...and so does a different date range or a second pick's filter.
        assert!(active("free=true&from=2026-09-24").is_empty());
        assert!(active("free=true&category=talk").is_empty());
        assert!(active("category=talk&to=2026-09-30").is_empty());
        assert!(active("from=2026-09-26&to=2026-09-27&free=true").is_empty());
        assert_eq!(
            active("pick=tonight&from=2026-09-26&to=2026-09-27"),
            ["Tonight"]
        );
    }
}
