-- Each live stream's definitions: the versions its current tree names
-- (`recorded_file`: each path's recorded file, else HEAD's), each stored once.
SELECT d.uri, t.snapshot_id, t.stream_id, t.path, d.name, d.kind, d.container, d.signature,
       c.language, d.line, d.col, d.start_line, d.start_col, d.end_line, d.end_col
FROM source('recorded_file') t
JOIN source('streams') s ON s.id = t.stream_id AND s.archived_at IS NULL
JOIN source('code_file') c ON c.path = t.path AND c.content_hash = t.current_hash
JOIN source('code_def') d ON d.file = c.id
