//! Venues as first-class objects (issue #204), the pure parts: which venue
//! a listing's venue name belongs to ([`Resolver`]: the normalised name
//! (`normalise::normalise_venue_for_key`) through `events.venue_aliases`),
//! which stored venue row that is ([`find_venue`]), URL slugs, UK postcodes
//! in addresses, picking a venue's representative name/address/point from
//! its events, and the whole venue sync ([`plan_sync`]), which
//! `repo::sync_venues` loads and applies after each ingest run.

use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

use crate::normalise::normalise_venue_for_key;

/// Where an event's venue name leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// The venue with this normalised name.
    Venue(String),
    /// No venue: no name, a placeholder, or an area (an alias with no venue).
    None,
}

/// Resolves venue names to venue keys through the aliases.
#[derive(Debug, Default, Clone)]
pub struct Resolver {
    aliases: HashMap<String, Option<String>>,
}

impl Resolver {
    /// `aliases`: `(name, canonical venue name or None for "not a venue")`.
    pub fn new<'a>(aliases: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Self {
        let aliases = aliases
            .into_iter()
            .map(|(name, to)| {
                (
                    normalise_venue_for_key(Some(name)),
                    to.map(|t| normalise_venue_for_key(Some(t))),
                )
            })
            .collect();
        Self { aliases }
    }

    pub fn resolve(&self, venue_name: Option<&str>) -> Resolved {
        let key = normalise_venue_for_key(venue_name);
        if key == "unknown" {
            return Resolved::None;
        }
        match self.aliases.get(&key) {
            Some(Some(to)) if to != "unknown" => Resolved::Venue(to.clone()),
            Some(_) => Resolved::None,
            None => Resolved::Venue(key),
        }
    }
}

/// Whether `venue` is one of a source's own venues (`own`, its declared
/// names: `sources::own_venues` and its `display_name`): the same venue
/// through the aliases. Unlike merge matching, shared words don't count
/// (William Morris Gallery is not the William Morris Society), nor do
/// coordinates, which come from scraped pages; another spelling of an own
/// venue is declared with it. A name that leads to no venue (an area) is
/// nobody's own.
pub fn is_own_venue(resolver: &Resolver, own: &[String], venue: Option<&str>) -> bool {
    let target = resolver.resolve(venue);
    target != Resolved::None
        && own
            .iter()
            .any(|name| resolver.resolve(Some(name)) == target)
}

/// URL slug of a venue name: folded to ASCII, lower case, `&` as "and",
/// apostrophes dropped, other runs of non-alphanumerics as one `-`
/// (`The Photographers' Gallery` → `the-photographers-gallery`). Never
/// empty (`venue`).
pub fn slugify(name: &str) -> String {
    let folded = crate::search::fold(name).replace('&', " and ");
    let mut out = String::with_capacity(folded.len());
    let mut dash = false;
    for c in folded.chars() {
        if c.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(c);
        } else if !matches!(c, '\'' | '’' | '‘') {
            dash = true;
        }
    }
    if out.is_empty() { "venue".into() } else { out }
}

/// `base`, or `base-2`, `base-3`… whichever `taken` doesn't hold.
pub fn unique_slug(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|s| !taken(s))
        .unwrap_or_default()
}

/// The last full UK postcode in `address`, formatted `SE5 8UH`. Only the
/// spaced form counts (outward code: 1–2 letters, a digit, then an optional
/// letter or digit; inward code: a digit and two letters); a bare district
/// such as `EC1A` is not a postcode.
pub fn postcode(address: &str) -> Option<String> {
    let words: Vec<String> = address
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    words
        .windows(2)
        .rev()
        .find(|w| is_outward(&w[0]) && is_inward(&w[1]))
        .map(|w| format!("{} {}", w[0], w[1]))
}

fn is_outward(w: &str) -> bool {
    let b = w.as_bytes();
    let letters = b.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    if !(1..=2).contains(&letters) || b.len() <= letters {
        return false;
    }
    let rest = &b[letters..];
    rest[0].is_ascii_digit()
        && match rest.len() {
            1 => true,
            2 => rest[1].is_ascii_alphanumeric(),
            _ => false,
        }
}

fn is_inward(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() == 3 && b[0].is_ascii_digit() && b[1..].iter().all(u8::is_ascii_alphabetic)
}

