//! Proves Muse & Mingle never touches anything outside the `events` schema.

mod common;

use common::TestDb;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use std::collections::BTreeSet;
use std::str::FromStr;
use tokio::sync::Mutex;

/// Every relation, TOAST owner, type, function, schema and extension, as
/// `kind:schema.name`.
async fn catalog_snapshot(pool: &PgPool) -> BTreeSet<String> {
    let rows: Vec<(String,)> = sqlx::query_as(
        r#"
        SELECT 'rel:' || n.nspname || '.' || c.relname || ':' || c.relkind::text
          FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname <> 'pg_toast'
        UNION ALL
        -- TOAST tables (and their indexes) live in pg_toast by definition;
        -- attribute each one to the schema of the table that owns it.
        SELECT 'toast:' || n.nspname || '.' || o.relname
          FROM pg_catalog.pg_class o JOIN pg_catalog.pg_namespace n ON n.oid = o.relnamespace
         WHERE o.reltoastrelid <> 0
        UNION ALL
        SELECT 'orphan-toast:pg_toast.' || c.relname
          FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'pg_toast' AND c.relkind = 't'
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_class o WHERE o.reltoastrelid = c.oid)
        UNION ALL
        SELECT 'type:' || n.nspname || '.' || t.typname
          FROM pg_catalog.pg_type t JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
        UNION ALL
        SELECT 'proc:' || n.nspname || '.' || p.proname
          FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
        UNION ALL
        SELECT 'schema:' || nspname FROM pg_catalog.pg_namespace
        UNION ALL
        SELECT 'ext:' || extname FROM pg_catalog.pg_extension
        "#,
    )
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter().map(|(s,)| s).collect()
}

fn schema_of(entry: &str) -> Option<&str> {
    let rest = entry.split_once(':')?.1;
    if entry.starts_with("schema:") {
        return Some(rest);
    }
    if entry.starts_with("ext:") {
        return None;
    }
    rest.split_once('.').map(|(s, _)| s)
}

#[tokio::test]
async fn migrations_create_nothing_outside_events_schema() {
    let Some(db) = TestDb::create("migrations_create_nothing_outside_events_schema").await else {
        return;
    };
    // Deliberately NOT the app pool: default search_path ("$user", public),
    // so any unqualified CREATE in a migration would land in `public`.
    let raw = db.raw_pool().await;
    let before = catalog_snapshot(&raw).await;

    musenmingle::db::migrate(&raw).await.expect("first migrate");
    musenmingle::db::migrate(&raw)
        .await
        .expect("second migrate is a no-op");

    let after = catalog_snapshot(&raw).await;
    let added: Vec<&String> = after.difference(&before).collect();
    let removed: Vec<&String> = before.difference(&after).collect();
    assert!(
        removed.is_empty(),
        "migrations removed objects: {removed:?}"
    );
    assert!(!added.is_empty());

    let outside: Vec<&&String> = added
        .iter()
        .filter(|e| schema_of(e) != Some("events"))
        .collect();
    assert!(
        outside.is_empty(),
        "objects created outside the `events` schema: {outside:?}"
    );

    // The bookkeeping table specifically.
    let (in_events, in_public): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT to_regclass('events._sqlx_migrations')::text, to_regclass('public._sqlx_migrations')::text",
    )
    .fetch_one(&raw)
    .await
    .unwrap();
    assert_eq!(in_events.as_deref(), Some("events._sqlx_migrations"));
    assert_eq!(in_public, None);
    let applied: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events._sqlx_migrations WHERE success")
            .fetch_one(&raw)
            .await
            .unwrap();
    assert_eq!(applied as usize, musenmingle::db::migrator().iter().count());

    // Sanity: the tables we expect exist.
    for t in [
        "sources",
        "events",
        "event_sources",
        "source_runs",
        "health_issues",
        "site_suggestions",
        "merge_overrides",
        "refused_sources",
    ] {
        assert!(
            added
                .iter()
                .any(|e| e.as_str() == format!("rel:events.{t}:r")),
            "missing table events.{t}"
        );
    }

    raw.close().await;
    db.drop_db().await;
}

/// `musenmingle` is a cluster-wide role, so tests that create or drop it must
/// not overlap.
static MUSENMINGLE_ROLE: Mutex<()> = Mutex::const_new(());

fn create_role_script() -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ops/sql/create-role.sql"),
    )
    .unwrap()
}

