-- Charles Burnand Gallery (artlogic-charles-burnand) lists its presentation
-- at the Collect fair, "Collect 2027: Beyond The Familiar", among its own
-- shows (issue #598). The card names the place, "Somerset House, London",
-- only in its subtitle, so it was stored at the gallery, 20 Bruton Place.
--   * elsewhere: a card naming Somerset House is placed there (the address
--     is Somerset House's own, as in src/sources/somerset_house.rs). Not
--     `locations`: those are the gallery's own venues, and it must not take
--     precedence over Somerset House's site for events there.
--   * venue_type: Somerset House is a museum, as its own source says;
--     without the override the event would take the Artlogic galleries'
--     default, commercial_gallery.
-- The gallery's next run moves the stored event.
--
-- Migrations are APPEND-ONLY: never edit this file once merged.

UPDATE events.sources
   SET config = config || '{"elsewhere": [{"match": "Somerset House", "name": "Somerset House, London", "address": "Strand, London WC2R 1LA"}]}'::jsonb
 WHERE key = 'artlogic-charles-burnand';

INSERT INTO events.venues (name, venue_type) VALUES ('Somerset House', 'museum')
ON CONFLICT (name) DO UPDATE SET venue_type = EXCLUDED.venue_type;
