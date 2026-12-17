//! `musenmingle-migrate`: applies pending migrations and grants the API's
//! role its table privileges, then exits. The API service's Railway
//! pre-deploy step, so the schema is current before a new API serves.
//!
//! Connects with `MIGRATION_DATABASE_URL` (the role that owns `events`),
//! falling back to `DATABASE_URL`.

use anyhow::Context;
use musenmingle::{config, db};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    musenmingle::init_tracing();
    let url = config::migration_database_url()?;
    let pool = db::connect(&url)
        .await
        .context("connecting to the database")?;
    db::migrate(&pool).await.context("running migrations")?;
    if let Err(e) = db::ensure_optional_schema(&pool).await {
        tracing::warn!(error = %e, "optional schema (event embeddings) not applied");
    }
    db::grant_api_role(&pool)
        .await
        .context("granting the API role")?;
    pool.close().await;
    tracing::info!("migrations applied");
    Ok(())
}
