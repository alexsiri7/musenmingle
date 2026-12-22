-- Bow Arts (tec-bow-arts); issue #578.
--   * read_event_pages: its walks start away from the venue they are
--     listed at. "Pictures and the Past", listed at Royal Albert Wharf
--     (E16 2QP), prints "Meeting Point: Well Bean Café 1-2 Upper Dock
--     Walk, London E16 2GU" on its event page only, so every event page is
--     read for its meeting point, as Foundling Museum's walks are.
--   * skip_keywords "online": events without a JSON-LD location now take
--     the venue their list-view card is filed under, and its online talks
--     ("Bow Skills talk (online): …") are filed under a venue, marked
--     OfflineEventAttendanceMode and say "online" only in the title. (The
--     Educator CPD session that 20261002000001 left skipped is now kept
--     at the Bow Road & Nunnery Gallery its card is filed under.)
--
-- Migrations are APPEND-ONLY: never edit this file once merged.

UPDATE events.sources
   SET config = config || '{"read_event_pages": true, "skip_keywords": ["yoga", "online"]}'::jsonb
 WHERE key = 'tec-bow-arts';
