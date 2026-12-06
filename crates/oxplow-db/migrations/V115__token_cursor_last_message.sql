-- The id of the last transcript message a session's cursor counted: a message
-- whose block lines fall in two reads counts once.
ALTER TABLE agent_token_cursor ADD COLUMN last_message TEXT;
