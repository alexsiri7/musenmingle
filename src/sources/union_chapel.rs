//! Union Chapel (Compton Terrace, Islington, N1) — the arty end of a
//! working chapel's mixed programme, from the Nuxt payload of the site's
//! "What's On" page and event pages (issues #221, #590).
//!
//! * robots.txt (checked 2026-12-24, saved as a fixture) is Cloudflare's
//!   managed block: `User-agent: *` gets `Allow: /` (with a content signal
//!   `ai-train=no`, which ingest doesn't touch); only AI-training crawlers
//!   are disallowed.
//! * No `Event` JSON-LD on the listing or the event pages, but both embed
//!   their data (`ibraaz::nuxt_payload`). `/venue/whats-on` carries every
//!   upcoming event (106 on 2026-12-24, in date order) with its slug, name
//!   and `start_date`; its HTML has cards for the first 36 only, the rest
//!   being paged in by script. An event's page is `/venue/whats-on/<slug>`.
//! * No images: they are all on `unionchapel.pazaz.studio`, whose robots.txt
//!   disallows everything (checked 2026-12-24).
//! * Scope (issue #209, option (b)): the programme is mostly mainstream
//!   gigs, comedy, podcasts, films and building tours, and neither the
//!   listing nor the pages carry usable genre labels (`performance_type` is
//!   empty). So only titles naming an arty music genre
//!   (`crate::music`'s keywords: "An Organ Recital with …", "… Requiem",
//!   "… Choir", "… Orchestra") or one of the chapel's own music series
//!   ([`OWN_SERIES`]: Daylight Music, the Sunday jazz jam) are music, and
//!   titles naming a talk (`map_category`) are talks; the rest, sing-alongs
//!   and cancelled events are skipped. `qa_scope` tells the scraper check.
//! * Each in-scope event's page (at most [`MAX_DETAILS`] a run) gives the
//!   time and description; without it (failed or over the cap, reported)
//!   the event is left out, since the listing has no time. Its `when` lines
//!   are free text in London wall clock: "Doors 6.30pm", "Starts 7pm",
//!   "Show Starts: 7.45pm", "Onstage 8pm", "Doors & Bar 18:00", "Ends
//!   20:30", "Curfew 10.30pm", "2pm - 4:30pm" or a time on the date line
//!   ("Sunday 8th November 2026. 10:50am."). The start is the start line's
//!   time, else the doors', else an unlabelled range's or the date line's
//!   ([`event_times`]); the end is "Ends" or the range's end, not the
//!   curfew. A page with no time at all is all day. Pages have no price
//!   field (prices are on the ticket sites, which are never fetched); a door
//!   price in the text ("available on the door (£15)") is not read. The
//!   description is the paragraphs of `content` up to the venue's
//!   boilerplate (Margins Cafe dinners, "More Information:"); a cafe note
//!   above the text is passed over. An event whose content is headed
//!   "CANCELLED", or whose `strapline` says so (where the site now puts
//!   "SOLD-OUT" and "RESCHEDULED"), is skipped.

use async_trait::async_trait;
use chrono::{NaiveDate, NaiveTime, Utc};
use scraper::{ElementRef, Html, Selector};
use serde_json::{Value, json};
use url::Url;

use super::ibraaz::nuxt_payload;
use super::{Source, SourceError};
use crate::fetch::FetchContext;
use crate::model::{Category, NewEvent, Price, RawEvent};
use crate::normalise::{
    clean_description, clean_text, dedupe_key, london_date, london_to_utc, map_category,
    padded_words,
};

pub const KEY: &str = "union-chapel";
pub const LISTING_PATH: &str = "/venue/whats-on";
/// At most this many event pages a run (6 in scope on 2026-12-24).
pub const MAX_DETAILS: usize = 30;
const VENUE_NAME: &str = "Union Chapel";
/// The venues this site speaks for (`sources::own_venues`).
pub const OWN_VENUES: &[&str] = &[VENUE_NAME];
const VENUE_ADDRESS: &str = "Compton Terrace, London N1 2UN";
/// The chapel's own music series whose titles don't name a genre, as
/// [`padded_words`] phrases, with their music subtag.
const OWN_SERIES: &[(&str, &str)] = &[("daylight music", "contemporary"), ("sunday jam", "jazz")];
/// Title words or phrases (as [`padded_words`]) of an event that is out of
/// scope even when it names a genre.
const SKIP_TITLE: &[&str] = &[
    "sing along",
    "sing a long",
    "singalong",
    "cancelled",
    "postponed",
];

