//! Barbican scraper: snapshot tests over saved HTML fixtures and an
//! end-to-end fetch against wiremock.
//!
//! The listings link to ~140 events at ~150 KB each, so only a representative
//! set of detail pages is saved (every category, every skip reason, and the
//! same slug under two years); the fetch test serves 404 for the rest.

mod common;

use common::fixture;
use musenmingle::config::RateLimitConfig;
use musenmingle::fetch::FetchContext;
use musenmingle::sources::Source;
use musenmingle::sources::barbican::{
    Barbican, MAX_DETAIL_PAGES_PER_LISTING, MAX_LISTING_PAGES, parse_detail, parse_listing,
};
use std::collections::BTreeMap;
use url::Url;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DIR: &str = "scrapers/barbican";
const SITE: &str = "https://www.barbican.org.uk";

/// Listing fixtures in crawl order: (art form, page number, file stem).
const LISTINGS: &[(&str, u32, &str)] = &[
    ("art-design", 0, "art-design"),
    ("art-design", 1, "art-design-page-1"),
    ("talks-events", 0, "talks-events"),
    ("talks-events", 1, "talks-events-page-1"),
    ("talks-events", 2, "talks-events-page-2"),
    ("classical-music", 0, "classical-music"),
    ("classical-music", 1, "classical-music-page-1"),
    ("contemporary-music", 0, "contemporary-music"),
    ("contemporary-music", 1, "contemporary-music-page-1"),
    ("contemporary-music", 2, "contemporary-music-page-2"),
];

/// What a run over the listing fixtures requests.
struct Crawl {
    /// Whether each of [`LISTINGS`] is fetched.
    fetched: Vec<bool>,
    /// Detail paths, in fetch order.
    paths: Vec<String>,
    /// Whether some listing stopped at its quota with a next page left.
    cut: bool,
}

/// A listing stops paginating once it has added its quota of new events.
fn crawl() -> Crawl {
    let mut fetched = Vec::new();
    let mut cut = false;
    let mut paths: Vec<String> = Vec::new();
    let mut current = "";
    let (mut added, mut done) = (0, false);
    for (form, _, stem) in LISTINGS {
        if *form != current {
            current = form;
            (added, done) = (0, false);
        }
        fetched.push(!done);
        if done {
            continue;
        }
        let page = parse_listing(&fixture(&format!("{DIR}/{stem}.html")));
        for p in page.event_paths {
            if added < MAX_DETAIL_PAGES_PER_LISTING && !paths.contains(&p) {
                paths.push(p);
                added += 1;
            }
        }
        let full = added == MAX_DETAIL_PAGES_PER_LISTING;
        cut |= full && page.next_page.is_some();
        done = full || page.next_page.is_none();
    }
    Crawl {
        fetched,
        paths,
        cut,
    }
}

/// `<year>/<slug>` of every saved detail page, sorted.
fn detail_ids() -> Vec<String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(DIR)
        .join("detail");
    let mut ids = Vec::new();
    for year in std::fs::read_dir(dir).unwrap() {
        let year = year.unwrap().path();
        let y = year.file_name().unwrap().to_string_lossy().into_owned();
        for page in std::fs::read_dir(&year).unwrap() {
            let stem = page.unwrap().path();
            ids.push(format!(
                "{y}/{}",
                stem.file_stem().unwrap().to_string_lossy()
            ));
        }
    }
    ids.sort();
    ids
}

fn detail_html(id: &str) -> String {
    fixture(&format!("{DIR}/detail/{id}.html"))
}

fn event_path(id: &str) -> String {
    let (year, slug) = id.split_once('/').unwrap();
    format!("/whats-on/{year}/event/{slug}")
}

/// Card image of every listed event path, from all listing fixtures.
fn listing_images() -> BTreeMap<String, String> {
    let mut images = BTreeMap::new();
    for (_, _, stem) in LISTINGS {
        for (path, image) in parse_listing(&fixture(&format!("{DIR}/{stem}.html"))).image_urls {
            images.entry(path).or_insert(image);
        }
    }
    images
}

/// Card title of every listed event path, from all listing fixtures.
fn listing_titles() -> BTreeMap<String, String> {
    let mut titles = BTreeMap::new();
    for (_, _, stem) in LISTINGS {
        for (path, title) in parse_listing(&fixture(&format!("{DIR}/{stem}.html"))).titles {
            titles.entry(path).or_insert(title);
        }
    }
    titles
}

