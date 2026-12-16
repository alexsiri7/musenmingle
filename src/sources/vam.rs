//! V&A (South Kensington, V&A East Museum, V&A East Storehouse, Young V&A) —
//! scraper over the schema.org microdata on the `/whatson` listing.
//!
//! * robots.txt (checked 2026-09-27, saved as a fixture): `User-agent: *`,
//!   `Crawl-delay: 2`; `/whatson` is allowed, but pagination (`/*page=`,
//!   `/*p=`) and search (`/*q=*`) are disallowed, so the source reads only
//!   the first listing page (~85 items), without a query string. The grid
//!   cards have every field needed, so they need no detail pages.
//! * Every card is an `article[itemprop=event]` with `name`, `startDate`,
//!   `endDate`, `description`, `image` and an `Offer` (`price` is `5.0`,
//!   `0`, `£6.00` or `£1,600.00`). The microdata `location` is always
//!   "Victoria and Albert Museum, South Kensington", even for online and V&A
//!   East events, so the venue comes from the card's visible pin label
//!   instead; only the four London sites are kept (online, "No venue", V&A
//!   Dundee, Wedgwood → skipped).
//! * Times: exhibitions (`/exhibitions/`, `/season/`, `/festival/`) have
//!   date-only `startDate`/`endDate`: all day, both ends London midnight.
//!   `/event/` items have `2026-10-01 14:00:00 +0100`, but the site renders
//!   London wall-clock time as if it were UTC: in summer the stamp is one
//!   hour late. Verified 2026-09-27 against the event pages: the lunchtime
//!   lecture of 1 October (`14:00:00 +0100`) says "13.00 – 14.00", and Sandy
//!   Powell's talk on 28 September (`20:00:00 +0100` – `21:45:00 +0100`)
//!   says "Talk 19:00 - 20:00 … closing 20:45". Winter stamps are right
//!   (`14:00:00 +0000` for the 14:00 library talks). [`parse_vam_time`] reads
//!   the stamp's UTC instant as London wall-clock time, which fixes both.
//!   For exhibitions, an explicit range in the card's visible calendar line
//!   ("Saturday, 18 April 2026 - Sunday, 18 October 2026") wins over the
//!   microdata, which sometimes gives a later start (checked 2026-09-29,
//!   #261; see [`visible_range`]).
//! * Displays on `/event/` pages carry opening hours as times over months;
//!   like other exhibitions they are all day over their London dates.
//! * Categories from the card's type label: display/exhibition/season →
//!   exhibition; festival/special event → community; talks and one-day
//!   courses → talk; workshop → workshop. Skipped (`Ok(None)`): tours, film
//!   screenings, year courses, drop-in play, online/livestream/recording/
//!   on-demand items, members-only, schools and educators' events, recurring
//!   series ("Every Monday …"), open-ended displays ("Now open" without a
//!   closing date) and timed non-exhibition items spanning several days
//!   (session series whose start and end are months apart; the card shows
//!   only the envelope, e.g. "On now until …", and the dates of the
//!   sessions, such as upperground's Thursdays with a gap on 29 October
//!   2026, are in prose only); `qa_scope` tells the scraper check.
//! * The flagship exhibitions are not grid cards: they appear only in the
//!   page's "Current" and "Upcoming" exhibition carousels
//!   (`a.exhibiton-carousel-card`, the site's spelling), whose cards say
//!   only "Closes …" or "Opens …" (scraper check of 2026-11-04, #397). Some
//!   events, too, appear only in the "Featured" carousel
//!   (`a.featured-events-carousel-card`, same card markup), such as the talk
//!   "Songs My Father Taught Me" (scraper check of 2026-12-13, #485). So
//!   each carousel card's own page (`/exhibitions/<slug>`, `/event/<id>/…`,
//!   allowed by robots.txt) is fetched for its JSON-LD event: for
//!   exhibitions an `ExhibitionEvent` with date-only `startDate`/`endDate`,
//!   for events an `Event` with the grid's time stamps
//!   (`2027-01-09 13:30:00 +0000`), and the `Offer` (`price` a number such
//!   as `28.0` or a string such as `"20.0"`; no offer while tickets are
//!   "available soon"; on presale an empty `"price": ,`, invalid JSON that
//!   `fill_empty_price` reads as no price, #443). Title, type, date line,
//!   venue and image come from the card, so the payload has the grid's
//!   shape and goes through the same rules. A carousel card that is also a
//!   grid card is left to the grid; at most [`MAX_CAROUSEL_PAGES`] pages are
//!   fetched, and a page that fails or has no JSON-LD event is a reported
//!   error, not a failed run.
//! * Content policy (seed): facts + link only; see the migration.

