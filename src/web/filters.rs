//! The home page's filters (`GET /?…`), shared with the calendar: parsed
//! from the query string, written back as the page's own links and turned
//! into the equivalent `GET /v1/events` query. Pure: no clock, no database.
//!
//! The single-value parameters are described once, in [`PARAMS`]; parsing,
//! the page's links, the API query, the quick picks' "no other filters"
//! test and the tag filters' selects and chips all read it.

use chrono::NaiveDate;

use super::{AREAS, PAGE_SIZE};
use crate::listing::{self, Sort};
use crate::model::Category;

/// The home-page filter form, as submitted.
#[derive(Debug, Default, Clone)]
pub(super) struct Filters {
    /// Search words (`q=`); empty = no search.
    pub(super) q: String,
    pub(super) from: String,
    pub(super) to: String,
    pub(super) category: String,
    pub(super) free: bool,
    /// `when=` bucket (`evening`, …); empty = any time.
    pub(super) when: String,
    /// `price_max=` amount; empty = any price.
    pub(super) price_max: String,
    /// `near=`: an area preset key ([`AREAS`], a group of boroughs) or a
    /// borough key (`crate::borough::BOROUGHS`); empty = anywhere.
    pub(super) near: String,
    /// "Near me": `here=<lat>,<lng>`, rounded to 3 decimals (about 100 m)
    /// as soon as it is parsed; empty = off. An area or borough wins over it.
    pub(super) here: String,
    /// `walk=` minutes for `here` (10, 20 or 30; 20 by default); empty
    /// without `here`.
    pub(super) walk: String,
    /// `sort=` value; empty = the default (best match with a search,
    /// nearest with Near me, else richest: soonest, fullest listings first).
    pub(super) sort: String,
    /// `pick=` quick pick (`tonight`, …); empty = none.
    pub(super) pick: String,
    /// Source keys (repeatable), e.g. from a link on `/sources`.
    pub(super) sources: Vec<String>,
    /// AI/default tag filters (one value each on the page; the API repeats).
    pub(super) medium: String,
    pub(super) format: String,
    pub(super) good_for: String,
    /// `venue_type=` (`crate::venue_type::VENUE_TYPES`).
    pub(super) venue_type: String,
    /// `music=` subtag (`crate::music::MUSIC_TAGS`).
    pub(super) music: String,
    /// `membership=` key (`crate::memberships::KEYS`); an unknown one is
    /// dropped, so it never empties the page.
    pub(super) membership: String,
    pub(super) cursor: String,
}

/// One single-value parameter of the page's query.
pub(super) struct Param {
    pub(super) name: &'static str,
    pub(super) get: fn(&Filters) -> &String,
    pub(super) get_mut: fn(&mut Filters) -> &mut String,
    /// The value to keep for a submitted one; `None` ignores it.
    accept: fn(String) -> Option<String>,
    /// Passed to `GET /v1/events` under its own name (else it is part of
    /// the place, written by [`Filters::api_query`]).
    to_api: bool,
    /// Set by no quick pick: while it is chosen, no quick pick is active.
    beyond_quick_picks: bool,
    /// A tag filter: a select in the form and a removable chip.
    pub(super) tag: Option<Tag>,
}

/// A tag filter's select and chip.
pub(super) struct Tag {
    /// The select's label, and the chip's ("Medium: Painting").
    pub(super) label: &'static str,
    /// The select's empty option.
    pub(super) any: &'static str,
    /// The values offered (a function: some vocabularies are built lazily).
    pub(super) vocab: fn() -> &'static [&'static str],
    pub(super) label_of: fn(&str) -> &str,
    /// Offered only with no category or this one (unless already chosen).
    pub(super) only_for: Option<Category>,
}

/// A [`Param`] for the `Filters` field of the same name: kept as given,
/// passed to the API under its name, not beyond the quick picks and not a
/// tag filter (the builder methods below change that).
macro_rules! param {
    ($field:ident) => {
        Param {
            name: stringify!($field),
            get: |f| &f.$field,
            get_mut: |f| &mut f.$field,
            accept: Some,
            to_api: true,
            beyond_quick_picks: false,
            tag: None,
        }
    };
}

