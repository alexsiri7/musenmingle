//! The Events Calendar platform: snapshot tests over each seeded venue's
//! saved API pages / list view (normalised with the venue's seed `config`),
//! robots.txt checks of the URLs each venue is read from, and end-to-end
//! fetches against wiremock.

mod common;

use common::fixture;
use musenmingle::config::RateLimitConfig;
use musenmingle::fetch::{FetchContext, RobotsPolicy};
use musenmingle::model::{RawEvent, SourceKind};
use musenmingle::repo::SourceRow;
use musenmingle::sources::tec::{PLATFORM, Tec, TecConfig, parse_api_page, parse_list_view};
use musenmingle::sources::{Source, own_venues};
use musenmingle::venues::{Resolver, is_own_venue};
use reqwest::StatusCode;
use serde_json::{Value, json};
use url::Url;
use wiremock::matchers::{method, path, path_regex, query_param, query_param_contains};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SEED: &str = "migrations/20260927400002_seed_tec_venues.sql";
/// Later migrations merging into a seeded row's config.
const CONFIG_UPDATES: &[&str] = &[
    "migrations/20261002000001_tec_bow_arts_categories.sql",
    "migrations/20261003000001_tec_slbi_categories.sql",
    "migrations/20261216100001_tec_own_venues.sql",
    "migrations/20261221000001_tec_bow_arts_event_pages.sql",
    "migrations/20261222000001_tec_chats_palace_workshops.sql",
];
const API_PATH: &str = "/wp-json/tribe/events/v1/events";

fn seed_rows() -> Vec<(String, String, Value)> {
    common::seed_rows(SEED, "tec-", CONFIG_UPDATES)
}

fn seed_row(key: &str) -> (String, Value) {
    let (_, base, config) = seed_rows()
        .into_iter()
        .find(|(k, _, _)| k == key)
        .unwrap_or_else(|| panic!("no seed row {key}"));
    (base, config)
}

fn source(key: &str, base: &str) -> Tec {
    let (_, config) = seed_row(key);
    Tec::from_row(key, base.parse().unwrap(), Some(&config)).unwrap()
}

fn api_page(key: &str, page: u32) -> Vec<RawEvent> {
    api_fixture(&format!("scrapers/{key}/api-page-{page}.json"))
}

fn api_fixture(file: &str) -> Vec<RawEvent> {
    let body: Value = serde_json::from_str(&fixture(file)).unwrap();
    let (items, _) = parse_api_page(&body).unwrap();
    items.into_iter().map(Result::unwrap).collect()
}

fn list_view(key: &str) -> Vec<RawEvent> {
    let (base, _) = seed_row(key);
    let (_, config) = seed_row(key);
    let list_path = config["list_path"].as_str().unwrap();
    let url = Url::parse(&base).unwrap().join(list_path).unwrap();
    parse_list_view(&fixture(&format!("scrapers/{key}/list.html")), &url)
        .into_iter()
        .map(Result::unwrap)
        .collect()
}

fn normalised(key: &str, raws: &[RawEvent]) -> Vec<Value> {
    let (base, _) = seed_row(key);
    let s = source(key, &base);
    raws.iter()
        .map(
            |raw| json!({"id": raw.source_event_id, "event": s.normalise(raw).expect("normalise")}),
        )
        .collect()
}

#[test]
fn every_seeded_config_is_valid() {
    let rows = seed_rows();
    assert_eq!(rows.len(), 7);
    for (key, _, config) in rows {
        TecConfig::from_json(Some(&config)).unwrap_or_else(|e| panic!("{key}: {e}"));
    }
}

/// Every venue that leaves events out says so to the scraper check.
#[test]
fn every_seeded_venue_that_skips_events_has_a_qa_scope() {
    for (key, base, config) in seed_rows() {
        let skips = config.get("default_category").is_none()
            || config
                .get("skip_categories")
                .is_some_and(|s| s != &json!([]));
        if skips {
            assert!(source(&key, &base).qa_scope().is_some(), "{key}");
        }
    }
}

#[test]
fn housmans_api_normalised() {
    let raws = api_page("tec-housmans", 1);
    insta::assert_json_snapshot!(
        "tec_housmans_api_normalised",
        normalised("tec-housmans", &raws)
    );
}