pub struct UnionChapel {
    base_url: Url,
    max_details: usize,
}

impl UnionChapel {
    pub fn new(base_url: Url) -> Self {
        Self {
            base_url,
            max_details: MAX_DETAILS,
        }
    }

    /// Override the per-run cap on event pages (tests).
    pub fn with_max_details(mut self, n: usize) -> Self {
        self.max_details = n;
        self
    }
}

fn selector(s: &str) -> Selector {
    Selector::parse(s).expect("valid selector")
}

fn text_of(e: ElementRef<'_>) -> String {
    clean_text(&e.text().collect::<Vec<_>>().join(" "))
}

/// The category and music subtags of an event titled `title`; `None` when
/// it is out of scope.
pub fn scope(title: &str) -> Option<(Category, Vec<String>)> {
    let words = padded_words(title);
    let has = |phrase: &str| words.contains(&format!(" {phrase} "));
    if SKIP_TITLE.iter().any(|p| has(p)) {
        return None;
    }
    let mut tags: Vec<String> = crate::music::tags_for("music", &[], title)
        .into_iter()
        .map(str::to_string)
        .collect();
    for (series, tag) in OWN_SERIES {
        if has(series) && !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_string());
        }
    }
    if !tags.is_empty() {
        return Some((Category::Music, tags));
    }
    (map_category(&[title]) == Some(Category::Talk)).then(|| (Category::Talk, Vec::new()))
}

/// The events in a decoded payload: every object with a slug, a name and a
/// `start_date`, wherever it is (the page's data is keyed by build hashes).
fn payload_events(value: &Value) -> Vec<&Value> {
    match value {
        Value::Object(map)
            if ["slug", "name", "start_date"]
                .iter()
                .all(|k| map.contains_key(*k)) =>
        {
            vec![value]
        }
        Value::Object(map) => map.values().flat_map(payload_events).collect(),
        Value::Array(items) => items.iter().flat_map(payload_events).collect(),
        _ => Vec::new(),
    }
}

/// The events of the What's On page fetched from `page_url`, in page order.
/// A page without any is an error: the venue always has a programme, so its
/// markup must have changed.
pub fn parse_listing(html: &str, page_url: &Url) -> Result<Vec<Value>, String> {
    let payload = nuxt_payload(html)?;
    let cards: Vec<Value> = payload_events(&payload)
        .into_iter()
        .filter_map(|e| {
            let slug = e["slug"].as_str()?;
            let url = page_url.join(&format!("{LISTING_PATH}/{slug}")).ok()?;
            Some(json!({
                "slug": slug,
                "url": url.as_str(),
                "title": e["name"].as_str().map(clean_text),
                "date": e["start_date"],
            }))
        })
        .collect();
    if cards.is_empty() {
        return Err("no events in the Nuxt payload".into());
    }
    Ok(cards)
}

/// A card's day (`start_date`: "2027-01-10").
fn card_date(card: &Value) -> Option<NaiveDate> {
    card["date"].as_str()?.parse().ok()
}

/// Whether a card is worth its event page: in scope and not over before
/// `listed_on`. A card whose date can't be read is, so that `normalise`
/// reports it.
pub fn wanted(card: &Value, listed_on: NaiveDate) -> bool {
    card["title"].as_str().and_then(scope).is_some()
        && card_date(card).is_none_or(|d| d >= listed_on)
}

/// The non-empty lines of a `when` text: its paragraphs, some of which
/// hold several lines split by `<br>`.
fn when_lines(html: &str) -> Vec<String> {
    Html::parse_fragment(&html.replace("<br", "</p><p"))
        .select(&selector("p"))
        .map(text_of)
        .filter(|line| !line.is_empty())
        .collect()
}

/// The paragraphs of an event's `content` that describe it.
fn description(content: &Html) -> Option<String> {
    let mut paragraphs: Vec<String> = Vec::new();
    for e in content.select(&selector("h1, h2, h3, h4, h5, h6, p")) {
        let text = text_of(e);
        let lower = text.to_lowercase();
        if lower.starts_with("more information") {
            break;
        }
        // Notes about the cafe can sit above the text too; below it, they
        // start the boilerplate.
        if lower.contains("margins") || lower.contains("dinner") {
            if paragraphs.is_empty() {
                continue;
            }
            break;
        }
        if e.value().name() == "p" && !text.is_empty() {
            paragraphs.push(e.html());
        }
    }
    (!paragraphs.is_empty()).then(|| paragraphs.join("\n"))
}

