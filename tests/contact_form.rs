//! The public contact form (`GET/POST /contact`): spam protection, issue
//! filing through a wiremock GitHub, dedupe, the GitHub-down pending path
//! and what may (not) reach the issue.

mod common;

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode, header};
use chrono::{Duration, Utc};
use common::TestDb;
use musenmingle::api::ApiSettings;
use musenmingle::config::SuggestionConfig;
use musenmingle::contact;
use musenmingle::github::{GitHubIssueFiler, IssueFiler};
use musenmingle::repo;
use musenmingle::suggestions::{IpHashTable, Suggestions, ip_hash};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "alexsiri7/musenmingle";
const SALT: &str = "test-salt";

fn app(pool: &PgPool, filer: Option<Box<dyn IssueFiler>>) -> Router {
    app_with(pool, filer, SuggestionConfig::default().issues_per_day)
}

fn app_with(pool: &PgPool, filer: Option<Box<dyn IssueFiler>>, issues_per_day: u32) -> Router {
    musenmingle::api::router(
        pool.clone(),
        Suggestions::new(
            SuggestionConfig {
                ip_salt: Some(SALT.into()),
                issues_per_day,
                ..Default::default()
            },
            filer,
        )
        .unwrap(),
        ApiSettings {
            github_repo: REPO.into(),
            cors_origins: Vec::new(),
        },
    )
    .layer(MockConnectInfo(SocketAddr::from(([10, 0, 0, 7], 4000))))
}

fn filer(server: &MockServer) -> Option<Box<dyn IssueFiler>> {
    Some(Box::new(
        GitHubIssueFiler::new(&server.uri(), REPO, "token").unwrap(),
    ))
}

/// A form body with a token old enough to pass the fill-time check.
fn body(t: &str, url: &str, details: &str, email: &str, honeypot: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("request_type", t)
        .append_pair("url", url)
        .append_pair("details", details)
        .append_pair("reply_email", email)
        .append_pair("website", honeypot)
        .append_pair(
            "token",
            &contact::form_token(SALT, Utc::now() - Duration::seconds(10)),
        )
        .finish()
}

async fn post(app: &Router, body: String) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::post("/contact")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn rows(pool: &PgPool) -> Vec<(String, String, Option<String>, Option<i64>, String)> {
    sqlx::query_as(
        "SELECT request_type, domain, reply_email, github_issue_number, status
         FROM events.contact_requests ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn mock_open_issues(server: &MockServer, issues: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO}/issues")))
        .respond_with(ResponseTemplate::new(200).set_body_json(issues))
        .mount(server)
        .await;
}

async fn mock_create(server: &MockServer, number: i64) {
    Mock::given(method("POST"))
        .and(path(format!("/repos/{REPO}/issues")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "number": number, "title": "x"
        })))
        .mount(server)
        .await;
}

async fn requests_to(server: &MockServer, suffix: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with(suffix))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

