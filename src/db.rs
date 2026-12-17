//! Database connection and migrations.
//!
//! Schema isolation: Muse & Mingle shares a production Postgres with other apps, so
//! everything it creates lives in the `events` schema. That includes sqlx's
//! migration bookkeeping table, which is configured as
//! `events._sqlx_migrations` in `sqlx.toml` (read by `migrate!` at compile
//! time) and re-asserted here at runtime.

use std::str::FromStr;
use std::time::Duration;

use sqlx::AssertSqlSafe;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgSslMode};

/// The only schema Muse & Mingle may touch.
pub const SCHEMA: &str = "events";
/// Fully-qualified migration bookkeeping table.
pub const MIGRATIONS_TABLE: &str = "events._sqlx_migrations";

/// Migrations embedded at compile time (configured by `sqlx.toml`).
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error(
        "schema `events` does not exist and this role cannot create it; \
         run ops/sql/create-role.sql as the database owner first: {0}"
    )]
    SchemaBootstrap(#[source] sqlx::Error),
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

/// Connection options for `url` with `search_path=events` set at startup,
/// so that even an accidental unqualified name resolves inside `events`.
///
/// Connections to anything but a Unix socket or loopback host require TLS:
/// an `sslmode` weaker than `require` (sqlx defaults to `prefer`, which
/// falls back to plaintext) is raised to `require`; `verify-ca` and
/// `verify-full` are kept. Production's Postgres is remote (#511); local and
/// test databases are left as configured.
pub fn connect_options(url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    let mut options = PgConnectOptions::from_str(url)?.options([("search_path", SCHEMA)]);
    if !is_local(&options)
        && matches!(
            options.get_ssl_mode(),
            PgSslMode::Disable | PgSslMode::Allow | PgSslMode::Prefer
        )
    {
        options = options.ssl_mode(PgSslMode::Require);
    }
    Ok(options)
}

/// Whether `options` target a Unix socket or a loopback host. A socket
/// directory from `PGHOST` or sqlx's default probe (no host in the URL) sits
/// in the host field, and sqlx connects through it; IPv6 hosts keep their URL
/// brackets.
fn is_local(options: &PgConnectOptions) -> bool {
    let host = options.get_host();
    options.get_socket().is_some()
        || host.starts_with('/')
        || host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Postgres cancels any statement on the API's connections that runs longer
/// than this, so a slow query cannot hold one of the pool's few connections.
pub const API_STATEMENT_TIMEOUT: &str = "5s";

/// Connect a pool (search_path pinned to `events`).
pub async fn connect(url: &str) -> Result<PgPool, sqlx::Error> {
    pool(connect_options(url)?).await
}

/// [`connect`] with [`API_STATEMENT_TIMEOUT`] on every connection, for the
/// HTTP service. Migrations and ingest work use [`connect`]: they may
/// legitimately run longer.
pub async fn connect_api(url: &str) -> Result<PgPool, sqlx::Error> {
    pool(connect_options(url)?.options([("statement_timeout", API_STATEMENT_TIMEOUT)])).await
}

async fn pool(options: PgConnectOptions) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
}

/// Create the `events` schema if (and only if) it is missing.
///
/// We deliberately do not use `CREATE SCHEMA IF NOT EXISTS` unconditionally:
/// Postgres checks CREATE-on-database before the IF NOT EXISTS short-circuit,
/// so it fails for the restricted `musenmingle` role even when the schema exists.
pub async fn ensure_schema(pool: &PgPool) -> Result<(), DbError> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = $1)",
    )
    .bind(SCHEMA)
    .fetch_one(pool)
    .await?;
    if !exists {
        sqlx::query("CREATE SCHEMA events")
            .execute(pool)
            .await
            .map_err(DbError::SchemaBootstrap)?;
    }
    Ok(())
}

/// The migrator with the bookkeeping table pinned to `events`.
pub fn migrator() -> Migrator {
    let mut m = sqlx::migrate!("./migrations");
    // Redundant with sqlx.toml, kept so the invariant does not hinge on a
    // config file being picked up by the macro.
    m.dangerous_set_table_name(MIGRATIONS_TABLE);
    m
}

/// Bootstrap the schema and apply pending migrations. Run by
/// `musenmingle-migrate` (the API's pre-deploy step) and the ingest, as the
/// role that owns `events`; the API only checks [`pending_migrations`].
pub async fn migrate(pool: &PgPool) -> Result<(), DbError> {
    ensure_schema(pool).await?;
    migrator().run(pool).await?;
    Ok(())
}