impl Param {
    const fn accept(self, accept: fn(String) -> Option<String>) -> Self {
        Param { accept, ..self }
    }

    const fn place(self) -> Self {
        Param {
            to_api: false,
            ..self
        }
    }

    const fn beyond_quick_picks(self) -> Self {
        Param {
            beyond_quick_picks: true,
            ..self
        }
    }

    const fn tag(self, tag: Tag) -> Self {
        Param {
            tag: Some(tag),
            ..self
        }
    }
}

/// The single-value parameters, in the order the page's links carry them
/// (after `q=` and `from=`; then `free=` and `source=`).
pub(super) const PARAMS: [Param; 15] = [
    param!(to),
    param!(category),
    param!(when).beyond_quick_picks(),
    param!(price_max).beyond_quick_picks(),
    param!(near).place().beyond_quick_picks(),
    param!(here)
        .place()
        .beyond_quick_picks()
        .accept(|v| Some(round_here(&v).unwrap_or_default())),
    param!(walk).place(),
    param!(sort),
    param!(pick),
    param!(medium).beyond_quick_picks().tag(Tag {
        label: "Medium",
        any: "Any medium",
        vocab: || crate::enrich::output::MEDIUM_TAGS,
        label_of: crate::enrich::output::label,
        only_for: None,
    }),
    param!(format).beyond_quick_picks().tag(Tag {
        label: "Format",
        any: "Any format",
        vocab: || crate::enrich::output::FORMAT_TAGS,
        label_of: crate::enrich::output::label,
        only_for: None,
    }),
    param!(good_for).beyond_quick_picks().tag(Tag {
        label: "Good for",
        any: "Anyone",
        vocab: || crate::enrich::output::GOOD_FOR,
        label_of: crate::enrich::output::label,
        only_for: None,
    }),
    param!(venue_type).beyond_quick_picks().tag(Tag {
        label: "Venue",
        any: "Any venue",
        vocab: || crate::venue_type::VENUE_TYPES,
        label_of: crate::venue_type::label,
        only_for: None,
    }),
    param!(music).beyond_quick_picks().tag(Tag {
        label: "Music",
        any: "Any music",
        vocab: || crate::music::MUSIC_TAGS,
        label_of: crate::music::label,
        only_for: Some(Category::Music),
    }),
    param!(membership)
        .beyond_quick_picks()
        .accept(|v| crate::memberships::get(&v).is_some().then_some(v))
        .tag(Tag {
            label: "Membership",
            any: "Any",
            vocab: || &crate::memberships::KEYS,
            label_of: crate::memberships::label,
            only_for: None,
        }),
];

impl Tag {
    /// Whether the form offers this filter with `f`'s category.
    pub(super) fn offered(&self, f: &Filters, chosen: &str) -> bool {
        self.only_for
            .is_none_or(|c| f.category.is_empty() || f.category == c.as_str() || !chosen.is_empty())
    }
}

