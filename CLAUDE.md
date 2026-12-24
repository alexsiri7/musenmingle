# CLAUDE.md — guidance for coding agents

Muse & Mingle: London cultural events ingestion backend + read API. Rust,
single crate `musenmingle` (lib) with binaries `musenmingle-api` and `musenmingle-ingest`.
Read `README.md` for the architecture.

## Commands

```bash
cargo fmt --all                                              # CI runs --check
cargo clippy --all-targets --all-features -- -D warnings     # must be clean
cargo test                                                   # DB tests skip without TEST_DATABASE_URL
TEST_DATABASE_URL=postgres://postgres@localhost:5432/postgres cargo test   # full suite
INSTA_UPDATE=always cargo test --test <name>                 # rewrite snapshots, then REVIEW them
```

CI (`.github/workflows/ci.yml`) runs fmt, clippy and tests against a
`pgvector/pgvector:pg17` service (pgvector, like production; `tests/common` installs it in schema `extensions` per test database) with `MUSENMINGLE_REQUIRE_DB=1`, plus a `docker build`.
`.github/workflows/audit.yml` checks the locked dependencies against known
advisories (`cargo deny check advisories` with `deny.toml`; `npm audit
--audit-level=high` in `mobile/` and `.railway/`) on PRs that change them and
daily; Dependabot (`.github/dependabot.yml`) opens the update PRs. An advisory
with no fix goes in `deny.toml`'s `ignore` with its reason, never by loosening
the check.
There is no local Docker; never try to use testcontainers.

## Invariants — do not break these

1. **Never touch schemas other than `events`.** Every SQL object and query is
   schema-qualified `events.`; the migration table is `events._sqlx_migrations`
   (`sqlx.toml` + `src/db.rs`). No extensions, no objects in `public`, no
   `CREATE SCHEMA` in migrations. The one exception is *using* pgvector's
   type and operators from the owner's `extensions` schema
   (`extensions.vector`, `OPERATOR(extensions.<=>)`,
   `extensions.vector_cosine_ops`) for `events.event_embeddings`; that
   migration is idempotent and a no-op without the grant (see its header). `tests/schema_isolation.rs` must keep
   passing. Do not use `sqlx migrate run` with a different config, and never
   run anything against the production database.
2. **Migrations are append-only.** Never edit or delete a file in
   `migrations/` once merged; add a new timestamped file instead.
3. **No LLM parsing.** All extraction is deterministic code (JSON-LD first,
   then CSS selectors); scrapers never call a model. AI enrichment
   (`src/enrich/`) runs only AFTER ingest, on data already stored in
   `events.events` (title, venue, dates, category, source tags, price, the
   stored excerpt, source names: `enrich::input`) plus, for listings the
   same tick scraped, their full cleaned text (`enrich::input::PageText`,
   from `repo::upsert_listing`; only for sources that let us keep
   descriptions). That page text is transient: never written to the DB,
   logs or caches (only its hash, `page_text_hash`), dropped after the tick.
   Enrichment never fetches pages and never sends visitor data. Its output is validated strictly
   (`enrich::output::validate`: fixed vocabularies, lengths, grounding,
   artists/evidence quoted from the input), always labelled as AI-written
   on pages and in JSON (`ai.label`), withdrawn when its input hash changes
   (`enrich::sync`), and never presented as the venue's words. Every call
   goes in the `events.enrichment_calls` ledger and must fit the daily/run
   caps; the chat model must have a zero-retention `events.model_prices`
   row (`/about` promises it). Changing the prompt/schema/validation means
   bumping `PROMPT_VERSION`; changing the embedding text means bumping
   `EMBED_VERSION`. The scraper QA check (`src/qa/`) is the one AI pass
   that sees page text: it only judges our extraction against pages fetched
   through `FetchContext` (the run's own, plus at most 4 detail pages), stores verdicts in `events.qa_checks`,
   never writes event data, and shares the ledger (`pass = 'qa'`) under its
   own `QA_DAILY_CAP_USD`; changing its prompt/input/validation means
   bumping `QA_PROMPT_VERSION`.
4. **Every scraper needs a saved fixture + an `insta` snapshot test** of its
   normalised output (see `docs/adding-a-scraper.md`), and a wiremock fetch
   test. Tests never hit the real network.
5. **robots.txt, the MuseNMingleBot User-Agent and the per-domain rate limit are
   enforced by `FetchContext` and must not be bypassed.** Sources get network
   access only through `FetchContext`; do not create a `reqwest::Client` in a
   source or expose FetchContext's client. (The other HTTP clients are
   authenticated API clients, not sources, and never fetch web pages: the
   GitHub issue filer in `src/github.rs`, the Requesty client in
   `src/enrich/requesty.rs`, the ntfy notifier in `src/notify.rs` and the
   journey planners in `src/transit.rs`.)