#[test]
fn housmans_jsonld_normalised() {
    let raws = list_view("tec-housmans");
    insta::assert_json_snapshot!(
        "tec_housmans_jsonld_normalised",
        normalised("tec-housmans", &raws)
    );
}

/// Scraper check #99 (#297): a "Free – £42.00" cost is a sliding scale
/// from £0, not £42.
#[test]
fn housmans_qa_2026_10_04_normalised() {
    let raws = api_fixture("scrapers/tec-housmans/qa-2026-10-04.json");
    let events = normalised("tec-housmans", &raws);
    let taj = events
        .iter()
        .find(|e| e["event"]["title"] == "TAJ ALI IN CONVERSATION WITH KOJO KORAM")
        .expect("Taj Ali event");
    assert_eq!(
        taj["event"]["price"],
        json!({"is_free": false, "min": "0", "max": "42.00", "currency": "GBP"})
    );
    insta::assert_json_snapshot!("tec_housmans_qa_2026_10_04_normalised", events);
}

#[test]
fn chats_palace_normalised() {
    let raws = api_page("tec-chats-palace", 1);
    insta::assert_json_snapshot!(
        "tec_chats_palace_normalised",
        normalised("tec-chats-palace", &raws)
    );
}

/// #580: a day workshop the venue also files under music was dropped with
/// its gigs.
#[test]
fn chats_palace_qa_2026_12_22_normalised() {
    let raws = api_fixture("scrapers/tec-chats-palace/qa-2026-12-22.json");
    let events = normalised("tec-chats-palace", &raws);
    let event = |id: &str| {
        &events
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("{id} listed"))["event"]
    };
    let choir = event("/events/honky-tonk-choir-winter-warmer/");
    assert_eq!(choir["title"], "HONKY TONK CHOIR WINTER WARMER");
    assert_eq!(choir["category"], "workshop");
    assert!(event("/events/june-mcdoom/").is_null());
    insta::assert_json_snapshot!("tec_chats_palace_qa_2026_12_22_normalised", events);
}

#[test]
fn select_gallery_normalised() {
    let raws = api_page("tec-select-gallery", 1);
    insta::assert_json_snapshot!(
        "tec_select_gallery_normalised",
        normalised("tec-select-gallery", &raws)
    );
}

/// Scraper check 2026-09-30 (#262): the venue's calendar starts the fair
/// at 18:00, its description's "Wednesday 14 October / Private View
/// 5 – 9pm" at 17:00.
#[test]
fn qa_2026_09_30_page_values() {
    let events = normalised("tec-select-gallery", &api_page("tec-select-gallery", 1));
    let fair = events
        .iter()
        .map(|e| &e["event"])
        .find(|e| e["title"] == "Affordable Art Fair Battersea 2026")
        .expect("fair listed");
    assert_eq!(fair["starts_at"], "2026-10-14T16:00:00Z");
    assert_eq!(fair["ends_at"], "2026-10-18T17:00:00Z");
}

#[test]
fn freud_museum_normalised() {
    let raws = api_page("tec-freud-museum", 1);
    insta::assert_json_snapshot!(
        "tec_freud_museum_normalised",
        normalised("tec-freud-museum", &raws)
    );
}

#[test]
fn cinema_museum_normalised() {
    let mut raws = api_page("tec-cinema-museum", 1);
    raws.extend(api_page("tec-cinema-museum", 2));
    insta::assert_json_snapshot!(
        "tec_cinema_museum_normalised",
        normalised("tec-cinema-museum", &raws)
    );
}

#[test]
fn bow_arts_jsonld_normalised() {
    let raws = list_view("tec-bow-arts");
    insta::assert_json_snapshot!(
        "tec_bow_arts_jsonld_normalised",
        normalised("tec-bow-arts", &raws)
    );
}

