SELECT owner, id, stream_id, event_seq, since, touched
FROM source('pending_run')