6. Runtime-checked sqlx queries only (`sqlx::query*` + `AssertSqlSafe` for
   constant-built strings); no `query!` macros — builds must not need a DB.
7. Secrets (API keys, tokens) are never logged; FetchContext redacts query
   strings in logs and errors.
8. Skips are not errors: out-of-scope items return `Ok(None)` from
   `normalise`; only real failures count toward `source_runs.errors` (which
   drive the health checker).
9. **HTML is server-rendered, escaped and self-contained.** Pages in
   `src/web.rs` are `maud` templates: never wrap data in `PreEscaped`;
   emit `href` only via `safe_link` (http(s) only). No
   third-party assets (CDNs, fonts, embeds, scripts, images), no inline `style=`,
   `<style>`, inline `<script>` or `on*=` handlers (CSS lives in
   `src/web.css`, the scripts in `src/web.js` (every page) and
   `src/map.mjs` (`/map` only), served from `/static/`; the map's vendored
   MapLibre/pmtiles/glyphs/styles are under `static/map/` and its tiles in
   `static/tiles/`, see `docs/map.md`);
   keep the `CSP` constant strict. JavaScript is progressive enhancement
   only: every page must work without it (JS-only controls render
   `hidden`), and it builds DOM with `textContent`, never `innerHTML`. Pages
   read data through the same `api.rs` helpers as the JSON API, never over
   HTTP. `node --test tests/js/*.test.js` tests `web.js` and `map.mjs`.
10. **Respect sources' content (content policy).** Never hotlink or expose a
    source's image URL: images reach pages and JSON only as our own
    thumbnails (`src/thumbs.rs`, served from `/thumbs/`, `img-src 'self'`),
    always with the visible credit "Image: <display_name>" linking to the
    event's page on that source. Thumbnails are made only by the
    thumbnailer, through `FetchContext`. Every source seeds `display_name`
    and decides `store_description` / `store_image` (+ `policy_note`) from
    the site's terms: default true only when the terms don't forbid it;
    sites/APIs whose terms restrict reproduction are facts + link only
    (both false). `repo::upsert_event` enforces the flags and the 300-char
    excerpt (`normalise::excerpt`); don't bypass it, and don't change
    `clean_description`/sources to do it. Venue links use `rel="noopener"`
    (not `noreferrer`). On the event detail page the primary call to action
    is the source's page ("See it on <venue> →"); event cards, the map
    popover and the /map list lead to our detail page and keep a "See it
    on" link.
11. **`/about` must stay true.** It makes public promises (robots.txt, the
    MuseNMingleBot UA linking to `/about#for-venues`, 2 s default rate limit,
    excerpts, credited thumbnails, no cookies, removal within 7 days of confirming ownership via
    `docs/venue-requests.md`, the `/contact` form, and `#ai`: what the AI
    sees, the "✨ AI note" label, zero-retention chat model, the embedding
    model's retention, no visitor data). If you change any of that
    behaviour, update the page (`web::about`) in the same PR. Public HTML
    never links into the GitHub repo (`github.com/alexsiri7/…`; tests
    assert it; it is public, but visitors have no use for those links),
    and a contact request's reply email never goes to GitHub (only the
    `events.contact_requests` row id does).