/// What the page of event `slug` adds to its card: the `when` lines, the
/// description and whether it is cancelled.
pub fn parse_detail(html: &str, slug: &str) -> Result<Value, String> {
    let payload = nuxt_payload(html)?;
    let event = payload_events(&payload)
        .into_iter()
        .find(|e| e["slug"] == slug && e.get("when").is_some())
        .ok_or("no such event in its page's Nuxt payload")?;
    let text = |key: &str| event[key].as_str().unwrap_or_default();
    let content = Html::parse_fragment(text("content"));
    let cancelled = content
        .select(&selector("h1, h2, h3, h4, h5, h6"))
        .map(text_of)
        .chain([text("strapline").to_string()])
        .any(|t| padded_words(&t).contains(" cancelled "));
    Ok(json!({
        "when": when_lines(text("when")),
        "description": description(&content),
        "cancelled": cancelled,
    }))
}

/// The stored payload for a card; `listed_on` is the London date of the
/// fetch; `detail` is [`parse_detail`]'s output.
pub fn raw_event(card: &Value, listed_on: NaiveDate, detail: Value) -> RawEvent {
    RawEvent {
        source_event_id: card["slug"].as_str().unwrap_or_default().to_string(),
        source_url: card["url"].as_str().map(str::to_string),
        payload: json!({
            "card": card,
            "detail": detail,
            "listed_on": listed_on.to_string(),
        }),
    }
}

/// One clock time: "7pm", "6.30pm", "12:00pm", "6.30PM", "10:50am." or
/// 24-hour "18:30".
fn parse_clock(token: &str) -> Option<NaiveTime> {
    let t = token
        .trim_matches(|c: char| matches!(c, '.' | ',' | ':' | '(' | ')'))
        .to_lowercase();
    let (num, pm) = match (t.strip_suffix("pm"), t.strip_suffix("am")) {
        (Some(n), _) => (n, Some(true)),
        (_, Some(n)) => (n, Some(false)),
        _ => (t.as_str(), None),
    };
    let (h, m): (u32, u32) = match num.split_once(['.', ':']) {
        Some((h, m)) if m.len() == 2 => (h.parse().ok()?, m.parse().ok()?),
        Some(_) => return None,
        // A bare number is a time only with am/pm.
        None if pm.is_some() => (num.parse().ok()?, 0),
        None => return None,
    };
    let h = match pm {
        Some(_) if !(1..=12).contains(&h) => return None,
        Some(true) if h == 12 => 12,
        Some(true) => h + 12,
        Some(false) if h == 12 => 0,
        _ => h,
    };
    NaiveTime::from_hms_opt(h, m, 0)
}

/// A WHEN line's label (the lowercase words before its first time) and
/// its times.
fn when_line(line: &str) -> (String, Vec<NaiveTime>) {
    let mut label = Vec::new();
    let mut times = Vec::new();
    for token in line.split(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—')) {
        match parse_clock(token) {
            Some(t) => times.push(t),
            None if times.is_empty() && !token.is_empty() => label.push(token.to_lowercase()),
            None => {}
        }
    }
    (label.join(" "), times)
}

/// The start and end of an event from its page's WHEN lines (the first is
/// the date line); `None` when they give no time.
pub fn event_times(when: &[String]) -> Option<(NaiveTime, Option<NaiveTime>)> {
    let (mut start, mut doors, mut end, mut plain) = (None, None, None, None);
    for (n, line) in when.iter().enumerate() {
        let (label, times) = when_line(line);
        let Some(&first) = times.first() else {
            continue;
        };
        if label.contains("start") || label.contains("onstage") {
            start = start.or(Some(first));
        } else if label.starts_with("doors") || label.starts_with("dorrs") {
            doors = doors.or(Some(first));
        } else if label.starts_with("ends") {
            end = end.or(Some(first));
        } else if label.is_empty() || n == 0 {
            plain = plain.or(Some((first, times.get(1).copied())));
        }
    }
    let start = start.or(doors).or(plain.map(|(s, _)| s))?;
    let end = end.or(plain.and_then(|(_, e)| e)).filter(|e| *e > start);
    Some((start, end))
}