/// A single-connection pool that logs in as the test superuser and then
/// switches to `role` (avoids needing a password / pg_hba entry in CI).
async fn pool_as(options: PgConnectOptions, role: &str) -> PgPool {
    let set_role = format!("SET ROLE {role}");
    PgPoolOptions::new()
        .max_connections(1)
        .after_connect(move |conn, _| {
            let set_role = set_role.clone();
            Box::pin(async move {
                sqlx::raw_sql(AssertSqlSafe(set_role)).execute(conn).await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .unwrap()
}

/// Runs ops/sql/create-role.sql twice (it must be idempotent) on `pool`.
async fn run_create_role(pool: &PgPool) {
    let script = create_role_script();
    sqlx::raw_sql(AssertSqlSafe(script.clone()))
        .execute(pool)
        .await
        .expect("create-role.sql");
    sqlx::raw_sql(AssertSqlSafe(script))
        .execute(pool)
        .await
        .expect("create-role.sql rerun");
}

/// Checks the `musenmingle` role's attributes, then migrates AS the role and
/// checks it cannot reach other schemas.
async fn assert_musenmingle_confined(db: &TestDb, admin: &PgPool) {
    let attrs: (bool, bool, bool, bool, bool, bool, bool) = sqlx::query_as(
        "SELECT rolcanlogin, rolsuper, rolcreatedb, rolcreaterole, rolinherit, rolreplication, rolbypassrls
           FROM pg_catalog.pg_roles WHERE rolname = 'musenmingle'",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(attrs, (true, false, false, false, false, false, false));

    // A sentinel table in another schema the role must not see.
    sqlx::raw_sql(
        "CREATE SCHEMA other_app; CREATE TABLE other_app.secrets (x int); INSERT INTO other_app.secrets VALUES (1);
         CREATE TABLE public.public_secrets (x int);",
    )
    .execute(admin)
    .await
    .unwrap();

    let as_role = pool_as(
        db.options.clone().options([("search_path", "events")]),
        "musenmingle",
    )
    .await;
    let who: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&as_role)
        .await
        .unwrap();
    assert_eq!(who, "musenmingle");

    musenmingle::db::migrate(&as_role)
        .await
        .expect("migrate as musenmingle");
    musenmingle::db::migrate(&as_role)
        .await
        .expect("re-migrate as musenmingle");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM events.sources")
        .fetch_one(&as_role)
        .await
        .unwrap();
    assert!(n >= 2);

    for (sql, what) in [
        ("CREATE TABLE public.nope (x int)", "create in public"),
        ("SELECT * FROM other_app.secrets", "read other schema"),
        ("SELECT * FROM public.public_secrets", "read public table"),
        ("CREATE SCHEMA another", "create schema"),
    ] {
        let r = sqlx::raw_sql(sql).execute(&as_role).await;
        assert!(r.is_err(), "musenmingle role should not be able to {what}");
    }

    as_role.close().await;
}

/// Runs ops/sql/create-role.sql as the superuser.
#[tokio::test]
async fn restricted_role_can_migrate_but_not_touch_other_schemas() {
    let _role = MUSENMINGLE_ROLE.lock().await;
    let Some(db) = TestDb::create("restricted_role_can_migrate_but_not_touch_other_schemas").await
    else {
        return;
    };
    let admin = db.raw_pool().await;
    run_create_role(&admin).await;
    // A superuser operator re-running the script strips SUPERUSER again.
    sqlx::raw_sql("ALTER ROLE musenmingle SUPERUSER")
        .execute(&admin)
        .await
        .unwrap();
    run_create_role(&admin).await;
    assert_musenmingle_confined(&db, &admin).await;

    admin.close().await;
    db.drop_db().await;
}

/// Runs ops/sql/create-role.sql as a database owner that is not a superuser
/// but has what Supabase's `postgres` role has (CREATEROLE, REPLICATION,
/// BYPASSRLS).
#[tokio::test]
async fn create_role_script_runs_as_non_superuser_owner() {
    let _role = MUSENMINGLE_ROLE.lock().await;
    let Some(db) = TestDb::create("create_role_script_runs_as_non_superuser_owner").await else {
        return;
    };
    let admin = db.raw_pool().await;
    // Roles left by another test (or run) were created by the superuser;
    // this owner must create its own.
    sqlx::raw_sql("DROP ROLE IF EXISTS musenmingle; DROP ROLE IF EXISTS musenmingle_api;")
        .execute(&admin)
        .await
        .expect("drop stale musenmingle role");
    let owner = format!("musenmingle_test_owner_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE ROLE {owner} LOGIN NOSUPERUSER CREATEDB CREATEROLE REPLICATION BYPASSRLS;
         ALTER DATABASE {} OWNER TO {owner};",
        db.name
    )))
    .execute(&admin)
    .await
    .unwrap();

    let as_owner = pool_as(db.options.clone(), &owner).await;
    let is_superuser: bool =
        sqlx::query_scalar("SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user")
            .fetch_one(&as_owner)
            .await
            .unwrap();
    assert!(!is_superuser);
    run_create_role(&as_owner).await;
    as_owner.close().await;

    assert_musenmingle_confined(&db, &admin).await;
    let api_attrs: (bool, bool, bool, bool, bool, bool, bool, bool) = sqlx::query_as(
        "SELECT rolcanlogin, rolsuper, rolcreatedb, rolcreaterole, rolinherit, rolreplication, rolbypassrls,
                has_schema_privilege('musenmingle_api', 'events', 'CREATE')
           FROM pg_catalog.pg_roles WHERE rolname = 'musenmingle_api'",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(
        api_attrs,
        (true, false, false, false, false, false, false, false)
    );

    admin.close().await;
    let admin_url = db.admin_url.clone();
    db.drop_db().await;
    let mut conn = PgConnectOptions::from_str(&admin_url)
        .unwrap()
        .connect()
        .await
        .unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP ROLE musenmingle; DROP ROLE musenmingle_api; DROP ROLE {owner};"
    )))
    .execute(&mut conn)
    .await
    .expect("drop test roles");
}