use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use rust_decimal::Decimal;
use scraper::{ElementRef, Html, Selector};
use serde_json::{Value, json};
use url::Url;

use super::{Source, SourceError, jsonld};
use crate::fetch::FetchContext;
use crate::model::{Category, NewEvent, Price, RawEvent};
use crate::normalise::{
    clean_description, clean_text, dedupe_key, london_date, london_to_utc, price_from_amounts,
};

pub const KEY: &str = "vam";
const LISTING_PATH: &str = "/whatson";
const SITE: &str = "https://www.vam.ac.uk";
/// Upper bound on carousel pages fetched per run (the exhibition carousels
/// hold ~9 cards, the featured one 5, mostly grid cards too).
pub const MAX_CAROUSEL_PAGES: usize = 20;
/// A card's visible date line and venue label, on grid and carousel cards.
const DATE_LINE: &str = ".b-icon-list__icon--calendar .b-icon-list__item-text";
const PIN_LABEL: &str = ".b-icon-list__icon--pin .b-icon-list__item-text";

/// The London sites, by the card's pin label: (label, address, lat, lng).
/// Addresses from the site footer (2026-09-27); coordinates approximate.
const VENUES: &[(&str, &str, f64, f64)] = &[
    (
        "V&A South Kensington",
        "Cromwell Road, London SW7 2RL",
        51.4966,
        -0.1722,
    ),
    (
        "V&A East Museum",
        "East Bank, 107 Carpenters Rd, Queen Elizabeth Olympic Park, Stratford, London E20 2AR",
        51.5396,
        -0.0107,
    ),
    (
        "V&A East Storehouse",
        "2 Parkes Street, London E20 3AX",
        51.5460,
        -0.0225,
    ),
    (
        "Young V&A",
        "Cambridge Heath Rd, Bethnal Green, London E2 9PA",
        51.5291,
        -0.0553,
    ),
];
/// The venues this site speaks for (`sources::own_venues`).
pub const OWN_VENUES: &[&str] = &[VENUES[0].0, VENUES[1].0, VENUES[2].0, VENUES[3].0];

/// Type labels skipped outright.
const SKIP_TYPES: &[&str] = &["tour", "film", "online", "year course", "drop-in"];
/// Title/type words marking online, members-only or closed-audience items.
const SKIP_WORDS: &[&str] = &[
    "livestream",
    "recording",
    "on-demand",
    "online",
    "members'",
    "schools",
    "educators",
];

pub struct Vam {
    base_url: Url,
}

impl Vam {
    pub fn new(base_url: Url) -> Self {
        Self { base_url }
    }
}

fn selector(s: &str) -> Selector {
    Selector::parse(s).expect("valid selector")
}

fn element_text(e: ElementRef<'_>) -> String {
    clean_text(&e.text().collect::<Vec<_>>().join(" "))
}

/// `content` of the first `meta[itemprop=<prop>]` directly describing `card`
/// (not the nested `Place`).
fn card_meta(card: ElementRef<'_>, prop: &str) -> Option<String> {
    card.children()
        .filter_map(ElementRef::wrap)
        .find(|e| e.value().name() == "meta" && e.value().attr("itemprop") == Some(prop))
        .and_then(|e| e.value().attr("content"))
        .map(str::to_string)
}