/// Versions of the embedded migrations not (successfully) applied to the
/// database, oldest first; all of them when there is no bookkeeping table
/// yet. Versions applied but not embedded are ignored: a newer build may
/// already have migrated.
pub async fn pending_migrations(pool: &PgPool) -> Result<Vec<i64>, sqlx::Error> {
    let has_table: bool = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT to_regclass('{MIGRATIONS_TABLE}') IS NOT NULL"
    )))
    .fetch_one(pool)
    .await?;
    let applied: std::collections::HashSet<i64> = if has_table {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT version FROM {MIGRATIONS_TABLE} WHERE success"
        )))
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect()
    } else {
        Default::default()
    };
    let mut pending: Vec<i64> = migrator()
        .iter()
        .filter(|m| m.migration_type.is_up_migration() && !applied.contains(&m.version))
        .map(|m| m.version)
        .collect();
    pending.sort_unstable();
    Ok(pending)
}

/// The login role `musenmingle-api` connects as (created by
/// `ops/sql/create-role.sql`).
pub const API_ROLE: &str = "musenmingle_api";

/// See [`grant_api_role`]. The advisory lock serialises the pre-deploy and an
/// ingest run: concurrent GRANTs on one table fail with "tuple concurrently
/// updated".
const GRANT_API_ROLE_SQL: &str = "
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'musenmingle_api') THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('events api grants', 0));
        GRANT SELECT ON ALL TABLES IN SCHEMA events TO musenmingle_api;
        ALTER DEFAULT PRIVILEGES IN SCHEMA events GRANT SELECT ON TABLES TO musenmingle_api;
        GRANT INSERT, UPDATE ON events.site_suggestions, events.contact_requests,
            events.form_issue_quota, events.form_row_quota TO musenmingle_api;
    END IF;
END
$$;
";

/// Give [`API_ROLE`] its privileges on the `events` tables, as their owner
/// (so tables added by later migrations are covered without the database
/// owner re-running a script); a no-op when the role does not exist.
///
/// The API reads every table and writes exactly these, for the public forms:
/// `site_suggestions` (`repo::insert_*_suggestion`, `mark_suggestion_filed`),
/// `contact_requests` (`contact::submit`, `deliver`), `form_issue_quota`
/// (`repo::reserve_form_issue`) and `form_row_quota`
/// (`repo::reserve_form_row`). A new API write to another table must be
/// granted here. Never grant it DELETE or DDL: purges and migrations run in
/// the ingest and `musenmingle-migrate`.
pub async fn grant_api_role(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(GRANT_API_ROLE_SQL).execute(pool).await?;
    Ok(())
}

/// Re-run the idempotent embeddings migration (see its header): it creates
/// `events.event_embeddings` only once pgvector is usable (the owner granted
/// USAGE on schema `extensions`), so the ingest calls this on every start and
/// embeddings switch on without a new migration.
pub async fn ensure_optional_schema(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(include_str!(
        "../migrations/20260927000002_event_embeddings.sql"
    ))
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlx_toml_puts_bookkeeping_table_in_events() {
        // Proves sqlx.toml was honoured by the `migrate!` macro, which is what
        // sqlx-cli would use too.
        assert_eq!(MIGRATOR.table_name, MIGRATIONS_TABLE);
        assert!(MIGRATOR.create_schemas.is_empty());
        assert_eq!(migrator().table_name, MIGRATIONS_TABLE);
        assert_eq!(migrator().migrations.len(), MIGRATOR.migrations.len());
    }

    #[test]
    fn api_role_grants_name_the_role_and_the_form_tables() {
        assert!(GRANT_API_ROLE_SQL.contains(&format!("rolname = '{API_ROLE}'")));
        for table in [
            "site_suggestions",
            "contact_requests",
            "form_issue_quota",
            "form_row_quota",
        ] {
            assert!(
                GRANT_API_ROLE_SQL.contains(&format!("events.{table}")),
                "{table}"
            );
        }
    }

    #[test]
    fn remote_connections_require_tls() {
        let mode = |url: &str| connect_options(url).unwrap().get_ssl_mode();
        let remote = "postgres://u:p@db.example.supabase.co:5432/postgres";
        for weak in ["disable", "allow", "prefer"] {
            let url = format!("{remote}?sslmode={weak}");
            assert!(matches!(mode(&url), PgSslMode::Require), "{url}");
        }
        let url = format!("{remote}?sslmode=verify-ca");
        assert!(matches!(mode(&url), PgSslMode::VerifyCa));
        let url = format!("{remote}?sslmode=verify-full");
        assert!(matches!(mode(&url), PgSslMode::VerifyFull));
        let url = "postgres://u@10.0.0.5/x?sslmode=prefer";
        assert!(matches!(mode(url), PgSslMode::Require));

        for local in [
            "postgres://u@localhost/x?sslmode=disable",
            "postgres://u@LOCALHOST/x?sslmode=disable",
            "postgres://u@127.0.0.1/x?sslmode=disable",
            "postgres://u@[::1]/x?sslmode=disable",
            "postgres:///x?host=/var/run/postgresql&sslmode=disable",
        ] {
            assert!(matches!(mode(local), PgSslMode::Disable), "{local}");
        }
        assert!(is_local(
            &PgConnectOptions::new().host("/var/run/postgresql")
        ));
    }
}
