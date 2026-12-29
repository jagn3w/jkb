-- Index the delivery ledger by session. The autonomy decision (`claude_session::autonomy::facts_of`)
-- reads a session's delivered rows once per card whose work-autonomously toggle is on, and its
-- `d.session = ?1` arm planned as `SCAN d`: the only session indexes on `exec_delivery` were partial
-- (`kind = 'operator_request'`, `kind = 'autonomy_nudge'`, `state <> 'delivered'`), and the ledger
-- grows with every run request. With this partial index the arm plans as
-- `SEARCH d USING INDEX idx_exec_delivery_session (session=?)`, which a test pins.
CREATE INDEX IF NOT EXISTS idx_exec_delivery_session ON exec_delivery (session)
    WHERE session IS NOT NULL;
