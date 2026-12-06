-- `events_json`: the events an effect's reaction composed beside its calls,
-- kept with its proposal so approving it logs them (written only by the
-- effect path; the sequence's own input never carries events).
-- `unrecorded`: the approved run happened but recording it failed; the
-- claim is spent, and a later start must not make the proposal pending.
ALTER TABLE command_proposal ADD COLUMN events_json TEXT;
ALTER TABLE command_proposal ADD COLUMN unrecorded INTEGER NOT NULL DEFAULT 0;
