# syntax=docker/dockerfile:1

# ---- build ----
FROM rust:1-slim-bookworm AS build
WORKDIR /app
# aws-lc-rs (reqwest's rustls backend) needs cmake and a C toolchain.
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake clang pkg-config \
    && rm -rf /var/lib/apt/lists/*
# Everything `cargo build` needs: `sqlx::migrate!` embeds ./migrations and
# reads ./sqlx.toml at compile time; src/suggestions.rs embeds the new-scraper
# issue template.
COPY Cargo.toml Cargo.lock sqlx.toml ./
COPY migrations ./migrations
COPY .github/ISSUE_TEMPLATE/new-scraper.md ./.github/ISSUE_TEMPLATE/new-scraper.md
COPY src ./src
# Self-hosted fonts and map assets, embedded by src/web.rs (include_bytes!).
COPY static ./static
# Tests reference fixtures via include_bytes! only under #[cfg(test)], so
# they are not needed for a release build.
RUN cargo build --release --locked --bins \
    && strip target/release/musenmingle-api target/release/musenmingle-ingest \
        target/release/musenmingle-migrate

# ---- runtime ----
FROM debian:bookworm-slim AS runtime
# ca-certificates: rustls uses the platform verifier (system trust store).
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home musenmingle
COPY --from=build /app/target/release/musenmingle-api /usr/local/bin/musenmingle-api
COPY --from=build /app/target/release/musenmingle-ingest /usr/local/bin/musenmingle-ingest
COPY --from=build /app/target/release/musenmingle-migrate /usr/local/bin/musenmingle-migrate
# The London map tiles (docs/map.md), read from disk by the API.
COPY static/tiles/london.pmtiles /usr/share/musenmingle/london.pmtiles
USER musenmingle
ENV RUST_LOG=info PORT=8080 TILES_PATH=/usr/share/musenmingle/london.pmtiles
EXPOSE 8080
# The API is the default (its Railway pre-deploy runs `musenmingle-migrate`);
# the Railway cron service overrides the start command with
# `musenmingle-ingest`.
CMD ["musenmingle-api"]