/// The most common value (ties: the smallest), ignoring blanks.
pub fn most_common<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for v in values {
        let v = v.trim();
        if !v.is_empty() {
            *counts.entry(v).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|(a, n), (b, m)| n.cmp(m).then_with(|| b.cmp(a)))
        .map(|(v, _)| v)
}

/// The most common point among `points` (compared at ~1 m, 5 decimals;
/// ties: the smallest), so one odd listing doesn't move a venue.
pub fn most_common_point(points: impl IntoIterator<Item = (f64, f64)>) -> Option<(f64, f64)> {
    let mut counts: HashMap<(i64, i64), (usize, (f64, f64))> = HashMap::new();
    for (lat, lng) in points {
        let k = ((lat * 1e5).round() as i64, (lng * 1e5).round() as i64);
        counts.entry(k).or_insert((0, (lat, lng))).0 += 1;
    }
    counts
        .into_iter()
        .max_by(|(ka, (n, _)), (kb, (m, _))| n.cmp(m).then_with(|| kb.cmp(ka)))
        .map(|(_, (_, p))| p)
}

/// The first of `rows` (in their order) that is the venue `key` (a
/// [`Resolver`] key): its own name, through the aliases, leads there. The
/// one rule for "which stored venue is this".
pub fn find_venue<T>(
    resolver: &Resolver,
    key: &str,
    rows: impl IntoIterator<Item = T>,
    name: impl Fn(&T) -> &str,
) -> Option<T> {
    rows.into_iter()
        .find(|row| matches!(resolver.resolve(Some(name(row))), Resolved::Venue(k) if k == key))
}

/// A stored `events.venues` row, as the sync reads it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct VenueRecord {
    pub id: i64,
    pub name: String,
    pub slug: Option<String>,
    pub address: Option<String>,
    pub postcode: Option<String>,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub borough: Option<String>,
    pub opening_hours: Option<serde_json::Value>,
}

/// An event's venue fields (`events.events`).
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct EventVenueRecord {
    pub id: Uuid,
    pub venue_name: Option<String>,
    pub address: Option<String>,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub venue_id: Option<i64>,
}

/// A hand-seeded `events.venue_hours` row.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct VenueHoursRecord {
    pub name: String,
    pub opening_hours: serde_json::Value,
    pub hours_source: String,
}

/// A venue in a [`VenueSyncPlan`]: a stored one, or the plan's `create[i]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VenueRef {
    Existing(i64),
    New(usize),
}

/// A venue to create, from its events' most common name/address/point.
#[derive(Debug, Clone, PartialEq)]
pub struct NewVenue {
    pub name: String,
    pub address: Option<String>,
    pub point: Option<(f64, f64)>,
}

/// A venue's gaps to fill (`None`: leave as is) and its borough (always
/// written: it follows the coordinates).
#[derive(Debug, Clone, PartialEq)]
pub struct VenueFill {
    pub venue: VenueRef,
    pub slug: Option<String>,
    pub address: Option<String>,
    pub postcode: Option<String>,
    pub point: Option<(f64, f64)>,
    pub borough: Option<String>,
    /// `(opening_hours, hours_source)`.
    pub hours: Option<(serde_json::Value, String)>,
}

/// What a venue sync does, in order: create, fill, then link and locate.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VenueSyncPlan {
    pub create: Vec<NewVenue>,
    pub fill: Vec<VenueFill>,
    /// Events whose `venue_id` changes (`None`: unlinked).
    pub links: Vec<(Uuid, Option<VenueRef>)>,
    /// Events without coordinates and their venue's point.
    pub locate: Vec<(Uuid, f64, f64)>,
}

