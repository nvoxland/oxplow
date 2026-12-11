-- A paced collector that reads a stream waits once per stream: with one row
-- for all of them, a later event of another stream took the place of the
-- first one's. Change analysis names its stream in its id, and a collector
-- of the whole project has none.
CREATE TABLE pending_run_new (
    owner TEXT NOT NULL,
    id TEXT NOT NULL,
    stream_id INTEGER REFERENCES streams(id) ON DELETE CASCADE,
    event_seq INTEGER NOT NULL,
    since TEXT NOT NULL,
    touched TEXT NOT NULL
) STRICT;
INSERT INTO pending_run_new (owner, id, event_seq, since, touched)
SELECT owner, id, event_seq, since, touched FROM pending_run;
DROP TABLE pending_run;
ALTER TABLE pending_run_new RENAME TO pending_run;
CREATE UNIQUE INDEX pending_run_key ON pending_run (owner, id, ifnull(stream_id, 0));
CREATE INDEX pending_run_stream ON pending_run (stream_id);
