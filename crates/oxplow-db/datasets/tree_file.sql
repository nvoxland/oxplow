SELECT stream_id, path, name, storage, size_bytes, content_hash, snapshot_id,
       file_snapshot_id
FROM source('file_snapshot_latest')
WHERE storage <> 'deleted'
