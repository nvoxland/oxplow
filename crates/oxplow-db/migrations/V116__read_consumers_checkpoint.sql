-- The `record.file_reads` and `refs.drift` consumers are new: start each at
-- the log's head when it has no checkpoint yet, so an upgrade doesn't read
-- the whole log as new (and append `record.read` and `snapshot.ref_drifted`
-- for old history, stamped now). One that already ran keeps its checkpoint.
INSERT OR IGNORE INTO event_consumer_checkpoint (consumer, last_seq, updated_at)
SELECT c.consumer, coalesce((SELECT max(seq) FROM event_log), 0),
       strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM (SELECT 'record.file_reads' AS consumer UNION ALL SELECT 'refs.drift') AS c;
