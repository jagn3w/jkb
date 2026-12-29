-- The work queue asks, on every read, which stored entry uids this knowledge base ever held: the
-- uids no longer in `items` are looked up among the changelog's item inserts. Without an index that
-- was a scan of every item ever inserted (the queue's cold-cache 10 s). This partial expression
-- index serves exactly that question; `queue::KNOWN_DELETED_SQL` repeats its expression and WHERE
-- text, and a test pins with EXPLAIN QUERY PLAN that the index is used.
CREATE INDEX IF NOT EXISTS idx_changelog_item_insert_uid
    ON changelog (json_extract(after, '$.uid'))
    WHERE entity_type = 'items' AND op = 'insert';
