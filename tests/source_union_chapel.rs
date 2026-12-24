//! The Union Chapel scraper: snapshot tests over saved HTML fixtures and an
//! end-to-end fetch against wiremock.

mod common;

use chrono::NaiveDate;
use common::fixture;
use musenmingle::config::RateLimitConfig;
use musenmingle::fetch::{FetchContext, RobotsPolicy};
use musenmingle::sources::Source;
use musenmingle::sources::union_chapel::{
    UnionChapel, parse_detail, parse_listing, raw_event, wanted,
};
use reqwest::StatusCode;
use serde_json::Value;
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DIR: &str = "scrapers/union-chapel";
const SITE: &str = "https://unionchapel.org.uk";

/// The in-scope, upcoming cards on 2026-12-24 in listing order, whose
/// pages are all saved.
const SLUGS: &[&str] = &[
    "sunday-jam",
    "britten-sinfonia",
    "an-organ-recital-with-yvette-murphy",
    "an-organ-recital-with-katy-silverman",
    "the-cinematic-orchestra",
    "johns-boys-welsh-male-voice-choir",
];

fn listed_on() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 24).unwrap()
}

fn page(slug: &str) -> String {
    fixture(&format!("{DIR}/{slug}.html"))
}

fn listing() -> String {
    fixture(&format!("{DIR}/whats-on.html"))
}

fn cards() -> Vec<Value> {
    let url = Url::parse(&format!("{SITE}/venue/whats-on")).unwrap();
    parse_listing(&listing(), &url).expect("events")
}

#[test]
fn saved_robots_allow_the_events_pages() {
    let robots = RobotsPolicy::from_response(
        StatusCode::OK,
        fixture(&format!("{DIR}/robots.txt")).as_bytes(),
    );
    for p in ["/venue/whats-on", "/venue/whats-on/sunday-jam"] {
        assert!(
            robots.allowed(&Url::parse(SITE).unwrap().join(p).unwrap()),
            "{p}"
        );
    }
}

/// Why the source emits no images: the host serving all of them disallows
/// every robot.
#[test]
fn the_image_hosts_saved_robots_disallow_images() {
    let robots = RobotsPolicy::from_response(
        StatusCode::OK,
        fixture(&format!("{DIR}/image-host-robots.txt")).as_bytes(),
    );
    let image =
        "https://unionchapel.pazaz.studio/assets/db818aff-9e00-4e29-94f7-5be00afd6d40?width=782";
    assert!(listing().contains("https://unionchapel.pazaz.studio/assets/db818aff-"));
    assert!(!robots.allowed(&Url::parse(image).unwrap()));
}