impl Filters {
    /// Last value wins; unknown parameters are ignored (it is a page).
    /// Without `from=`, the listing starts at `today` (a London date).
    pub(super) fn parse(raw: &str, today: NaiveDate) -> Self {
        let mut f = Filters::default();
        for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
            let v = v.trim().to_string();
            match k.as_ref() {
                "q" => f.q = v,
                "from" => f.from = v,
                "free" => f.free = matches!(v.as_str(), "true" | "on" | "1"),
                "source"
                    if listing::is_source_key(&v)
                        && f.sources.len() < listing::MAX_SOURCES
                        && !f.sources.contains(&v) =>
                {
                    f.sources.push(v)
                }
                "cursor" => f.cursor = v,
                k => {
                    if let Some(p) = PARAMS.iter().find(|p| p.name == k) {
                        if let Some(v) = (p.accept)(v) {
                            *(p.get_mut)(&mut f) = v;
                        }
                    }
                }
            }
        }
        if !f.near.is_empty() {
            f.here.clear();
        }
        if f.here.is_empty() {
            f.walk.clear();
        } else if !WALK_MINUTES.contains(&f.walk.as_str()) {
            f.walk = DEFAULT_WALK.to_string();
        }
        if f.from.is_empty() {
            f.from = today.format("%Y-%m-%d").to_string();
        }
        f
    }

    /// The chosen single-value parameters, in [`PARAMS`] order.
    fn chosen(&self) -> impl Iterator<Item = (&'static Param, &str)> {
        PARAMS
            .iter()
            .map(|p| (p, (p.get)(self).as_str()))
            .filter(|(_, v)| !v.is_empty())
    }

    /// The page's own query string (for the "More" link), without cursor.
    pub(super) fn page_query(&self) -> String {
        let mut s = url::form_urlencoded::Serializer::new(String::new());
        if !self.q.is_empty() {
            s.append_pair("q", &self.q);
        }
        s.append_pair("from", &self.from);
        for (p, v) in self.chosen() {
            s.append_pair(p.name, v);
        }
        if self.free {
            s.append_pair("free", "true");
        }
        for src in &self.sources {
            s.append_pair("source", src);
        }
        s.finish()
    }

    /// `page_query` without one source (the chip's "clear" link).
    pub(super) fn without_source(&self, key: &str) -> String {
        let rest = Filters {
            sources: self.sources.iter().filter(|s| *s != key).cloned().collect(),
            cursor: String::new(),
            ..self.clone()
        };
        format!("/?{}", rest.page_query())
    }

    /// Whether a filter no quick pick sets is chosen (then no quick pick
    /// is active).
    pub(super) fn beyond_quick_picks(&self) -> bool {
        !self.sources.is_empty() || self.chosen().any(|(p, _)| p.beyond_quick_picks)
    }

    /// The equivalent `GET /v1/events` query.
    pub(super) fn api_query(&self) -> Result<listing::EventQuery, String> {
        let mut s = url::form_urlencoded::Serializer::new(String::new());
        if !self.q.is_empty() {
            s.append_pair("q", &self.q);
        }
        s.append_pair("from", &self.from);
        if self.sort.is_empty() && self.q.is_empty() && self.here.is_empty() {
            // The home page's own default (the API's is fullest).
            s.append_pair("sort", Sort::Richest.as_str());
        }
        for (p, v) in self.chosen() {
            if p.to_api {
                s.append_pair(p.name, v);
            }
        }
        if self.free {
            s.append_pair("free", "true");
        }
        for src in &self.sources {
            s.append_pair("source", src);
        }
        if !self.near.is_empty() {
            for b in
                near_boroughs(&self.near).ok_or_else(|| format!("unknown area {:?}", self.near))?
            {
                s.append_pair("borough", b);
            }
        } else if !self.here.is_empty() {
            s.append_pair("near", &self.here);
            s.append_pair("within_walk_min", &self.walk);
        }
        if !self.cursor.is_empty() {
            s.append_pair("cursor", &self.cursor);
        }
        s.append_pair("limit", &PAGE_SIZE.to_string());
        listing::parse_query(&s.finish())
    }
}

/// The boroughs a `near=` value stands for: an area preset's group, or
/// the one borough; None if it is neither.
pub(super) fn near_boroughs(near: &str) -> Option<Vec<&'static str>> {
    if let Some(a) = AREAS.iter().find(|a| a.key == near) {
        return Some(a.boroughs.to_vec());
    }
    crate::borough::BOROUGH_KEYS
        .iter()
        .find(|k| **k == near)
        .map(|k| vec![*k])
}

/// The label of a `near=` value: an area preset's, else the borough's name.
pub(super) fn near_label(near: &str) -> &str {
    AREAS
        .iter()
        .find(|a| a.key == near)
        .map_or_else(|| crate::borough::name(near), |a| a.label)
}

/// "Near me" walking-time presets (minutes) and the default.
pub(super) const WALK_MINUTES: [&str; 3] = ["10", "20", "30"];
pub(super) const DEFAULT_WALK: &str = "20";