/// Parse the `/whatson` listing into one [`RawEvent`] per card, in document
/// order. Cards without a link or name are dropped.
pub fn parse_listing(html: &str) -> Vec<RawEvent> {
    let doc = Html::parse_document(html);
    let base = Url::parse(SITE).expect("valid url");
    let link_sel = selector("a.b-event-teaser__link[href]");
    let type_sel = selector(".b-event-teaser__type");
    let date_sel = selector(DATE_LINE);
    let pin_sel = selector(PIN_LABEL);
    let offer_sel = selector("[itemprop=offers]");
    let price_sel = selector("[itemprop=price]");
    let currency_sel = selector("meta[itemprop=priceCurrency]");
    let image_sel = selector("img[itemprop=image]");
    let mut out = Vec::new();
    for card in doc.select(&selector("article[itemprop=event]")) {
        let Some(url) = card
            .select(&link_sel)
            .next()
            .and_then(|a| a.value().attr("href"))
            .and_then(|h| base.join(h).ok())
        else {
            continue;
        };
        let Some(title) = card_meta(card, "name")
            .map(|t| clean_text(&t))
            .filter(|t| !t.is_empty())
        else {
            continue;
        };
        let text = |sel: &Selector| card.select(sel).next().map(element_text);
        let offer = card.select(&offer_sel).next();
        let price = offer
            .and_then(|o| o.select(&price_sel).next())
            .and_then(|p| p.value().attr("content"))
            .map(str::to_string);
        let currency = offer
            .and_then(|o| o.select(&currency_sel).next())
            .and_then(|c| c.value().attr("content"))
            .map(str::to_string);
        let image_url = card
            .select(&image_sel)
            .next()
            .and_then(|i| i.value().attr("src"))
            .and_then(|s| base.join(s).ok())
            .map(String::from);
        let path = url.path().to_string();
        out.push(RawEvent {
            source_event_id: path.trim_matches('/').to_string(),
            source_url: Some(url.to_string()),
            payload: json!({
                "url": url.to_string(),
                "title": title,
                "type": text(&type_sel),
                "date_text": text(&date_sel),
                "venue": text(&pin_sel),
                "start": card_meta(card, "startDate"),
                "end": card_meta(card, "endDate"),
                "description": card_meta(card, "description"),
                "price": price,
                "currency": currency,
                "image_url": image_url,
            }),
        });
    }
    out
}

/// Parse the exhibition and featured carousels of the `/whatson` listing
/// into one [`RawEvent`] per card, in document order, without the dates and
/// price only its page has (see [`with_event_page`]).
pub fn parse_carousels(html: &str) -> Vec<RawEvent> {
    let doc = Html::parse_document(html);
    let base = Url::parse(SITE).expect("valid url");
    let title_sel = selector("h3.b-card__heading");
    let type_sel = selector(".exhibiton-carousel-card__event-type-label");
    let date_sel = selector(DATE_LINE);
    let pin_sel = selector(PIN_LABEL);
    let image_sel = selector("img.b-card__image");
    let mut out: Vec<RawEvent> = Vec::new();
    for card in doc.select(&selector(
        "a.exhibiton-carousel-card[href], a.featured-events-carousel-card[href]",
    )) {
        let Some(url) = card.value().attr("href").and_then(|h| base.join(h).ok()) else {
            continue;
        };
        let id = url.path().trim_matches('/').to_string();
        if out.iter().any(|r| r.source_event_id == id) {
            continue;
        }
        let text = |sel: &Selector| card.select(sel).next().map(element_text);
        let Some(title) = text(&title_sel).filter(|t| !t.is_empty()) else {
            continue;
        };
        let image_url = card
            .select(&image_sel)
            .next()
            .and_then(|i| i.value().attr("src"))
            .and_then(|s| base.join(s).ok())
            .map(String::from);
        out.push(RawEvent {
            source_event_id: id,
            source_url: Some(url.to_string()),
            payload: json!({
                "url": url.to_string(),
                "title": title,
                "type": text(&type_sel),
                "date_text": text(&date_sel),
                "venue": text(&pin_sel),
                "start": null,
                "end": null,
                "description": null,
                "price": null,
                "currency": null,
                "image_url": image_url,
            }),
        });
    }
    out
}