/// Normalise a Union Chapel [`RawEvent`] payload.
pub fn normalise_payload(payload: &Value) -> Result<Option<NewEvent>, SourceError> {
    let card = &payload["card"];
    let detail = &payload["detail"];
    let text = |key: &str| card[key].as_str().filter(|s| !s.is_empty());
    let title = text("title").ok_or_else(|| SourceError::Parse("card without a title".into()))?;
    let Some((category, tags)) = scope(title) else {
        return Ok(None);
    };
    let date = card_date(card)
        .ok_or_else(|| SourceError::Parse(format!("{title:?}: date {}", card["date"])))?;
    let listed_on = payload["listed_on"]
        .as_str()
        .and_then(|d| d.parse::<NaiveDate>().ok())
        .ok_or_else(|| SourceError::Parse("payload without listed_on".into()))?;
    if date < listed_on {
        return Ok(None);
    }
    if !detail.is_object() {
        return Err(SourceError::Parse(format!("{title:?}: no event page")));
    }
    if detail["cancelled"].as_bool() == Some(true) {
        return Ok(None);
    }
    let when: Vec<String> = detail["when"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|l| l.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let (starts_at, ends_at, all_day) = match event_times(&when) {
        Some((start, end)) => (
            london_to_utc(date.and_time(start)),
            end.map(|e| london_to_utc(date.and_time(e))),
            false,
        ),
        None => (london_to_utc(date.and_time(NaiveTime::MIN)), None, true),
    };
    Ok(Some(NewEvent {
        sessions: Vec::new(),
        dedupe_key: dedupe_key(title, starts_at, Some(VENUE_NAME)),
        description: clean_description(detail["description"].as_str()),
        title: title.to_string(),
        venue_name: Some(VENUE_NAME.to_string()),
        address: Some(VENUE_ADDRESS.to_string()),
        lat: None,
        lng: None,
        starts_at,
        ends_at,
        all_day,
        price: Price::default(),
        url: text("url").map(str::to_string),
        image_url: None,
        category,
        tags,
    }))
}

#[async_trait]
impl Source for UnionChapel {
    fn key(&self) -> &str {
        KEY
    }

    async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawEvent>, SourceError> {
        let listed_on = london_date(Utc::now());
        let listing_url = self
            .base_url
            .join(LISTING_PATH)
            .map_err(|e| SourceError::Config(e.to_string()))?;
        let listing = ctx.get_text(&listing_url).await?;
        let cards = parse_listing(&listing, &listing_url)
            .map_err(|e| SourceError::Parse(format!("{LISTING_PATH}: {e}")))?;
        let mut out = Vec::new();
        for (n, card) in cards.iter().filter(|c| wanted(c, listed_on)).enumerate() {
            let slug = card["slug"].as_str().unwrap_or_default();
            if n >= self.max_details {
                ctx.report_error(format!(
                    "{slug}: over the {} event-page cap",
                    self.max_details
                ));
                continue;
            }
            let Some(Ok(url)) = card["url"].as_str().map(Url::parse) else {
                continue;
            };
            match ctx.get_text(&url).await {
                Ok(html) => match parse_detail(&html, slug) {
                    Ok(detail) => out.push(raw_event(card, listed_on, detail)),
                    Err(e) => ctx.report_error(format!("{slug}: {e}")),
                },
                Err(e) => ctx.report_error(format!("{slug}: {e}")),
            }
        }
        Ok(out)
    }

    fn normalise(&self, raw: &RawEvent) -> Result<Option<NewEvent>, SourceError> {
        normalise_payload(&raw.payload)
    }

    fn qa_scope(&self) -> Option<&'static str> {
        Some(
            "Only the arty end of the programme: events whose titles name a classical, \
             jazz or other art-music genre (organ recitals, choirs, orchestras, a \
             Requiem), the chapel's own Daylight Music and Sunday jazz jam, and talks \
             whose titles say so (a talk, lecture, conversation or discussion). \
             Mainstream gigs, comedy, podcasts, films, building tours, sing-alongs, \
             \"An Evening with ...\" shows whose titles name no talk, and cancelled \
             events are left out on purpose; the pages have no price field, and a \
             door price mentioned in the text is not read.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An author evening titled "An Evening with ..." and naming no talk was
    /// reported as missed (#461); the scope note says only titles naming a
    /// talk count.
    #[test]
    fn the_qa_scope_says_talks_are_named_in_titles() {
        let scope = UnionChapel::new(Url::parse("https://x.test/").unwrap())
            .qa_scope()
            .unwrap();
        for words in ["talks whose titles say so", "An Evening with"] {
            assert!(scope.contains(words), "{words}");
        }
    }

    fn t(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }

    fn lines(ls: &[&str]) -> Vec<String> {
        ls.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn clocks() {
        assert_eq!(parse_clock("7pm"), Some(t(19, 0)));
        assert_eq!(parse_clock("6.30PM"), Some(t(18, 30)));
        assert_eq!(parse_clock("12:00pm"), Some(t(12, 0)));
        assert_eq!(parse_clock("10:50am."), Some(t(10, 50)));
        assert_eq!(parse_clock("18:30"), Some(t(18, 30)));
        assert_eq!(parse_clock("2026."), None);
        assert_eq!(parse_clock("8th"), None);
        assert_eq!(parse_clock("16+"), None);
        assert_eq!(parse_clock("13pm"), None);
    }

    #[test]
    fn the_start_line_wins_then_doors_then_a_range_or_the_date_line() {
        assert_eq!(
            event_times(&lines(&[
                "Wednesday 14th April 2027",
                "Doors 6.30pm",
                "Starts 7pm",
                "(approx runtime one hour)",
                "Curfew 10.30pm",
            ])),
            Some((t(19, 0), None))
        );
        assert_eq!(
            event_times(&lines(&[
                "Saturday 5th December 2026",
                "Doors: 6.30pm",
                "Show Starts: 7.45pm",
                "Curfew: 10:30pm",
            ])),
            Some((t(19, 45), None))
        );
        assert_eq!(
            event_times(&lines(&[
                "Monday 30th November 2026",
                "Doors 6.30pm",
                "Onstage 8pm"
            ])),
            Some((t(20, 0), None))
        );
        assert_eq!(
            event_times(&lines(&[
                "Monday 21st December 2026",
                "VIP Check-in: 5.45pm - 6pm",
                "Doors 7pm",
                "Curfew 10.30pm",
            ])),
            Some((t(19, 0), None))
        );
        assert_eq!(
            event_times(&lines(&[
                "Sunday 20th December 2026",
                "Doors & Bar 18:00",
                "Starts 19:00",
                "Ends 20:30",
            ])),
            Some((t(19, 0), Some(t(20, 30))))
        );
        assert_eq!(
            event_times(&lines(&["Sunday 8th November 2026", "2pm - 4:30pm"])),
            Some((t(14, 0), Some(t(16, 30))))
        );
        assert_eq!(
            event_times(&lines(&[
                "Sunday 8th November 2026. 10:50am.",
                "All are welcome"
            ])),
            Some((t(10, 50), None))
        );
        assert_eq!(
            event_times(&lines(&["Sunday 8th November 2026", "Dorrs 7pm"])),
            Some((t(19, 0), None))
        );
        assert_eq!(event_times(&lines(&["Sunday 8th November 2026"])), None);
    }

    #[test]
    fn scope_from_the_title() {
        let music = |title: &str| scope(title).map(|(c, tags)| (c, tags.join(",")));
        assert_eq!(
            music("An Organ Recital with Katy Silverman"),
            Some((Category::Music, "classical".into()))
        );
        assert_eq!(music("Sunday Jam"), Some((Category::Music, "jazz".into())));
        assert_eq!(
            music("Daylight Music 412: Anna Meredith"),
            Some((Category::Music, "contemporary".into()))
        );
        assert_eq!(
            music("Poets in conversation"),
            Some((Category::Talk, String::new()))
        );
        for title in [
            "Jake Bugg 27 FEB",
            "Live At The Chapel with Tim Key",
            "Union Chapel Guided Tour | April 2027",
            "Banff Mountain Film Festival World Tour - Red Film Programme - 11 March 27",
            "Choir!Choir!Choir!: An EPIC QUEEN Sing-Along",
            "Organ Recital (CANCELLED)",
        ] {
            assert_eq!(scope(title), None, "{title}");
        }
    }

    #[test]
    fn when_lines_split_paragraphs_and_line_breaks() {
        assert_eq!(
            when_lines("<p>Doors open 5:30pm<br>Show starts 6pm</p><p>&nbsp;</p>"),
            lines(&["Doors open 5:30pm", "Show starts 6pm"])
        );
        assert_eq!(
            when_lines("<p>Doors <strong>7pm</strong><br />\r\nEnds 9pm</p>"),
            lines(&["Doors 7pm", "Ends 9pm"])
        );
    }

    /// An event page whose payload holds `event`.
    fn event_page(event: &[(&str, &str)]) -> String {
        let mut values = vec![json!({})];
        for (key, value) in event {
            values[0][key] = json!(values.len());
            values.push(json!(value));
        }
        format!(
            r#"<script type="application/json" id="__NUXT_DATA__">{}</script>"#,
            Value::Array(values)
        )
    }

    #[test]
    fn a_cancelled_heading_or_strapline_cancels_the_event() {
        let cancelled = |strapline: &str, content: &str| {
            let page = event_page(&[
                ("slug", "x"),
                ("name", "Organ recital"),
                ("start_date", "2027-01-10"),
                ("when", "<p>Doors 7pm</p>"),
                ("strapline", strapline),
                ("content", content),
            ]);
            parse_detail(&page, "x").unwrap()["cancelled"] == true
        };
        assert!(cancelled("CANCELLED: SJM Concerts Presents", ""));
        assert!(cancelled("SJM Concerts Presents", "<h1>CANCELLED</h1>"));
        assert!(!cancelled(
            "RESCHEDULED: SJM Concerts Presents",
            "<p>Tickets can't be cancelled.</p>"
        ));
    }

    /// Without the field, every event would silently become all-day.
    #[test]
    fn an_event_page_without_its_when_field_is_an_error() {
        let page = event_page(&[
            ("slug", "x"),
            ("name", "Organ recital"),
            ("start_date", "2027-01-10"),
        ]);
        assert!(parse_detail(&page, "x").is_err());
    }

    #[test]
    fn past_cards_are_not_wanted_but_unreadable_dates_are() {
        let card = |date: &str| json!({"title": "Organ recital", "date": date});
        let today = NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        assert!(!wanted(&card("2026-11-07"), today));
        assert!(wanted(&card("2026-11-08"), today));
        assert!(wanted(&card("TBC"), today));
        assert!(!wanted(
            &json!({"title": "Jake Bugg", "date": "2026-11-08"}),
            today
        ));
    }

    fn payload(date: &str, title: &str, detail: Value) -> Value {
        json!({
            "card": {
                "slug": "x",
                "url": "https://unionchapel.org.uk/venue/whats-on/x",
                "title": title,
                "date": date,
            },
            "detail": detail,
            "listed_on": "2026-11-08",
        })
    }

    #[test]
    fn a_page_without_a_time_is_all_day() {
        let detail = json!({"when": ["Wednesday 9th December 2026"], "cancelled": false});
        let ev = normalise_payload(&payload("2026-12-09", "Organ recital", detail))
            .unwrap()
            .unwrap();
        assert!(ev.all_day);
        assert_eq!(ev.starts_at.to_rfc3339(), "2026-12-09T00:00:00+00:00");
        assert_eq!(ev.ends_at, None);
    }

    #[test]
    fn past_and_cancelled_events_are_skipped_and_a_missing_page_is_an_error() {
        let detail = json!({"when": ["Doors 7pm"], "cancelled": false});
        assert!(
            normalise_payload(&payload("2026-11-07", "Organ recital", detail.clone()))
                .unwrap()
                .is_none()
        );
        let cancelled = json!({"when": ["Doors 7pm"], "cancelled": true});
        assert!(
            normalise_payload(&payload("2026-11-09", "Orchestra", cancelled))
                .unwrap()
                .is_none()
        );
        let err = normalise_payload(&payload("2026-11-09", "Orchestra", Value::Null))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no event page"), "{err}");
    }

    #[test]
    fn an_unreadable_card_date_is_an_error() {
        let detail = json!({"when": ["Doors 7pm"], "cancelled": false});
        let err = normalise_payload(&payload("TBC", "Organ recital", detail))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("Organ recital") && err.contains("TBC"),
            "{err}"
        );
    }
}
