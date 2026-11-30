SELECT stream_id, snapshot_id, path, language, kind, from_symbol,
       target_name, target_path, target_symbol, line, end_line, certainty, raw
FROM source('code_relation')
