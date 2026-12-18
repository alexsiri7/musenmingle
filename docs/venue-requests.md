# Venue requests

Venues and site owners use the **contact form** on the site (`/contact`,
linked from `/about`, the footer and the "Sites we couldn't use" note on
`/sources`; code in `src/contact.rs`). No GitHub account or email address is
needed. Each request:

- is stored in `events.contact_requests` (type, URL, registrable domain,
  details, optional reply email, salted IP hash, status, issue number) and
  deleted 90 days after it arrived (`repo::FORM_DATA_RETENTION_DAYS`, by
  every ingest tick), or once it is filed if it is still `pending_issue`
  then;
- arrives as a GitHub issue labelled **`venue-request`**, titled
  "Venue request: <domain> (<type>, request <id>)", filed by the API with the server-side
  `GITHUB_TOKEN`. The issue carries only the row id ("contact request
  #<id>"), the type and the domain. **The website as given, the details and
  the reply email are never put in the issue**: read them with
  `SELECT url, details, reply_email FROM events.contact_requests WHERE id = <id>;`;
- is added as a comment to the earlier issue when the same domain and type
  were requested within 7 days;
- stays `pending_issue` when GitHub is not configured or fails, and the next
  ingest run files it (the visitor sees "Thanks" either way);
- also waits as `pending_issue` when the site's forms have used up the day's
  GitHub issue cap (`FORM_ISSUES_PER_DAY`, default 20); it is filed, oldest
  first, on a later day, and meanwhile the owner gets an ntfy digest once a
  day. Contact requests may use the whole cap but site suggestions only
  half of it (rounded down, so none at a cap of 1), so spam suggestions
  can't use up venue requests' slots, and the ingest run files pending contact requests
  before pending suggestions.

Spam protection: a honeypot field, a signed form timestamp (submissions
under 3 s are dropped), 3 requests per hour / 10 per day per IP hash (an
IPv6 client's whole /64 counts as one IP), 200 stored requests per London
day from everyone together, and a 16 KB body limit. No
CAPTCHA and no third-party scripts. Visitor text never reaches GitHub,
because coding agents read the issues there.

The About page promises that we act on every request and **remove a venue's
listings within 7 days of confirming the request comes from the venue** (see
"Confirm it's the venue" below), so the owner checks the `venue-request`
label at least **weekly**. Reply (if an email was given) from your own mail client,
then note it on the issue. The About page also promises the request is
deleted 90 days after it reaches us (or once it is filed, if that is
later), so copy anything you still need for a reply before then.

(`.github/ISSUE_TEMPLATE/venue-request.md` stays for internal use; it is not
linked from public pages: the repository is public, but visitors have no use
for links into it.)

Every change below is a normal PR with a **new** migration (migrations are
append-only); it takes effect when Railway deploys `main` (the API service's
pre-deploy step, `musenmingle-migrate`, applies migrations) and the next
ingest tick (≤ 15 min) runs `repo::enforce_content_policy`.

## Stop listing our events (removal)

### Confirm it's the venue

The form is anonymous, so anyone can ask for any venue to be removed. Before
writing the migration, confirm the request comes from the venue, in one of
two ways:

- an email from an address at the venue's **registrable domain**, e.g.
  `someone@barbican.org.uk` for `barbican.org.uk`. Establish that domain
  yourself, never from the request: the request's `domain` is whatever the
  visitor typed, and a look-alike domain they own would "confirm" itself.
  Take it from the venue's own source, the site we already scrape (`SELECT
  key, display_name, domain FROM events.sources WHERE display_name ILIKE
  '%<venue>%';`, the registrable domain of its `domain`: drop any subdomain,
  e.g. `wellcomecollection.org` for `api.wellcomecollection.org`), and go on
  this way only if the request's `domain` is that same domain; if the venue has no
  source of its own (it only appears through e.g. Ticketmaster), or the
  domains differ, use the next way instead. If the request gave a reply
  email at that domain, write to it and wait for the answer (a reply proves
  the sender reads that mailbox; the address typed into the form alone
  proves nothing);
- otherwise, write to the **contact address published on the venue's own
  website** (its contact or press page, found yourself, not one given in the
  request) and ask them to confirm.

Note on the issue how it was confirmed ("reply from the venue's domain" or
"the venue's published contact address", and the date; never an email
address, which stays out of GitHub). **Until it is confirmed the
issue waits and nothing is deleted or disabled**; the 7 days run from the
confirmation. If nobody confirms, close the issue as not confirmed.

### The migration

Once confirmed, one migration, e.g. `migrations/<timestamp>_owner_request_<key>.sql`:

```sql
-- Owner request: <venue>, <issue URL>.
UPDATE events.sources
   SET enabled = FALSE, store_description = FALSE, store_image = FALSE,
       policy_note = 'Owner asked us not to list their events (<issue URL>, <date>)'
 WHERE key = '<key>';

-- Events only this venue lists go (their links and thumbnails cascade).
DELETE FROM events.events e
 WHERE EXISTS (SELECT 1 FROM events.event_sources es JOIN events.sources s ON s.id = es.source_id
               WHERE es.event_id = e.id AND s.key = '<key>')
   AND NOT EXISTS (SELECT 1 FROM events.event_sources es JOIN events.sources s ON s.id = es.source_id
                   WHERE es.event_id = e.id AND s.key <> '<key>');
-- Events other sources also list stay, without this venue's text or image
-- (the other sources refill theirs on their next run) and without its link.
UPDATE events.events e SET description = NULL, image_url = NULL, image_source_id = NULL
 WHERE EXISTS (SELECT 1 FROM events.event_sources es JOIN events.sources s ON s.id = es.source_id
               WHERE es.event_id = e.id AND s.key = '<key>');
DELETE FROM events.event_sources
 WHERE source_id = (SELECT id FROM events.sources WHERE key = '<key>');

INSERT INTO events.refused_sources (domain, name, url, reason_code, reason_text, checked_on, issue_url)
VALUES ('<registrable domain>', '<Venue name>', '<https://… events page>', 'owner_request',
        'the venue asked us not to list their events, so we don''t', DATE '<today>',
        '<issue URL>');
```

The venue then shows under "Sites we couldn't use" on `/sources`, and new
suggestions for its domain are answered with that reason instead of filing a
`new-scraper` issue. Keep the scraper code (it is disabled by `enabled =
FALSE`); remove it in a later clean-up PR if you like.

If the venue only appears through another source (e.g. Ticketmaster), there is
no source to disable: delete its events in the migration by `venue_name`, and
make that source skip the venue from then on (return `Ok(None)` from its
`normalise` for that venue, with a test), in the same PR.

## Stop using our images / descriptions

Set the flag(s) on the source in a migration, with a `policy_note`:

```sql
UPDATE events.sources SET store_image = FALSE,
       policy_note = 'Owner asked us not to use their images (<issue URL>, <date>)'
 WHERE key = '<key>';
```

The next ingest tick clears the stored images and deletes their thumbnails
(`repo::enforce_content_policy`); `/thumbs/...` stops serving them at once.
`store_description = FALSE` works the same way for descriptions.

## Corrections

Wrong dates, venue or price usually mean a scraper bug: fix the parser, add
the page as a fixture and update the snapshot (see
`docs/adding-a-scraper.md`). The source re-reports the event on its next run
and its values replace the old ones. For a bad merge of two events use
`events.merge_overrides` (see README, "Merging and overrides").

## Closing the issue

Reply on the issue with what changed and the PR link, then close it once the
change is deployed and verified on the live site.
