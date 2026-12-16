-- Declare the venues two TEC organisations run under other names than
-- their `display_name` (TecConfig `own_venues`), so their listings there
-- still lead merges now that a venue site leads only at its own venues
-- (SEC-009, issue #500):
--   * Bow Arts runs events at several sites and has no default venue; these
--     are the venues its own list view names.
--   * Chats Palace's events name it "Chats Palace Arts Centre".
--
-- Migrations are APPEND-ONLY: never edit this file once merged.

UPDATE events.sources
   SET config = config || '{"own_venues": ["Bow Road & Nunnery Gallery", "Lakeside Centre", "The Rum Factory", "Old Manor Park Library"]}'::jsonb
 WHERE key = 'tec-bow-arts';

UPDATE events.sources
   SET config = config || '{"own_venues": ["Chats Palace Arts Centre"]}'::jsonb
 WHERE key = 'tec-chats-palace';