/// Each venue's listings lead merges at the venues they name (#500): its
/// row declares them (`sources::own_venues`), or they are its display name.
/// Select Gallery's one listing is an art fair elsewhere.
#[test]
fn listed_venues_are_the_rows_own() {
    let cases = [
        (
            "tec-housmans",
            "Housmans Bookshop",
            api_page("tec-housmans", 1),
        ),
        (
            "tec-chats-palace",
            "Chats Palace",
            api_page("tec-chats-palace", 1),
        ),
        (
            "tec-freud-museum",
            "Freud Museum London",
            api_page("tec-freud-museum", 1),
        ),
        (
            "tec-cinema-museum",
            "The Cinema Museum",
            api_page("tec-cinema-museum", 1),
        ),
        ("tec-bow-arts", "Bow Arts", list_view("tec-bow-arts")),
        (
            "tec-slbi",
            "South London Botanical Institute",
            list_view("tec-slbi"),
        ),
    ];
    let resolver = Resolver::new(std::iter::empty());
    for (key, display_name, raws) in cases {
        let (base, config) = seed_row(key);
        let row = SourceRow {
            id: 1,
            key: key.into(),
            kind: SourceKind::Scraper,
            domain: Url::parse(&base).unwrap().host_str().unwrap().into(),
            base_url: base,
            interval_minutes: 1440,
            enabled: true,
            last_run_at: None,
            platform: Some(PLATFORM.into()),
            config: Some(config),
            may_be_empty: false,
            display_name: Some(display_name.into()),
        };
        let mut own = own_venues(&row);
        own.extend(row.display_name);
        let events: Vec<Value> = normalised(key, &raws)
            .into_iter()
            .map(|e| e["event"].clone())
            .filter(|e| !e.is_null())
            .collect();
        assert!(!events.is_empty(), "{key}");
        for e in events {
            let venue = e["venue_name"].as_str();
            assert!(is_own_venue(&resolver, &own, venue), "{key}: {venue:?}");
        }
    }
}

#[test]
fn slbi_jsonld_normalised() {
    let raws = list_view("tec-slbi");
    insta::assert_json_snapshot!("tec_slbi_jsonld_normalised", normalised("tec-slbi", &raws));
}

/// Scraper check 2026-10-01 (#267): events whose text matches no category
/// keyword were dropped; they are kept as community events, and keywords
/// still win over the default.
#[test]
fn slbi_qa_2026_10_01_kept() {
    let events = normalised("tec-slbi", &list_view("tec-slbi"));
    assert_eq!(events.len(), 7);
    assert!(events.iter().all(|e| !e["event"].is_null()));
    let category = |title: &str| -> Vec<&Value> {
        events
            .iter()
            .map(|e| &e["event"])
            .filter(|e| e["title"].as_str().unwrap().starts_with(title))
            .map(|e| &e["category"])
            .collect()
    };
    assert_eq!(category("Mushroom University"), ["community", "community"]);
    assert_eq!(category("SLBI Open Evening"), ["community"]);
    assert_eq!(
        category("Harvest Festival: A Family Celebration of Plants"),
        ["community"]
    );
    assert_eq!(category("Botanical Cyanotype Workshop"), ["workshop"]);
    assert_eq!(category("Photomonth at the SLBI"), ["exhibition"]);
}

#[test]
fn ids_survive_a_switch_between_api_and_list_view() {
    let api: Vec<String> = api_page("tec-housmans", 1)
        .into_iter()
        .map(|r| r.source_event_id)
        .collect();
    let list: Vec<String> = list_view("tec-housmans")
        .into_iter()
        .map(|r| r.source_event_id)
        .collect();
    assert!(!list.is_empty());
    assert!(
        list.iter().all(|id| api.contains(id)),
        "{list:?} vs {api:?}"
    );
}

#[test]
fn saved_robots_allow_what_each_venue_reads() {
    for (key, base, config) in seed_rows() {
        let robots = RobotsPolicy::from_response(
            StatusCode::OK,
            fixture(&format!("scrapers/{key}/robots.txt")).as_bytes(),
        );
        let base = Url::parse(&base).unwrap();
        let api = base
            .join(&format!(
                "{API_PATH}?ends_after=2026-09-26&per_page=50&page=1"
            ))
            .unwrap();
        match config.get("api_path") {
            Some(Value::Null) => assert!(!robots.allowed(&api), "{key}: API is allowed after all"),
            _ => assert!(robots.allowed(&api), "{key}: {api}"),
        }
        if let Some(list_path) = config.get("list_path").and_then(Value::as_str) {
            let list = base.join(list_path).unwrap();
            assert!(robots.allowed(&list), "{key}: {list}");
        }
    }
}