#[tokio::test]
async fn form_renders_with_honeypot_and_token() {
    let Some(db) = TestDb::create("contact_form_renders").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let resp = app(&pool, None)
        .oneshot(Request::get("/contact").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let csp = resp.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .to_string();
    assert!(csp.contains("form-action 'self'"), "{csp}");
    let html = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    for needle in [
        "<form class=\"contact\" method=\"post\" action=\"/contact\">",
        "value=\"remove_listings\"",
        "value=\"correct_event\"",
        "value=\"other\"",
        "name=\"url\"",
        "name=\"details\"",
        "Your email (optional)",
        "We only use it to reply to you",
        "name=\"website\"",
        "name=\"token\"",
        "the request comes from the venue (by email from its own domain, or through \
         the contact address on its website)",
    ] {
        assert!(html.contains(needle), "missing {needle}");
    }
    assert!(!html.contains("<script>"));
    assert!(!html.contains("github.com"));
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn honeypot_and_too_fast_submissions_are_dropped_silently() {
    let Some(db) = TestDb::create("contact_honeypot").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let server = MockServer::start().await;
    mock_create(&server, 1).await;
    let app = app(&pool, filer(&server));

    let (status, html) = post(
        &app,
        body("other", "example.org", "hi", "", "http://spam.example"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Thanks, we&#39;ve got it") || html.contains("Thanks, we've got it"));
    assert!(html.contains(
        "listings we confirm the request comes from the venue, \
         by email from an address on its own domain or through the contact address on its \
         website"
    ));

    // Token issued just now: too fast.
    let fast = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("request_type", "other")
        .append_pair("url", "example.org")
        .append_pair("details", "hi")
        .append_pair("token", &contact::form_token(SALT, Utc::now()))
        .finish();
    let (status, _) = post(&app, fast).await;
    assert_eq!(status, StatusCode::OK);
    // No token at all.
    let (status, _) = post(&app, "request_type=other&url=example.org&details=hi".into()).await;
    assert_eq!(status, StatusCode::OK);

    assert!(rows(&pool).await.is_empty());
    assert!(requests_to(&server, "/issues").await.is_empty());
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn files_an_issue_without_visitor_text_and_dedupes_by_comment() {
    let Some(db) = TestDb::create("contact_files_issue").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let server = MockServer::start().await;
    mock_create(&server, 77).await;
    Mock::given(method("POST"))
        .and(path(format!("/repos/{REPO}/issues/77/comments")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 1 })))
        .mount(&server)
        .await;
    let app = app(&pool, filer(&server));

    let evil =
        "<script>alert(1)</script> **bold** ```\n# heading\n[x](javascript:alert(1)) @someone";
    let (status, html) = post(
        &app,
        body(
            "remove_listings",
            "https://www.example-venue.org/whats-on",
            evil,
            "owner@example-venue.org",
            "",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{html}");
    assert!(!html.contains("github.com"));
    assert!(!html.contains("#77"));

    let created = requests_to(&server, "/issues").await;
    assert_eq!(created.len(), 1);
    let issue = &created[0];
    assert_eq!(
        issue["title"],
        "Venue request: example-venue.org (remove listings, request 1)"
    );
    assert_eq!(issue["labels"], json!(["venue-request"]));
    let b = issue["body"].as_str().unwrap();
    for leak in [
        "owner@example-venue.org",
        "<script>",
        "@someone",
        "whats-on",
    ] {
        assert!(!b.contains(leak), "{leak} leaked: {b}");
    }
    assert!(b.contains("contact request #1"));
    // The issue's pointer recovers exactly what the visitor sent (#497).
    let lookup = "SELECT url, details, reply_email FROM events.contact_requests WHERE id = 1";
    assert!(b.contains(&format!("`{lookup};`")), "{b}");
    let (url, details, email): (String, String, Option<String>) =
        sqlx::query_as(lookup).fetch_one(&pool).await.unwrap();
    assert_eq!(url, "https://www.example-venue.org/whats-on");
    assert_eq!(details, evil);
    assert_eq!(email.as_deref(), Some("owner@example-venue.org"));
    assert_eq!(
        rows(&pool).await,
        [(
            "remove_listings".to_string(),
            "example-venue.org".to_string(),
            Some("owner@example-venue.org".to_string()),
            Some(77),
            "filed".to_string()
        )]
    );

    // Same domain and type within 7 days: a comment on #77, no new issue.
    let (status, _) = post(
        &app,
        body(
            "remove_listings",
            "example-venue.org",
            "Again, please.",
            "",
            "",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(requests_to(&server, "/issues").await.len(), 1);
    let comments = requests_to(&server, "/issues/77/comments").await;
    assert_eq!(comments.len(), 1);
    let comment = comments[0]["body"].as_str().unwrap();
    assert!(comment.contains("contact request #2"), "{comment}");
    assert!(!comment.contains("Again, please."), "{comment}");
    assert_eq!(rows(&pool).await[1].3, Some(77));
    assert_eq!(rows(&pool).await[1].4, "commented");

    // Different type for the same domain: its own issue.
    let (status, _) = post(
        &app,
        body("correct_event", "example-venue.org", "Wrong date.", "", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(requests_to(&server, "/issues").await.len(), 2);
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn invalid_input_rerenders_and_rate_limit_applies() {
    let Some(db) = TestDb::create("contact_rate_limit").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let app = app(&pool, None);
    let (status, html) = post(&app, body("other", "example.org", "", "", "")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        html.contains("tell us a little about the request"),
        "{html}"
    );
    assert!(html.contains("value=\"example.org\""));

    for i in 0..contact::PER_HOUR {
        let (status, _) = post(&app, body("other", &format!("site{i}.org"), "hi", "", "")).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, html) = post(&app, body("other", "site9.org", "hi", "", "")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{html}");
    assert_eq!(rows(&pool).await.len(), contact::PER_HOUR as usize);
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT ip_hash FROM events.contact_requests")
            .fetch_all(&pool)
            .await
            .unwrap();
    let client = [10, 0, 0, 7].into();
    assert_eq!(
        stored,
        [ip_hash(client, SALT, IpHashTable::ContactRequests)]
    );
    assert_ne!(
        stored[0],
        ip_hash(client, SALT, IpHashTable::SiteSuggestions)
    );
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn daily_cap_on_stored_requests_covers_every_client() {
    let Some(db) = TestDb::create("contact_daily_cap").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let app = app(&pool, None);
    sqlx::query("INSERT INTO events.form_row_quota (form, day, stored) VALUES ($1, $2, $3)")
        .bind("contact_requests")
        .bind(musenmingle::normalise::london_date(Utc::now()))
        .bind(contact::STORED_PER_DAY - 1)
        .execute(&pool)
        .await
        .unwrap();

    let (status, _) = post(&app, body("other", "site1.org", "hi", "", "")).await;
    assert_eq!(status, StatusCode::OK);
    // Well within this client's own PER_HOUR.
    let (status, html) = post(&app, body("other", "site2.org", "hi", "", "")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{html}");
    assert_eq!(rows(&pool).await.len(), 1);
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn github_down_leaves_pending_and_the_ingest_run_files_it() {
    let Some(db) = TestDb::create("contact_github_down").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let down = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&down)
        .await;
    let (status, html) = post(
        &app(&pool, filer(&down)),
        body("other", "https://example.org", "Test", "", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("got it"));
    // No filer at all behaves the same.
    let (status, _) = post(
        &app(&pool, None),
        body("correct_event", "https://example.org", "Test 2", "", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let r = rows(&pool).await;
    assert!(
        r.iter().all(|r| r.4 == "pending_issue" && r.3.is_none()),
        "{r:?}"
    );

    // Too recent for the ingest run (grace period)...
    let up = MockServer::start().await;
    mock_open_issues(&up, json!([])).await;
    mock_create(&up, 90).await;
    let gh = GitHubIssueFiler::new(&up.uri(), REPO, "token").unwrap();
    assert_eq!(
        contact::file_pending(&pool, &gh, Utc::now(), 20)
            .await
            .unwrap(),
        (0, false)
    );
    // ...then filed.
    let later = Utc::now() + contact::RETRY_GRACE + Duration::minutes(1);
    assert_eq!(
        contact::file_pending(&pool, &gh, later, 20).await.unwrap(),
        (2, false)
    );
    let r = rows(&pool).await;
    assert!(r.iter().all(|r| r.4 == "filed" && r.3 == Some(90)), "{r:?}");
    assert_eq!(
        contact::file_pending(&pool, &gh, later, 20).await.unwrap(),
        (0, false)
    );
    pool.close().await;
    db.drop_db().await;
}

/// #520: a filing GitHub accepted but that timed out before it was
/// recorded leaves the row pending; the retry adopts that issue.
#[tokio::test]
async fn retry_adopts_the_issue_a_timed_out_attempt_filed() {
    let Some(db) = TestDb::create("contact_retry_adopts_issue").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let app = app(&pool, None);
    for t in ["remove_listings", "other"] {
        let (status, _) = post(&app, body(t, "https://example.org", "Test", "", "")).await;
        assert_eq!(status, StatusCode::OK);
    }

    let server = MockServer::start().await;
    mock_open_issues(
        &server,
        json!([
            { "number": 61, "title": "Venue request: example.org (remove listings, request 1)" },
            { "number": 62, "title": "Venue request: example.org (other)" },
        ]),
    )
    .await;
    mock_create(&server, 63).await;
    let gh = GitHubIssueFiler::new(&server.uri(), REPO, "token").unwrap();
    let later = Utc::now() + contact::RETRY_GRACE + Duration::minutes(1);
    // A cap of one: adopting spends no slot, so the new filing still fits.
    assert_eq!(
        contact::file_pending(&pool, &gh, later, 1).await.unwrap(),
        (2, false)
    );
    let r: Vec<_> = rows(&pool).await.into_iter().map(|r| (r.4, r.3)).collect();
    assert_eq!(
        r,
        vec![("filed".into(), Some(61)), ("filed".into(), Some(63))]
    );
    let created = requests_to(&server, "/issues").await;
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(
        created[0]["title"],
        "Venue request: example.org (other, request 2)"
    );
    assert!(requests_to(&server, "/comments").await.is_empty());
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn oversized_bodies_are_rejected() {
    let Some(db) = TestDb::create("contact_body_limit").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let huge = body("other", "example.org", &"x".repeat(64 * 1024), "", "");
    let (status, _) = post(&app(&pool, None), huge).await;
    assert!(
        status == StatusCode::PAYLOAD_TOO_LARGE || status == StatusCode::BAD_REQUEST,
        "{status}"
    );
    assert!(rows(&pool).await.is_empty());
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn daily_issue_cap_leaves_contact_requests_pending() {
    let Some(db) = TestDb::create("contact_daily_issue_cap").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let server = MockServer::start().await;
    mock_create(&server, 5).await;
    let app = app_with(&pool, filer(&server), 1);

    for site in ["first.org", "second.org"] {
        let (status, _) = post(&app, body("other", site, "hi", "", "")).await;
        assert_eq!(status, StatusCode::OK);
    }
    let r = rows(&pool).await;
    assert_eq!((r[0].4.as_str(), r[0].3), ("filed", Some(5)), "{r:?}");
    assert_eq!((r[1].4.as_str(), r[1].3), ("pending_issue", None), "{r:?}");
    assert_eq!(requests_to(&server, "/issues").await.len(), 1);
    assert!(requests_to(&server, "/comments").await.is_empty());
    pool.close().await;
    db.drop_db().await;
}

/// #504: at a cap of 1 suggestions get no slot, even the day's first.
#[tokio::test]
async fn cap_of_one_keeps_the_only_slot_for_contact_requests() {
    let Some(db) = TestDb::create("contact_cap_of_one").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let server = MockServer::start().await;
    mock_create(&server, 5).await;
    let app = app_with(&pool, filer(&server), 1);

    let resp = app
        .clone()
        .oneshot(
            Request::post("/v1/suggestions")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "url": "https://spam-one.org" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let answer: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(answer["github_issue"], Value::Null, "{answer}");

    let (status, _) = post(&app, body("other", "venue.org", "hi", "", "")).await;
    assert_eq!(status, StatusCode::OK);
    let r = rows(&pool).await;
    assert_eq!((r[0].4.as_str(), r[0].3), ("filed", Some(5)), "{r:?}");
    assert_eq!(requests_to(&server, "/issues").await.len(), 1);
    pool.close().await;
    db.drop_db().await;
}

/// #504: suggestions with made-up domains can take only half the day's cap,
/// so a contact request still gets its issue.
#[tokio::test]
async fn spam_suggestions_leave_contact_requests_a_share_of_the_cap() {
    let Some(db) = TestDb::create("contact_cap_share").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let server = MockServer::start().await;
    mock_create(&server, 5).await;
    let app = app_with(&pool, filer(&server), 2);

    let mut answers = Vec::new();
    for site in ["https://spam-one.org", "https://spam-two.org"] {
        let resp = app
            .clone()
            .oneshot(
                Request::post("/v1/suggestions")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "url": site }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        answers.push(serde_json::from_slice::<Value>(&bytes).unwrap());
    }
    assert_eq!(answers[0]["github_issue"], 5, "{answers:?}");
    assert_eq!(answers[1]["status"], "accepted", "{answers:?}");
    assert_eq!(answers[1]["github_issue"], Value::Null, "{answers:?}");
    let held: String = sqlx::query_scalar(
        "SELECT status FROM events.site_suggestions WHERE domain = 'spam-two.org'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(held, "pending");

    let (status, _) = post(&app, body("other", "venue.org", "hi", "", "")).await;
    assert_eq!(status, StatusCode::OK);
    let r = rows(&pool).await;
    assert_eq!((r[0].4.as_str(), r[0].3), ("filed", Some(5)), "{r:?}");
    assert_eq!(requests_to(&server, "/issues").await.len(), 2);
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn expired_form_data_is_purged() {
    let Some(db) = TestDb::create("form_data_purge").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let now = Utc::now();
    let old = now - Duration::days(91);
    let recent = now - Duration::days(89);
    for (domain, status, at) in [
        ("old-filed.org", "filed", old),
        ("old-pending.org", "pending_issue", old),
        ("recent.org", "filed", recent),
    ] {
        sqlx::query(
            "INSERT INTO events.contact_requests
                 (request_type, url, domain, details, reply_email, ip_hash, created_at, status)
             VALUES ('other', 'https://' || $1, $1, 'please', 'me@example.org', 'hash', $2, $3)",
        )
        .bind(domain)
        .bind(at)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }
    for (domain, status, issue, note, at) in [
        (
            "old-accepted.org",
            "accepted",
            Some(7_i64),
            Some("a note"),
            old,
        ),
        ("old-duplicate.org", "duplicate", None, None, old),
        (
            "old-unfiled.org",
            "pending",
            None,
            Some("unfiled note"),
            old,
        ),
        ("fresh.org", "pending", None, Some("fresh note"), recent),
    ] {
        sqlx::query(
            "INSERT INTO events.site_suggestions
                 (url, domain, submitter_ip_hash, status, github_issue_number, note, created_at)
             VALUES ('https://' || $1, $1, 'hash', $2, $3, $4, $5)",
        )
        .bind(domain)
        .bind(status)
        .bind(issue)
        .bind(note)
        .bind(at)
        .execute(&pool)
        .await
        .unwrap();
    }

    let purged = repo::purge_form_submissions(&pool, now).await.unwrap();
    assert_eq!(
        purged,
        repo::FormPurge {
            contact_requests_deleted: 1,
            suggestions_cleared: 1,
        }
    );
    let contacts: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT domain, reply_email FROM events.contact_requests ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        contacts,
        [
            (
                "old-pending.org".to_string(),
                Some("me@example.org".to_string())
            ),
            ("recent.org".to_string(), Some("me@example.org".to_string())),
        ]
    );
    type Suggestion = (
        String,
        String,
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
    );
    let suggestions: Vec<Suggestion> = sqlx::query_as(
        "SELECT url, domain, status, github_issue_number, note, submitter_ip_hash
         FROM events.site_suggestions ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let s =
        |url: &str, domain: &str, status: &str, issue, note: Option<&str>, hash: Option<&str>| {
            (
                url.to_string(),
                domain.to_string(),
                status.to_string(),
                issue,
                note.map(str::to_string),
                hash.map(str::to_string),
            )
        };
    assert_eq!(
        suggestions,
        [
            s(
                "https://old-accepted.org",
                "old-accepted.org",
                "accepted",
                Some(7),
                None,
                None
            ),
            s(
                "https://old-duplicate.org",
                "old-duplicate.org",
                "duplicate",
                None,
                None,
                None
            ),
            s(
                "https://old-unfiled.org",
                "old-unfiled.org",
                "pending",
                None,
                Some("unfiled note"),
                Some("hash")
            ),
            s(
                "https://fresh.org",
                "fresh.org",
                "pending",
                None,
                Some("fresh note"),
                Some("hash")
            ),
        ]
    );

    assert_eq!(
        repo::purge_form_submissions(&pool, now).await.unwrap(),
        repo::FormPurge::default()
    );

    // Once filed, the old unfiled rows go like any other.
    sqlx::query(
        "UPDATE events.contact_requests SET status = 'filed' WHERE domain = 'old-pending.org'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE events.site_suggestions SET status = 'accepted', github_issue_number = 8
         WHERE domain = 'old-unfiled.org'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        repo::purge_form_submissions(&pool, now).await.unwrap(),
        repo::FormPurge {
            contact_requests_deleted: 1,
            suggestions_cleared: 1,
        }
    );
    let unfiled: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT note, submitter_ip_hash FROM events.site_suggestions
         WHERE domain = 'old-unfiled.org'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unfiled, (None, None));
    let remaining: Vec<(String,)> = sqlx::query_as("SELECT domain FROM events.contact_requests")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, [("recent.org".to_string(),)]);
    pool.close().await;
    db.drop_db().await;
}