async fn api_get(app: &axum::Router, uri: &str) -> axum::http::StatusCode {
    use tower::ServiceExt;
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::get(uri)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    resp.status()
}

async fn api_post(app: &axum::Router, uri: &str, content_type: &str, body: String) -> String {
    use tower::ServiceExt;
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::post(uri)
                .header(axum::http::header::CONTENT_TYPE, content_type)
                .body(axum::body::Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    assert!(
        status.is_success(),
        "POST {uri}: {status} {}",
        String::from_utf8_lossy(&bytes)
    );
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The API's `musenmingle_api` role (#512): serves the pages, the read API and
/// both public forms (including filing their issues), and cannot change
/// anything else or migrate.
#[tokio::test]
async fn api_role_reads_and_files_forms_but_cannot_change_anything_else() {
    use musenmingle::config::SuggestionConfig;
    use musenmingle::github::GitHubIssueFiler;
    use musenmingle::suggestions::Suggestions;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _role = MUSENMINGLE_ROLE.lock().await;
    let Some(db) =
        TestDb::create("api_role_reads_and_files_forms_but_cannot_change_anything_else").await
    else {
        return;
    };
    let admin = db.raw_pool().await;
    let embedded = musenmingle::db::migrator()
        .iter()
        .filter(|m| m.migration_type.is_up_migration())
        .count();
    let pending = musenmingle::db::pending_migrations(&admin).await.unwrap();
    assert_eq!(pending.len(), embedded);
    assert!(pending.is_sorted());

    run_create_role(&admin).await;
    let attrs: (bool, bool, bool, bool, bool, bool, bool) = sqlx::query_as(
        "SELECT rolcanlogin, rolsuper, rolcreatedb, rolcreaterole, rolinherit, rolreplication, rolbypassrls
           FROM pg_catalog.pg_roles WHERE rolname = 'musenmingle_api'",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(attrs, (true, false, false, false, false, false, false));
    sqlx::raw_sql(
        "CREATE SCHEMA other_app; CREATE TABLE other_app.secrets (x int); INSERT INTO other_app.secrets VALUES (1);",
    )
    .execute(&admin)
    .await
    .unwrap();

    let owner = pool_as(
        db.options.clone().options([("search_path", "events")]),
        "musenmingle",
    )
    .await;
    musenmingle::db::migrate(&owner)
        .await
        .expect("migrate as musenmingle");
    musenmingle::db::ensure_optional_schema(&owner)
        .await
        .expect("optional schema");
    for _ in 0..2 {
        musenmingle::db::grant_api_role(&owner)
            .await
            .expect("grant the API role (idempotent)");
    }
    owner.close().await;

    let api = pool_as(
        db.options.clone().options([("search_path", "events")]),
        musenmingle::db::API_ROLE,
    )
    .await;
    assert!(
        musenmingle::db::pending_migrations(&api)
            .await
            .unwrap()
            .is_empty()
    );

    let github = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/alexsiri7/musenmingle/issues"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(serde_json::json!({ "number": 9, "title": "x" })),
        )
        .mount(&github)
        .await;
    let salt = "a-test-salt-of-some-length";
    let filer = || -> Option<Box<dyn musenmingle::github::IssueFiler>> {
        Some(Box::new(
            GitHubIssueFiler::new(&github.uri(), "alexsiri7/musenmingle", "token").unwrap(),
        ))
    };
    let app = musenmingle::api::router(
        api.clone(),
        Suggestions::new(
            SuggestionConfig {
                ip_salt: Some(salt.into()),
                ..Default::default()
            },
            filer(),
        )
        .unwrap(),
        musenmingle::api::ApiSettings {
            github_repo: "alexsiri7/musenmingle".into(),
            cors_origins: Vec::new(),
        },
    )
    .layer(axum::extract::connect_info::MockConnectInfo(
        std::net::SocketAddr::from(([10, 0, 0, 1], 4000)),
    ));

    for uri in [
        "/",
        "/v1/events",
        "/sources",
        "/calendar",
        "/contact",
        "/about",
    ] {
        assert_eq!(
            api_get(&app, uri).await,
            axum::http::StatusCode::OK,
            "{uri}"
        );
    }
    api_post(
        &app,
        "/v1/suggestions",
        "application/json",
        serde_json::json!({ "url": "https://www.example-gallery.org.uk/whats-on" }).to_string(),
    )
    .await;
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("request_type", "remove_listings")
        .append_pair("url", "https://www.example-venue.org/")
        .append_pair("details", "Please remove us.")
        .append_pair("reply_email", "")
        .append_pair("website", "")
        .append_pair(
            "token",
            &musenmingle::contact::form_token(
                salt,
                chrono::Utc::now() - chrono::Duration::seconds(10),
            ),
        )
        .finish();
    api_post(&app, "/contact", "application/x-www-form-urlencoded", form).await;
    let filed: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT status, github_issue_number FROM events.site_suggestions
         UNION ALL
         SELECT status, github_issue_number FROM events.contact_requests",
    )
    .fetch_all(&admin)
    .await
    .unwrap();
    assert_eq!(
        filed,
        [
            ("accepted".to_string(), Some(9)),
            ("filed".to_string(), Some(9))
        ]
    );

    if common::has_pgvector(&api).await {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events.event_embeddings e
              WHERE (e.embedding OPERATOR(extensions.<=>) e.embedding) IS NOT NULL",
        )
        .fetch_one(&api)
        .await
        .expect("More like this needs pgvector's operators");
        assert_eq!(n, 0);
    }

    for (sql, what) in [
        ("CREATE TABLE events.nope (x int)", "create in events"),
        ("DELETE FROM events.site_suggestions", "delete suggestions"),
        (
            "DELETE FROM events.contact_requests",
            "delete contact requests",
        ),
        ("UPDATE events.events SET title = title", "update events"),
        (
            "INSERT INTO events.alert_state (key) VALUES ('x')",
            "write alert state",
        ),
        ("TRUNCATE events.form_row_quota", "truncate"),
        ("DROP TABLE events.site_suggestions", "drop a table"),
        ("DELETE FROM events._sqlx_migrations", "edit the migrations"),
        ("SELECT * FROM other_app.secrets", "read other schema"),
        ("CREATE SCHEMA another", "create schema"),
    ] {
        let r = sqlx::raw_sql(sql).execute(&api).await;
        assert!(r.is_err(), "musenmingle_api should not be able to {what}");
    }
    sqlx::raw_sql("DELETE FROM events._sqlx_migrations WHERE version = (SELECT max(version) FROM events._sqlx_migrations)")
        .execute(&admin)
        .await
        .unwrap();
    assert_eq!(
        musenmingle::db::pending_migrations(&api)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        musenmingle::db::migrate(&api).await.is_err(),
        "musenmingle_api should not be able to migrate"
    );

    api.close().await;
    admin.close().await;
    // Privileges granted to the role die with the database.
    db.drop_db().await;
}