async fn mount_open_robots(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string("User-agent: *\nAllow: /\n"))
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_api_page(server: &MockServer, page: u32, body: String, expect: u64) {
    Mock::given(method("GET"))
        .and(path(API_PATH))
        .and(query_param("page", page.to_string()))
        .and(query_param("per_page", "50"))
        .and(query_param_contains("ends_after", "-"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .expect(expect)
        .mount(server)
        .await;
}

async fn mount_status(server: &MockServer, at: &str, status: u16, expect: u64) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(status))
        .expect(expect)
        .mount(server)
        .await;
}

async fn mount_list(server: &MockServer, at: &str, body: String, expect: u64) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .expect(expect)
        .mount(server)
        .await;
}

fn ctx() -> FetchContext {
    FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap()
}

fn tec(server: &MockServer, config: Value) -> Tec {
    Tec::from_row("tec-test", server.uri().parse().unwrap(), Some(&config)).unwrap()
}

fn ids(raws: &[RawEvent]) -> Vec<String> {
    raws.iter().map(|r| r.source_event_id.clone()).collect()
}

#[tokio::test]
async fn follows_api_pages_via_fetch_context() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    for page in [1, 2] {
        let body = fixture(&format!("scrapers/tec-cinema-museum/api-page-{page}.json"));
        mount_api_page(&server, page, body, 1).await;
    }
    let ctx = ctx();
    let (_, config) = seed_row("tec-cinema-museum");
    let s = tec(&server, config);
    let raws = s.fetch(&ctx).await.expect("fetch");
    assert!(ctx.take_errors().is_empty());
    let mut want = api_page("tec-cinema-museum", 1);
    want.extend(api_page("tec-cinema-museum", 2));
    assert_eq!(ids(&raws), ids(&want));
    for raw in &raws {
        s.normalise(raw).expect("normalise");
    }
}

#[tokio::test]
async fn api_pages_are_capped() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    for page in 1..=3 {
        let body = json!({"events": [{"url": format!("https://venue.example/event/e{page}/"),
                                      "title": "E"}],
                          "total": 10, "total_pages": 10});
        mount_api_page(&server, page, body.to_string(), 1).await;
    }
    mount_api_page(&server, 4, "{}".into(), 0).await;
    let raws = tec(&server, json!({})).fetch(&ctx()).await.expect("fetch");
    assert_eq!(ids(&raws), ["/event/e1/", "/event/e2/", "/event/e3/"]);
}

#[tokio::test]
async fn a_failed_later_page_keeps_what_was_fetched() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    let body = fixture("scrapers/tec-cinema-museum/api-page-1.json");
    mount_api_page(&server, 1, body, 1).await;
    mount_status(&server, API_PATH, 500, 1).await;
    let ctx = ctx();
    let raws = tec(&server, json!({})).fetch(&ctx).await.expect("fetch");
    assert_eq!(ids(&raws), ids(&api_page("tec-cinema-museum", 1)));
    let errors = ctx.take_errors();
    assert!(
        errors.len() == 1 && errors[0].contains("API page 2") && errors[0].contains("HTTP 500"),
        "{errors:?}"
    );
}

#[tokio::test]
async fn a_malformed_later_page_keeps_what_was_fetched() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    let body = fixture("scrapers/tec-cinema-museum/api-page-1.json");
    mount_api_page(&server, 1, body, 1).await;
    mount_api_page(&server, 2, r#"{"message": "busy"}"#.into(), 1).await;
    let ctx = ctx();
    let raws = tec(&server, json!({})).fetch(&ctx).await.expect("fetch");
    assert_eq!(ids(&raws), ids(&api_page("tec-cinema-museum", 1)));
    let errors = ctx.take_errors();
    assert!(
        errors.len() == 1 && errors[0].contains("API page 2") && errors[0].contains("no events"),
        "{errors:?}"
    );
}

#[tokio::test]
async fn an_empty_programme_is_not_an_error() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    let body = json!({"events": [], "total": 0, "total_pages": 0});
    mount_api_page(&server, 1, body.to_string(), 1).await;
    let raws = tec(&server, json!({})).fetch(&ctx()).await.expect("fetch");
    assert!(raws.is_empty());
}

