-- Mall Galleries (mall-galleries) lists "FBA editions | New to the
-- Collection" among its exhibitions (issue #589). It is an online sale of
-- limited-edition prints: the page's location line is "Online". It was
-- stored as an exhibition at The Mall. src/sources/mall_galleries.rs now
-- skips online-only entries, but a skip leaves the stored event in place, so
-- it is removed here when Mall Galleries is its only source (its links,
-- enrichment and embeddings cascade).
--
-- Migrations are APPEND-ONLY: never edit this file once merged.

DELETE FROM events.events e
 WHERE EXISTS (SELECT 1 FROM events.event_sources es JOIN events.sources s ON s.id = es.source_id
               WHERE es.event_id = e.id AND s.key = 'mall-galleries'
                 AND es.source_event_id = 'fba-editions-collect-art')
   AND NOT EXISTS (SELECT 1 FROM events.event_sources es JOIN events.sources s ON s.id = es.source_id
                   WHERE es.event_id = e.id AND s.key <> 'mall-galleries');
