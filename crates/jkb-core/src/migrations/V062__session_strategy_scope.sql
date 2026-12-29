-- A session's strategy becomes a scoped, live grant read at each gated act (the Sessions design,
-- "a session strategy is a scoped, live grant read at the act, not a pin";
-- `jkb_core::claude_session::strategy` and `jkb_core::workflow::store::current_for`).
--
-- `claude_session_strategies` gains what the grant is:
--   * `scope`: a JSON object `{"repos": ["jkb", ...]}`, the repositories it applies in;
--   * `spec`: the resolved strategy spec when it was set, so redefining the strategy later never
--     widens a running session (choosing it again takes the new version);
--   * `source`: the name it resolved from (`name`, or `name@version` for a definition).
-- Every row V040 wrote has a NULL scope and spec and grants nothing until the operator chooses again:
-- a legacy choice fails toward the operator rather than applying everywhere. A scope key this binary
-- does not know grants nothing either (unknown means stricter).
--
-- Nothing is pinned to tasks any more: the grant's effect is recorded on each act it admits, in
-- `workflow_transitions.via` (a JSON object naming the session, the strategy source, the scope and
-- when it was set), on the `approve_design`/`reject_design` row it admitted and on the `landed` row
-- of a landing it admitted. NULL on every other row and on every row written before this: an act
-- with no `via` ran under the task's own strategy, and nothing is inferred later from what a
-- session's grant is now.
ALTER TABLE claude_session_strategies ADD COLUMN scope TEXT;
ALTER TABLE claude_session_strategies ADD COLUMN spec TEXT;
ALTER TABLE claude_session_strategies ADD COLUMN source TEXT;
ALTER TABLE workflow_transitions ADD COLUMN via TEXT;
