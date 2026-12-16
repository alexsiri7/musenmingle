-- Venue aliases (issue #489): the Photographers' Gallery lists its outdoor
-- displays in the surrounding Soho streets under "Soho Photography Quarter",
-- an area with no address, not a venue.
--
-- Migrations are APPEND-ONLY: never edit this file once merged.

INSERT INTO events.venue_aliases (name, venue_name, note) VALUES
    ('Soho Photography Quarter', NULL, 'an area, not a venue (photographers-gallery, #489)')
ON CONFLICT (name) DO NOTHING;