/// The venue sync (#204), given every stored venue, event and
/// `events.venue_hours` row, each in id order: create a venue for every
/// venue key the events lead to that no venue has (venues are keyed on
/// their own normalised name, the oldest winning a shared key), fill
/// venues' missing slug (unique), address, postcode, point and hours and
/// refresh their borough, link every event to its venue (or unlink it when
/// its name leads to none), and give events without coordinates their
/// venue's. Synced data plans nothing.
pub fn plan_sync(
    venues: &[VenueRecord],
    events: &[EventVenueRecord],
    hours: &[VenueHoursRecord],
    resolver: &Resolver,
) -> VenueSyncPlan {
    let mut by_key: HashMap<String, VenueRef> = HashMap::new();
    for v in venues {
        by_key
            .entry(normalise_venue_for_key(Some(&v.name)))
            .or_insert(VenueRef::Existing(v.id));
    }
    // Sorted, so creation order is stable.
    let mut groups: BTreeMap<String, Vec<&EventVenueRecord>> = BTreeMap::new();
    let mut unlinks = Vec::new();
    for e in events {
        match resolver.resolve(e.venue_name.as_deref()) {
            Resolved::Venue(key) => groups.entry(key).or_default().push(e),
            Resolved::None if e.venue_id.is_some() => unlinks.push((e.id, None)),
            Resolved::None => {}
        }
    }

    let mut create = Vec::new();
    for (key, group) in &groups {
        if by_key.contains_key(key) {
            continue;
        }
        let Some(name) = most_common(group.iter().filter_map(|e| e.venue_name.as_deref())) else {
            continue;
        };
        by_key.insert(key.clone(), VenueRef::New(create.len()));
        create.push(NewVenue {
            name: name.to_string(),
            address: group_address(group),
            point: group_point(group),
        });
    }

    let mut hours_by_key: HashMap<String, &VenueHoursRecord> = HashMap::new();
    for h in hours {
        if let Resolved::Venue(key) = resolver.resolve(Some(&h.name)) {
            hours_by_key.entry(key).or_insert(h);
        }
    }
    let key_of: HashMap<VenueRef, &str> = by_key.iter().map(|(k, &r)| (r, k.as_str())).collect();
    let mut slugs: HashSet<String> = venues.iter().filter_map(|v| v.slug.clone()).collect();
    let slots = venues.iter().map(Slot::stored).chain(
        create
            .iter()
            .enumerate()
            .map(|(i, v)| Slot::created(VenueRef::New(i), v)),
    );
    let mut fill = Vec::new();
    let mut points: HashMap<VenueRef, (Option<f64>, Option<f64>)> = HashMap::new();
    for v in slots {
        let key = key_of.get(&v.venue).copied();
        let group = key
            .and_then(|k| groups.get(k))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let slug = (!v.has_slug).then(|| {
            let s = unique_slug(&slugify(v.name), |s| slugs.contains(s));
            slugs.insert(s.clone());
            s
        });
        let address = v.address.is_none().then(|| group_address(group)).flatten();
        let postcode = match (v.has_postcode, address.as_deref().or(v.address)) {
            (false, Some(a)) => postcode(a),
            _ => None,
        };
        let point = v.lat.is_none().then(|| group_point(group)).flatten();
        let (lat, lng) = point.map_or((v.lat, v.lng), |p| (Some(p.0), Some(p.1)));
        let borough = crate::borough::of(lat, lng).map(str::to_string);
        let borough_changed = borough.as_deref() != v.borough;
        let hours = match (v.has_hours, key.and_then(|k| hours_by_key.get(k))) {
            (false, Some(h)) => Some((h.opening_hours.clone(), h.hours_source.clone())),
            _ => None,
        };
        points.insert(v.venue, (lat, lng));
        if slug.is_none()
            && address.is_none()
            && postcode.is_none()
            && point.is_none()
            && !borough_changed
            && hours.is_none()
        {
            continue;
        }
        fill.push(VenueFill {
            venue: v.venue,
            slug,
            address,
            postcode,
            point,
            borough,
            hours,
        });
    }

    let mut links = Vec::new();
    let mut locate = Vec::new();
    for (key, group) in &groups {
        let Some(&venue) = by_key.get(key) else {
            continue;
        };
        let (lat, lng) = points[&venue];
        for e in group {
            if !matches!(venue, VenueRef::Existing(id) if e.venue_id == Some(id)) {
                links.push((e.id, Some(venue)));
            }
            if let (None, Some(lat), Some(lng)) = (e.lat, lat, lng) {
                locate.push((e.id, lat, lng));
            }
        }
    }
    links.extend(unlinks);
    VenueSyncPlan {
        create,
        fill,
        links,
        locate,
    }
}

fn group_address(group: &[&EventVenueRecord]) -> Option<String> {
    most_common(group.iter().filter_map(|e| e.address.as_deref())).map(str::to_string)
}

fn group_point(group: &[&EventVenueRecord]) -> Option<(f64, f64)> {
    most_common_point(group.iter().filter_map(|e| e.lat.zip(e.lng)))
}

/// A venue as the fill step sees it: stored, or just planned (with what
/// its INSERT would store).
struct Slot<'a> {
    venue: VenueRef,
    name: &'a str,
    has_slug: bool,
    address: Option<&'a str>,
    has_postcode: bool,
    lat: Option<f64>,
    lng: Option<f64>,
    borough: Option<&'a str>,
    has_hours: bool,
}

