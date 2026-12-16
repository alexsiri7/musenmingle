//! `GET /healthz` against a real database.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::TestDb;
use tower::ServiceExt;

fn suggestions() -> musenmingle::suggestions::Suggestions {
    musenmingle::suggestions::Suggestions::new(
        musenmingle::config::SuggestionConfig {
            ip_salt: Some("salt".into()),
            ..Default::default()
        },
        None,
    )
    .unwrap()
}

fn settings() -> musenmingle::api::ApiSettings {
    musenmingle::api::ApiSettings {
        github_repo: "alexsiri7/musenmingle".into(),
        cors_origins: Vec::new(),
    }
}

#[tokio::test]
async fn healthz_ok_with_database() {
    let Some(db) = TestDb::create("healthz_ok_with_database").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let resp = musenmingle::api::router(pool.clone(), suggestions(), settings())
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "ok");
    assert_eq!(json["db"], "ok");
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn api_pool_bounds_statement_time() {
    let Some(db) = TestDb::create("api_pool_bounds_statement_time").await else {
        return;
    };
    db.migrated_pool().await.close().await;
    let pool = musenmingle::db::connect_api(&db.url()).await.unwrap();
    let timeout: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(timeout, "5s");
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn healthz_ok_while_the_site_holds_every_connection() {
    let Some(db) = TestDb::create("healthz_ok_while_the_site_holds_every_connection").await else {
        return;
    };
    db.migrated_pool().await.close().await;
    let pool = musenmingle::db::connect_api(&db.url()).await.unwrap();
    let app = musenmingle::api::router(pool.clone(), suggestions(), settings());
    let mut held = Vec::new();
    for _ in 0..5 {
        held.push(pool.acquire().await.unwrap());
    }
    let resp = app
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    drop(held);
    pool.close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn ingest_pool_leaves_statement_time_unbounded() {
    let Some(db) = TestDb::create("ingest_pool_leaves_statement_time_unbounded").await else {
        return;
    };
    let pool = db.migrated_pool().await;
    let timeout: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(timeout, "0");
    pool.close().await;
    db.drop_db().await;
}