fn scraper() -> Barbican {
    Barbican::new(SITE.parse().unwrap())
}

#[test]
fn listing_snapshot() {
    let pages: Vec<_> = LISTINGS
        .iter()
        .map(|(_, _, stem)| {
            serde_json::json!({
                "fixture": stem,
                "page": parse_listing(&fixture(&format!("{DIR}/{stem}.html"))),
            })
        })
        .collect();
    insta::assert_json_snapshot!("barbican_listing", pages);
}

#[test]
fn normalised_output_snapshot() {
    let s = scraper();
    let images = listing_images();
    let titles = listing_titles();
    let mut out = Vec::new();
    for id in detail_ids() {
        let url: Url = format!("{SITE}{}", event_path(&id)).parse().unwrap();
        let image = images.get(&event_path(&id)).map(String::as_str);
        let title = titles.get(&event_path(&id)).map(String::as_str);
        let raw = parse_detail(&detail_html(&id), &url, image, title).expect("detail parses");
        assert_eq!(raw.source_event_id, id);
        out.push(serde_json::json!({
            "id": id,
            "payload": raw.payload,
            "event": s.normalise(&raw).expect("normalise"),
        }));
    }
    insta::assert_json_snapshot!("barbican_normalised", out);
}

#[test]
fn normalised_titles_follow_the_listing() {
    // Scraper check #251: the venue's title, not the detail page's h1.
    let s = scraper();
    let images = listing_images();
    let titles = listing_titles();
    for (id, expected) in [
        (
            "2025/concrete-and-clay-archiving-the-barbican",
            "Concrete and Clay: Archiving the Barbican",
        ),
        (
            "2026/an-evening-with-fran-lebowitz",
            "An Evening with Fran Lebowitz",
        ),
        (
            "2026/architecture-on-stage-walters-and-cohen",
            "Architecture on Stage: Walters and Cohen",
        ),
        (
            "2026/architecture-on-stage-worofila",
            "Architecture on Stage: Worofila",
        ),
        (
            "2026/robert-ryman-the-real-thing",
            "Robert Ryman: The Real Thing",
        ),
    ] {
        let path = event_path(id);
        let url: Url = format!("{SITE}{path}").parse().unwrap();
        let raw = parse_detail(
            &detail_html(id),
            &url,
            images.get(&path).map(String::as_str),
            titles.get(&path).map(String::as_str),
        )
        .expect("detail parses");
        let event = s.normalise(&raw).expect("normalise").expect("in scope");
        assert_eq!(event.title, expected, "{id}");
    }

    // A card title cut short ("…Curatorial Assistant...") leaves the h1.
    let path = event_path("2026/robert-ryman-exhibition-tour-with-curatorial-assistant");
    assert_eq!(titles.get(&path), None);
    let url: Url = format!("{SITE}{path}").parse().unwrap();
    let raw = parse_detail(
        &detail_html("2026/robert-ryman-exhibition-tour-with-curatorial-assistant"),
        &url,
        None,
        None,
    )
    .expect("detail parses");
    assert_eq!(
        raw.payload["title"],
        "Exhibition Tour with Curatorial Assistant Amber Li"
    );
}

#[test]
fn an_off_site_partner_symposium_is_out_of_scope() {
    // Scraper check #345: tagged Art & design only, a single slot, and held
    // at The Courtauld, not the Barbican.
    let id = "2026/robert-ryman-a-new-way-of-seeing-courtauld-symposium";
    let path = event_path(id);
    let url: Url = format!("{SITE}{path}").parse().unwrap();
    let raw = parse_detail(
        &detail_html(id),
        &url,
        listing_images().get(&path).map(String::as_str),
        listing_titles().get(&path).map(String::as_str),
    )
    .expect("detail parses");
    assert_eq!(raw.payload["art_forms"], serde_json::json!(["art-design"]));
    assert!(scraper().normalise(&raw).expect("normalise").is_none());
}

