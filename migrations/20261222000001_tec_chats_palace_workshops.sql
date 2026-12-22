-- Chats Palace (tec-chats-palace) dropped its workshops that it also files
-- under music or theatre, such as "HONKY TONK CHOIR WINTER WARMER", a day of
-- learning country songs; issue #580. A category in `category_map` wins over
-- `skip_categories`, so mapping the venue's "Classes & Workshops" keeps them;
-- its gigs, performances and theatre stay out.
--
-- Migrations are APPEND-ONLY: never edit this file once merged.

UPDATE events.sources
   SET config = config || '{"category_map": {"workshops": "workshop"}}'::jsonb
 WHERE key = 'tec-chats-palace';
