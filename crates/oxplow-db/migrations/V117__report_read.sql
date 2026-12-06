-- The version of each report file a run with no known start last read: its
-- absolute path and mtime. Such a run reads a report only when it isn't the
-- version already read (an earlier run's, still on disk).
CREATE TABLE report_read (
    path TEXT PRIMARY KEY,
    mtime_ms INTEGER NOT NULL,
    read_at TEXT NOT NULL
) STRICT;