impl<'a> Slot<'a> {
    fn stored(v: &'a VenueRecord) -> Self {
        Slot {
            venue: VenueRef::Existing(v.id),
            name: &v.name,
            has_slug: v.slug.is_some(),
            address: v.address.as_deref(),
            has_postcode: v.postcode.is_some(),
            lat: v.lat,
            lng: v.lng,
            borough: v.borough.as_deref(),
            has_hours: v.opening_hours.is_some(),
        }
    }

    fn created(venue: VenueRef, v: &'a NewVenue) -> Self {
        Slot {
            venue,
            name: &v.name,
            has_slug: false,
            address: v.address.as_deref(),
            has_postcode: false,
            lat: v.point.map(|p| p.0),
            lng: v.point.map(|p| p.1),
            borough: None,
            has_hours: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_through_aliases() {
        let r = Resolver::new([
            ("Institute of Contemporary Arts", Some("ICA")),
            ("Clerkenwell", None),
        ]);
        assert_eq!(r.resolve(Some("ICA")), Resolved::Venue("ica".into()));
        assert_eq!(
            r.resolve(Some("The Institute of Contemporary Arts")),
            Resolved::Venue("ica".into())
        );
        assert_eq!(
            r.resolve(Some("Barbican Centre")),
            Resolved::Venue("barbican".into())
        );
        assert_eq!(r.resolve(Some("Clerkenwell")), Resolved::None);
        assert_eq!(r.resolve(Some("-")), Resolved::None);
        assert_eq!(r.resolve(Some("  ")), Resolved::None);
        assert_eq!(r.resolve(None), Resolved::None);
    }

    #[test]
    fn own_venues() {
        let r = Resolver::new([
            ("Institute of Contemporary Arts", Some("ICA")),
            ("Clerkenwell", None),
        ]);
        let own = |names: &[&str], venue: Option<&str>| {
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            is_own_venue(&r, &names, venue)
        };
        assert!(own(&["Whitechapel Gallery"], Some("Whitechapel Gallery")));
        assert!(own(&["ICA"], Some("Institute of Contemporary Arts")));
        assert!(own(&["Serpentine South Gallery"], Some("Serpentine South")));
        assert!(own(&["Barbican"], Some("Barbican Centre")));
        assert!(!own(&["Clerkenwell"], Some("Clerkenwell")));
        assert!(!own(&["Gallery"], Some("Gallery")));
        assert!(!own(&["Whitechapel Gallery"], None));
        assert!(!own(&["Whitechapel Gallery"], Some(" ")));
        assert!(!own(&[], Some("Whitechapel Gallery")));
        assert!(!own(&["Elsewhere Arts"], Some("Whitechapel Gallery")));
        assert!(!own(
            &["Serpentine North Gallery"],
            Some("Serpentine South Gallery")
        ));
        assert!(!own(&["Tate Modern"], Some("Tate Modern Bankside")));
        assert!(!own(
            &["William Morris Gallery"],
            Some("William Morris Society")
        ));
        assert!(!own(
            &["William Morris Society"],
            Some("William Morris Gallery")
        ));
    }

    #[test]
    fn slugs() {
        assert_eq!(
            slugify("The Photographers' Gallery"),
            "the-photographers-gallery"
        );
        assert_eq!(slugify("V&A South Kensington"), "v-and-a-south-kensington");
        assert_eq!(slugify("Sir John Soane’s Museum"), "sir-john-soanes-museum");
        assert_eq!(
            slugify("Thaddaeus Ropac, Ely House"),
            "thaddaeus-ropac-ely-house"
        );
        assert_eq!(slugify("Galería Élan"), "galeria-elan");
        assert_eq!(slugify("—"), "venue");
        let taken = ["ica", "ica-2"];
        assert_eq!(unique_slug("ica", |s| taken.contains(&s)), "ica-3");
        assert_eq!(unique_slug("tate", |s| taken.contains(&s)), "tate");
    }

    #[test]
    fn postcodes() {
        assert_eq!(
            postcode("65-67 Peckham Road, London SE5 8UH").as_deref(),
            Some("SE5 8UH")
        );
        assert_eq!(
            postcode("39a Canonbury Square, London N1 2AN").as_deref(),
            Some("N1 2AN")
        );
        assert_eq!(
            postcode("1st Floor, 47 Farringdon Road, London EC1M 3JB").as_deref(),
            Some("EC1M 3JB")
        );
        assert_eq!(
            postcode("20 Maresfield Gardens, London, nw3 5sx").as_deref(),
            Some("NW3 5SX")
        );
        assert_eq!(
            postcode("222 Brixton Rd, London SW9 6AH, UK").as_deref(),
            Some("SW9 6AH")
        );
        assert_eq!(postcode("London, London, EC1A, United Kingdom"), None);
        assert_eq!(postcode("11 Bury Street, St James's, London"), None);
        assert_eq!(
            postcode("The Mall, London SW1Y 5AH").as_deref(),
            Some("SW1Y 5AH")
        );
    }

    #[test]
    fn most_common_values() {
        assert_eq!(most_common(["b", "a", "b", " "]), Some("b"));
        assert_eq!(most_common(["b", "a"]), Some("a"));
        assert_eq!(most_common([""]), None);
        assert_eq!(
            most_common_point([(51.5, -0.1), (51.6, -0.2), (51.500001, -0.1)]),
            Some((51.5, -0.1))
        );
        assert_eq!(most_common_point([]), None);
    }

    const PECKHAM: &str = "65-67 Peckham Road, London SE5 8UH";
    const TATE: (f64, f64) = (51.5076, -0.0994);

    fn resolver() -> Resolver {
        Resolver::new([
            ("Institute of Contemporary Arts", Some("ICA")),
            ("CAC", Some("Camden Art Centre")),
            ("Clerkenwell", None),
        ])
    }

    fn venue(id: i64, name: &str) -> VenueRecord {
        VenueRecord {
            id,
            name: name.into(),
            slug: None,
            address: None,
            postcode: None,
            lat: None,
            lng: None,
            borough: None,
            opening_hours: None,
        }
    }

    /// Tate Modern, with nothing left to fill.
    fn tate(id: i64, name: &str, slug: &str) -> VenueRecord {
        VenueRecord {
            slug: Some(slug.into()),
            address: Some("Bankside, London SE1 9TG".into()),
            postcode: Some("SE1 9TG".into()),
            lat: Some(TATE.0),
            lng: Some(TATE.1),
            borough: Some("southwark".into()),
            ..venue(id, name)
        }
    }

    fn event(n: u128, name: &str) -> EventVenueRecord {
        EventVenueRecord {
            id: Uuid::from_u128(n),
            venue_name: Some(name.into()),
            address: None,
            lat: None,
            lng: None,
            venue_id: None,
        }
    }

    fn at(e: EventVenueRecord, (lat, lng): (f64, f64)) -> EventVenueRecord {
        EventVenueRecord {
            lat: Some(lat),
            lng: Some(lng),
            ..e
        }
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn plan_creates_a_venue_from_grouped_events() {
        let point = (51.474, -0.0811);
        let with_address = |e: EventVenueRecord| EventVenueRecord {
            address: Some(PECKHAM.into()),
            ..at(e, point)
        };
        let events = [
            with_address(event(1, "Peckham Arts Hall")),
            with_address(event(2, "The Peckham Arts Hall")),
            event(3, "Peckham Arts Hall"),
            event(4, "Clerkenwell"),
            event(5, "-"),
        ];
        let plan = plan_sync(&[], &events, &[], &resolver());
        let new = Some(VenueRef::New(0));
        assert_eq!(
            plan,
            VenueSyncPlan {
                create: vec![NewVenue {
                    name: "Peckham Arts Hall".into(),
                    address: Some(PECKHAM.into()),
                    point: Some(point),
                }],
                fill: vec![VenueFill {
                    venue: VenueRef::New(0),
                    slug: Some("peckham-arts-hall".into()),
                    address: None,
                    postcode: Some("SE5 8UH".into()),
                    point: None,
                    borough: Some("southwark".into()),
                    hours: None,
                }],
                links: vec![(id(1), new), (id(2), new), (id(3), new)],
                locate: vec![(id(3), 51.474, -0.0811)],
            }
        );
    }

    #[test]
    fn plan_oldest_row_wins_a_shared_key() {
        let venues = [
            tate(1, "Tate Modern", "tate-modern"),
            tate(2, "The Tate Modern", "the-tate-modern"),
        ];
        let events = [
            at(event(1, "Tate Modern"), TATE),
            at(event(2, "The Tate Modern"), TATE),
        ];
        let plan = plan_sync(&venues, &events, &[], &resolver());
        let tate = Some(VenueRef::Existing(1));
        assert_eq!(
            plan,
            VenueSyncPlan {
                links: vec![(id(1), tate), (id(2), tate)],
                ..VenueSyncPlan::default()
            }
        );
    }

    #[test]
    fn plan_gives_unique_slugs() {
        let venues = [
            VenueRecord {
                slug: Some("rooms".into()),
                ..venue(1, "Nowhere")
            },
            venue(2, "Rooms"),
        ];
        let plan = plan_sync(&venues, &[event(1, "Rooms 2")], &[], &resolver());
        let slugs: Vec<(VenueRef, Option<&str>)> = plan
            .fill
            .iter()
            .map(|f| (f.venue, f.slug.as_deref()))
            .collect();
        // Stored venues first, then the new ones, each taking a free slug.
        assert_eq!(
            slugs,
            [
                (VenueRef::Existing(2), Some("rooms-2")),
                (VenueRef::New(0), Some("rooms-2-2")),
            ]
        );
    }

    #[test]
    fn plan_fills_postcode_borough_and_hours() {
        let camden = (51.5513, -0.1885);
        let hours = json!({"mon": "11:00-18:00"});
        let venues = [
            VenueRecord {
                address: Some("Arkwright Road, London NW3 6DG".into()),
                ..venue(1, "Camden Art Centre")
            },
            VenueRecord {
                opening_hours: Some(json!({"tue": "10:00-18:00"})),
                ..tate(2, "Tate Modern", "tate-modern")
            },
        ];
        let events = [
            at(event(1, "Camden Art Centre"), camden),
            at(event(2, "Tate Modern"), TATE),
        ];
        let seeded = [
            VenueHoursRecord {
                name: "CAC".into(),
                opening_hours: hours.clone(),
                hours_source: "venue website".into(),
            },
            VenueHoursRecord {
                name: "Tate Modern".into(),
                opening_hours: json!({"wed": "10:00-18:00"}),
                hours_source: "seed".into(),
            },
        ];
        let plan = plan_sync(&venues, &events, &seeded, &resolver());
        assert_eq!(
            plan.fill,
            [VenueFill {
                venue: VenueRef::Existing(1),
                slug: Some("camden-art-centre".into()),
                address: None,
                postcode: Some("NW3 6DG".into()),
                point: Some(camden),
                borough: Some("camden".into()),
                hours: Some((hours, "venue website".into())),
            }]
        );
    }

    #[test]
    fn plan_unlinks_an_event_whose_name_no_longer_resolves() {
        let events = [EventVenueRecord {
            venue_id: Some(1),
            ..event(1, "Clerkenwell")
        }];
        let plan = plan_sync(
            &[tate(1, "Tate Modern", "tate-modern")],
            &events,
            &[],
            &resolver(),
        );
        assert_eq!(
            plan,
            VenueSyncPlan {
                links: vec![(id(1), None)],
                ..VenueSyncPlan::default()
            }
        );
    }

    #[test]
    fn plan_locates_events_without_coordinates() {
        let linked = |e: EventVenueRecord| EventVenueRecord {
            venue_id: Some(1),
            ..e
        };
        let events = [
            linked(event(1, "Tate Modern")),
            linked(at(event(2, "Tate Modern"), (51.5, -0.1))),
            linked(event(3, "The Tate Modern")),
        ];
        let plan = plan_sync(
            &[tate(1, "Tate Modern", "tate-modern")],
            &events,
            &[],
            &resolver(),
        );
        assert_eq!(
            plan,
            VenueSyncPlan {
                locate: vec![(id(1), TATE.0, TATE.1), (id(3), TATE.0, TATE.1)],
                ..VenueSyncPlan::default()
            }
        );
    }

    #[test]
    fn plan_is_empty_when_already_synced() {
        let venues = [tate(1, "Tate Modern", "tate-modern")];
        let events = [
            EventVenueRecord {
                venue_id: Some(1),
                ..at(event(1, "Tate Modern"), TATE)
            },
            event(2, "Clerkenwell"),
        ];
        assert_eq!(
            plan_sync(&venues, &events, &[], &resolver()),
            VenueSyncPlan::default()
        );
    }

    #[test]
    fn find_venue_matches_through_the_aliases() {
        let rows = [("Institute of Contemporary Arts", 1), ("ICA", 2)];
        let r = resolver();
        assert_eq!(find_venue(&r, "ica", rows, |row| row.0), Some(rows[0]));
        assert_eq!(find_venue(&r, "tate-modern", rows, |row| row.0), None);
    }
}
