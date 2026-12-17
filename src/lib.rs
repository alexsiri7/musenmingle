//! Muse & Mingle: London cultural events for creative people.
//!
//! This crate contains the ingestion backend (sources, normalisation, the
//! ingest runner and health checks) and the HTTP API. See
//! `README.md` for the architecture overview and `CLAUDE.md` for invariants.

pub mod api;
pub mod borough;
pub mod calendar;
pub mod config;
pub mod contact;
pub mod db;
pub mod enrich;
pub mod fetch;
pub mod geocode;
pub mod github;
pub mod health;
pub mod host_redirect;
pub mod hours;
pub mod ics;
pub mod issue_cap;
pub mod listing;
pub mod matching;
pub mod memberships;
pub mod model;
pub mod music;
pub mod netguard;
pub mod normalise;
pub mod notify;
pub mod placement;
pub mod qa;
pub mod repo;
pub mod runner;
pub mod search;
pub mod share;
pub mod sources;
pub mod suggestions;
pub mod thumbs;
pub mod transit;
pub mod venue_type;
pub mod venues;
pub mod web;

/// Crate version, used in the bot User-Agent.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Initialise `tracing` from `RUST_LOG` (default `info`), with dependencies
/// capped by [`log_layer`].
pub fn init_tracing() {
    use tracing_subscriber::prelude::*;
    let env = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::registry()
        .with(log_layer(env, std::io::stdout))
        .try_init();
}

/// The log output, filtered by `env` intersected with a cap of `info` on
/// every target outside our own crates, whatever `RUST_LOG` asks for:
/// dependencies' debug and trace logs carry request URLs, and so the TfL key
/// and visitors' coordinates.
fn log_layer<S, W>(
    env: tracing_subscriber::EnvFilter,
    writer: W,
) -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + 'static,
{
    use tracing::level_filters::LevelFilter;
    use tracing_subscriber::Layer;
    use tracing_subscriber::filter::{FilterExt, Targets};
    let ours = Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target("musenmingle", LevelFilter::TRACE);
    tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_filter(env.and(ours))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::prelude::*;

    fn logged(rust_log: &str) -> String {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = {
            let buf = buf.clone();
            move || Captured(buf.clone())
        };
        let subscriber = tracing_subscriber::registry().with(log_layer(
            tracing_subscriber::EnvFilter::new(rust_log),
            writer,
        ));
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(target: "reqwest::connect", "dep-debug app_key=SECRET");
            tracing::trace!(target: "hyper_util::client", "dep-trace");
            tracing::info!(target: "reqwest", "dep-info");
            tracing::debug!(target: "musenmingle::transit", "app-debug");
            tracing::debug!(target: "musenmingle_api", "bin-debug");
        });
        let out = buf.lock().unwrap().clone();
        String::from_utf8(out).unwrap()
    }

    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn rust_log_cannot_raise_dependencies_past_info() {
        for rust_log in ["trace", "debug", "reqwest=trace,hyper_util=trace,debug"] {
            let out = logged(rust_log);
            assert!(!out.contains("SECRET"), "{rust_log}: {out}");
            assert!(!out.contains("dep-trace"), "{rust_log}: {out}");
            assert!(out.contains("dep-info"), "{rust_log}: {out}");
            assert!(out.contains("app-debug"), "{rust_log}: {out}");
            assert!(out.contains("bin-debug"), "{rust_log}: {out}");
        }
    }

    #[test]
    fn rust_log_still_quietens_dependencies_and_us() {
        let out = logged("warn");
        assert!(!out.contains("dep-info"), "{out}");
        assert!(!out.contains("app-debug"), "{out}");
    }
}
