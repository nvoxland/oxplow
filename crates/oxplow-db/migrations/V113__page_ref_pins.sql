-- The pins (`file_pin`, `dir_pin`): a few hundred of page_ref's hundreds of
-- thousands of rows. Each primary-stream take reads them in the event
-- pump's write transaction to say which pinned sources drifted, and
-- without an index that was a scan of every row while the write lock was
-- held.
CREATE INDEX idx_page_ref_pins ON page_ref(ref_type, source_uri, target_uri)
    WHERE ref_type IN ('file_pin', 'dir_pin');
