-- When each held task was last claimed, released or reclaimed (`timeline::summary::touched_many`'s
-- changelog arm), named by a `slow_sql` line in `jkb serve`'s op log on 2026-12-26 with the build
-- pools busy. `idx_changelog_entity` found a task's rows, then read every change ever logged against
-- it, each with its before and after JSON, to keep the claim-family rows. This partial index holds
-- only those rows, and every column the arm reads, so the arm (whose `op` term repeats this
-- predicate as literals, which a bound parameter cannot satisfy) plans as a covering search. One
-- entry per claim, release or reclaim.
--
-- The session registry's covering index of the same change is the sessions extension's own
-- migration (`claude_session/migrations/V1__session_state_index.sql`): this sequence may touch
-- only the kernel's tables.
CREATE INDEX IF NOT EXISTS idx_changelog_claims
    ON changelog (entity_type, entity_id, op, ts)
    WHERE op IN ('claim', 'release', 'reclaim');