#[test]
fn front_controller_card_links_are_kept_under_the_clean_path() {
    // Scraper check #551: most of these cards link to
    // `/index%2ephp/whats-on/…`.
    let page = parse_listing(&fixture(&format!("{DIR}/qa-2026-12-18.html")));
    for id in [
        "2026/yuko-mohri-in-concert",
        "2026/robert-ryman-the-real-thing",
        "2027/architecture-on-stage-peter-apps",
        "2027/architecture-on-stage-onkruid",
        "2027/uprising-in-the-wake",
        "2027/ryman-in-rhythm-soweto-kinch",
    ] {
        let path = event_path(id);
        assert!(page.event_paths.contains(&path), "{id} is not listed");
        assert!(page.titles.contains_key(&path), "{id} has no title");
    }
    assert!(page.event_paths.iter().all(|p| p.starts_with("/whats-on/")));
}

#[test]
fn every_detail_fixture_is_linked_from_a_listing() {
    let linked: Vec<String> = LISTINGS
        .iter()
        .flat_map(|(_, _, stem)| parse_listing(&fixture(&format!("{DIR}/{stem}.html"))).event_paths)
        .collect();
    for id in detail_ids() {
        assert!(
            linked.contains(&event_path(&id)),
            "{id} is not on any listing"
        );
    }
}

#[test]
fn every_listed_event_has_a_jpeg_card_image() {
    let images = listing_images();
    for (_, _, stem) in LISTINGS {
        for path in parse_listing(&fixture(&format!("{DIR}/{stem}.html"))).event_paths {
            let image = images
                .get(&path)
                .unwrap_or_else(|| panic!("{path}: no image"));
            assert!(
                image.starts_with(&format!(
                    "{SITE}/sites/default/files/styles/event_listing_small_jpg/"
                )),
                "{path}: {image}"
            );
        }
    }
}

#[tokio::test]
async fn fetches_paginated_listings_and_details_via_fetch_context() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(fixture(&format!("{DIR}/robots.txt"))),
        )
        .expect(1) // cached for the rest of the run
        .mount(&server)
        .await;
    // Unsaved next pages are unmocked: requesting one fails the fetch.
    let crawl = crawl();
    assert!(crawl.cut, "fixtures should exercise the per-listing quota");
    let requested = &crawl.paths;
    for ((form, page, stem), fetched) in LISTINGS.iter().zip(crawl.fetched) {
        let body = fixture(&format!("{DIR}/{stem}.html"));
        let listing = Mock::given(method("GET")).and(path(format!("/whats-on/{form}")));
        let listing = if *page == 0 {
            listing.and(query_param_is_missing("page"))
        } else {
            listing.and(query_param("page", page.to_string()))
        };
        listing
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(u64::from(fetched))
            .mount(&server)
            .await;
    }
    let ids = detail_ids();
    let mut expected_ids = Vec::new();
    for id in &ids {
        let p = event_path(id);
        let fetched = requested.contains(&p);
        if fetched {
            expected_ids.push(id.clone());
        }
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_string(detail_html(id)))
            .expect(u64::from(fetched))
            .mount(&server)
            .await;
    }

    let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
    let s = Barbican::new(server.uri().parse().unwrap());
    let raws = s.fetch(&ctx).await.expect("fetch");

    // Linked pages without a fixture got wiremock's 404: soft errors.
    let errors = ctx.take_errors();
    let missing: Vec<&String> = requested
        .iter()
        .filter(|p| !ids.iter().any(|id| event_path(id) == **p))
        .collect();
    assert_eq!(errors.len(), missing.len(), "{errors:?}");
    for p in missing {
        assert!(
            errors.iter().any(|e| e.starts_with(&format!("{p}: "))),
            "no error for {p}: {errors:?}"
        );
    }
    let site = server.uri();
    let images = listing_images();
    let titles = listing_titles();
    for raw in &raws {
        let path = event_path(&raw.source_event_id);
        let expected = format!("{site}{path}");
        assert_eq!(raw.source_url.as_deref(), Some(expected.as_str()));
        assert_eq!(
            raw.payload["image_url"].as_str(),
            images.get(&path).map(String::as_str),
            "{path}: the listing card's JPEG, not the AVIF og:image"
        );
        assert_eq!(
            raw.payload["listing_title"].as_str(),
            titles.get(&path).map(String::as_str),
            "{path}"
        );
    }
    let mut got: Vec<String> = raws.into_iter().map(|r| r.source_event_id).collect();
    got.sort();
    assert_eq!(got, expected_ids);
}

#[test]
fn the_fetch_timeout_covers_a_full_crawl_at_the_default_rate_limit() {
    // Robots.txt, then per listing 5 pages and 30 detail pages, 2 s apart,
    // plus a margin: above the 300 s default, so the runner uses it.
    assert_eq!(
        scraper().fetch_timeout(),
        Some(std::time::Duration::from_secs(342))
    );
}

