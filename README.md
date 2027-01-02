# Muse & Mingle

London cultural events for creative people: exhibitions, expos, talks,
workshops and community events (CreativeMornings, writing groups, ...).

This repository is the **ingestion backend**, the **read API** and a
minimal server-rendered **web page** (https://musenmingle.interstellarai.net),
written in Rust (axum, tokio, sqlx, reqwest, maud). The Android and
iPhone apps in `mobile/` are that website in a Capacitor shell (`docs/mobile.md`).

The project was called **Thaleia** until 2026-09-26. The old host
`thaleia.interstellarai.net` stays attached and redirects to the new one
(`CANONICAL_HOST`, see `src/host_redirect.rs`), and the Saved-events
script moves the old `letsart.saved.v1` key to the new one.

## Architecture

```
            +-------------------+        +---------------------------+
cron ─────▶ |  musenmingle-ingest   |        |       musenmingle-api         |
(15 min)    |  (one-shot run)   |        |  GET /healthz,            |
            +---------+---------+        |  GET /v1/events[/{id}],   |
                      │                  |  GET /v1/sources,         |
                      │                  |  POST /v1/suggestions     |
                      │                  |  HTML: /, /events/{id},   |
                      │                  |  /sources, POST /suggest  |
                      │                  +-------------+-------------+
       ┌──────────────┼──────────────┐                 │
       ▼              ▼              ▼                 ▼
  Source trait   normalise     health checker ──▶ GitHub issues
  (API/scraper)  + dedupe key  (3 rules)          (scraper-broken,
                                                   new-scraper)
       │              │              │
       ▼              ▼              ▼
  FetchContext   repo::upsert_event / source_runs / health_issues
  (UA, robots,           │
   rate limit)           ▼
                 Postgres, schema `events` only
```

- **Sources** (`src/sources/`): each implements the async, object-safe
  `Source` trait: `key()`, `fetch(&FetchContext) -> Vec<RawEvent>`,
  `normalise(&RawEvent) -> Option<NewEvent>`. Implemented:
  - `ticketmaster` — Discovery API v2, London (`city=London&countryCode=GB`),
    segments Arts & Theatre + Miscellaneous, filtered to our categories,
    paginated with a page cap.
  - `serpentine-galleries` — example hand-written scraper: listing page →
    detail pages → schema.org JSON-LD `Event` (CSS only for the price line).
  - `somerset-house` — listing-only scraper that reads the page's embedded
    `script#props` JSON (the site has no JSON-LD), paginated, no detail pages.
  - `design-museum` — CSS-selector scraper (the site has no JSON-LD): the
    current and future exhibition listings → detail pages for the date range.
  - `garden-museum` — reads the what's-on listing's embedded `script#json-data`
    (no JSON-LD) → event pages for times, location, booking prices and
    description; exhibitions, talks, workshops, festivals and lates; a same-day
    event dropped early from `json-data` is recovered from the listing's
    server-rendered "now & next" carousel.
  - `goldsmiths-cca` — CSS-selector scraper (no JSON-LD): the homepage's
    exhibition list (title, dates, image) → exhibition pages for the
    subtitle and description.
  - `mall-galleries` — CSS-selector scraper (no JSON-LD): the homepage's
    server-rendered current + upcoming exhibition teasers (the
    `/exhibitions-events` list is a JavaScript app) → detail pages for
    dates, admission price and description; entries located "Online" (print
    sales) skipped.
  - `whitechapel-gallery` — CSS-selector scraper (no JSON-LD): exhibitions
    listing → detail pages for dates and free-entry status.
  - `courtauld` — the site's listing is rendered by JavaScript, so it reads
    the same GET JSON endpoints (the programme id list + WordPress REST
    `events` for links and taxonomy classes) → server-rendered detail pages
    (CSS selectors) for dates, times and price; gallery exhibitions and
    public talks at Vernon Square, online items and courses skipped.
  - `barbican` — CSS-selector scraper (no JSON-LD): the art & design,
    talks & events, classical music and contemporary music listings
    (paginated, at most 30 new events each) → detail pages for times,
    art-form tags (category, including music; the Barbican's Jazz series
    adds `jazz`) and the standard ticket price.
  - `clerkenwell-design-week` — the annual design festival: one homepage
    request for its schema.org JSON-LD `Event` (category expo).
  - `chisenhale-gallery` — listing-only CSS scraper (no JSON-LD; robots.txt
    Crawl-delay 20, so no detail pages): year-less card dates resolved
    against the run date.
  - `soane-museum` — CSS-selector scraper (no JSON-LD): the paginated
    "What's on" listing (dates, type label, price line), plus detail pages
    of talks and events for their location (some are off-site).
  - `william-morris-society` — listing-only CSS scraper (no JSON-LD): the
    "What's on" cards' date, time and location fields. Events at Kelmscott
    House only; online-only, off-site (e.g. Birmingham) and undated recurring
    programmes skipped.
  - `headstone-manor` — CSS-selector scraper (its JSON-LD is malformed): the
    paginated "What's on" cards' `<time>` attributes and genre, plus detail
    pages of in-scope items for description and price; multi-day
    programmes, tours and Special Events (performances) skipped.
  - `old-royal-naval-college` — CSS-selector scraper (no JSON-LD): the
    "What's on" cards' label and schedule line (year-less dates resolved
    against the run date, "Load more" pages followed), plus detail pages of
    dated items for price and page title; recurring programmes, runs of
    sessions and performances skipped; facts + link only (terms).
  - `william-morris-gallery` — CSS-selector scraper (no JSON-LD): the "What's
    on" featured and grid cards ("Load more" endpoint followed when the grid
    is full), plus every card's detail page for dates, session times,
    category classes and price; runs of sessions, online, off-site events,
    tours and films skipped; descriptions but no images (collection images
    need permission).
  - `four-corners` — listing-only CSS scraper (no JSON-LD): the "What's on"
    cards' type labels, date line (date-only range or date and start time),
    title and summary; exhibitions and talks only (screenings, courses,
    projects and open calls skipped); descriptions but no images (credited
    third-party photographs).
  - `london-review-bookshop` — listing-only scraper over `/events`
    (microdata `Event` previews, no JSON-LD; one request per run): date
    line without a year (resolved against the fetch date and checked
    against the printed weekday), London time, title and price; author
    talks at the shop (late-night shopping and screenings skipped; recorded
    podcasts on the same page ignored); links to the Events page, not
    Eventbrite; facts + link only (LRB terms).
  - `lux` — CSS-selector scraper (no JSON-LD): the "What's on" upcoming
    cards' taxonomy, location, days and price, plus the detail page of each
    in-scope card for its time and description; exhibitions, workshops,
    talks and festivals (online, password-protected, non-London and
    multi-day non-exhibition events skipped); descriptions but no images
    (licensed stills of artists' works).
  - `royal-museums-greenwich` — reads the site's own `/whats-on-api` JSON
    feed (no JSON-LD; one request per run) for the National Maritime
    Museum, Queen's House, Royal Observatory, Cutty Sark and the Prince
    Philip Maritime Collections Centre; exhibitions, talks and tours,
    workshops and festivals (recurring programmes, courses, online,
    members-only and multi-day non-exhibition events skipped); facts + link
    only (terms).
  - `october-gallery` — the current and forthcoming shows linked from
    `/exhibitions/`, each read from its detail page's JSON-LD
    `ExhibitionEvent` (with the page's prose as description), plus the
    "Forthcoming Events" cards of `/events/` (CSS, free-text date and time
    lines); exhibitions and talks (music lates skipped); descriptions but
    no images (artists' works and credited photographs).
  - `ibraaz` — reads the Nuxt payload (`__NUXT_DATA__`, no JSON-LD) of
    `/whats-on/`, which carries every current and forthcoming event with
    its dates, plus each event page's payload for its description; London
    wall-clock times checked against the printed date line; exhibitions,
    library residencies, talks and workshops (music, performance and film
    alone and multi-day non-exhibition events skipped); descriptions but no images (artists' works and credited
    photographs).
  - `horse-hospital` — links from the Squarespace summary block on
    `/whats-on/`, then each event page's JSON-LD `Event` (honest offsets,
    checked against the printed start time) with the lead text, ticket
    line and the page's own categories; talks, workshops and exhibitions
    (gigs skipped); descriptions but no images (credited posters).
  - `hunterian-museum` — links from the cards on `/whats-on/`, then CSS
    selectors on each event or exhibition page (no JSON-LD `Event`): date
    line with London wall-clock times, or a date-only exhibition range;
    price; category from `/exhibitions/` or keywords (else workshop);
    recurring programmes without a date skipped; facts + link only (the
    Royal College of Surgeons' terms restrict reuse).
  - `handel-hendrix` — links from the cards on `/whats-on`, then CSS
    selectors on each event page (no JSON-LD `Event`): a dated day with
    London wall-clock times, or a date-only exhibition range; price;
    category from keywords in the eyebrow and title (a demonstration is a
    talk); concerts and recurring or open-ended programmes skipped; facts +
    link only (the site's legal page restricts reuse).
  - `lisson-gallery` — the London cards (city "London" and dates) on
    `/exhibitions`, then each show's JSON-LD `ExhibitionEvent` (date-only
    range, stored `all_day`) with the artist from the page heading and the
    "About" section as description; other cities, museum and past shows
    skipped; descriptions but no images (artists' works).
  - `two-temple-place` — listing-only CSS scraper (no JSON-LD, no TEC
    API): the upcoming cards of `/whats-on/` (the ~540 past ones below are
    ignored): title, date lines with London wall-clock times, price
    overlay and summary; category from title/summary keywords (tours are
    talks); music and multi-day non-exhibition items skipped, and an
    exhibition's run is all day (its times are opening hours);
    descriptions but no images (credited photographs).
  - `foundling-museum` — CSS-selector scraper (no JSON-LD, no TEC API):
    the paginated "What's on" cards (category, date, title, summary);
    exhibitions from their card's date-only range, and the event page of
    every talk, tour, conference or workshop for its London wall-clock
    start time and intro; families, concerts and online editions skipped;
    facts + link only (terms).
  - `wellcome-collection` — Wellcome Collection's public Content API
    (`api.wellcomecollection.org/content/v0/events?timespan=future`, no
    key, one request per run): exhibitions as all-day London date ranges
    (permanent ones skipped), and one event per session of talks, tours,
    workshops and access sessions (the series' overall span dropped);
    performances, screenings and online-only events skipped; no
    description in the API; images are CC-BY/CC-BY-NC, credited.
  - `vam` — schema.org microdata on the V&A's `/whatson` listing (one
    request, no detail pages; pagination is robots-disallowed): venue from
    the card's pin label (South Kensington, V&A East Museum and Storehouse,
    Young V&A; online and non-London skipped); `/event/` time stamps are an
    hour late in summer and are corrected; exhibitions all day; tours,
    films, courses, drop-in series and members/schools events skipped;
    facts + link only (terms).
  - `conway-hall` — the JSON-LD `Event` inside each card on `/whats-on/`
    (one request, no detail pages; control characters in the blocks are
    tolerated): London wall-clock times; the site's categories decide
    (talks → talk, workshops → workshop, festivals → community; concerts
    and film skipped); online-only events skipped.
  - `camden-art-centre` — the site's own programme feed
    (`/api/programmes?format=in-the-building`, which its Vue listing reads;
    ≤ 5 pages) plus each in-scope event page (≤ 20 a run) for the sidebar
    time, price and description: exhibitions all day from the feed's ISO
    dates, single-day workshops timed (London wall clock); the sidebar
    price, not the JSON-LD `Course` offer (which says free for paid
    workshops); young people's and family programmes as workshop sessions
    (listed days, a weekly rule, or the Date row's weekday at both ends);
    residencies and untyped feed items (venue hires) skipped.
  - `estorick-collection` — CSS on three server-rendered listings
    (`/events`, `/exhibitions`, `/exhibitions/in-the/future`; no JSON-LD,
    no detail pages): date, time and description lines told apart by
    content; single days with a time timed (London wall clock), ranges,
    "From" dates and untimed days all day; families / under-5s skipped,
    talks, tours and symposia → talk, art classes → workshop, special
    events → community.
  - `south-london-gallery` — CSS on two server-rendered WordPress listings
    (events/film/talks and exhibitions; no `Event` JSON-LD, no detail
    pages): year-less date lines resolved against the fetch date, single
    days with a time timed (London wall clock), ranges and "From" dates all
    day; film screenings, children's/family sessions, raffles and online
    selling shows skipped; talks → talk, workshops → workshop, the rest →
    community.
  - `ica` — CSS on the ICA's `/talks`, `/exhibitions` and `/live` listings
    (no JSON-LD), plus the detail page of each single-day event (capped at
    20 a run for talks and exhibitions, an error past it; 45 for `/live`,
    whose furthest-out concerts wait for a later run) for its time (London
    wall clock) and price (fees and levies left out); ranges, "From" dates and days
    whose detail page lists no performances all day; residencies and the young artists' programme, film screenings and
    members-only events skipped; exhibitions → exhibition, book launches →
    talk, `/live` concerts → music (subtags from the title and named festivals,
    else contemporary), performances → community.
  - `the-showroom` — CSS on the `/exhibitions/` and `/events/` listings
    (no JSON-LD; only the current section, not the archive), plus each
    current event's detail page (capped at 8 a run) for its type label,
    price note and description; the `time` attributes are malformed, so the
    visible date text is parsed: single days with a time timed (London wall
    clock), ranges, "From" dates and untimed days all day; film screenings
    and children's/family sessions skipped; talks → talk, workshops →
    workshop, the rest → community.
  - `gasworks` — CSS on the `/exhibitions/` and `/events/` listings (no
    JSON-LD; the current and forthcoming sections, not the archive), plus
    each in-scope event's detail page (capped at 6 a run; robots.txt asks
    for one request a minute, a built-in 60 s floor, so the source asks
    for a longer fetch timeout) for its location line: an event held
    elsewhere (another venue with its own postcode, #200) gets that venue
    and address, otherwise, or when the page is missing, fails or is over
    the cap, Gasworks; two-digit years expanded, everything all day (no
    times are listed), ranges to their last day; free admission on exhibitions;
    screenings and children's/family sessions skipped; tours/talks → talk,
    the rest → community; no descriptions.
  - `cafe-oto` — CSS on the `/events/` listing pages (no JSON-LD; `?page=N`
    followed, capped at 10 a run): date line (London wall-clock door time),
    promoter prefix and title, image and non-member prices; a residency's
    page (capped at 15 a run; robots.txt asks for `Crawl-delay: 10`, so
    the source asks for a longer fetch timeout) gives its nights as
    sessions and its description; music tagged `experimental`, a fair →
    expo; cancelled, off-site and private events skipped.
  - `vortex-jazz-club` — the site's iCal feed (`/events/?ical=1`, one
    request a run; its times are labelled `UTC+0` but are London wall
    clock): title, door time to the end of the last set, link, image; all
    music at the club, tagged `jazz`, plus `experimental` when the title
    or description names free improvisation, free jazz or the avant-garde;
    no prices; facts + link only.
  - `sinfonia-smith-square` — the static JSON feed behind the site's
    JavaScript "What's On" list (`/wp-content/uploads/whats-on.json`, one
    request a run; no JSON-LD `Event`s): title, London wall-clock
    performance times (several are sessions) with the listed duration as
    the end, the excerpt or else the repertoire as the description, image,
    free flag; the venue's types as tags plus `classical` unless they or
    the title say jazz, folk or gospel; talks → talk, community events →
    community, dance-only items and events held "Elsewhere" skipped.
  - `blackheath-halls` — CSS on the `/whats-on/` listing pages (no JSON-LD
    `Event`s; `?pagetoshow=N`, up to 8): genre labels, title and year-less
    London wall-clock date line (the year is the one matching the written
    weekday); each in-scope card's event page (capped at 60 a run;
    robots.txt asks for `Crawl-delay: 10`, so a longer fetch timeout) adds
    price, duration (the end), location (a room of the halls, or another
    place such as a festival's church) and description. Music, Jazz or
    Opera → music (the labels as tags, plus `classical` unless they or the
    title say jazz, folk, gospel or swing), Talks → talk, fairs and markets
    (Exhibition) → expo; Family and Dance shows, Comedy, Take Part courses,
    festival passes and cancelled events skipped.
  - `nonclassical` — the promoter's upcoming list on `/events` (Squarespace,
    often one event or none), then the JSON-LD `Event` on each event page
    (capped at 20 a run; honest offsets): title, times, place, description
    and image. Every event is music, tagged `contemporary` and
    `experimental`; events whose postcode is outside London (e.g. Bristol)
    are skipped, and a place with neither "London" nor a postcode (e.g. an
    address of only "United Kingdom") is reported as an error.
  - `stone-nest` — CSS on the Webflow `/events` page's upcoming list (no
    JSON-LD; Webflow's hidden `w-condition-invisible` variants ignored):
    title, subtitle, summary, room and a year-less London wall-clock date
    line ("15 November 3pm & 6pm", "23/25/27/28 November 7.30pm": several
    are sessions; the year puts the last day at most a week before the
    fetch); each card's event page (capped at 40 a run) adds the
    description and the free flag. Every event is music, with subtags from
    the card's words ("EFG London Jazz Festival" → jazz); theatre, dance,
    comedy and cancelled events skipped.
  - `union-chapel` — the Nuxt payload of `/venue/whats-on` (no `Event`
    JSON-LD; every upcoming event with its title and date, where the HTML
    has only the first 36 cards) and, for in-scope events, of their event
    pages (capped at 30 a run): the free-text `when` lines give the start
    (the "Start"/"Onstage" time, else doors, else a range or the date
    line's time; "Ends" is the end, the curfew is not), the paragraphs
    before the venue's boilerplate the description. No price (the pages
    have no price field; a door price mentioned in the text is not read)
    and no images (their host's robots.txt disallows them).
    Only the arty end of the mixed programme: titles naming a
    `crate::music` genre (organ recitals, choirs, orchestras, a Requiem) or
    the chapel's own Daylight Music and Sunday jazz jam are music, titles
    naming a talk are talks; mainstream gigs, comedy, films, tours,
    sing-alongs and cancelled events are skipped.
  - `wiltons-music-hall` — CSS on the `/whats-on/` listing's own Music and
    Opera genre views (`?category=music`, `?category=opera`, following the
    pager; no JSON-LD) and every card's event page (capped at 40 a run):
    its "Tickets & Times" table gives one session per performance ("Tue 23
    Feb 2027" | "7 pm", the year left out in the current one), the block
    under the heading the price and the running time (each session's end),
    the "About" tab the description. Music subtags from the genre and title
    (Opera → classical); the venue's other genres (theatre, comedy, cabaret,
    magic, film, music hall, tours) are skipped.
  - `english-national-opera` — CSS on the `/whats-on/` listing (one page,
    no JSON-LD `Event`) for the event links, then every event page (capped
    at 40 a run): its `Event` JSON-LD is invalid JSON, so the performances
    come from the booking calendar's `<script id="json-data">` (one session
    per performance, London wall clock), the header the title, composer
    credit and venue, the sidebar the running time (each session's end) and
    the "Tickets from" price. Everything is music, operas (those with a
    composer credit) `classical`; only events at the London Coliseum and
    Royal Festival Hall (which keeps its own name and address) are kept,
    while any other venue (productions outside London such as Aviva
    Studios, Manchester, and unlisted venues until added), schools events
    with no listed performances and the Relaxed Programme page (its
    performances are other productions') are skipped.
  - `the-old-church` — the Wix Events data embedded in the `/whats-on`
    page (`<script id="wix-warmup-data">`; no JSON-LD on the list, one
    request a run): the next 18 or so events, with UTC start and end
    times; the rest load only with the page's "Load more" script. Music
    unless the title reads as a workshop or talk, subtags from the
    summary's words; wellness sessions (gong baths, sound journeys, yoga)
    and cancelled or undated events are skipped.
  - `606-club` — CSS on the `/whats-on/` weekly calendar (no JSON-LD),
    following its "Next Week" button (at most 10 weeks, up to the first
    with no shows), then every show's event page (capped at 70 a run): the
    dated heading ("Friday 13th November 2026 - 9:00 pm", London wall
    clock) gives the start, the "Music Charge" the price. Every show is
    music, tagged `jazz` (the club's own genre) plus subtags from the
    series label and title; the nights it lists as closed and its off-site
    Fulham Palace series are left out. Facts + link only (its terms limit
    content to personal use).
  - `artlogic-<gallery>` — one platform source (`src/sources/artlogic.rs`)
    for London commercial galleries whose sites run the Artlogic CMS (no
    JSON-LD): reads the listing page(s), keeping the current and
    forthcoming sections' cards (title, date range, location label, image,
    teaser); a listing that redirects to a single show is read from that
    show's header, and for a gallery with `unlabelled_at_venue` a card
    without a location label takes it from the show's own page. Dates are all-day ranges in many formats; multi-city
    galleries keep only cards whose location label matches the row's
    London `locations`; art-fair booths and biennale/museum presentations are
    skipped; a card those rules let through that names a London venue in the
    row's `elsewhere` is listed at that venue. Each gallery is an `events.sources` row with
    `platform = 'artlogic'` and its `config` (listing paths, venue, London
    locations), so a new gallery is a migration row. 38 galleries seeded
    (issue #52); content policy per gallery from its terms.
  - `luma-<calendar>` — one platform source (`src/sources/luma.rs`) for
    curated Luma calendars of London creative communities, each read only
    through its official iCal subscription feed (Luma's "publicly supported
    interface"; one request per calendar): UTC, `TZID` and all-day times,
    `RRULE` expansion (daily/weekly, 90 days ahead), cancelled and past
    events dropped, London-only by `GEO`, hidden addresses kept without a
    venue or pin; category from title keywords or the row's default. Each
    calendar is a `platform = 'luma'` row; the list and reasons are in
    `docs/luma-calendars.md`. Facts + link only (terms).
  - `photographers-gallery` — listing-only CSS scraper (no JSON-LD): the
    paginated "What's on" teasers' post type, date line (date-only range or
    a start time and date) and title; exhibitions (with the Soho
    Photography Quarter displays), talks and tours, and single-date
    workshops (open calls, untyped items and multi-week courses skipped);
    facts + link only (terms).
  - `tec-<venue>` — one platform source (`src/sources/tec.rs`) for venue
    sites running WordPress + The Events Calendar: the TEC REST API
    (`ends_after`, paginated with a page cap), falling back to the list
    view's JSON-LD `Event`s when the API is off (then fetching an event's
    own page when the list view cuts its description short, for the
    sessions it prints, #385). Each venue is an
    `events.sources` row with `platform = 'tec'` and its own `config`
    (default venue, category map and skips), so a new venue is a migration
    row, not code; London-only, online events skipped, times read as London
    wall clock. Seeded: Housmans Bookshop, Chats Palace, Select Gallery,
    Freud Museum London, the Cinema Museum, Bow Arts and the South London
    Botanical Institute (the last two from the list view: their robots.txt
    rules out the API).
- **FetchContext** (`src/fetch.rs`): the only way sources reach the network.
  Sends `MuseNMingleBot/<version> (+https://musenmingle.interstellarai.net/about#for-venues)`,
  fetches and caches robots.txt per origin (RFC 9309 semantics, Crawl-delay
  honoured) and rate-limits per domain (default 1 request / 2 s; built-in
  floors in `config::BUILTIN_MIN_INTERVALS` can't be lowered by
  configuration). It connects only to public addresses (`src/netguard.rs`:
  http(s) only; no loopback, private, link-local, CGNAT, unique-local IPv6
  or `*.internal` / `*.local` hosts, checked on the resolved IPs), follows
  at most 3 redirects (each hop checked again against its own site's
  robots.txt, rate limit and the address rules) and reads at most 10 MB of
  a body.
- **Normalisation** (`src/normalise.rs`): HTML/whitespace cleanup,
  Europe/London → UTC, price parsing (free detection), category mapping and
  the cross-source **dedupe key** (`title|London date|venue`, algorithm
  documented in the module).
- **Repository** (`src/repo.rs`): `upsert_event` inserts or merges events by
  exact dedupe key, then by fuzzy title and venue matching (`src/matching.rs`),
  and links each source in `events.event_sources`, so one event can carry
  several source links (e.g. Ticketmaster + the venue's own site). See
  [Merging and overrides](#merging-and-overrides).
- **Ingest runner** (`src/runner.rs`): takes an advisory lock, runs enabled
  sources whose `interval_minutes` has elapsed, each with a timeout, upserts,
  records `events.source_runs`, then runs the health checker and the
  [scraper QA](#scraper-qa) rules and check (a source that
  cannot be built, e.g. missing credentials, is instead recorded as skipped
  on `events.sources` and retried next tick). Every tick it then applies the
  content policy to stored rows, runs the thumbnailer, keeps AI fields in
  step with the stored facts, runs the [AI enrichment](#ai-enrichment)
  pass (when `REQUESTY_API_KEY` is set), files issues for site suggestions
  and contact requests the API left pending, and finally purges form data
  past its 90-day retention, skipping rows not filed yet
  (`repo::purge_form_submissions`).
- **Content policy** (see [Content policy](#content-policy)): per-source
  `display_name`, `store_description`, `store_image` and `policy_note` on
  `events.sources`; description excerpts; self-hosted, credited thumbnails
  (`src/thumbs.rs`, `events.thumbnails`, served at `/thumbs/...`).
- **Health checks** (`src/health.rs`, `src/github.rs`): after each run a source
  trips if (1) a successful run found 0 events while its trailing average
  is at least 2 (a source that normally lists about one item, such as a
  one-show gallery, is just empty between items; any other source whose
  normal state can be zero upcoming events is flagged `may_be_empty`), (2) it had errors on 2 consecutive runs,
  or (3) its count dropped > 60 % vs a trailing average of at least 5 (a
  gallery listing a few shows can lose most of them when several close
  together). A trip opens
  **one** GitHub issue `Scraper broken: <key>` labelled
  `scraper-broken` (deduped via `events.health_issues` *and* a lookup of open
  issues by label + title, so it survives DB resets). Recovery comments on and
  closes the issue.
- **Scraper QA** (`src/qa/`): checks that scrapers store what the page says;
  see [Scraper QA](#scraper-qa).
- **Site suggestions** (`src/suggestions.rs`, `POST /v1/suggestions` with
  `{"url": "...", "note": "optional, ≤ 500 chars"}`): http(s) URLs on a
  public domain (no IPs, `localhost`, `.local`, …) are reduced to their
  registrable domain (public suffix list; `www.example.org/x` →
  `example.org`) and deduped against `events.sources.domain` (409
  `already_covered`) and pending/accepted suggestions (200
  `already_suggested`). New domains get 201 `accepted` and one GitHub issue
  labelled `new-scraper` from `.github/ISSUE_TEMPLATE/new-scraper.md`
  (only the registrable domain and the row id; the note and full URL
  stay in the database; both the note and the submitter's IP hash are
  cleared after 90 days, or once it is filed if that is later, while the
  row stays for the domain dedupe); if
  GitHub fails the row stays `pending` and the next ingest run files it
  (adopting an open issue with the same title). Invalid input gets 400
  `invalid`. Each client IP (stored only as an HMAC-SHA256 keyed by
  `SUGGESTION_IP_SALT` under a per-table label, so it differs from the
  contact form's hash of the same IP; IPv6 clients are grouped by /64) may make 5 stored submissions per hour and 20
  per day, duplicates included; beyond that, 429 with `Retry-After`. All
  clients together may store 200 suggestions, and separately 200 contact
  requests, per London day (`events.form_row_quota`), since a client
  holding an IPv6 /48 has ~65k /64s; past that, 429 until London midnight.
  The
  URL is never fetched. GitHub issues and comments from both forms share a
  site-wide daily cap (`FORM_ISSUES_PER_DAY`, `src/issue_cap.rs`); site
  suggestions may use at most half of it (rounded down, so none at 1), so
  the rest is kept for contact requests. Past it, submissions stay pending, are filed oldest first on later days, and the
  owner gets one ntfy digest a day while any are held.
- **Read API** (`src/api.rs`, `src/listing.rs`; documented in
  [`docs/api.md`](docs/api.md)): `GET /v1/events` filters by London date
  window (events with an end date match on range overlap), category, free,
  `price_max`, time of day (`when=evening|after_work|weekend|daytime`, in
  London time) and `near`+`radius_km` (bounding-box prefilter on the lat/lng
  index, then haversine, nearest first), with keyset cursor pagination,
  every event's source links and per-option `counts`; `GET /v1/events/{id}`; `GET /v1/sources` with the last run
  and `pending`/`unconfigured`/`healthy`/`degraded`/`broken` status (skips
  recorded by ingest). Read-only; browser access is
  limited to `CORS_ORIGINS`.
- **Web pages** (`src/web.rs`, `src/web.css`): server-rendered HTML from the
  same process, for people rather than programs. `GET /` (`src/web/home.rs`,
  its filters in `src/web/filters.rs`) lists upcoming
  events (from today, London) with a plain GET filter form — dates,
  category, free only, and a preset "near" area (Central & South Bank,
  East, King's Cross, South Kensington) mapped to `near`+`radius_km` — so
  every filtered view is a shareable URL; above the filters, quick-pick chips (Tonight, This
  weekend, Free, Openings this week, Last chance, Hands-on, Talks) link to
  preset listings (`pick=` in `listing.rs`, SQL in `repo::pick_sql`) with
  live counts from one FILTER-aggregate query cached for 5 minutes, zero
  counts hidden; results are cards with a "More"
  link on the same cursor as the API. `GET /events/{id}` (`src/web/event_page.rs`) shows every field,
  the description as escaped paragraphs, each source link and an
  OpenStreetMap link. `GET /about` ("About & our approach", linked from
  the header and footer) states the site's objective and how it treats
  venues, their content and visitors' data (anchors `#objective`,
  `#how-we-collect`, `#ai`, `#for-venues`, `#your-data`, `#contact`); keep it true
  when crawler or content-policy behaviour changes. Venues use the `/contact`
  form (`src/contact.rs`): requests are stored in `events.contact_requests`
  and filed as `venue-request` GitHub issues with the server's token (the
  optional reply email stays in the database; rows are deleted after 90
  days), with a honeypot, a signed
  minimum fill time, a per-IP rate limit and the forms' daily issue cap
  against spam; see
  [docs/venue-requests.md](docs/venue-requests.md). Public pages never link
  into the GitHub repository: it is public, but visitors have no use for
  those links.
  `GET /sources` is the `/v1/sources` data as a table;
  each source links to `/?source=<key>` (only its events, with a clearable
  "From: <source>" chip), and "Sites we couldn't use" lists
  `events.refused_sources` (why a venue is missing; suggestions for those
  domains get the reason instead of a new issue).
  The footer's "Suggest a venue site" form posts to `POST /suggest`, which
  runs the same validation, dedupe, rate limit and issue filing as
  `POST /v1/suggestions`. Templates are [maud](https://maud.lambda.xyz)
  (compile-time checked, HTML-escaped by default); no third-party scripts or
  assets (images are our own credited thumbnails, never the sources' URLs),
  and a strict Content-Security-Policy (`default-src 'self'`, `script-src
  'self'`, `img-src 'self'`, no `unsafe-inline`: the CSS is served from
  `/static/style.css`). Sources are shown by `display_name`. Event cards
  lead to our own detail page (title, image and "Details" button), with a
  "See it on Barbican →" link under them; on the detail page the main button
  is the source's own page ("See it on Barbican →").
  **Calendar** (`/calendar`, `src/web/calendar_page.rs`, rules in
  `src/calendar.rs`): month (default), week (`?view=week&date=YYYY-MM-DD`)
  and agenda views with prev/next/today links and the listing's category,
  free, area and source filters as plain links and a GET form. Long-running
  events (4+ London days, mostly exhibitions) are listed once in an
  "Ongoing across London" strip, with "Opens" / "Last day" markers on their
  first and last visible day; other events sit on their London start day.
  The grid is one list of days: a 7-column grid on wide screens, an agenda
  of days with events at phone width or large text sizes (CSS only). Each
  day links to the listing for that day. `GET /calendar.ics` is the same
  filters as a subscribable iCalendar feed (next 90 days, cached 1 h; see
  `docs/api.md`, writer in `src/ics.rs`). `/saved/calendar` ("My calendar")
  is the same layout filled in by the Saved-events script from this
  browser's saves; saves can't be subscribed to, only exported.
  **Saved events** (`/saved`, `src/web.js` served as `/static/app.js?v=<hash>`):
  the site-wide script, and progressive enhancement — without it every page
  works and the save buttons stay `hidden`. Saves live only in the
  visitor's browser (`localStorage` key `musenmingle.saved.v1`: id, saved time
  and a title/venue/dates snapshot; no accounts, cookies or server
  storage). `/saved` is a server-rendered shell whose script fetches the
  saved events with `GET /v1/events?ids=…`, renders them from a `<template>`,
  marks vanished ones "No longer listed", and can export them as `.ics`.
  **Map** (`/map`, "Near me, right now"; `src/web/map.rs`, `src/map.mjs`):
  events on now or starting within 3 hours (or later today), nearest
  first from an area preset, as a server-rendered list that works without
  JavaScript. With it, a map drawn by MapLibre GL JS from our own
  self-hosted Greater London vector tiles (`/tiles/london.pmtiles`, one
  PMTiles file served with range requests; libraries, styles and glyphs
  vendored under `static/map/`, nothing from third parties), numbered and
  clustered markers, a popover whose main button is our detail page (with a "See it on
  <venue> →" link under it), and
  "Use my exact coordinates": the browser's position stays on the device
  (the script fetches the London-wide `at=now` listing and computes
  walking distances itself). Only `/map` allows geolocation
  (`Permissions-Policy`) and adds `worker-src 'self'` to its CSP. Venues
  that sources list without coordinates get them from `events.venues`
  (hand-seeded) at upsert. See [docs/map.md](docs/map.md).

### Content policy

The site is a free, for-fun aggregator: we don't want to use venues'
resources or take their traffic, so we keep facts, a short excerpt and a
small credited thumbnail, and send people to the venue.

- **Per-source policy** (`events.sources`, set by migration): `display_name`
  (shown on the pages and used in image credits), `store_description`,
  `store_image` (both default true; false when the site's terms restrict
  reuse — then we keep facts + link only) and `policy_note` (why, with the
  terms URL and date). `repo::upsert_event` enforces the flags for every
  source, and the ingest runner's `repo::enforce_content_policy` clears data
  already stored if a flag is turned off. Sources whose API or site terms
  restrict reuse (Ticketmaster, Serpentine Galleries, the 606 Club and
  others) are facts + link only; each source's `policy_note` says why.
- **Excerpts**: every stored description is cut to ≤ 300 characters at a
  sentence (else word) boundary with an ellipsis (`normalise::excerpt`);
  pages say "An excerpt. Read more on <venue>". The same cut applies to
  every long text in the stored raw payload (`repo::excerpt_raw`).
- **Thumbnails, never hotlinks** (`src/thumbs.rs`): after the sources of a
  tick, the runner fetches each new source image ONCE through
  `FetchContext` (robots.txt, User-Agent, rate limit), skips images over
  8 MB, shrinks it to fit 480×480 as a JPEG (quality 70, lowered until
  < 40 KB), and stores it in `events.thumbnails`. It re-fetches only when
  the event's `image_url` changes (failures are retried with exponential
  backoff, after 1, 2, 4 and 8 days, and given up after 5 attempts until
  the image URL changes), at
  most 60 per run and 20 per image host. `events.events.image_source_id`
  records which source the image came from, for the credit "Image:
  <display_name>" that links to the event's page on that source (not to the
  image file). Pages and JSON never expose the source's image URL.
- **Links** to venues use `rel="noopener"` without `noreferrer`, so venues
  can see (as our origin only, under `Referrer-Policy:
  strict-origin-when-cross-origin`) that visitors came from us.

### AI enrichment

Scrapers never use a language model; extraction stays deterministic. After
the sources of a tick, `src/enrich/` adds tags and a short note to each
upcoming event from what we store (`enrich::input`: title, venue, London
dates, category, the listing's own tags, price, the ≤ 300-character excerpt
when the source's terms let us keep one, and the sources' names) plus, for
listings the same tick just scraped, their **full cleaned text** (the
description before the excerpt cut, capped at 10,000 characters; issue
#208). That text is transient: `repo::upsert_listing` hands it to the
runner, which passes it to the pass and drops it after the tick; it is
never stored, logged or cached (its `Debug` is redacted), only its sha256
(`events.events.page_text_hash`, for the listing behind the stored
excerpt, so merged events don't flip between sources). An event is due
again when that hash differs from the one its enrichment saw; one that
shows a note but whose page text this tick doesn't hold keeps the note
until its source's next scrape rather than being re-enriched from the
excerpt alone (without a note, it is enriched from the excerpt now). The pass never fetches a page,
and facts-only sources (Ticketmaster, Serpentine) send just the facts.
Expect about 2–3× the input tokens per event; the caps below still apply.

- **Provider:** Requesty's OpenAI-compatible
  `POST https://router.requesty.ai/v1/chat/completions`, model
  `ENRICH_MODEL` (default `anthropic/claude-opus-5-5`, 0-day retention).
  The model must have an `events.model_prices` row with
  `retention_days = 0` (the `/about#ai` promise); otherwise the pass does
  nothing. Prices in that table (catalogue, per million tokens) turn each
  response's `usage` into dollars.
- **Output** (`src/enrich/prompt.txt`, `enrich::output`): per event
  `medium_tags` (≤ 3 of 16), `format_tags` (≤ 3 of 10), `good_for` (≤ 3 of 6),
  `vibe_tags` (≤ 2 of 8), `artists` (≤ 6, verbatim from the input),
  `is_opening` + `opening_evidence` (verbatim), `grounding`
  (`listing` / `listing_plus_general_knowledge` / `insufficient`),
  `whats_cool` (≤ 220 characters, British English, no hype words; null when
  insufficient), `one_liner` (≤ 90), both free of web addresses, of
  cancelled/postponed/sold-out claims the event's own input doesn't make, and
  of names that appear only in another event of the same request (a listing
  cannot steer another event's note), and `confidence`. The answer is requested
  as JSON (`ENRICH_OUTPUT_MODE`, default `json_object` with low reasoning:
  strict `json_schema` returned degenerate placeholders from Opus 5.5 in 4 of
  10 test calls) and validated strictly in Rust; invalid results are retried
  once with the validator's complaints, then given up (logged, stored in
  `events.enrichment_failures`, no partial writes, not re-sent until the
  input or `PROMPT_VERSION` changes).
- **Storage:** `events.enrichments` (event, model, prompt version, input
  hash, output JSON, tokens, cost) and materialised onto `events.events`
  (`medium_tags`, `format_tags`, `good_for`, `vibe_tags`, `is_opening`,
  `whats_cool`, `one_liner`, `ai_grounding`, `ai_model`, `ai_enriched_at`)
  for filters and pages. Events are re-enriched only when their input hash,
  their page-text hash (above) or the prompt version changes; when the
  stored facts change the materialised AI fields are cleared at once
  (`enrich::sync`, every tick) so a note never outlives its facts (a changed
  page text alone keeps the note until the re-enrichment replaces it). `medium_tags` also carries the sources'
  `default_medium_tags` (e.g. Design Museum → `design`), which is all an
  event has while AI is off.
- **Cost control:** batches of `ENRICH_BATCH_SIZE` (10) behind one long
  static system prompt, with Requesty `auto_cache` when a pass makes several
  calls; every call (failed ones too) is recorded in
  `events.enrichment_calls`; a call is made only if its pessimistic estimate
  fits under `ENRICH_DAILY_CAP_USD` (1.00, per London day, embeddings
  included; the [scraper QA](#scraper-qa) check has its own
  `QA_DAILY_CAP_USD`, so the worst-case Requesty spend per day is the sum of
  both caps, $2 by default) and `ENRICH_RUN_CAP_USD` (0.40); `ENRICH_RUN_BUDGET_SECS` (300)
  bounds the pass's time inside the ingest lock. Each pass logs events
  enriched, tokens and dollars. Measured 2026-09-26: ~$0.005 per event on
  Opus 5.5 (see the evaluation notes in the PR).
- **Credits:** a 402 from Requesty (or a 403/429 whose message is about
  credits, balance, quota or spend limits) stops the pass for that run and
  is recorded in `events.alert_state`; the owner gets one high-priority
  ntfy (`NTFY_TOPIC`) per London day while it lasts, and one "OK again"
  message when a later call succeeds.
- **Embeddings** (`enrich::embed`): after enrichment, each upcoming event with
  a current enrichment (or a given-up one: then facts only, re-embedded once
  enriched) gets an `EMBED_MODEL` (default `openai/text-embedding-3-small`,
  1536 dimensions) vector of a documented text template (`EMBED_VERSION`),
  in batches of 100, re-embedded when the text hash changes. They live in
  `events.event_embeddings` (pgvector `extensions.vector(1536)`, HNSW
  cosine index), which exists only when the role may use the shared
  database's `extensions` schema (`GRANT USAGE ON SCHEMA extensions TO
  musenmingle`, in `ops/sql/create-role.sql`); the ingest re-applies that
  idempotent migration on start, so embeddings switch on after the grant.
  Used for "More like this" on event pages (`GET /v1/events/{id}/similar`)
  and by `repo::semantic_candidates` for future hybrid search.
- **Pages:** cards show the `one_liner` (muted); event pages show "What's
  cool" labelled "✨ AI note" (linking to `/about#ai`), medium/format chips
  and "More like this"; the listing filters by medium, format and "good for"
  with live counts (`GET /v1/events?medium=…&format=…&good_for=…&facets=true`).
- **Evaluating prompts/models:** `cargo run --example enrich_eval -- events.json
  <model> <in> <out> <cache-read> <cache-write>` runs the production request
  builder and validator on exported events without a database.

### Scraper QA

Invalid data (for example a time read as midnight, or an end date that is
really a start) usually comes from a clean run, so the health checks miss
it. `src/qa/` looks for it in three layers:

1. **Rules, every successful run, no AI** (`qa::rules`): events ending
   before they start (including ones the database refused), dates over a year
   in the past or three years ahead, spans over a year, timed events at
   exactly London midnight, two events with the same title on the same day,
   a jump of 30+ points in the share of events without a venue or
   coordinates, five or more events all on one day, and the health checks'
   count drop. Hits go in `events.qa_findings` (the run's counts on
   `events.source_runs`), are logged, and show on `/sources` and
   `GET /v1/sources`.
2. **AI check** (`qa::QaChecker`, needs `REQUESTY_API_KEY`): a source is
   checked after its run when it was never checked, when its file in
   `src/sources/` changed (`qa::code`), a week after its last check, or when
   its latest run hit a rule the last check did not see. The runner captures
   the pages that run fetched (`FetchContext` capture: no extra requests,
   except up to 4 detail pages when the run's own fetches don't include
   any); the judge gets the listing as its visible text and up to 2 detail
   pages as main-content text (Readability via `dom_smoothie` plus the
   `<aside>`s it always drops and any price heading it leaves out, falling
   back to the visible text)
   plus JSON-LD, and our records, within ~12k tokens (`qa::input`), plus
   the source's scope note when it has one (`Source::qa_scope`: what it
   leaves out on purpose, so deliberate skips aren't reported as missed). Its
   answer is validated strictly (`qa::output`: fixed fields and verdicts,
   quotes copied verbatim from the pages; retried once, then `invalid`).
   Model `QA_MODEL` (zero-retention `model_prices` row required), at most
   `QA_MAX_CHECKS_PER_RUN` (2) checks per tick, under `QA_DAILY_CAP_USD`
   (1.00, per London day); calls go in `events.enrichment_calls` with
   `pass = 'qa'`. Results (page URLs and sizes, verdict with short quotes,
   never the page text) are stored in `events.qa_checks`.
3. **Issues** (`qa::issue`): wrong fields or missed events open **one**
   `scraper-broken` issue per source titled `Scraper check: <key> — …`
   (deduped via `events.qa_issues` and the title prefix), with the page
   URLs, a table of stored value / quote from the page, and the regression
   fixture to add (see `docs/adding-a-scraper.md`). Later checks comment on
   it; a clean check closes it.

The AI verifies but never supplies data: nothing it says is written to
`events.events`; fixes go through the scraper's code, or, when the
judge misread a page we had right, through `qa::input` (bumping
`QA_PROMPT_VERSION`).

### Merging and overrides

A listing whose dedupe key matches no event is compared with existing events
of nearby dates (`src/matching.rs`). It joins one when the dates agree (same
London day, or overlapping ranges when both run over several days), the venue
agrees (same or contained normalised name, or coordinates within 150 m) and
the titles agree (after dropping stop words, "exhibition"/"tickets"/"london",
years and venue words: token Jaccard ≥ 0.8 or bigram Sørensen–Dice ≥ 0.9).
Fuzzy matching never joins two distinct listings of the same source. Every
fuzzy merge is logged at `info` ("fuzzy merge") with both titles and scores.

When a second source joins an event, fields are merged by source kind:

| Field | Winner |
| --- | --- |
| title | first source (merges never change it) |
| dates, description, image | the venue's own site (a `scraper` whose own venue is the event's) |
| price, URL | `api` (price only when it reports one) |
| everything else | existing value; newcomer fills gaps; tags unioned |

A `scraper`'s own venues are declared by us, never read from what it
scrapes: its module's `OWN_VENUES`, a platform row's `config` (`venue`, TEC's
`own_venues`, Artlogic's `locations`), and its `display_name`
(`sources::own_venues`). It wins only for an event whose stored venue is one
of them (the same name or an `events.venue_aliases` spelling; shared words or
nearby coordinates don't count), and only while no other linked `scraper` also owns that
venue, so a site cannot rewrite another venue's event (#500). Likewise a
listing's opening hours replace the event's only when it leads the row, and
a venue's hours come only from its own site. An `api` wins only while it is
the sole linked `api`. Otherwise a source just fills gaps. An `aggregator` (a third-party listing site; none at
present since ArtRabbit was retired, #96) never wins: it only fills gaps, and pages link to the venue's own
site (then an API) before it.

Bad (or missed) merges are corrected in `events.merge_overrides`, keyed on
the source listings `(source_id, source_event_id)`:

```sql
INSERT INTO events.merge_overrides
    (action, source_id_a, source_event_id_a, source_id_b, source_event_id_b, note)
VALUES ('never_merge', 1, 'Z698xZG2Z17aTalks', 2, 'some-slug', 'different talks');
```

`action` is `never_merge` (keep apart, even on an identical dedupe key) or
`force_merge` (join even though they do not match). The pair must be in
canonical order, `(source_id_a, source_event_id_a) < (source_id_b,
source_event_id_b)` (enforced by a CHECK). An override takes effect the next
time either listing is ingested.

### Schema isolation

Muse & Mingle will run inside an existing, shared production Postgres (Supabase).
Everything it owns lives in the **`events`** schema:

- every migration object is schema-qualified `events.`;
- sqlx's bookkeeping table is `events._sqlx_migrations`, configured in
  `sqlx.toml` (sqlx 0.9 `[migrate] table-name`, read by `sqlx::migrate!` and by
  sqlx-cli) and re-asserted at runtime in `src/db.rs`;
- connections set `search_path=events`;
- the `events` schema is created by `ops/sql/create-role.sql` (or by the app if
  it is missing and the role may create it);
- `tests/schema_isolation.rs` runs the migrations on an empty database and
  diffs `pg_class`/`pg_type`/`pg_proc`/`pg_namespace`/`pg_extension` to prove
  nothing is created outside `events`, runs the migrations **as** the
  restricted role to prove it cannot touch other schemas, and serves the API
  as `musenmingle_api` to prove it can read and file the public forms but not
  change anything else.

`ops/sql/create-role.sql` is run once by the database owner; it creates two
login roles and nothing elsewhere:

- `musenmingle` (ingest, migrations): USAGE + CREATE on `events` only (plus
  default privileges); it owns the tables it creates;
- `musenmingle_api` (the API): USAGE on `events` without CREATE. Its table
  privileges come from `musenmingle` on every migrate (`db::grant_api_role`):
  SELECT on every table, and INSERT/UPDATE only on the tables the public
  forms write (`site_suggestions`, `contact_requests`, `form_issue_quota`,
  `form_row_quota`). No DELETE, no DDL, no migrations.

## Local development

```bash
cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo deny check advisories   # known vulnerabilities in Cargo.lock (deny.toml)
```

There is no Docker requirement. Database integration tests read
`TEST_DATABASE_URL`, pointing at **any** Postgres (15+, with TLS unless it is
local: see `DATABASE_URL` below) where the user may `CREATE DATABASE`; each test creates and drops its own database. Without it
they print `SKIPPING ...` and pass. CI runs them against a
`pgvector/pgvector:pg17` service with `MUSENMINGLE_REQUIRE_DB=1`, which turns a
missing URL into a failure. When the server has pgvector, every test database
gets it in schema `extensions` (as in production), so the embedding tests
run; without it they print `SKIPPING` for those parts.

```bash
TEST_DATABASE_URL=postgres://postgres@localhost:5432/postgres cargo test
```

Never point `TEST_DATABASE_URL` at a shared or production database.

Snapshot tests use [`insta`](https://insta.rs): after an intentional change,
`INSTA_UPDATE=always cargo test` rewrites the `.snap` files — review the diff
before committing.

Running the binaries locally:

```bash
set -a; . ./.env; set +a
cargo run --bin musenmingle-migrate  # apply migrations (also done by the ingest)
cargo run --bin musenmingle-ingest   # one ingestion pass
cargo run --bin musenmingle-api      # http://localhost:8080/healthz
```

`musenmingle-migrate` and the ingest apply pending migrations on start (sqlx
takes a migration lock) and grant the API's role its table privileges. The API
does not migrate: it refuses to start while any migration is pending.

### Environment variables

| Variable | Used by | Default | Purpose |
|---|---|---|---|
| `DATABASE_URL` | all | — (required for api and ingest) | Postgres URL (in prod: `musenmingle_api` for the API, `musenmingle` for the ingest). TLS is required for any host but localhost/loopback/a Unix socket: an `sslmode` below `require` is raised to `require`; add `sslmode=verify-full&sslrootcert=…` to also verify the certificate |
| `MIGRATION_DATABASE_URL` | migrate | `DATABASE_URL` | Postgres URL of the role that owns `events` (`musenmingle`), for the API service's pre-deploy step |
| `TICKETMASTER_API_KEY` | ingest | unset → source skipped | Discovery API key |
| `GITHUB_TOKEN` | both | unset → trips only logged; suggestions stay pending | Issues read/write on `GITHUB_REPO` |
| `GITHUB_REPO` | both | `alexsiri7/musenmingle` | Where health and new-scraper issues are filed |
| `SUGGESTION_IP_SALT` | api | — (required) | Secret key for the stored submitter-IP hashes (HMAC-SHA256); at least 16 characters, placeholders such as `change-me` refused at startup |
| `SUGGESTION_RATE_PER_HOUR` | api | `5` | Stored suggestions per client IP per hour |
| `SUGGESTION_RATE_PER_DAY` | api | `20` | Stored suggestions per client IP per day |
| `FORM_ISSUES_PER_DAY` | both | `20` | GitHub issues/comments the site's forms may file per London day (site suggestions at most half, rounded down; the rest is kept for contact requests); the rest wait as pending and the owner gets one ntfy digest per day |
| `TRUSTED_PROXY_COUNT` | api | `0` | Proxies whose `X-Forwarded-For` entries are trusted (Railway: `1`; at `0` every visitor behind the proxy shares one rate-limit bucket). Logged at startup as `trusted_proxies` |
| `PORT` | api | `8080` | HTTP port |
| `CANONICAL_HOST` | api | unset → no redirect | Host that requests to `LEGACY_HOSTS` are redirected to (301 for GET/HEAD, 308 otherwise; path and query kept; `/healthz` never redirects) |
| `LEGACY_HOSTS` | api | `thaleia.interstellarai.net` | Comma-separated old host names that redirect to `CANONICAL_HOST` |
| `CORS_ORIGINS` | api | unset → no cross-origin access | Comma-separated browser origins allowed to call the API |
| `RUST_LOG` | both | `info` | tracing filter; dependencies log at most `info` whatever it says (their debug logs carry request URLs, so keys and coordinates), only `musenmingle` targets go further |
| `RATE_LIMIT_MS` | ingest | `2000` | Min ms between requests to one host |
| `RATE_LIMIT_OVERRIDES` | ingest | — | `host=ms,host=ms` per-host overrides |
| `SOURCE_TIMEOUT_SECS` | ingest | `300` | Per-source fetch timeout (a source can ask for longer via `Source::fetch_timeout`, e.g. gasworks) |
| `REQUESTY_API_KEY` | ingest | unset → AI enrichment and embeddings off | Requesty key ([AI enrichment](#ai-enrichment)) |
| `TFL_APP_KEY` | api | unset → TfL's anonymous limits | TfL Unified API key for public-transport times (`/v1/transit`, docs/map.md) |
| `TRANSIT_LONDON` | api | `tfl` | `off` switches London public-transport times off |
| `ENRICH_MODEL` | ingest | `anthropic/claude-opus-5-5` | Chat model (needs a zero-retention `events.model_prices` row) |
| `ENRICH_DAILY_CAP_USD` | ingest | `1.00` | Max Requesty spend per London day (enrichment + embeddings) |
| `QA_MODEL` | ingest | `anthropic/claude-opus-5-5` | [Scraper QA](#scraper-qa) chat model (needs a zero-retention `events.model_prices` row) |
| `QA_DAILY_CAP_USD` | ingest | `1.00` | Max scraper-QA spend per London day (separate from the enrichment cap) |
| `QA_MAX_CHECKS_PER_RUN` | ingest | `2` | Scraper-QA AI checks per ingest tick (`0` = off; the rules still run) |
| `ENRICH_RUN_CAP_USD` | ingest | `0.40` | Max spend per ingest run |
| `ENRICH_BATCH_SIZE` | ingest | `10` | Events per chat call (1–25) |
| `ENRICH_MAX_EVENTS_PER_RUN` | ingest | `120` | Events queued per run |
| `ENRICH_RUN_BUDGET_SECS` | ingest | `300` | Wall-clock budget of the pass |
| `ENRICH_OUTPUT_MODE` | ingest | `json_object` | Or `json_schema` (strict) |
| `ENRICH_REASONING_EFFORT` | ingest | `low` | `reasoning_effort` sent to the model (`default` = omit) |
| `EMBED_MODEL` | ingest | `openai/text-embedding-3-small` | Embedding model (`off` = none; needs a `model_prices` row) |
| `REQUESTY_BASE_URL` | ingest | `https://router.requesty.ai` | Tests point it at a mock |
| `NTFY_TOPIC` | ingest | unset → alerts logged | ntfy topic for owner alerts (secret) |
| `NTFY_BASE_URL` | ingest | `https://ntfy.sh` | ntfy server |
| `POSTCODES_IO_BASE_URL` | ingest | `https://api.postcodes.io` | postcodes.io API, for venues without coordinates (#204) |
| `TILES_PATH` | api | `static/tiles/london.pmtiles` (Docker: `/usr/share/musenmingle/london.pmtiles`) | Map tiles served at `/tiles/london.pmtiles`; missing → `/map` shows only its list |
| `TEST_DATABASE_URL` | tests | unset → DB tests skip | Throwaway Postgres for tests |

See `.env.example`.

## Deployment (Railway)

Railway project `musenmingle`, environment `production`, region
`europe-west4-drams3a` (EU West), runs two services. Both deploy from
`alexsiri7/musenmingle` `main`, are built from the same `Dockerfile` (multi-stage;
the runtime image contains all three binaries), and are declared in
`.railway/railway.ts`:

1. **musenmingle-api** — pre-deploy command `musenmingle-migrate` (migrations
   and the API role's grants, before the new deployment goes live), start
   command `musenmingle-api`, health check `GET /healthz`
   (30 s timeout), restart on failure (max 5 retries).
2. **musenmingle-ingest** — cron job `*/15 * * * *` (every 15 minutes), start
   command `musenmingle-ingest`, no healthcheck, never restarted. The process
   exits when done, as Railway cron requires. Per-source `interval_minutes` in
   `events.sources` decides what actually runs on each tick (Ticketmaster
   every 6 h, Serpentine, Somerset House, the Design Museum, Whitechapel
   Gallery, the Barbican, Chisenhale Gallery, Sir John Soane's Museum, the William Morris Society, Headstone Manor & Museum, the Old Royal Naval College, the William Morris Gallery, Four Corners, LUX, Royal Museums Greenwich, October Gallery, Ibraaz, The Horse Hospital, the Hunterian Museum, Handel Hendrix House, Conway Hall, the London Review Bookshop, Camden Art Centre, the TEC venues and the Artlogic galleries daily), and an advisory lock prevents overlapping
   runs.

See the environment variable table above (`Used by` column) for the full
per-service list and defaults.

**Infrastructure as Code.** Railway retired `railway.toml` config-as-code
(cutoff 2026-12-01); service settings now live in `.railway/railway.ts`, which
Railway does **not** read on deploy. To change a setting, edit the file, then
run the steps below with the global `railway` CLI at 5.42.1 or newer (check
`railway --version`; upgrade it if needed). `npm ci` installs only the
TypeScript SDK the file imports, not the CLI:

```bash
cd .railway && npm ci
railway link            # project musenmingle, environment production
railway config plan     # review the diff
railway config apply
```

Variables are declared with `preserve()`, so their values are managed in the
dashboard and never committed; when you add a variable in the dashboard, add
its `preserve()` line too. `CORS_ORIGINS` is not set on Railway yet — add it to `railway.ts` when it is.
The ingest service also has `GITHUB_TOKEN`, `TICKETMASTER_API_KEY`,
`REQUESTY_API_KEY`, `ENRICH_MODEL`, `ENRICH_DAILY_CAP_USD` and `NTFY_TOPIC`
(the API needs none of the enrichment ones). Before the first `apply`, check that `plan` shows no unintended changes;
if it reports a service as still managed by a config file, clear that
service's config-as-code path in the dashboard first.

Database: run `ops/sql/create-role.sql` once as the Supabase owner and set both
roles' passwords. Use **session**-mode (or direct) connection strings — the
transaction pooler does not support the startup `search_path` option or
prepared statements reliably: `musenmingle` for the ingest's `DATABASE_URL`
and the API's `MIGRATION_DATABASE_URL`, `musenmingle_api` for the API's
`DATABASE_URL`. The API role's table privileges appear after the next
`musenmingle-migrate` or ingest run.

## Roadmap

- **More sources** — CreativeMornings London, galleries/museums, writing groups;
  each via a `new-scraper` issue (`docs/adding-a-scraper.md`).