#[tokio::test]
async fn falls_back_to_the_list_view_when_the_api_is_off() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    mount_status(&server, API_PATH, 404, 1).await;
    let html = fixture("scrapers/tec-housmans/list.html");
    mount_list(&server, "/events/", html, 1).await;
    let (_, config) = seed_row("tec-housmans");
    let raws = tec(&server, config).fetch(&ctx()).await.expect("fetch");
    assert_eq!(ids(&raws), ids(&list_view("tec-housmans")));
}

async fn mount_html(server: &MockServer, at: &str, status: u16, expect: u64) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(
            ResponseTemplate::new(status)
                .set_body_raw("<!DOCTYPE html><html></html>", "text/html; charset=UTF-8"),
        )
        .expect(expect)
        .mount(server)
        .await;
}

#[tokio::test]
async fn an_html_api_response_falls_back_to_the_list_view() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    mount_html(&server, API_PATH, 200, 1).await;
    let html = fixture("scrapers/tec-housmans/list.html");
    mount_list(&server, "/events/", html, 1).await;
    let (_, config) = seed_row("tec-housmans");
    let raws = tec(&server, config).fetch(&ctx()).await.expect("fetch");
    assert_eq!(ids(&raws), ids(&list_view("tec-housmans")));
}

/// #401: the Cinema Museum has no list view to fall back to.
#[tokio::test]
async fn a_bot_challenge_without_a_list_view_is_an_error() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    mount_html(&server, API_PATH, 202, 1).await;
    let err = tec(&server, json!({}))
        .fetch(&ctx())
        .await
        .expect_err("challenged");
    assert!(
        err.to_string().contains("possible anti-bot challenge"),
        "{err}"
    );
}

#[tokio::test]
async fn list_only_venues_never_call_the_api() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    mount_status(&server, API_PATH, 200, 0).await;
    let html = fixture("scrapers/tec-bow-arts/list.html");
    mount_list(&server, "/bow-arts-events/", html, 1).await;
    let (_, config) = seed_row("tec-bow-arts");
    let raws = tec(&server, config).fetch(&ctx()).await.expect("fetch");
    assert_eq!(ids(&raws), ids(&list_view("tec-bow-arts")));
}

/// Scraper check 2026-12-21 (#578): the walk "Pictures and the Past" is
/// listed at Royal Albert Wharf (E16 2QP) but its page gives a meeting
/// point elsewhere (E16 2GU), its venue then, and "Forest Bathing in Lesnes Abbey Woods"
/// has no JSON-LD location while its card is filed at the Lakeside Centre
/// like four other events. Bow Arts' pages use TEC's block editor.
#[tokio::test]
async fn bow_arts_qa_2026_12_21() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    let list = fixture("scrapers/tec-bow-arts/qa-2026-12-21.html");
    mount_list(&server, "/bow-arts-events/", list, 1).await;
    let walk = "/event/pictures-and-the-past-a-royal-docks-photography-walk/";
    let page = fixture("scrapers/tec-bow-arts/qa-2026-12-21-2.html");
    mount_list(&server, walk, page, 1).await;
    let forest = "/event/bow-skills-workshop-thamesmead-forest-bathing-in-lesnes-abbey-woods/";
    let page = fixture("scrapers/tec-bow-arts/qa-2026-12-21-3.html");
    mount_list(&server, forest, page, 1).await;
    let other = r#"<div id="tribe-events-content" class="tribe-blocks-editor">
        <div class="tribe_events"><p>About the event.</p></div></div>"#;
    Mock::given(method("GET"))
        .and(path_regex("^/event/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(other))
        .with_priority(10)
        .expect(11)
        .mount(&server)
        .await;
    let (_, config) = seed_row("tec-bow-arts");
    let ctx = ctx();
    let raws = tec(&server, config).fetch(&ctx).await.expect("fetch");
    assert_eq!(ctx.take_errors(), Vec::<String>::new());

    let events = normalised("tec-bow-arts", &raws);
    insta::assert_json_snapshot!("tec_bow_arts_qa_2026_12_21", events);
    let event = |title: &str| {
        events
            .iter()
            .map(|e| &e["event"])
            .find(|e| e["title"].as_str().is_some_and(|t| t.contains(title)))
            .unwrap_or_else(|| panic!("{title} listed"))
    };
    let walk = event("Pictures and the Past");
    assert_eq!(walk["venue_name"], "Well Bean Café");
    assert_eq!(
        walk["address"],
        "Well Bean Café 1-2 Upper Dock Walk, London E16 2GU"
    );
    assert!(walk["lat"].is_null());
    let forest = event("Forest Bathing in Lesnes Abbey Woods");
    assert_eq!(forest["venue_name"], "Lakeside Centre");
    assert_eq!(forest["address"], "Lakeside Centre, London, SE2 9AN");
    assert_eq!(forest["starts_at"], "2027-03-06T11:00:00Z");
    let online: Vec<&str> = events
        .iter()
        .filter(|e| e["event"].is_null())
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        online,
        [
            "/event/bow-skills-talk-online-money-matters-building-your-financial-toolkit-as-an-artist-with-opus-gold/",
            "/event/bow-skills-workshop-thamesmead-money-matters-reframing-finances-and-managing-your-money-with-sally-moussawi/",
        ]
    );
}