/// Complete a carousel card with the dates and price of its page's JSON-LD
/// event; `None` if the page has none.
pub fn with_event_page(mut raw: RawEvent, html: &str) -> Option<RawEvent> {
    let event = jsonld::extract_events(&Html::parse_document(&fill_empty_price(html)))
        .into_iter()
        .next()?;
    let offer = jsonld::first_offer(&event);
    let price = offer.and_then(|o| match o.get("price")? {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    });
    let payload = raw.payload.as_object_mut()?;
    payload.insert("start".into(), event["startDate"].clone());
    payload.insert("end".into(), event["endDate"].clone());
    payload.insert("price".into(), json!(price));
    payload.insert(
        "currency".into(),
        json!(
            offer
                .and_then(|o| o.get("priceCurrency"))
                .and_then(Value::as_str)
        ),
    );
    Some(raw)
}

/// `html` with an empty `"price"` value filled with `null`. Exhibition pages
/// on presale give their offer an empty price (`"price": ,`, checked
/// 2026-11-12, #443), which is invalid JSON, so the whole JSON-LD block would
/// be dropped. Any other invalid JSON, an empty value under another key
/// included, is left as it is and still fails as "no JSON-LD event".
fn fill_empty_price(html: &str) -> String {
    const KEY: &str = "\"price\":";
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = rest.find(KEY) {
        let (head, tail) = rest.split_at(i + KEY.len());
        out.push_str(head);
        if tail
            .trim_start_matches(|c: char| c.is_ascii_whitespace())
            .starts_with([',', '}'])
        {
            out.push_str(" null");
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// A V&A `/event/` time stamp (`2026-10-01 14:00:00 +0100`). The digits
/// are one hour late in summer: the stamp's UTC instant is the London
/// wall-clock time (see the module docs), so it is read as that.
pub fn parse_vam_time(s: &str) -> Option<DateTime<Utc>> {
    let t = DateTime::parse_from_str(s.trim(), "%Y-%m-%d %H:%M:%S %z").ok()?;
    Some(london_to_utc(t.naive_utc()))
}

/// An explicit range in a card's visible calendar line ("Saturday, 18 April
/// 2026 - Sunday, 18 October 2026", hyphen or en dash) → first and last day.
/// The V&A's microdata start can disagree with it: On the Sly (V&A East)
/// says 28 June in `startDate` but 18 April on the card, the date the whole
/// season opened (checked 2026-09-29, #261). `None` for every other form of
/// the line ("Closes …", "On now until …", single dates, "Every …"), for a
/// weekday that doesn't match its date and for a reversed range.
pub fn visible_range(date_text: &str) -> Option<(NaiveDate, NaiveDate)> {
    let (first, last) = date_text
        .split_once(" – ")
        .or_else(|| date_text.split_once(" - "))?;
    let day = |s: &str| NaiveDate::parse_from_str(s.trim(), "%A, %d %B %Y").ok();
    let (first, last) = (day(first)?, day(last)?);
    (first <= last).then_some((first, last))
}

/// Offer price (`5.0`, `0`, `£6.00`, `£1,600.00`) → [`Price`].
pub fn parse_offer_price(amount: Option<&str>, currency: Option<&str>) -> Price {
    let Some(amount) = amount else {
        return Price::default();
    };
    let digits: String = amount
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    match Decimal::from_str(&digits) {
        Ok(d) => {
            let currency = currency.or(amount.contains('£').then_some("GBP"));
            price_from_amounts(Some(d), None, currency)
        }
        Err(_) => Price::default(),
    }
}

fn category_for(kind: &str) -> Option<Category> {
    let k = kind.to_lowercase();
    if ["display", "exhibition", "season"].contains(&k.as_str()) {
        Some(Category::Exhibition)
    } else if k == "festival" || k == "special event" {
        Some(Category::Community)
    } else if k.contains("talk") || k.contains("lecture") || k.contains("one-day course") {
        Some(Category::Talk)
    } else if k.contains("workshop") {
        Some(Category::Workshop)
    } else {
        None
    }
}

fn london_midnight(d: NaiveDate) -> DateTime<Utc> {
    london_to_utc(d.and_time(NaiveTime::MIN))
}

fn str_field<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(Value::as_str)
}

/// Normalise a V&A [`RawEvent`] payload.
pub fn normalise_payload(payload: &Value) -> Result<Option<NewEvent>, SourceError> {
    let title = str_field(payload, "title")
        .map(clean_text)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| SourceError::Parse("card without title".into()))?;
    let kind = str_field(payload, "type").unwrap_or_default();
    let date_text = str_field(payload, "date_text").unwrap_or_default();

    let Some(&(venue, address, lat, lng)) = VENUES
        .iter()
        .find(|v| Some(v.0) == str_field(payload, "venue"))
    else {
        return Ok(None); // online, "No venue" or outside London
    };
    let kind_lower = kind.to_lowercase();
    let title_lower = title.to_lowercase();
    if SKIP_TYPES.iter().any(|t| kind_lower.contains(t))
        || SKIP_WORDS
            .iter()
            .any(|w| title_lower.contains(w) || kind_lower.contains(w))
        || date_text.to_lowercase().starts_with("every ")
    {
        return Ok(None);
    }
    let Some(category) = category_for(kind) else {
        return Ok(None);
    };

    let start = str_field(payload, "start")
        .ok_or_else(|| SourceError::Parse(format!("{title}: no startDate")))?;
    let end = str_field(payload, "end");
    let bad = |s: &str| SourceError::Parse(format!("{title}: unrecognised date {s:?}"));
    let visible = (category == Category::Exhibition)
        .then(|| visible_range(date_text))
        .flatten();
    let (starts_at, ends_at, all_day) = if let Ok(first) =
        NaiveDate::parse_from_str(start, "%Y-%m-%d")
    {
        if date_text.eq_ignore_ascii_case("now open") {
            return Ok(None); // open-ended; the end date is a placeholder
        }
        let last = match end {
            Some(e) => NaiveDate::parse_from_str(e, "%Y-%m-%d").map_err(|_| bad(e))?,
            None => first,
        };
        let (first, last) = visible.unwrap_or((first, last));
        (london_midnight(first), Some(london_midnight(last)), true)
    } else {
        let s = parse_vam_time(start).ok_or_else(|| bad(start))?;
        let e = match end {
            Some(e) => Some(parse_vam_time(e).ok_or_else(|| bad(e))?),
            None => None,
        };
        if category == Category::Exhibition {
            let (first, last) = visible.unwrap_or((london_date(s), london_date(e.unwrap_or(s))));
            (london_midnight(first), Some(london_midnight(last)), true)
        } else if e.is_some_and(|e| london_date(e) != london_date(s)) {
            return Ok(None); // a series of sessions over several days
        } else {
            (s, e, false)
        }
    };
    if ends_at.is_some_and(|e| e < starts_at) {
        return Err(SourceError::Parse(format!(
            "{title}: ends before it starts"
        )));
    }

    let tags = if kind.is_empty() {
        Vec::new()
    } else {
        vec![kind_lower]
    };
    Ok(Some(NewEvent {
        sessions: Vec::new(),
        dedupe_key: dedupe_key(&title, starts_at, Some(venue)),
        description: clean_description(str_field(payload, "description")),
        title,
        venue_name: Some(venue.to_string()),
        address: Some(address.to_string()),
        lat: Some(lat),
        lng: Some(lng),
        starts_at,
        ends_at: ends_at.filter(|e| *e > starts_at),
        all_day,
        price: parse_offer_price(str_field(payload, "price"), str_field(payload, "currency")),
        url: str_field(payload, "url").map(str::to_string),
        image_url: str_field(payload, "image_url").map(str::to_string),
        category,
        tags,
    }))
}

#[async_trait]
impl Source for Vam {
    fn key(&self) -> &str {
        KEY
    }

    async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawEvent>, SourceError> {
        let url = self
            .base_url
            .join(LISTING_PATH)
            .map_err(|e| SourceError::Config(e.to_string()))?;
        let html = ctx.get_text(&url).await?;
        let mut raws = parse_listing(&html);
        if raws.is_empty() {
            return Err(SourceError::Parse(
                "no microdata events found on /whatson".into(),
            ));
        }
        let carousels: Vec<RawEvent> = parse_carousels(&html)
            .into_iter()
            .filter(|c| !raws.iter().any(|r| r.source_event_id == c.source_event_id))
            .take(MAX_CAROUSEL_PAGES)
            .collect();
        for raw in carousels {
            let id = raw.source_event_id.clone();
            let page = match self.base_url.join(&format!("/{id}")) {
                Ok(page) => page,
                Err(e) => {
                    ctx.report_error(format!("bad carousel path {id}: {e}"));
                    continue;
                }
            };
            match ctx.get_text(&page).await {
                Ok(html) => match with_event_page(raw, &html) {
                    Some(raw) => raws.push(raw),
                    None => ctx.report_error(format!("{id}: no JSON-LD event")),
                },
                Err(e) => ctx.report_error(format!("{id}: {e}")),
            }
        }
        Ok(raws)
    }

    fn normalise(&self, raw: &RawEvent) -> Result<Option<NewEvent>, SourceError> {
        normalise_payload(&raw.payload)
    }

    fn qa_scope(&self) -> Option<&'static str> {
        Some(
            "Only events at the four London sites (V&A South Kensington, V&A East \
             Museum, V&A East Storehouse, Young V&A) whose type is a display, \
             exhibition, season, festival, special event, talk, lecture, one-day \
             course or workshop. Left out on purpose: tours (including members' \
             tours), film screenings, year courses (in-person and online), drop-in \
             play, online, livestream, recording and on-demand items, members-only, \
             schools and educators' events, items with no venue (museum-wide seasons \
             such as the Digital Art Season), recurring series whose date line \
             starts \"Every …\" (the National Art Library talks), open-ended \
             displays (\"Now open\"), and special events, talks and workshops that \
             run over several days, whether the date line gives a range or reads \
             \"On now until …\" (weekly or session series such as the upperground DJ \
             sets, Woodworking Saturdays or Mini Play).",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_site_is_an_own_venue() {
        assert_eq!(OWN_VENUES.len(), VENUES.len());
    }

    fn utc(s: &str) -> Option<String> {
        parse_vam_time(s).map(|t| t.to_rfc3339())
    }

    #[test]
    fn summer_stamps_are_an_hour_late() {
        // Sandy Powell talk, page: "Talk 19:00 - 20:00 … closing 20:45".
        assert_eq!(
            utc("2026-09-28 20:00:00 +0100").as_deref(),
            Some("2026-09-28T18:00:00+00:00")
        );
        assert_eq!(
            utc("2026-09-28 21:45:00 +0100").as_deref(),
            Some("2026-09-28T19:45:00+00:00")
        );
        // Lunchtime lecture, page: "13.00 – 14.00".
        assert_eq!(
            utc("2026-10-01 14:00:00 +0100").as_deref(),
            Some("2026-10-01T12:00:00+00:00")
        );
    }

    #[test]
    fn winter_stamps_are_right() {
        assert_eq!(
            utc("2026-12-28 14:00:00 +0000").as_deref(),
            Some("2026-12-28T14:00:00+00:00")
        );
        assert_eq!(utc("2026-10-01"), None);
    }

    #[test]
    fn offer_prices() {
        let p = parse_offer_price(Some("£1,600.00"), None);
        assert_eq!(p.min, Some(Decimal::from(1600)));
        assert_eq!(p.currency.as_deref(), Some("GBP"));
        assert!(!p.is_free);
        assert!(parse_offer_price(Some("0"), None).is_free);
        assert!(parse_offer_price(Some("0.0"), Some("GBP")).is_free);
        let p = parse_offer_price(Some("5.0"), Some("GBP"));
        assert_eq!(p.min, Some(Decimal::from(5)));
        assert_eq!(parse_offer_price(None, Some("GBP")), Price::default());
    }

    #[test]
    fn an_empty_price_is_filled_with_null() {
        for (json, filled) in [
            (r#"{"price": , "a": 1}"#, r#"{"price": null , "a": 1}"#),
            ("{\"price\":\n }", "{\"price\": null\n }"),
        ] {
            assert!(serde_json::from_str::<Value>(json).is_err());
            assert_eq!(fill_empty_price(json), filled);
            let v: Value = serde_json::from_str(filled).unwrap();
            assert_eq!(v["price"], Value::Null);
        }
        for json in [
            r#"{"price": "28.0", "b": "x", "c": ""}"#,
            r#"{"a": {"price": 2}}"#,
            r#"{"endDate": , "price": 1}"#,
            r#"{"lowPrice": , "a": 1}"#,
        ] {
            assert_eq!(fill_empty_price(json), json);
        }
    }

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn visible_ranges() {
        assert_eq!(
            visible_range("Saturday, 18 April 2026 - Sunday, 18 October 2026"),
            Some((day("2026-04-18"), day("2026-10-18")))
        );
        assert_eq!(
            visible_range("Tuesday, 29 September 2026 – Tuesday, 1 December 2026"),
            Some((day("2026-09-29"), day("2026-12-01")))
        );
        for text in [
            "On now until Sunday, 18 October 2026",
            "Closes Sunday, 18 October 2026",
            "Saturday, 3 October 2026",
            "Every Monday until 28th December 2026, excluding bank holidays",
            "Now open",
            "Friday, 18 April 2026 - Sunday, 18 October 2026",
            // dRMM's own line: 30 October 2026 is a Friday.
            "Tuesday, 25 November 2025 - Saturday, 30 October 2026",
            "Sunday, 18 October 2026 - Saturday, 18 April 2026",
        ] {
            assert_eq!(visible_range(text), None, "{text}");
        }
    }

    #[test]
    fn the_qa_scope_names_what_is_kept_and_left_out() {
        let scope = Vam::new(Url::parse("https://x.test/").unwrap())
            .qa_scope()
            .unwrap();
        for &(venue, ..) in VENUES {
            assert!(scope.contains(venue), "{venue}");
        }
        for kept in [
            "display",
            "exhibition",
            "season",
            "festival",
            "special event",
            "talk",
            "lecture",
            "one-day course",
            "workshop",
        ] {
            assert!(scope.contains(kept), "{kept}");
            assert!(category_for(kept).is_some(), "{kept}");
        }
        for word in SKIP_TYPES.iter().chain(SKIP_WORDS) {
            assert!(scope.contains(word), "{word}");
        }
        for word in [
            "no venue",
            "\"Every",
            "\"Now open\"",
            "several days",
            "\"On now until",
        ] {
            assert!(scope.contains(word), "{word}");
        }
    }

    #[test]
    fn only_exhibitions_take_their_dates_from_the_visible_line() {
        let card = |kind: &str| {
            json!({
                "title": "Half-term Festival",
                "type": kind,
                "venue": VENUES[0].0,
                "date_text": "Saturday, 18 April 2026 - Sunday, 18 October 2026",
                "start": "2026-06-28",
                "end": "2026-06-29",
            })
        };
        let festival = normalise_payload(&card("Festival")).unwrap().unwrap();
        assert_eq!(festival.starts_at, london_midnight(day("2026-06-28")));
        assert_eq!(festival.ends_at, Some(london_midnight(day("2026-06-29"))));
        let exhibition = normalise_payload(&card("Exhibition")).unwrap().unwrap();
        assert_eq!(exhibition.starts_at, london_midnight(day("2026-04-18")));
        assert_eq!(exhibition.ends_at, Some(london_midnight(day("2026-10-18"))));
    }
}