#[tokio::test]
async fn robots_disallow_blocks_the_scraper() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("User-agent: MuseNMingleBot\nDisallow: /whats-on\n"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/whats-on/art-design"))
        .respond_with(ResponseTemplate::new(200).set_body_string("should never be fetched"))
        .expect(0)
        .mount(&server)
        .await;
    let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
    let s = Barbican::new(server.uri().parse().unwrap());
    let err = s.fetch(&ctx).await.unwrap_err().to_string();
    assert!(err.contains("robots.txt disallows"), "{err}");
}

#[tokio::test]
async fn empty_listings_are_an_error() {
    // Only a series hub card: a template change must reach the health
    // checker instead of producing clean, empty runs.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(fixture(&format!("{DIR}/robots.txt"))),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<html><body><article class="listing--event"><a class="search-listing__link" href="/whats-on/2026/series/some-series"></a></article></body></html>"#,
        ))
        .expect(4)
        .mount(&server)
        .await;
    let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
    let s = Barbican::new(server.uri().parse().unwrap());
    let err = s.fetch(&ctx).await.unwrap_err().to_string();
    assert!(err.contains("no event links"), "{err}");
}

#[tokio::test]
async fn listing_pagination_stops_at_the_page_cap() {
    // Every listing page links to a further one; the page past the cap must
    // never be requested.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(fixture(&format!("{DIR}/robots.txt"))),
        )
        .mount(&server)
        .await;
    let forms = [
        "art-design",
        "talks-events",
        "classical-music",
        "contemporary-music",
    ];
    for form in forms {
        for page in 0..=MAX_LISTING_PAGES {
            let body = format!(
                r#"<html><body>
                <article class="listing--event"><a class="search-listing__link" href="/whats-on/2026/event/{form}-{page}"></a></article>
                <div class="pager"><a rel="next" href="?page={}">Load More</a></div>
                </body></html>"#,
                page + 1
            );
            let listing = Mock::given(method("GET")).and(path(format!("/whats-on/{form}")));
            let listing = if page == 0 {
                listing.and(query_param_is_missing("page"))
            } else {
                listing.and(query_param("page", page.to_string()))
            };
            listing
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .expect(u64::from(page < MAX_LISTING_PAGES))
                .mount(&server)
                .await;
        }
    }

    let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
    let s = Barbican::new(server.uri().parse().unwrap());
    let raws = s.fetch(&ctx).await.expect("fetch");

    // Detail pages are unmocked (404), so each collected event is one error.
    assert!(raws.is_empty());
    assert_eq!(ctx.take_errors().len(), forms.len() * MAX_LISTING_PAGES);
}

#[tokio::test]
async fn a_cross_listed_event_keeps_its_first_card_image_and_title() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(fixture(&format!("{DIR}/robots.txt"))),
        )
        .mount(&server)
        .await;
    let id = "2026/robert-ryman-the-real-thing";
    for (form, image, title) in [
        ("art-design", "first.jpg", "First title"),
        ("talks-events", "second.jpg", "Second title"),
        ("classical-music", "third.jpg", "Third title"),
        ("contemporary-music", "fourth.jpg", "Fourth title"),
    ] {
        let body = format!(
            r#"<html><body><article class="listing--event">
            <div class="search-listing__image"><img src="/{image}"></div>
            <a class="search-listing__link" href="{}"></a>
            <h2 class="listing-title listing-title--event">{title}</h2>
            </article></body></html>"#,
            event_path(id)
        );
        Mock::given(method("GET"))
            .and(path(format!("/whats-on/{form}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(event_path(id)))
        .respond_with(ResponseTemplate::new(200).set_body_string(detail_html(id)))
        .expect(1)
        .mount(&server)
        .await;

    let ctx = FetchContext::new_allowing_loopback(RateLimitConfig::disabled()).unwrap();
    let s = Barbican::new(server.uri().parse().unwrap());
    let raws = s.fetch(&ctx).await.expect("fetch");

    assert_eq!(raws.len(), 1);
    assert_eq!(
        raws[0].payload["image_url"].as_str(),
        Some(format!("{SITE}/first.jpg").as_str())
    );
    assert_eq!(raws[0].payload["listing_title"], "First title");
}