/// Scraper check 2026-10-30 (#385): the list view gives the four-day
/// course "Green Futures: ROOT" as its first day only, with its description
/// cut short; the event page prints every session, the last "Saturday 21st
/// November 1-4pm". Only events whose description is cut have their page
/// fetched.
#[tokio::test]
async fn slbi_qa_2026_10_30_page_values() {
    let server = slbi_qa_2026_10_30_server().await;
    let seed = fixture("scrapers/tec-slbi/qa-2026-10-30-3.html");
    mount_list(&server, "/event/green-futures-seed/", seed, 1).await;
    let root = fixture("scrapers/tec-slbi/qa-2026-10-30-2.html");
    mount_list(&server, "/event/green-futures-root/", root, 1).await;
    for uncut in [
        "/event/mushroom-university-10/",
        "/event/mushroom-university-11/",
    ] {
        mount_status(&server, uncut, 200, 0).await;
    }
    let (_, config) = seed_row("tec-slbi");
    let ctx = ctx();
    let raws = tec(&server, config).fetch(&ctx).await.expect("fetch");
    assert_eq!(ctx.take_errors(), Vec::<String>::new());

    let events = normalised("tec-slbi", &raws);
    insta::assert_json_snapshot!("tec_slbi_qa_2026_10_30", events);
    let event = |title: &str| {
        events
            .iter()
            .map(|e| &e["event"])
            .find(|e| e["title"] == title)
            .unwrap_or_else(|| panic!("{title} listed"))
    };
    let root = event("Green Futures: ROOT");
    assert_eq!(root["starts_at"], "2026-11-18T11:00:00Z");
    assert_eq!(root["ends_at"], "2026-11-21T16:00:00Z");
    assert_eq!(root["sessions"].as_array().map(Vec::len), Some(4));
    let seed = event("Green Futures: SEED");
    assert_eq!(seed["ends_at"], "2026-11-05T16:00:00Z");
    assert!(seed.get("sessions").is_none());
}

#[tokio::test]
async fn a_failed_event_page_is_reported_and_the_event_kept() {
    let server = slbi_qa_2026_10_30_server().await;
    mount_status(&server, "/event/green-futures-root/", 404, 1).await;
    let seed = fixture("scrapers/tec-slbi/qa-2026-10-30-3.html");
    mount_list(&server, "/event/green-futures-seed/", seed, 1).await;
    let (_, config) = seed_row("tec-slbi");
    let ctx = ctx();
    let raws = tec(&server, config).fetch(&ctx).await.expect("fetch");
    let errors = ctx.take_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("/event/green-futures-root/"),
        "{errors:?}"
    );
    let events = normalised("tec-slbi", &raws);
    let root = events
        .iter()
        .map(|e| &e["event"])
        .find(|e| e["title"] == "Green Futures: ROOT")
        .expect("kept");
    assert_eq!(root["ends_at"], "2026-11-18T16:00:00Z");
}

