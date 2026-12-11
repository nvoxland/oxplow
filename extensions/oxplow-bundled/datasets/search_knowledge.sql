-- What site search indexes for each knowledge page, in
-- `v_oxplow_search_knowledge`'s shape, over the shared knowledge model.
SELECT CAST(k.uri AS TEXT) AS uri,
       CAST(k.title AS TEXT) AS title,
       CAST(coalesce(k.body, '') AS TEXT) AS body,
       CAST(NULL AS TEXT) AS stream_id,
       -- The time alone misses a page whose store gave it another title or
       -- text with the time it had.
       CAST(coalesce(k.updated_at, '') || ' ' || coalesce(k.title, '') || ' ' || length(coalesce(k.body, ''))
            AS TEXT) AS version
FROM ref('knowledge_record') k