/// `<lat>,<lng>` rounded to 3 decimals (about 100 m, so the page's links
/// never carry a precise position), or None if it isn't a valid position.
fn round_here(v: &str) -> Option<String> {
    let (lat, lng) = v.split_once(',')?;
    let (lat, lng): (f64, f64) = (lat.trim().parse().ok()?, lng.trim().parse().ok()?);
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng))
        .then(|| format!("{:.3},{:.3}", lat, lng).replace("-0.000", "0.000"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 9, 23).unwrap()
    }

    #[test]
    fn from_defaults_to_the_given_day() {
        assert_eq!(Filters::parse("", today()).from, "2026-09-23");
        assert_eq!(Filters::parse("from=", today()).from, "2026-09-23");
        let f = Filters::parse("from=2026-10-01&from=2026-10-02", today());
        assert_eq!(f.from, "2026-10-02");
        assert!(f.page_query().starts_with("from=2026-10-02"));
    }

    #[test]
    fn every_param_survives_the_page_links() {
        let raw = "q=print&from=2026-10-01&to=2026-10-31&category=talk&when=evening\
                   &price_max=10&here=51.5,-0.1&walk=10&sort=ending&pick=tonight\
                   &medium=painting&format=hands_on&good_for=kids&venue_type=museum\
                   &music=jazz&membership=art_pass&free=true&source=barbican&cursor=abc";
        let f = Filters::parse(raw, today());
        // Every param but `near`, which Near me gives way to (below).
        for p in PARAMS.iter().filter(|p| p.name != "near") {
            assert!(!(p.get)(&f).is_empty(), "{} was not parsed", p.name);
        }
        assert_eq!(
            f.page_query(),
            "q=print&from=2026-10-01&to=2026-10-31&category=talk&when=evening\
             &price_max=10&here=51.500%2C-0.100&walk=10&sort=ending&pick=tonight\
             &medium=painting&format=hands_on&good_for=kids&venue_type=museum\
             &music=jazz&membership=art_pass&free=true&source=barbican"
        );
        let again = Filters::parse(&f.page_query(), today());
        assert_eq!(again.page_query(), f.page_query());
        assert!(again.cursor.is_empty());
        let f = Filters::parse("near=central&here=51.5,-0.1", today());
        assert!(f.page_query().contains("near=central") && f.here.is_empty());
    }

    #[test]
    fn an_unknown_membership_is_dropped() {
        let f = Filters::parse("membership=art_pass&membership=nope", today());
        assert_eq!(f.membership, "art_pass");
        assert!(
            Filters::parse("membership=nope", today())
                .membership
                .is_empty()
        );
    }

    #[test]
    fn without_source_keeps_everything_else_but_the_cursor() {
        let f = Filters::parse(
            "music=jazz&membership=art_pass&source=a&source=b&cursor=abc",
            today(),
        );
        assert_eq!(
            f.without_source("a"),
            "/?from=2026-09-23&music=jazz&membership=art_pass&source=b"
        );
    }

    #[test]
    fn beyond_quick_picks_ignores_what_a_quick_pick_sets() {
        let beyond = |raw: &str| Filters::parse(raw, today()).beyond_quick_picks();
        assert!(!beyond(
            "q=x&from=2026-10-01&to=2026-10-02&category=talk&free=true&sort=ending&pick=tonight"
        ));
        assert!(beyond("source=barbican"));
        assert!(beyond("music=jazz"));
        assert!(beyond("here=51.5,-0.1"));
    }

    #[test]
    fn the_api_query_carries_the_tag_filters() {
        let f = Filters::parse(
            "medium=painting&format=hands_on&good_for=kids&venue_type=museum\
             &music=jazz&membership=art_pass",
            today(),
        );
        let q = f.api_query().unwrap();
        assert_eq!(q.filter.mediums, ["painting"]);
        assert_eq!(q.filter.formats, ["hands_on"]);
        assert_eq!(q.filter.good_for, ["kids"]);
        assert_eq!(q.filter.venue_types, ["museum"]);
        assert_eq!(q.filter.music, ["jazz"]);
        assert_eq!(q.filter.memberships, ["art_pass"]);
    }
}
