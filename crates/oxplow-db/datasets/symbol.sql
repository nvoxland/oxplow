-- Each live stream's definitions: the versions its current tree names
-- (`v_tree_file`: its snapshot rows over its HEAD), each stored once.
SELECT d.uri, o.snapshot_id, t.stream_id, t.path, d.name, d.kind, d.container, d.signature,
       c.language, d.line, d.col, d.start_line, d.start_col, d.end_line, d.end_col
FROM ref('tree_file') t
JOIN source('streams') s ON s.id = t.stream_id AND s.archived_at IS NULL
-- The snapshot that recorded the file (NULL for a file as HEAD has it).
LEFT JOIN source('file_snapshot_latest') o ON o.stream_id = t.stream_id AND o.path = t.path
JOIN source('code_file') c ON c.path = t.path AND c.content_hash = t.content_hash
JOIN source('code_def') d ON d.file = c.id