12. **Sites we decided not to scrape go in `events.refused_sources`** (via a
    new migration, with reason and issue link) when a `new-scraper` issue is
    closed as not possible; see `docs/adding-a-scraper.md`. Never retry them.

## Layout

- `src/fetch.rs` — FetchContext (UA, robots, rate limit)
- `src/normalise.rs` — text/time/price/category helpers, dedupe key, multi-session day lists (`session_days`/`weekly_days`/`day_sessions`, #207)
- Multi-session events (#207): `model::Session` + `NewEvent::set_sessions` (envelope dates); stored in `events.events.sessions` (JSONB, NULL for others) by `repo::upsert_event` (sessions follow whichever source wins the dates); the listing SQL checks them through `repo`'s `session_sql`; cards show the next session, the calendar/.ics one entry per session
- `src/hours.rs` — weekly opening hours (pure): parsed from a listing's full text at ingest (`repo::upsert_event`), or from structured schema.org hours in its payload (`from_payload`: the event's own win over text; its `location`'s fill the venue's `events.venues.opening_hours` when empty and the source owns that venue, #206/#500), open-at/status/display (the /map cards' "Open now until …", mirrored in `map.mjs`); the listing SQL mirrors its JSON shape, and `pick=open_now` is the home page's "Open now" chip
- `src/borough.rs` — London borough of a point (pure): point-in-polygon against `src/london_boroughs.geojson` (ONS, OGL; credited on `/about`, regenerate with `docs/boroughs.md`); stored at upsert and by `repo::sync_boroughs` after each run; `borough=` filter, facet, and the home page's area presets (groups of boroughs, `web::AREAS`)
- `src/venue_type.rs` — venue type facet (pure): overrides from `events.venues.venue_type`, source defaults, venue-name keywords; applied by `repo::sync_venue_types` after each ingest run
- `src/venues.rs` — venues as first-class objects (#204, pure): venue-name resolution (normalised name through `events.venue_aliases`, where a NULL target marks an area, not a venue), slugs, UK postcodes; `repo::sync_venues` (after each ingest run, before the borough sync) creates `events.venues` rows from events' venue names, links `events.venue_id`, fills venues' address/postcode/coordinates/borough/hours (from their events and `events.venue_hours`) and events' missing coordinates from their venue; the sync's rules are `plan_sync` (pure; `repo::sync_venues` loads, plans, applies), and `find_venue` is the one rule for matching a stored venue row. New same-place spellings or area names go in `events.venue_aliases` via a new migration
- `src/music.rs` — music subtags (pure): the `music` category's `classical`/`contemporary`/`experimental`/`jazz`/`sound_art` from source tags + title keywords; applied by `repo::sync_music_tags` after each ingest run; `music=` filter and facet
- `src/memberships.rs` — memberships (#313, pure): the fixed list (`art_pass`, the National Art Pass) and matching through the venue's hand-kept offer (`events.venue_memberships`, added by migration only, never scraped from the provider) or the event's tags/excerpt naming it; applied by `repo::sync_memberships` after each ingest run (`events.event_memberships`); `membership=` filter and facet, `memberships` in event JSON, the offer on cards, detail and venue pages
- `src/matching.rs` — fuzzy cross-source match rules (pure)
- `src/placement.rs` — where an upserted listing goes (pure, #522): overrides, the six placement cases (`decide`/`decide_fuzzy`), the never-merge key, merge precedence; `repo::upsert_event` loads the facts and applies the `Placement`
- `src/sources/` — `Source` trait, `jsonld` helpers, `ticketmaster`, `serpentine`
- `src/repo.rs` — all SQL (upsert/merge, runs, health issues)
- `src/runner.rs` — ingest run; `src/health.rs` rules + issue lifecycle; `src/github.rs` REST filer
- `src/thumbs.rs` — thumbnailer (fetch once, resize, store in `events.thumbnails`)
- `src/enrich/` — AI enrichment + embeddings after ingest: `input` (what the
  model sees, input hash, the transient `PageText`), `prompt.txt` + `output` (vocabularies, schema,
  validation), `requesty` (client, credit-exhaustion detection), `embed`
  (embedding text), `store` (its SQL, "More like this"), `mod` (the pass,
  caps, ntfy alert). `examples/enrich_eval.rs` evaluates prompts/models
  without a database.
- `src/qa/` — scraper QA: `rules` (per-run sanity rules, no AI), `code`
  (per-source code hash; list new source files in `SOURCE_FILES`), `input`
  (page text via Readability/visible text + JSON-LD, the judge's message),
  `prompt.txt` + `output` (verdict validation), `issue` ("Scraper check"
  issues), `store` (its SQL), `mod` (`QaChecker`: when a check is due,
  caps, the check)
- `src/notify.rs` — ntfy owner alerts
- `src/transit.rs` — public-transport times for `GET /v1/transit`: `TransitProvider` per city (London → TfL Journey Planner, `TFL_APP_KEY`), ~200 m origin rounding, 15-minute cache, throttle; never logs coordinates or the key
- `src/contact.rs` — `/contact` venue requests (spam checks, `venue-request` issues, pending filing)
- `src/suggestions.rs` — site-suggestion validation, domain dedupe, IP rate limit, new-scraper issues
- `src/api.rs` — axum router (`/healthz`, read API, `POST /v1/suggestions`, CORS); `docs/api.md` documents it
- `src/listing.rs` — `GET /v1/events` parameter parsing and cursors (pure)
- `src/search.rs` — `q=` full-text search: accent folding (must match `events.search_fold`), prefix query, typo correction (no `pg_trgm`)
- `docs/design/stitch-2026-09/` — the visual design (DESIGN.md tokens/components + Stitch screens); follow it for UI work, but Stitch's copy is not ours (see its README)
- `src/calendar.rs` + `src/web/calendar_page.rs` + `src/ics.rs` — calendar views (`/calendar`, `/saved/calendar`: London date ranges, placement of long-running events) and the `/calendar.ics` feed
- `static/fonts/` — self-hosted, subset woff2 fonts (SIL OFL, licences alongside), embedded and served at `/static/fonts/`
- `src/share.rs` — event hand-offs (pure): `.ics`, Google Calendar link, Google/Apple Maps links
- `src/web.rs` + `src/web.css` + `src/web.js` — HTML pages (`/venues/{slug}`, `/sources`, `/saved`, `/about`, `POST /suggest`, `/thumbs/...`) and the Saved-events script
- `src/web/event_page.rs` — the event detail page `/events/{id}` (one function per section) and its `.ics`; where an event stands today is `model::EventStatus` (pure), mapped to a CSS class only here
- `src/web/home.rs` + `src/web/filters.rs` — the home page `/` (quick picks: a pure `quick_picks` over cached counts) and its filters (pure: `Filters::parse` takes today's date; the single-value parameters are described once in `PARAMS`, so a new tag filter is one entry there)
- `src/web/map.rs` + `src/map.mjs` — `/map` ("Near me, right now"), `/tiles/london.pmtiles` (range requests) and the vendored map assets; `docs/map.md` (tiles refresh, licences, privacy)
- `mobile/` — the Android (#363) and iPhone (#364) apps: a Capacitor shell whose WebView loads the live site (`server.url`), with a bundled offline page (`www/index.html`) and no SDKs beyond Capacitor's except, on Android, Google's Play update library (`PlayUpdate`); `.github/workflows/android.yml` builds the release AAB, signed with the upload key from Doppler, and sends main's to Google Play internal testing when `PLAY_SERVICE_ACCOUNT_JSON` is set, and `.github/workflows/ios.yml` the IPA on a macOS runner, signed with the distribution certificate and profile from Doppler; `docs/mobile.md`, tests in `tests/js/mobile_apps.test.js`
- `ops/sql/create-role.sql` — role script for the DB owner (`musenmingle`, which owns `events` and migrates; `musenmingle_api`, the API's read-mostly role, whose table grants `db::grant_api_role` keeps in sync); `src/bin/musenmingle-migrate.rs` applies migrations (the API's pre-deploy step; the API itself never migrates)
- `tests/` — integration tests (`common/` helpers), `fixtures/`, `snapshots/`