/// The page's HTML has cards for the first 36 events only; the choir (July)
/// is on its third screen.
#[test]
fn the_listing_reads_every_event_and_keeps_the_arty_upcoming_ones() {
    let cards = cards();
    assert_eq!(cards.len(), 106);
    let slugs: Vec<_> = cards
        .iter()
        .filter(|c| wanted(c, listed_on()))
        .map(|c| c["slug"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(slugs, SLUGS);
    let first = &cards[0];
    assert_eq!(
        first["url"],
        "https://unionchapel.org.uk/venue/whats-on/gong-bath-meditation-with-cathy-eastburn"
    );
    assert_eq!(first["title"], "Gong Bath Meditation with Cathy Eastburn");
    assert_eq!(first["date"], "2027-01-06");
}

#[test]
fn normalised_output_snapshot() {
    let s = UnionChapel::new(SITE.parse().unwrap());
    let out: Vec<_> = cards()
        .iter()
        .filter(|c| wanted(c, listed_on()))
        .map(|card| {
            let slug = card["slug"].as_str().unwrap();
            let detail = parse_detail(&page(slug), slug).expect("event page");
            let raw = raw_event(card, listed_on(), detail);
            match s.normalise(&raw) {
                Ok(event) => serde_json::json!({
                    "source_event_id": raw.source_event_id,
                    "when": raw.payload["detail"]["when"],
                    "event": event,
                }),
                Err(e) => serde_json::json!({
                    "source_event_id": raw.source_event_id,
                    "error": e.to_string(),
                }),
            }
        })
        .collect();
    insta::assert_json_snapshot!("union_chapel_normalised", out);
}

async fn serve_robots(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(fixture(&format!("{DIR}/robots.txt"))),
        )
        .expect(1) // cached for the rest of the run
        .mount(server)
        .await;
}

async fn serve_listing(server: &MockServer, body: String) {
    Mock::given(method("GET"))
        .and(path("/venue/whats-on"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

/// The saved listing with its dates moved so that every card is upcoming
/// whenever the test runs: `wanted` compares them with today.
fn listing_in_the_future() -> String {
    listing().replace("\"2027-", "\"2099-")
}

#[tokio::test]
async fn fetches_the_listing_and_in_scope_event_pages_via_fetch_context() {
    let server = MockServer::start().await;
    serve_robots(&server).await;
    serve_listing(&server, listing_in_the_future()).await;
    for slug in SLUGS {
        Mock::given(method("GET"))
            .and(path(format!("/venue/whats-on/{slug}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(page(slug)))
            .expect(1)
            .mount(&server)
            .await;
    }
    let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
    let s = UnionChapel::new(server.uri().parse().unwrap());
    let raws = s.fetch(&ctx).await.expect("fetch");
    assert!(ctx.take_errors().is_empty());
    let ids: Vec<_> = raws.iter().map(|r| r.source_event_id.as_str()).collect();
    assert_eq!(ids, SLUGS);
    assert_eq!(
        raws[0].source_url.as_deref(),
        Some(format!("{}/venue/whats-on/{}", server.uri(), SLUGS[0]).as_str())
    );
    // robots.txt, the listing and the in-scope event pages only.
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        2 + SLUGS.len()
    );
}

#[tokio::test]
async fn caps_event_page_fetches_and_reports_the_rest() {
    let server = MockServer::start().await;
    serve_robots(&server).await;
    serve_listing(&server, listing_in_the_future()).await;
    Mock::given(method("GET"))
        .and(path(format!("/venue/whats-on/{}", SLUGS[0])))
        .respond_with(ResponseTemplate::new(200).set_body_string(page(SLUGS[0])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/venue/whats-on/{}", SLUGS[1])))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html></html>"))
        .mount(&server)
        .await;
    let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
    let s = UnionChapel::new(server.uri().parse().unwrap()).with_max_details(2);
    let raws = s.fetch(&ctx).await.expect("fetch");
    // Without its page an event has no time, so it is left out.
    assert_eq!(raws.len(), 1);
    assert_eq!(raws[0].source_event_id, SLUGS[0]);
    let errors = ctx.take_errors();
    assert_eq!(errors.len(), SLUGS.len() - 1, "{errors:?}");
    assert!(errors[0].contains("no Nuxt payload"), "{errors:?}");
    assert!(
        errors[1].contains("over the 2 event-page cap"),
        "{errors:?}"
    );
    // robots.txt, the listing and two event pages.
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

/// A listing whose data moved or changed shape must fail loudly, not read
/// as an empty programme.
#[tokio::test]
async fn a_listing_without_events_is_an_error() {
    for (body, reason) in [
        ("<html><body></body></html>", "no Nuxt payload"),
        (
            r#"<script type="application/json" id="__NUXT_DATA__">[{"data":1},[]]</script>"#,
            "no events in the Nuxt payload",
        ),
    ] {
        let server = MockServer::start().await;
        serve_robots(&server).await;
        serve_listing(&server, body.into()).await;
        let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
        let err = UnionChapel::new(server.uri().parse().unwrap())
            .fetch(&ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(reason), "{err}");
    }
}

#[tokio::test]
async fn robots_disallow_blocks_the_scraper() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("User-agent: MuseNMingleBot\nDisallow: /venue/whats-on\n"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/venue/whats-on"))
        .respond_with(ResponseTemplate::new(200).set_body_string("should never be fetched"))
        .expect(0)
        .mount(&server)
        .await;
    let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
    let err = UnionChapel::new(server.uri().parse().unwrap())
        .fetch(&ctx)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("robots.txt disallows"), "{err}");
}
