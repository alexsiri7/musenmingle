//! The Mall Galleries migration (#589) deletes the stored online print sale
//! and leaves the gallery's exhibitions alone.

mod common;

use common::TestDb;
use musenmingle::db;
use sqlx::PgPool;

/// The last migration before
/// `20261224000001_mall_galleries_online_fba_editions.sql`.
const BEFORE: i64 = 20261222000001;

async fn insert_listed_event(pool: &PgPool, slug: &str) {
    sqlx::query(
        "WITH e AS (
             INSERT INTO events.events (title, starts_at, category, dedupe_key)
             VALUES ($1, now() + interval '7 days', 'exhibition', $1)
             RETURNING id)
         INSERT INTO events.event_sources (event_id, source_id, source_event_id, raw)
         SELECT e.id, s.id, $1, '{}' FROM e, events.sources s WHERE s.key = 'mall-galleries'",
    )
    .bind(slug)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn migration_deletes_only_the_online_print_sale() {
    let Some(tdb) = TestDb::create("mall_galleries_online").await else {
        return;
    };
    let pool = db::connect(&tdb.url()).await.unwrap();
    db::ensure_schema(&pool).await.unwrap();
    db::migrator().run_to(BEFORE, &pool).await.unwrap();

    let show = "hesketh-hubbard-art-society-annual-exhibition-2027";
    insert_listed_event(&pool, "fba-editions-collect-art").await;
    insert_listed_event(&pool, show).await;

    db::migrate(&pool).await.unwrap();

    let left: Vec<String> = sqlx::query_scalar("SELECT title FROM events.events")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(left, [show]);

    pool.close().await;
    tdb.drop_db().await;
}
