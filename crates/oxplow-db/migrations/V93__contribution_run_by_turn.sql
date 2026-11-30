-- The runs a turn set off, read by the turn (`.context/data-model.md`
-- "contribution_run"): a request's timeline joins its turns' runs, and with
-- no index on `turn_id` every read scanned the whole table.
CREATE INDEX contribution_run_by_turn ON contribution_run (turn_id) WHERE turn_id IS NOT NULL;
