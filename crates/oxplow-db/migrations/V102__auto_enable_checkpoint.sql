-- The `extension.auto_enable` consumer (an extension turning itself on when
-- a take brings files its `enabled_when` names) is new: start it at the log's
-- head, so an upgrade doesn't read every take the project ever logged as new
-- (a file written and deleted months ago is no reason to turn a pack on).
INSERT OR IGNORE INTO event_consumer_checkpoint (consumer, last_seq, updated_at)
SELECT 'extension.auto_enable', coalesce(max(seq), 0),
       strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM event_log;
