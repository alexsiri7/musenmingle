-- tec-slbi (South London Botanical Institute) lists one or two events at
-- a time and its calendar is sometimes empty ("There are no upcoming
-- events."), issue #482. See 20261003100001_source_may_be_empty.sql.
--
-- Migrations are APPEND-ONLY: never edit this file once merged.

UPDATE events.sources SET may_be_empty = TRUE
 WHERE key = 'tec-slbi';