#[tokio::test]
async fn an_event_page_without_a_description_is_reported() {
    let server = slbi_qa_2026_10_30_server().await;
    let moved = "<html><body><h1>Page moved</h1></body></html>".to_string();
    mount_list(&server, "/event/green-futures-root/", moved, 1).await;
    let seed = fixture("scrapers/tec-slbi/qa-2026-10-30-3.html");
    mount_list(&server, "/event/green-futures-seed/", seed, 1).await;
    let (_, config) = seed_row("tec-slbi");
    let ctx = ctx();
    let raws = tec(&server, config).fetch(&ctx).await.expect("fetch");
    let errors = ctx.take_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("/event/green-futures-root/: no event description"),
        "{errors:?}"
    );
    let events = normalised("tec-slbi", &raws);
    let root = events
        .iter()
        .map(|e| &e["event"])
        .find(|e| e["title"] == "Green Futures: ROOT")
        .expect("kept");
    assert_eq!(root["ends_at"], "2026-11-18T16:00:00Z");
}

/// A server with open robots.txt and SLBI's list view of 2026-10-30.
async fn slbi_qa_2026_10_30_server() -> MockServer {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    let list = fixture("scrapers/tec-slbi/qa-2026-10-30.html");
    mount_list(&server, "/events/", list, 1).await;
    server
}

#[tokio::test]
async fn api_off_without_a_list_view_is_an_error() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    mount_status(&server, API_PATH, 404, 1).await;
    let err = tec(&server, json!({})).fetch(&ctx()).await.unwrap_err();
    assert!(err.to_string().contains("HTTP 404"), "{err}");
}

#[tokio::test]
async fn server_errors_do_not_fall_back() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    mount_status(&server, API_PATH, 500, 1).await;
    mount_list(&server, "/events/", "unused".into(), 0).await;
    let err = tec(&server, json!({"list_path": "/events/"}))
        .fetch(&ctx())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("HTTP 500"), "{err}");
}

/// #482: TEC's "There are no upcoming events." page is an empty programme.
#[tokio::test]
async fn an_empty_list_view_is_not_an_error() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    mount_status(&server, API_PATH, 200, 0).await;
    let html = fixture("scrapers/tec-slbi/list-empty-2026-12-14.html");
    mount_list(&server, "/events/", html, 1).await;
    let (_, config) = seed_row("tec-slbi");
    let raws = tec(&server, config).fetch(&ctx()).await.expect("fetch");
    assert!(raws.is_empty());
}

#[tokio::test]
async fn an_empty_list_view_after_the_api_is_off_is_not_an_error() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    mount_status(&server, API_PATH, 404, 1).await;
    let html = fixture("scrapers/tec-slbi/list-empty-2026-12-14.html");
    mount_list(&server, "/events/", html, 1).await;
    let raws = tec(&server, json!({"list_path": "/events/"}))
        .fetch(&ctx())
        .await
        .expect("fetch");
    assert!(raws.is_empty());
}

#[tokio::test]
async fn event_rows_without_json_ld_are_an_error() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    let html = r#"<html><body>
        <div class="tribe-events-c-messages__message tribe-events-c-messages__message--notice">x</div>
        <article class="tribe-events-calendar-list__event">Talk</article>
        </body></html>"#
        .to_string();
    mount_list(&server, "/events/", html, 1).await;
    let err = tec(&server, json!({"api_path": null, "list_path": "/events/"}))
        .fetch(&ctx())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no Event JSON-LD"), "{err}");
}

/// Markup without TEC's empty-state notice is breakage, not an empty programme.
#[tokio::test]
async fn a_list_view_without_events_is_an_error() {
    let server = MockServer::start().await;
    mount_open_robots(&server).await;
    let html = "<html><body><h1>Events</h1></body></html>".to_string();
    mount_list(&server, "/events/", html, 1).await;
    let err = tec(&server, json!({"api_path": null, "list_path": "/events/"}))
        .fetch(&ctx())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no Event JSON-LD"), "{err}");
}

#[tokio::test]
async fn robots_disallow_blocks_the_source() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("User-agent: MuseNMingleBot\nDisallow: /\n"),
        )
        .mount(&server)
        .await;
    mount_status(&server, API_PATH, 200, 0).await;
    mount_list(&server, "/events/", "unused".into(), 0).await;
    let err = tec(&server, json!({"list_path": "/events/"}))
        .fetch(&ctx())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("robots.txt disallows"), "{err}");
}
