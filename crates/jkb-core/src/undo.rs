//! Undo: revert a transaction by inverting its changelog entries.
//!
//! ## A transaction is undone whole, or refused
//!
//! [`undo`] refuses a transaction containing work it cannot invert, and [`undo_last`] selects the
//! newest transaction containing **any** work rather than the newest one it happens to be able to
//! invert. Those two sentences are one rule, and the rule is the point of this module.
//!
//! What it replaces is a *retarget*: `undo_last` used to skip a transaction whose entries were not
//! in [`INVERSES`] and revert an older, unrelated one in its place — reporting success. Every
//! member of a three-pass family of defects was that retarget seen through a different hole.
//! Round 4 found `branch_records` missing from the undoable set (**which** tables); round 5 found
//! four upserts logging the op `insert` (**which** op); round 6 found that deriving the op
//! correctly produced `update` entries [`INVERSES`] could not invert (**invertibility**) — a
//! defect *caused* by the previous round's fix. Each axis was closed and the next one opened,
//! because the mechanism underneath — "cannot invert this? revert something else" — was untouched.
//! With the refusal in place a kind of entry nobody has taught this module about is a loud,
//! named refusal that writes nothing, whatever axis it arrives on.
//!
//! **What actually refuses is [`INVERSES`] and the pre-flight in [`undo`], not a list of flows.**
//! Naming flows here went stale within the commit that wrote it: `ns mv`, the claim, the status
//! change and the tag/placement/edge removals a file sync performs were all listed as newly
//! refused and all gained inverses in that same change. Ask the symbols instead — a flow refuses
//! exactly when one of its entries has no row in [`INVERSES`], [`blocker`] says its inverse could
//! not run, or the inverse fails when [`undo`] applies it — and note the two refusals that are
//! none of those: everything at or below the [`watermark`] predates undo history, and a
//! transaction [`already_undone`] is not undone twice.
//!
//! ## Refusal is total; the pre-flight only makes it better worded
//!
//! Two mechanisms, and only the second is the guarantee.
//!
//! [`blocker`] runs during the scan and asks what can be answered by **inspection**: is there an
//! inverse, does the before-state parse, does it name columns the table has, is the changelog key
//! a row id. Those produce a refusal that names the offending entry, so they are worth asking
//! before anything is attempted, and they are cheap. They are **not** exhaustive and cannot be —
//! an inverse that is well-formed in every way `blocker` can see still has to be accepted by the
//! database, and a UNIQUE or CHECK constraint answers that only at apply time.
//!
//! So [`undo`] wraps the apply loop: **any** error out of [`invert_entry`] becomes the same
//! [`refusal`] — the transaction named, nothing changed (the enclosing `write_txn` rolls back,
//! which is why a `&WriteMeta` is required to get here at all), and the next older work
//! transaction to try instead. That covers constraint violations, unreadable payloads, and the
//! entries the `is_work`-filtered scan never pre-flighted at all. Every previous round of this
//! family tried to *predict* one more kind of unrunnable entry; this stops predicting, and a kind
//! nobody has taught this module about is a named refusal rather than a transaction that fails
//! identically for ever.
//!
//! One inspection question is about **other transactions**: [`later_writer`] refuses an entry while
//! a strictly later, live, work transaction has logged an overlapping change to the identical
//! `(entity_type, entity_id)` — reverting it would overwrite that work, or write into a row whose
//! id `SQLite` has since reissued. Two column updates on disjoint columns do not overlap; anything
//! else covers the whole row. Only a later transaction blocks, so the newest work transaction never
//! is and [`undo_last`] is unaffected; an older one undoes once the history above it is peeled
//! back, newest first, and the refusal names the transaction to take back next.
//!
//! ## …which requires every arm to report its result honestly
//!
//! The wrapper can only see failures that are *reported*. Several arms used to answer `Ok(0)` for
//! work they had not done — an `INSERT OR IGNORE` whose UNIQUE key an unlogged writer had
//! re-taken, an `UPDATE … WHERE rowid = ?` addressing a row since deleted, an arm handed no
//! before-state at all — and a lie there is worse than a raw error, because [`undo`] writes its
//! `undo` marker on the strength of it. The user is told "reverted 0 change(s)", exit 0; then
//! clearing the obstruction and re-running meets [`already_undone`], and the before-state is gone
//! for good.
//!
//! So: **a count that could not be taken is not spelled the same as a count of none** (the rule
//! `gitrepo::ahead_count` and `gitrepo::has_own_commits` were each corrected against). [`restored`]
//! is the one place a restoring statement's row count is judged, and a restore reports zero only
//! where a named condition says the row was deliberately not put back — in this module, exactly
//! one: [`restore_children`]'s `WHERE EXISTS` guards, skipping a row whose other endpoint is gone.
//! [`Inverse::DeleteRow`] is the only arm for which zero is honest without a guard, because the
//! state an insert's inverse promises is *absence*, which a `DELETE` matching nothing already has.
//!
//! ## The inverses
//!
//! Listed once, in [`INVERSES`]. **Inserts** are reversed by deleting the affected row by `rowid`
//! (the common "oops, undo that" case for creates). An **item delete** is reversed by restoring it
//! from the complete snapshot `item::remove` recorded in `before` — the item row plus the
//! placements, tag applications, edges, and binding that `ON DELETE CASCADE` took with it. That
//! pairing is what lets `jkb item rm` exist at all: a delete nothing can undo would break the
//! promise that every mutation is reversible.
//!
//! A **column update** ([`Inverse::Columns`]) is reversed by writing the `before` object's fields
//! back to the columns they name. That is not a convention a writer has to remember: wherever
//! [`row_shaped`] says an entry's inverse is driven by a column map, [`crate::changelog`] refuses
//! at the *write* a before-state that is absent, empty, or names anything that is not a column of
//! the table ([`check_restorable`]) — so a payload like `{"content_len": 12}`, which reads as a
//! before-state and restores nothing, fails at its own writer instead of at somebody's later
//! `jkb undo`.
//!
//! The row's `rowid` is stored as the changelog `entity_id` and `entity_type` is the table name.

use std::collections::BTreeSet;

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::Value;

use jkb_types::{Error as TypeError, ItemId};

use crate::changelog::{Entity, InsertInverse, Op};
use crate::store::WriteMeta;
use crate::{changelog, Error, Result};

/// One inversion [`undo`] knows how to perform.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Inverse {
    /// Put an item back from the snapshot `item::remove` recorded.
    ItemSnapshot,
    /// Restore an edge's previous weight.
    EdgeWeight,
    /// Restore a mount's previous configuration.
    MountConfig,
    /// Restore a containment row's previous container and position.
    ContainmentRow,
    /// Restore a sync journal row's previous state, or neutralize one whose transaction is being undone.
    SyncStateRow,
    /// Write the `before` object's fields back to the columns they name, keyed on `entity_id`.
    ///
    /// The generic answer for a write that changed an existing row, and the one that needs
    /// nothing hand-written per statement: what a writer already has to supply — the values
    /// that were there before — *is* the inverse. A **subset** of the table's columns, since a
    /// write that touched one column restores one column.
    Columns,
    /// Put a deleted row back, from the columns `before` names.
    ///
    /// The mirror image of [`Inverse::Columns`], driven by the same payload — but validated more
    /// strictly: a deleted row's before-state must name **every** column of its table, because
    /// there is no surviving row for the unnamed ones to keep their values in. See
    /// [`check_restorable`]. A plain `INSERT`, so a key some unlogged writer has re-taken is a
    /// refusal rather than a swallowed conflict — see [`reinsert_row`].
    ReinsertRow,
    /// Delete the inserted row by `rowid`.
    DeleteRow,
    /// Append a design update that reverts the one inserted ([`crate::design::revert_update`]) —
    /// the [`InsertInverse::ForwardUpdate`] answer. Nothing is deleted.
    DesignRevert,
}

/// The generic inverse driven by a before-state made of column values, if this entry has one —
/// which is the question [`check_restorable`] validates and nothing else needs to ask.
fn row_shaped(op: &str, table: &str) -> Option<Inverse> {
    inverse_for(op, table).filter(|i| matches!(i, Inverse::Columns | Inverse::ReinsertRow))
}

/// The op an item delete is logged with, and the table it names — the one pair whose before-state
/// is a *cascade snapshot* rather than a plain column map.
const DELETE: &str = "delete";

/// The column map inside a before-state.
///
/// The payload itself, everywhere except an item delete: `item::remove` wraps the row's columns
/// in a cascade snapshot under `item`, beside the placements/tags/edges the cascade took. One
/// unwrapping rule, so the validator and the restorer cannot come to disagree about which object
/// the columns are in.
fn column_map<'a>(op: &str, table: &str, before: Option<&'a Value>) -> Option<&'a Value> {
    if is_cascade_snapshot(op, table) {
        return before.and_then(|b| b.get("item"));
    }
    before
}

/// Whether this entry's before-state is a **cascade snapshot** rather than a plain column map.
///
/// The one pair, asked in one place. [`column_map`] unwraps on it and [`check_restorable`]
/// dispatches on it, and those two disagreeing about which object holds the columns is a failure
/// this module has already had once — so they read the answer from here rather than each
/// re-spelling the test.
fn is_cascade_snapshot(op: &str, table: &str) -> bool {
    op == DELETE && table == Entity::Items.as_str()
}

/// The column names `table` has, straight from the schema.
///
/// Read rather than listed: a column list kept beside the schema is exactly the drift this
/// module has spent three passes on, and `pragma_table_info` cannot be out of date.
fn table_columns(conn: &Connection, table: &str) -> Result<BTreeSet<String>> {
    let mut stmt = conn.prepare_cached("SELECT name FROM pragma_table_info(?1)")?;
    let rows = stmt.query_map([table], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<BTreeSet<_>, _>>()?)
}

/// Refuse, **at the write**, a before-state that would restore nothing.
///
/// [`Inverse::Columns`] and [`Inverse::ReinsertRow`] can only put back what they are given, so a
/// payload that is absent, empty, or describes something other than the table's columns is an
/// inverse that silently does nothing — which is the shape this module keeps being bitten by.
/// `item::set_content` logged `{"content_len": 12}`, which reads like a before-state and restores
/// no content at all; `edge::unlink` logged `{"src": …, "dst": …}`, which are the *arguments* it
/// was called with rather than the columns `edges` has.
///
/// Checked here so the failure lands on the writer that got it wrong, in its own test, rather
/// than on an unrelated user's `jkb undo` much later.
///
/// # Errors
/// Returns a validation error naming the entity and the offending key.
pub(crate) fn check_restorable(
    conn: &Connection,
    op: &str,
    table: &str,
    before: Option<&Value>,
) -> Result<()> {
    check_restorable_as(conn, op, table, before, Reading::Write)
}

/// Who is asking whether a before-state can restore its row: the writer about to log it, or
/// `undo` about to replay one that is already in the log.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// Every column the table has now — the rule for anything logged from here on.
    Write,
    /// The same rule, less the columns a table gained after rows were logged without them and
    /// that a restore can do without ([`LATER_ID_COLUMNS`]).
    Replay,
}

/// The tables whose `id` column was added after deletes of them had been logged, and logged
/// whole, without one: `placements` and `tag_applications` until V029.
///
/// A replayed delete of either that names no `id` is put back under a fresh one, which `INSERT`
/// assigns when the column is omitted. Refusing it instead was measured to buy nothing: the row
/// was lost, and the refusal's own recommended escape (`jkb undo <older txn>`) then reached the
/// same row the refusal was protecting, through the old insert's reused rowid. A fresh id is
/// above every id the changelog names (V029 set the high-water mark there), so it collides with
/// nothing. **Replay only**: a writer logging a delete of either table without its `id` is still
/// refused at the write.
const LATER_ID_COLUMNS: &[Entity] = &[Entity::Placements, Entity::TagApplications];

/// The `items` columns added after item deletes had been logged, whole, without them: V030's
/// vector provenance. A replayed delete that names neither puts the item back at `content_rev` 0
/// and `chunked_rev` NULL. Its vector and `vector_sources` row went with the delete, so it is
/// pending whatever its rev. A NULL `chunked_rev` on a document that has chunks is read by the
/// chunker as "cut at revision 0" (`jkb-ingest`'s `needs_rechunk_sql`, the one place that rule
/// lives), so a later edit still re-cuts it. What a restore cannot recover is an edit made *before*
/// such a delete and before V030: nothing recorded it, and its chunks are taken as current.
/// **Replay only**, like [`LATER_ID_COLUMNS`]: `item::remove` logs both.
const LATER_ITEM_COLUMNS: &[&str] = &["content_rev", "chunked_rev"];

/// The columns a before-state may leave out of a whole-row delete when read for `reading`.
fn tolerated_missing(op: &str, table: &str, reading: Reading) -> &'static [&'static str] {
    let later = reading == Reading::Replay
        && op == DELETE
        && Entity::parse(table).is_some_and(|e| LATER_ID_COLUMNS.contains(&e));
    if later {
        &["id"]
    } else {
        &[]
    }
}

/// [`check_restorable`] for a before-state already in the log — what `undo` itself asks.
fn check_replayable(
    conn: &Connection,
    op: &str,
    table: &str,
    before: Option<&Value>,
) -> Result<()> {
    check_restorable_as(conn, op, table, before, Reading::Replay)
}

/// The shared body of [`check_restorable`] and [`check_replayable`].
fn check_restorable_as(
    conn: &Connection,
    op: &str,
    table: &str,
    before: Option<&Value>,
    reading: Reading,
) -> Result<()> {
    // THE ONE PAIR `row_shaped` DECLINES, CHECKED ANYWAY. An item delete's before-state is a
    // whole-cascade snapshot, so it is not a column map and `row_shaped` answers `None` — which
    // left `items`, the one table carrying a bespoke inverse, as the one table nothing validated.
    // The `item` object *inside* the snapshot is an ordinary column map, put back by the same
    // `reinsert_row` every other deleter uses, so it is held to the same completeness rule.
    // Without this, `items` had **two** hand-written 15-column lists (`item::snapshot`'s SELECT
    // and this module's restore) and the next column added to the table would have been dropped
    // by both, silently, on every restore.
    if is_cascade_snapshot(op, table) {
        let may_omit = if reading == Reading::Replay {
            LATER_ITEM_COLUMNS
        } else {
            &[]
        };
        return check_columns(
            conn,
            op,
            table,
            column_map(op, table, before),
            true,
            may_omit,
        );
    }
    let Some(inverse) = row_shaped(op, table) else {
        return Ok(());
    };
    check_columns(
        conn,
        op,
        table,
        before,
        inverse == Inverse::ReinsertRow,
        tolerated_missing(op, table, reading),
    )
}

/// The shared body: `before` must be a non-empty object naming only columns of `table`, and —
/// when `whole_row` — **every** column of it but those in `may_omit`.
fn check_columns(
    conn: &Connection,
    op: &str,
    table: &str,
    before: Option<&Value>,
    whole_row: bool,
    may_omit: &[&str],
) -> Result<()> {
    let fields = before.and_then(Value::as_object).filter(|o| !o.is_empty());
    let Some(fields) = fields else {
        return Err(TypeError::Validation(format!(
            "a `{op}` on `{table}` is undone by writing its before-state back to the columns it \
             names, so it must be logged with a non-empty before-state; without one `jkb undo` \
             would restore nothing and report success"
        ))
        .into());
    };
    let columns = table_columns(conn, table)?;
    for key in fields.keys() {
        if !columns.contains(key) {
            return Err(TypeError::Validation(format!(
                "`{key}` is not a column of `{table}`, so undoing this `{op}` would not restore \
                 it — log the previous value under the column's own name"
            ))
            .into());
        }
    }
    // A DELETED ROW'S BEFORE-STATE MUST BE THE WHOLE ROW. An update leaves the row in place, so
    // the columns it does not name keep their values; a delete leaves nothing, so an unnamed
    // column is a value that cannot come back.
    //
    // The rule earns its place on the columns the reinsert does NOT complain about. `reinsert_row`
    // issues a plain `INSERT` (see there), so omitting a `NOT NULL` column with no default
    // (`branch_records.created_at`) raises and leaves through `undo`'s funnel as a named refusal —
    // loud, and no worse than this check. An omitted *nullable* column is the silent case: the row
    // comes back, reported as restored, holding the column's default in place of what was there.
    //
    // Checked against the schema rather than a list, so adding a column to a table makes every
    // deleter of it fail at its next write until the column is logged. That is the property a
    // per-writer assertion cannot have: it covers columns nobody has added yet.
    if whole_row {
        let missing: Vec<&str> = columns
            .iter()
            .filter(|c| !fields.contains_key(*c) && !may_omit.contains(&c.as_str()))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(TypeError::Validation(format!(
                "the before-state for this `{op}` on `{table}` does not name {} — undoing a \
                 delete re-inserts the row from exactly what is logged, so an unnamed column \
                 comes back as its default, or the whole row is silently not restored at all",
                missing.join(", ")
            ))
            .into());
        }
    }
    Ok(())
}

/// A JSON before-state value as something `rusqlite` can bind.
fn as_sql(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
        Value::Number(n) => n.as_i64().map_or_else(
            || n.as_f64().map_or(SqlValue::Null, SqlValue::Real),
            SqlValue::Integer,
        ),
        Value::String(s) => SqlValue::Text(s.clone()),
        // A JSON column (`items.metadata`, `placements.metadata`) round-trips as its text.
        other => SqlValue::Text(other.to_string()),
    }
}

/// The before-state's fields as `(quoted column, bound value)`, having re-checked that each names
/// a column of `table`.
///
/// Re-checked here as well as at the write because a row may have been logged by a build whose
/// idea of the schema differs; the identifiers are spliced into SQL, so "these came from
/// `pragma_table_info`" has to be true at the moment they are used, not merely when they were
/// written.
fn restorable_fields(
    conn: &Connection,
    op: &str,
    table: &str,
    before: Option<&Value>,
) -> Result<Vec<(String, SqlValue)>> {
    check_replayable(conn, op, table, before)?;
    Ok(column_map(op, table, before)
        .and_then(Value::as_object)
        .map(|fields| {
            fields
                .iter()
                .map(|(column, value)| (format!("\"{column}\""), as_sql(value)))
                .collect()
        })
        .unwrap_or_default())
}

/// The row count a **restoring** statement reported, or the error that a restore which restored
/// nothing is.
///
/// A count that could not be taken must not be spelled the same as a count of none — the rule
/// `gitrepo::ahead_count` and `gitrepo::has_own_commits` were each corrected against, here in
/// undo's arms. Every arm of [`invert_entry`] returns a row count, [`undo`] adds it to the number
/// it reports as reverted, and an arm that restored nothing while returning `Ok(0)` is claiming to
/// have done work it did not do. That lie is not merely a wrong number: **`undo` writes its
/// `undo` marker only when every inverse succeeded**, so a truthful failure is a named refusal the
/// user can retry after clearing whatever is in the way, while `Ok(0)` reports success, marks the
/// transaction undone, and makes the retry refuse with "it has already been undone" — the
/// before-state gone for good.
///
/// So a restore reports zero **only** where a named condition says the row was deliberately not
/// put back; every other zero comes through here. The one such condition in this module is an
/// endpoint that no longer exists (see [`restore_children`]), and it is expressed as a `WHERE
/// EXISTS` guard on the statement rather than as an `OR IGNORE` that would also hide a conflict.
fn restored(rows: usize, nothing_happened: &str) -> Result<usize> {
    if rows == 0 {
        return Err(
            TypeError::Validation(format!("it restored nothing — {nothing_happened}")).into(),
        );
    }
    Ok(rows)
}

/// Put the columns named in `before` back on the row `entity_id` identifies.
fn restore_columns(
    conn: &Connection,
    op: &str,
    table: &str,
    entity_id: &str,
    before: Option<&Value>,
) -> Result<usize> {
    // The table name spliced into the SQL comes from `Entity`, never from the string the log
    // handed us — the same rule the `DeleteRow` arm follows.
    let Some(entity) = Entity::parse(table) else {
        return Err(TypeError::Validation(format!(
            "cannot restore columns of unknown table '{table}'"
        ))
        .into());
    };
    let fields = empty_is_a_refusal(restorable_fields(conn, op, table, before)?, op, table)?;
    // Every key column here is an integer one; a row id that is not a number is a corrupt entry,
    // not something to coerce.
    let row: i64 = entity_id.parse().map_err(|_| {
        TypeError::Validation(format!("bad {table} row id '{entity_id}' in changelog"))
    })?;
    let mut args: Vec<SqlValue> = fields.iter().map(|(_, v)| v.clone()).collect();
    args.push(SqlValue::Integer(row));
    // ADDRESSED BY `rowid`, always. Every entity with this inverse records `entity_id` as one —
    // the same convention `InsertInverse::DeleteRow` relies on — so there is no per-table key
    // column to keep in step with the schema. A list of them was tried and removed: `SQLite` reads
    // a double-quoted identifier that resolves to no column as a **string literal**, so a wrong
    // key in the `WHERE` matched nothing in perfect silence, and the test written to check the
    // list passed with a fabricated column name in it.
    let sql = format!(
        "UPDATE \"{}\" SET {} WHERE rowid = ?",
        entity.as_str(),
        fields
            .iter()
            .map(|(c, _)| format!("{c} = ?"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    // NO ROW, NO RESTORE. `UPDATE … WHERE rowid = ?` matching nothing means the row this entry
    // describes is gone — deleted by a later transaction, or an `items` row whose delete is being
    // undone in the wrong order — so the before-state was written nowhere. Reported as zero it was
    // indistinguishable from a restore that happened, and the marker written on the strength of it
    // made the retry refuse.
    restored(
        conn.prepare_cached(&sql)?.execute(params_from_iter(args))?,
        &format!(
            "no row of `{table}` has rowid {row} any more, so its previous values have \
                  nowhere to go — put that row back first, or revert the change that removed it"
        ),
    )
}

/// A before-state that named no column is a refusal, not an empty restore.
///
/// [`check_restorable`] has already refused an absent or empty before-state for every op/table
/// pair [`row_shaped`] covers, so this cannot fire for one of them — and an unreachable
/// `return Ok(0)` in its place is the same lie as any other: it says "restored, zero rows".
fn empty_is_a_refusal(
    fields: Vec<(String, SqlValue)>,
    op: &str,
    table: &str,
) -> Result<Vec<(String, SqlValue)>> {
    if fields.is_empty() {
        return Err(TypeError::Validation(format!(
            "the before-state logged for this `{op}` on `{table}` names no column of it, so there \
             is nothing to restore"
        ))
        .into());
    }
    Ok(fields)
}

/// Put a deleted row back, exactly as `before` describes it.
fn reinsert_row(conn: &Connection, op: &str, table: &str, before: Option<&Value>) -> Result<usize> {
    let Some(entity) = Entity::parse(table) else {
        return Err(TypeError::Validation(format!(
            "cannot restore a row of unknown table '{table}'"
        ))
        .into());
    };
    let fields = empty_is_a_refusal(restorable_fields(conn, op, table, before)?, op, table)?;
    // A PLAIN `INSERT`. This was `INSERT OR IGNORE`, on two rationales that were both false.
    //
    // *"so a row whose foreign keys are gone is skipped rather than failing the whole undo."*
    // `SQLite`'s ON CONFLICT clauses apply to UNIQUE, NOT NULL, CHECK and PRIMARY KEY constraints
    // and **not** to FOREIGN KEY constraints, so `OR IGNORE` never skipped a dangling-endpoint row
    // — it raised, exactly as a plain `INSERT` does. Verified by execution, not by reading. What
    // does skip such a row is `restore_children`'s explicit `WHERE EXISTS` guards.
    //
    // *"so a re-run is not an error."* A completed undo is refused by `already_undone`; a
    // rolled-back one left nothing behind to collide with.
    //
    // What `OR IGNORE` did do was swallow the case this whole module exists for: a later
    // writer re-taking a UNIQUE key (`ns::ensure` re-creating a deleted `namespaces.path`,
    // `apply_doc` re-placing a placement, `jkb task depend` re-linking an edge). The conflict
    // vanished, the arm answered `Ok(0)`, the CLI printed "reverted 0 change(s)" and exited 0 —
    // and then the marker was written, so clearing the conflict and re-running met "it has already
    // been undone" with the row's `metadata` — its namespace type, a file's sync structure, a
    // repo's gate — gone for good. Now the conflict leaves through `undo`'s funnel as a named
    // refusal, nothing is marked, and the retry works.
    let sql = format!(
        "INSERT INTO \"{}\" ({}) VALUES ({})",
        entity.as_str(),
        fields
            .iter()
            .map(|(c, _)| c.clone())
            .collect::<Vec<_>>()
            .join(", "),
        vec!["?"; fields.len()].join(", ")
    );
    // Not wrapped in `restored`: an unqualified `INSERT … VALUES` either inserts its one row or
    // raises, so a zero here is not a state. It is `OR IGNORE` that makes zero reachable, which is
    // the whole reason it is gone.
    Ok(conn
        .prepare_cached(&sql)?
        .execute(params_from_iter(fields.into_iter().map(|(_, v)| v)))?)
}

/// **The** list of inversions this module implements, as data: `(op, entity_type, inverse)`,
/// where a `None` entity type matches any table.
///
/// [`undo`] dispatches on it and refuses any *work* entry it does not cover, so a gap here is a
/// named refusal rather than an unrelated transaction quietly disappearing. It was the latter
/// once: the `update`+`mounts` inverse was added to `undo` alone, and a bare `jkb undo` — which
/// is the only form any surface offers, since nothing prints txn ids — walked straight past a
/// mount edit and reverted an older transaction, deleting the mount it had been asked to restore.
const INVERSES: &[(Op, Option<Entity>, Inverse)] = &[
    // The hand-written ones come first: `inverse_for` is first-match-wins, and each of these is a
    // table whose before-state is NOT a plain column map (an item delete carries a whole cascade
    // snapshot) or whose row is keyed by something `entity_id` does not hold.
    (Op::Delete, Some(Entity::Items), Inverse::ItemSnapshot),
    (Op::Update, Some(Entity::Edges), Inverse::EdgeWeight),
    (Op::Update, Some(Entity::Mounts), Inverse::MountConfig),
    (
        Op::Update,
        Some(Entity::Containment),
        Inverse::ContainmentRow,
    ),
    // (`insert` is deliberately absent from these table-specific entries and handled by the
    // wildcard below, whose membership is DERIVED from `Entity::insert_inverse`.)
    // A sync transaction deletes items AND advances the file's journal. With no inverse here
    // the journal survived the undo, so `last_synced_hash` still described bytes whose items
    // were gone — and the next reconcile saw "KB changed, disk did not" and exported an
    // item-less render over the file, silently emptying it. `undo_last` could select such a
    // transaction (it inserts items), so this was reachable by a bare `jkb undo` with the
    // watcher running.
    // NOT work — see `is_work`. This inverse exists to accompany a sync transaction that also
    // touched items; on its own the journal is bookkeeping, not the user's change.
    (Op::Update, Some(Entity::SyncState), Inverse::SyncStateRow),
    // …then the generic pair, which is where a new table should go. Both are driven by the
    // before-state the writer already records, and `changelog::write` refuses one that could not
    // restore anything — so adding a row here is a claim the compiler and the writer's own first
    // write both check, rather than a promise to have written the right SQL somewhere else.
    (Op::Update, Some(Entity::Items), Inverse::Columns),
    // The claim ops write `items` columns like any other write; naming them keeps `jkb undo`
    // after a `jkb task start` working instead of refusing on the claim that came with it.
    (Op::Claim, Some(Entity::Items), Inverse::Columns),
    (Op::Release, Some(Entity::Items), Inverse::Columns),
    (Op::Reclaim, Some(Entity::Items), Inverse::Columns),
    (Op::Update, Some(Entity::Bindings), Inverse::Columns),
    (Op::Update, Some(Entity::Placements), Inverse::Columns),
    (Op::Update, Some(Entity::TagApplications), Inverse::Columns),
    // `tag::rename_facet` rewrites `tag_defs.facet` and every application's, one logged entry per
    // row. Before that it logged one entry keyed on the facet *name* — not a row id, describing
    // none of the applications — so `jkb tag rename` left every later bare `jkb undo` refusing
    // that transaction, with no surface printing a txn id to escape it with.
    (Op::Update, Some(Entity::TagDefs), Inverse::Columns),
    (Op::Update, Some(Entity::Namespaces), Inverse::Columns),
    (Op::Update, Some(Entity::Ingestions), Inverse::Columns),
    // A design's doc target and sources are rows of their own (V026) so each write undoes alone,
    // and the target's UNIQUE path refuses an undo that would hand one file to two designs.
    (Op::Update, Some(Entity::DesignDocTargets), Inverse::Columns),
    (Op::Update, Some(Entity::DesignSources), Inverse::Columns),
    // A session's strategy: chosen again (an update), or cleared to the app default (a delete).
    (
        Op::Update,
        Some(Entity::ClaudeSessionStrategies),
        Inverse::Columns,
    ),
    // A self-approval mark's confirmation (V041): an update undone like any other. Its insert is
    // the `DeleteRow` wildcard below, undone with the approval that wrote it.
    (
        Op::Update,
        Some(Entity::DesignSelfApprovals),
        Inverse::Columns,
    ),
    (Op::Delete, Some(Entity::Placements), Inverse::ReinsertRow),
    (
        Op::Delete,
        Some(Entity::TagApplications),
        Inverse::ReinsertRow,
    ),
    (Op::Delete, Some(Entity::Edges), Inverse::ReinsertRow),
    // `containment::uncontain`: the `tasks` file sync drops a filed task's container when its
    // line is out-dented.
    (Op::Delete, Some(Entity::Containment), Inverse::ReinsertRow),
    (Op::Delete, Some(Entity::Namespaces), Inverse::ReinsertRow),
    (
        Op::Delete,
        Some(Entity::ClaudeSessionStrategies),
        Inverse::ReinsertRow,
    ),
    // A design update is reverted by a newer update, never by deleting the row (D53.4).
    (
        Op::Insert,
        Some(Entity::DesignUpdates),
        Inverse::DesignRevert,
    ),
    // Any table whose inserts delete by rowid; an insert into anything else is uninvertible, not
    // deleted on a guess. The wildcard entry must stay LAST: `inverse_for` is first-match-wins, so
    // a table-specific `insert` inverse placed after it would never be reached.
    (Op::Insert, None, Inverse::DeleteRow),
];

/// Whether an entry is the user's **work**, as opposed to bookkeeping that rides along with it.
///
/// Two consequences, and they are the whole selection policy. A transaction made only of
/// non-work entries is not what a bare `jkb undo` reaches for; and a non-work entry does not
/// make its transaction refusable, because failing to rewind a marker is not failing to give
/// work back.
///
/// The two members earn it differently. Several sync transactions write nothing but the
/// journal — a refusal flagging `needs_attention`, a re-settle, a legacy row being populated —
/// and once `sync_state` joined the inverse list those became "the last invertible
/// transaction", so `jkb undo` meaning to take back a `task add` rewound a journal flag,
/// reported "reverted 1 change(s)", left the task untouched and made the refused file invisible
/// to `jkb doctor`. An `undo` marker is the record that a transaction was reverted; undoing an
/// undo is not something this module does, and treating the marker as work would make every
/// `jkb undo` after the first refuse.
fn is_work(op: &str, table: &str) -> bool {
    // A pair this build cannot name is not bookkeeping — an entry from a newer binary is the
    // user's work until something here says otherwise, and the alternative (unknown = skip) is
    // the silent retarget this module exists to delete.
    let Some((op, table)) = Op::parse(op).zip(Entity::parse(table)) else {
        return true;
    };
    !BOOKKEEPING.contains(&(op, table))
}

/// The entries [`is_work`] excludes — **the list, spelled once**, because `undo_last`'s selection
/// query needs the same pairs and a `matches!` in Rust cannot be handed to `SQLite`.
///
/// It was written out twice, and the two copies did not do the same job: mutating the predicate
/// changed nothing about which transaction a bare `jkb undo` picked, because the query had its own
/// copy. Two spellings of one rule is the shape this whole module is a correction of.
const BOOKKEEPING: &[(Op, Entity)] = &[
    (Op::Update, Entity::SyncState),
    // A compaction rewrites how a design is stored, not what it says.
    (Op::Update, Entity::DesignSnapshots),
    (Op::Undo, Entity::Changelog),
];

/// Tables a bare `jkb undo` reaches **past** when choosing the last change, although each entry is
/// still work: an explicit `jkb undo <txn>` naming such a transaction refuses it by name, because
/// nothing inverts it.
///
/// Not [`BOOKKEEPING`], which is skipped by the selection *and* by [`undo`] itself (inverted as
/// zero rows). A run request (`exec_requests`) is the audit record of something done outside the
/// database — undo cannot un-run a command or un-ask a request — and it is written by transactions
/// the user did not choose: any session's `exec.status` that expires an overdue request, a session's
/// end. Were it selectable, each would become "the last change" and a bare `jkb undo` would refuse
/// it over and over while the user's real last change stood behind it.
const PASSED_OVER: &[Entity] = &[Entity::ExecRequests];

/// The inversion for a changelog entry, or `None` if this module cannot reverse it.
///
/// The wildcard `insert` entry is narrowed here rather than in the list: an insert is only
/// reversible by `DELETE … WHERE rowid = ?` for a table that answered
/// [`InsertInverse::DeleteRow`], which is the same derivation [`crate::changelog::write`]
/// enforces at the writer. A row naming any other table — from a hand-edited log, or a binary
/// that knows tables this one does not — is uninvertible, not deleted on a guess.
fn inverse_for(op: &str, table: &str) -> Option<Inverse> {
    // THE STRINGS STOP HERE. A changelog row is read back as two strings — a row a *newer* binary
    // wrote can name an op or a table this build does not know, which is a refusal, not a guess —
    // but they are turned into the closed types at this one door, so [`INVERSES`] holds no
    // literal anyone can mistype. A typo in the table half used to be worse than a missing
    // inverse: `check_restorable`'s gate runs through this lookup, so the same typo silently
    // switched off the write-time before-state validation for that table as well.
    let (op, table) = Op::parse(op).zip(Entity::parse(table))?;
    let inverse = INVERSES
        .iter()
        .find(|(o, t, _)| *o == op && t.is_none_or(|t| t == table))
        .map(|(_, _, inv)| *inv)?;
    if inverse == Inverse::DeleteRow && table.insert_inverse() != InsertInverse::DeleteRow {
        return None;
    }
    Some(inverse)
}

/// Invert one changelog entry, returning how many rows it changed.
///
/// Only called for entries [`inverse_for`] covers — [`undo`] refuses the transaction otherwise
/// — except for non-work entries, which are skipped with `Ok(0)`.
///
/// # Errors
/// Returns a validation error for a malformed `entity_id`, or for an unreadable or unusable
/// before-state.
fn invert_entry(
    conn: &Connection,
    meta: &WriteMeta,
    op: &str,
    table: &str,
    entity_id: &str,
    before: Option<&str>,
) -> Result<usize> {
    let mut rows = 0;
    // Dispatch through `INVERSES` — the same list `undo` refuses a missing entry from.
    let Some(inverse) = inverse_for(op, table) else {
        // ZERO IS THE ANSWER FOR BOOKKEEPING, AND ONLY FOR IT. The one member that gets here is
        // the `undo` marker itself: undoing an undo is not something this module does, and there
        // is no work behind the entry to leave un-restored. A *work* entry with no inverse is
        // `blocker`'s refusal, so reaching here with one would mean the scan and the dispatch
        // disagree about `INVERSES` — which is the "reverted 0 change(s)" that left the row you
        // asked about untouched, back again one layer down.
        return if is_work(op, table) {
            Err(TypeError::Validation(format!(
                "no inverse for `{op}` on `{table}`, and the pre-flight did not catch it"
            ))
            .into())
        } else {
            Ok(0)
        };
    };
    // A `match`, not an if-chain with a fall-through: the fall-through was
    // `DELETE FROM <table>`, so a future `Inverse` variant added to the enum and the table
    // but not to the dispatch compiled clean and deleted the row it was meant to restore
    // — the same shape as the mount bug above. Adding a variant now stops this compiling.
    let rowid = || -> Result<i64> {
        entity_id
            .parse::<i64>()
            .map_err(|_| TypeError::Validation(format!("bad entity id '{entity_id}'")).into())
    };
    let snapshot = |what: &str| -> Result<Option<Value>> {
        before
            .map(|b| {
                serde_json::from_str(b).map_err(|e| {
                    Error::from(TypeError::Validation(format!(
                        "unreadable {what} in changelog: {e}"
                    )))
                })
            })
            .transpose()
    };
    // AN ABSENT BEFORE-STATE IS A REFUSAL, NOT AN EMPTY RESTORE. Four arms used to read it with
    // `if let Some(snap)`, so an entry logged without one restored nothing and answered `Ok(0)` —
    // the same lie as a swallowed conflict, and the more dangerous one on the three arms
    // `check_restorable` does not cover (`edges`, `mounts`, `containment` are not `row_shaped`,
    // so nothing validates their payloads at the write). Unreachable today, because every one of
    // those entries is written by `changelog::upsert`, which derives `update` from a before-state
    // being present — but "unreachable" is what the `OR IGNORE` conflict was assumed to be too.
    let required = |what: &str| -> Result<Value> {
        snapshot(what)?.ok_or_else(|| {
            Error::from(TypeError::Validation(format!(
                "reversing `{op}` on `{table}` needs the {what} it was logged with, and this entry \
                 has none"
            )))
        })
    };
    match inverse {
        // An item delete is inverted by putting the snapshot back (see `restore_item`).
        Inverse::ItemSnapshot => {
            rows += restore_item(conn, &required("item snapshot")?)?;
        }
        // An edge weight update is inverted by putting the previous weight back. Without
        // this the edge would keep whatever weight the undone transaction gave it.
        Inverse::EdgeWeight => {
            rows += restore_edge_weight(conn, rowid()?, &required("edge before-state")?)?;
        }
        Inverse::SyncStateRow => {
            rows += revert_sync_state(conn, entity_id, snapshot("sync journal before-state")?)?;
        }
        // A forward update, appended: the reverted row stays, as every peer that merged it has it.
        Inverse::DesignRevert => {
            rows += crate::design::revert_update(conn, meta, rowid()?)?;
        }
        // A mount edit is inverted by putting the previous configuration back. `jkb mount
        // create` doubles as the update command, so without this the generic insert
        // inverse would `DELETE FROM mounts` and destroy a mount that existed before the
        // transaction, leaving its `file://` bindings with nothing to sync them.
        Inverse::MountConfig => {
            rows += restore_mount_config(conn, rowid()?, &required("mount before-state")?)?;
        }
        // Re-parenting is an update, not an insert (`containment::contain` upserts on the
        // child), so the generic inverse would delete a row that existed beforehand and
        // un-parent the item instead of putting its previous container back.
        Inverse::ContainmentRow => {
            rows +=
                restore_containment_row(conn, rowid()?, &required("containment before-state")?)?;
        }
        // Every write that changed an existing row, for the `(op, table)` pairs `INVERSES` maps
        // here: put the columns named in `before` back. Nothing is hand-written per statement,
        // so a new `UPDATE items SET …` gains an inverse by supplying its before-state — which
        // `changelog::write` requires of it anyway.
        Inverse::Columns => {
            let snap = snapshot("column before-state")?;
            rows += restore_columns(conn, op, table, entity_id, snap.as_ref())?;
        }
        // …and the mirror image for a delete: the row `before` describes, put back whole.
        Inverse::ReinsertRow => {
            let snap = snapshot("deleted row")?;
            rows += reinsert_row(conn, op, table, snap.as_ref())?;
        }
        // THE ONE ARM WHERE ZERO IS AN HONEST ANSWER, and the condition is worth naming because
        // every other arm here now refuses one. The inverse of an insert is *absence*: a `DELETE`
        // matching no row means the row this transaction created is already gone — dropped by a
        // later `jkb item rm`, or cascaded away with its parent — so the state this arm promises
        // is the state that already holds. Every restoring arm promises the opposite (a row with
        // particular values *present*), which no count of zero can be evidence of.
        Inverse::DeleteRow => {
            // The interpolated name comes from the **enum**, not from the string the log handed
            // us: a row written by a newer binary, or a hand-edited log, cannot name a table this
            // build will splice into SQL.
            let entity = Entity::parse(table)
                .filter(|e| e.insert_inverse() == InsertInverse::DeleteRow)
                .ok_or_else(|| {
                    TypeError::Validation(format!("cannot undo unknown table '{table}'"))
                })?;
            // THE ONE NAMED SKIP IN THIS ARM: a namespace this transaction created that later
            // work has since moved into is kept, and counts nothing — see `namespace_is_occupied`.
            // The transaction is still marked undone as a whole, so this entry is never revisited:
            // undoing the later work afterwards does not come back for the namespace (its own
            // entries never logged it, since it already existed), and the namespace stays, empty.
            if entity == Entity::Namespaces && namespace_is_occupied(conn, rowid()?)? {
                return Ok(rows);
            }
            rows += conn
                .prepare_cached(&format!("DELETE FROM {} WHERE rowid = ?1", entity.as_str()))?
                .execute([rowid()?])?;
        }
    }
    Ok(rows)
}

/// Whether namespace `id` holds something that is not the transaction being undone's to take
/// back: a child namespace, an item placement, or a mount.
///
/// Deleting such a namespace would cascade the placements and the mount away (`ON DELETE
/// CASCADE`) — work the user never asked to take back, with no entry of its own to restore it
/// from — and a child would fail the `parent_id` foreign key. So the creation's inverse **keeps**
/// an occupied namespace instead (see the `DeleteRow` arm). Anything the transaction being undone
/// put there itself was logged after the namespace and has already been inverted (`undo` walks
/// its entries newest first), so by the time this runs only other transactions' work can remain.
///
/// That is the everyday case, not a corner: `ns::ensure` logs only the namespaces it *creates*, so
/// the first `task add` into a fresh namespace logs the namespace and every later one does not.
/// Refusing here instead turned an explicit `jkb undo <that first transaction>` that used to work
/// into a refusal; keeping the row leaves exactly the state that undo produced before namespaces
/// were logged at all.
fn namespace_is_occupied(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM namespaces WHERE parent_id = ?1)
                 OR EXISTS (SELECT 1 FROM placements WHERE namespace_id = ?1)
                 OR EXISTS (SELECT 1 FROM mounts WHERE namespace_id = ?1)",
        )?
        .query_row([id], |r| r.get(0))?)
}

/// Put an edge's previous weight back on the row `row` identifies.
fn restore_edge_weight(conn: &Connection, row: i64, snap: &Value) -> Result<usize> {
    restored(
        conn.prepare_cached("UPDATE edges SET weight = ?2 WHERE rowid = ?1")?
            .execute(params![row, snap.get("weight").and_then(Value::as_f64)])?,
        &format!("edge {row} is gone, so its previous weight has nowhere to go"),
    )
}

/// Put a mount's previous configuration back on the namespace `row` identifies.
fn restore_mount_config(conn: &Connection, row: i64, snap: &Value) -> Result<usize> {
    let field = |k: &str| snap.get(k).and_then(Value::as_str).map(str::to_owned);
    restored(
        conn.prepare_cached(
            "UPDATE mounts
                SET backing_uri = ?2, sync_mode = ?3, serializer = ?4,
                    include_glob = ?5, exclude_glob = ?6, conflict_policy = ?7
              WHERE namespace_id = ?1",
        )?
        .execute(params![
            row,
            field("backing_uri"),
            field("sync_mode"),
            field("serializer"),
            field("include_glob"),
            field("exclude_glob"),
            field("conflict_policy"),
        ])?,
        &format!(
            "namespace {row} has no mount any more, so its previous configuration has nowhere to go"
        ),
    )
}

/// Put an item's previous container and position back on the containment row keyed by `row`.
fn restore_containment_row(conn: &Connection, row: i64, snap: &Value) -> Result<usize> {
    restored(
        conn.prepare_cached(
            "UPDATE containment SET parent_item_id = ?2, position = ?3 WHERE child_item_id = ?1",
        )?
        .execute(params![
            row,
            snap.get("parent_item_id").and_then(Value::as_i64),
            snap.get("position").and_then(Value::as_i64).unwrap_or(0),
        ])?,
        &format!(
            "item {row} is contained by nothing now, so its previous container has nowhere to go"
        ),
    )
}

/// Put one sync journal row back the way it was, or remove one the transaction created.
///
/// `entity_id` is the file **uri**, not a rowid: `sync_state` is keyed on `uri`, so the generic
/// delete-by-rowid inverse would address the wrong row entirely.
///
/// Restoring the hashes is the point. Without an inverse here, undoing a sync deleted the
/// items and left `last_synced_hash` describing bytes that no longer had any — after which the
/// next reconcile read "KB changed, disk did not" and exported an item-less render over the
/// file, silently emptying it.
fn revert_sync_state(conn: &Connection, entity_id: &str, before: Option<Value>) -> Result<usize> {
    let Some(snap) = before else {
        // NO BEFORE-STATE, AND IT IS AMBIGUOUS. `sync_state` writes are always logged with op
        // `update`, so an absent snapshot means either "this transaction created the row" or
        // "this entry was written before the snapshot existed" — and every entry any older
        // binary wrote is the second kind. Deleting on that reading destroys a journal row that
        // may long predate the transaction being undone, taking `base_blob_hash` and the
        // migrated `document` with it and making the file read as never synced.
        //
        // So clear the whole basis for the next direction decision — hash, base blob AND
        // document — rather than deleting the row.
        //
        // Clearing only `last_synced_hash` was tried and is worse than either: `base_blob_hash`
        // and `document` then still described the items this undo had just deleted, so the next
        // reconcile loaded that base, found the disk unchanged against it and the KB now empty,
        // and took the `(false, true)` EXPORT arm — writing an item-less render over the file and
        // stripping every task line from it. Undo is supposed to give work back, not delete more.
        //
        // With all three cleared, `load_base_doc` returns `None`, the base reads as empty, and
        // the disk side's items look like additions. An importing mount re-imports the file and
        // heals itself. An exporting one does **not** simply skip — that claim stood here and was
        // wrong: with no base, both sides read as changed, so the reconcile takes the three-way
        // arm rather than `export_or_skip`, and on an export-only mount that arm exports. What
        // stops it is `wholesale_loss` at the export seam, which refuses any render that
        // contributes no items to a file that declares some. Clearing these three fields is still
        // right — it is what lets an importing mount heal — but it is not by itself the guard.
        // The blob itself is never deleted (`jkb blob ls` still finds it), so this loses a
        // pointer, not content.
        //
        // Zero rows is a lie here as much as on the restoring arm below: nothing in this codebase
        // deletes a `sync_state` row (`grep -n "DELETE FROM sync_state" crates` is empty), so a
        // uri with no row means the journal entry names a file the journal never had — and
        // clearing nothing leaves the base still describing items this undo is deleting, which is
        // precisely the item-less export the paragraph above exists to prevent.
        return restored(
            conn.prepare_cached(
                "UPDATE sync_state
                    SET last_synced_hash = NULL, base_blob_hash = NULL, document = NULL
                  WHERE uri = ?1",
            )?
            .execute(params![entity_id])?,
            &format!("the sync journal has no row for `{entity_id}`, so its base was not cleared"),
        );
    };
    let field = |k: &str| snap.get(k).and_then(Value::as_str).map(str::to_owned);
    restored(
        conn.prepare_cached(
            "UPDATE sync_state
                SET status = ?2, serializer = ?3, last_synced_hash = ?4, base_blob_hash = ?5,
                    document = ?6, parse_error = ?7, quarantine_blob_hash = ?8
              WHERE uri = ?1",
        )?
        .execute(params![
            entity_id,
            field("status"),
            field("serializer"),
            field("last_synced_hash"),
            field("base_blob_hash"),
            // Structure rewinds WITH the hashes. Since D45 the document lives on this row, so
            // restoring the hashes and leaving the structure forward would undo a sync into a KB
            // that disagrees with its own base — the state every export bug here grew out of.
            field("document"),
            // …and so does the explanation for a non-`ok` status, or undo restores
            // `needs_attention` with nothing saying why.
            field("parse_error"),
            field("quarantine_blob_hash"),
        ])?,
        &format!("the sync journal has no row for `{entity_id}` to restore"),
    )
}

/// Why this entry's inverse could not be **run**, judged by inspection alone — or `None` if
/// nothing visible from here stops it.
///
/// It used to ask only whether an inverse *existed*, which is half the question: an entry written
/// under the old, unvalidated contract — `item::set_content`'s `{"content_len": 12}`,
/// `binding::mark_synced`'s absent before-state — has an inverse, passes an existence check, and
/// then dies inside [`restore_columns`]. Asking here instead turns that into a refusal that names
/// the entry and its reason, which is worth having and is why this function exists.
///
/// **It is deliberately not exhaustive, and must not be made to try.** Whether the database will
/// accept a well-formed inverse is knowable only by running it — a restored `tag_defs.facet`
/// whose old name an unlogged `tag::define_facet` has since re-taken violates a UNIQUE index, and
/// no amount of payload inspection sees that coming. What makes refusal *total* is [`undo`]'s
/// wrapper around [`invert_entry`], not this scan; this one only makes the common cases read
/// better. Adding a predicted constraint check here would be the fifth round of predicting.
/// When that wrapper meets a UNIQUE index, [`unique_refusal`] names the key's holder after the fact.
fn blocker(
    conn: &Connection,
    txn_id: i64,
    op: &str,
    table: &str,
    entity_id: &str,
    before: Option<&str>,
) -> Option<String> {
    let Some(inverse) = inverse_for(op, table) else {
        return Some("no inverse for it".to_owned());
    };
    if Entity::parse(table).is_none() {
        return Some(format!("`{table}` is not a table this build knows"));
    }
    let snapshot = match before.map(serde_json::from_str::<Value>).transpose() {
        Ok(snapshot) => snapshot,
        Err(e) => return Some(format!("its before-state is not readable JSON: {e}")),
    };
    // Covers what `row_shaped` declines to shape as well as what it accepts — the item-snapshot
    // arm included, since `check_restorable` now dispatches on the pair rather than on the shape.
    if let Err(e) = check_replayable(conn, op, table, snapshot.as_ref()) {
        return Some(e.to_string());
    }
    // The inverses that address a row by `rowid`. `SyncStateRow`'s key is a file uri and
    // `ItemSnapshot`/`ReinsertRow` take their key from the payload, so neither is asked for one.
    if matches!(
        inverse,
        Inverse::Columns
            | Inverse::DeleteRow
            | Inverse::EdgeWeight
            | Inverse::MountConfig
            | Inverse::ContainmentRow
            | Inverse::DesignRevert
    ) && entity_id.parse::<i64>().is_err()
    {
        return Some(format!("its changelog key `{entity_id}` is not a row id"));
    }
    // A later transaction that wrote the same row: reverting this entry would overwrite its work, or
    // write into a row whose id `SQLite` has since reissued. Asked after the payload checks, so an
    // unreadable entry is named for what is wrong with it, and before the design check, which
    // covers rows keyed by `design_id` that this key match cannot see.
    match later_writer_refusal(conn, txn_id, op, table, entity_id, snapshot.as_ref()) {
        Ok(None) => {}
        Ok(Some(why)) => return Some(why),
        Err(e) => return Some(e.to_string()),
    }
    // Deleting a design cascades its document away, so a design's creation is undone only while
    // `design::undo_would_lose` finds no later work: no compaction, and no row in a design-owned
    // table (`design::DESIGN_OWNED`) whose `txn_id` is a later transaction not itself undone and not
    // an `undo`. Design-only on purpose — the rule and the generic guard tried and dropped are under
    // docs/foundation.md. Every item's own row is covered by `later_writer` above; this adds the
    // design's cascade children, which are keyed by `design_id` and so invisible to that key match.
    if op == Op::Insert.as_str() && table == Entity::Items.as_str() {
        if let Some(why) = entity_id.parse::<i64>().ok().and_then(|row| {
            crate::design::undo_would_lose(conn, ItemId::new(row), txn_id).transpose()
        }) {
            return Some(why.unwrap_or_else(|e| e.to_string()));
        }
    }
    if inverse == Inverse::DesignRevert {
        if let Some(why) = entity_id
            .parse::<i64>()
            .ok()
            .and_then(|row| crate::design::unrevertable(conn, row).transpose())
        {
            return Some(why.unwrap_or_else(|e| e.to_string()));
        }
    }
    None
}

/// What of a row a changelog entry's inverse writes — the unit [`later_writer`] compares.
#[derive(Debug, PartialEq, Eq)]
enum Touched {
    /// Only these columns: the entry is an [`Inverse::Columns`] update, and its before-state is
    /// the column map that inverse writes back, so its keys are exactly what an undo would touch.
    Columns(BTreeSet<String>),
    /// The whole row: an insert, a delete, or a hand-written inverse whose payload is not
    /// guaranteed to be a column map.
    Row,
}

/// What of its row the entry `(op, table, before)` touches.
///
/// Precise only where the precision is guaranteed: [`check_restorable`] holds every
/// [`Inverse::Columns`] before-state to "a non-empty object naming real columns" at its writer, so
/// its keys can be trusted to be the columns it changed. Every other entry — and a `Columns` entry
/// whose before-state is somehow not an object — covers the whole row, which can only make the
/// guard refuse more, never let a lost update through.
fn touched(op: &str, table: &str, before: Option<&Value>) -> Touched {
    if inverse_for(op, table) != Some(Inverse::Columns) {
        return Touched::Row;
    }
    match column_map(op, table, before).and_then(Value::as_object) {
        Some(map) if !map.is_empty() => Touched::Columns(map.keys().cloned().collect()),
        _ => Touched::Row,
    }
}

/// What two entries on the same row both touch, or `None` when they are disjoint — which only two
/// column updates can be.
fn overlap(earlier: &Touched, later: &Touched) -> Option<String> {
    match (earlier, later) {
        (Touched::Columns(a), Touched::Columns(b)) => {
            let shared: Vec<String> = a.intersection(b).map(|c| format!("`{c}`")).collect();
            (!shared.is_empty()).then(|| shared.join(", "))
        }
        _ => Some("the whole row".to_owned()),
    }
}

/// The newest **later, live, work** transaction that wrote the row entry `(op, table, entity_id)`
/// of transaction `txn_id` would restore, and what of it the two share — or `None`.
///
/// Reverting an entry writes its before-state over whatever is there now; if a later transaction
/// changed the same thing since, that later work is lost, and an undo cannot itself be undone. On a
/// table without `AUTOINCREMENT` it is worse: the rowid may have been reissued to an unrelated row,
/// which the inverse would then write into or delete. So the entry waits until the later work is
/// undone — newest first, exactly as a bare `jkb undo` would take it — and the refusal names the
/// newest such transaction, the one to undo next.
///
/// **Keyed, not attributed.** It reads only the changelog and matches the identical
/// `(entity_type, entity_id)` — the key every writer logs under one convention — so an `items` key
/// is never compared with a `placements` one, and no table row is ever attributed to a writer.
/// That is what separates it from the generic cascade guard docs/foundation.md records as tried
/// and dropped. And only a *strictly later* transaction blocks, so two transactions can never
/// refuse each other: the newest work transaction is never blocked, and `undo_last` is unchanged.
///
/// "Live" excludes a transaction already undone ([`undone_sql`]) and one that is itself an undo
/// (its forward design revert and marker are not work), the same two exclusions
/// `design::undo_would_lose` makes; "work" is [`is_work`], so a later `sync_state` journal update
/// never blocks.
///
/// # Errors
/// A database error.
fn later_writer(
    conn: &Connection,
    txn_id: i64,
    op: &str,
    table: &str,
    entity_id: &str,
    before: Option<&Value>,
) -> Result<Option<(i64, String)>> {
    let later = conn
        .prepare_cached(&later_writer_sql())?
        .query_map(params![table, entity_id, txn_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mine = touched(op, table, before);
    for (later_txn, later_op, later_before) in later {
        if !is_work(&later_op, table) {
            continue;
        }
        // An unreadable later before-state is taken as the whole row: the guard errs towards
        // refusing, never towards writing over work it could not read.
        let later_before = later_before.and_then(|b| serde_json::from_str::<Value>(&b).ok());
        if let Some(what) = overlap(&mine, &touched(&later_op, table, later_before.as_ref())) {
            return Ok(Some((later_txn, what)));
        }
    }
    Ok(None)
}

/// [`later_writer`]'s query: every later entry on one `(entity_type, entity_id)`, newest first,
/// from transactions neither undone nor themselves an undo. Served by `idx_changelog_entity`
/// (`V036`); every value is bound, and the only splice is [`undone_sql`]'s operand.
fn later_writer_sql() -> String {
    format!(
        "SELECT l.txn_id, l.op, l.before FROM changelog l
          WHERE l.entity_type = ?1 AND l.entity_id = ?2 AND l.txn_id > ?3
            AND NOT {}
            AND NOT EXISTS (SELECT 1 FROM changelog x
                             WHERE x.txn_id = l.txn_id AND x.op = 'undo')
          ORDER BY l.txn_id DESC, l.id DESC",
        undone_sql("l.txn_id")
    )
}

/// Why entry `(op, table, entity_id)` of `txn_id` waits for a later writer of its row, or `None`.
///
/// The refusal text for [`later_writer`]'s answer. An item's creation also gets the reversible way
/// to remove it now: `jkb item rm` snapshots the item and its cascade, so it can be undone, where
/// deleting it through this undo would take its later history with it for good.
fn later_writer_refusal(
    conn: &Connection,
    txn_id: i64,
    op: &str,
    table: &str,
    entity_id: &str,
    before: Option<&Value>,
) -> Result<Option<String>> {
    let Some((later, what)) = later_writer(conn, txn_id, op, table, entity_id, before)? else {
        return Ok(None);
    };
    let deletes = inverse_for(op, table) == Some(Inverse::DeleteRow);
    let effect = if deletes {
        "deleting it would take that work with it"
    } else {
        "reverting this would overwrite it"
    };
    let instead = if deletes && table == Entity::Items.as_str() {
        let uid: Option<String> = match entity_id.parse::<i64>() {
            Ok(row) => conn
                .prepare_cached("SELECT uid FROM items WHERE id = ?1")?
                .query_row([row], |r| r.get(0))
                .optional()?,
            Err(_) => None,
        };
        let target = uid.unwrap_or_else(|| "<uid>".to_owned());
        format!(
            ", or remove the item with `jkb item rm {target}`, which keeps its history and can \
             itself be undone"
        )
    } else {
        String::new()
    };
    Ok(Some(format!(
        "transaction {later} has changed the same row since ({what}), and {effect}. Undo \
         transaction {later} first{instead}"
    )))
}

/// Whether `e` is `SQLite` refusing a write on a UNIQUE index (`SQLITE_CONSTRAINT_UNIQUE`).
///
/// The extended code, not the primary one: `SQLITE_CONSTRAINT` alone also covers CHECK, NOT NULL,
/// foreign key and primary key failures, and only a UNIQUE index has a *holder* to name.
fn is_unique_violation(e: &Error) -> bool {
    matches!(
        e,
        Error::Sqlite(rusqlite::Error::SqliteFailure(f, _))
            if f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    )
}

/// An identifier as a double-quoted `SQL` identifier, any `"` inside it doubled — the quoting
/// rule `SQLite` documents for identifiers. Used only on names read back from `pragma_table_info`
/// / `pragma_index_info` for a table named by [`Entity`], never on a string from the log.
fn quoted(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// A value as one shell word: bare when it is plainly safe, else single-quoted with any `'`
/// spliced out as `'\''`, so a refusal's command can be pasted as printed.
fn shell_word(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,^".contains(c))
    {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The columns of each **full** UNIQUE index on `table`, read from the schema.
///
/// `pragma_index_list`/`pragma_index_info` are called as table-valued functions with the table
/// and index names **bound**, so no name is spliced to ask. A partial index (its key only
/// collides where its `WHERE` holds) and an index on an expression (a key column with no name) are
/// left out: an equality lookup on their columns could find a row that is not the one in the way,
/// and naming the wrong row is worse than the plain error this falls back to.
fn unique_keys(conn: &Connection, table: &str) -> Result<Vec<Vec<String>>> {
    let indexes: Vec<(String, bool)> = conn
        .prepare_cached("SELECT name, partial FROM pragma_index_list(?1) WHERE \"unique\" = 1")?
        .query_map([table], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut keys = Vec::new();
    for (index, partial) in indexes {
        if partial {
            continue;
        }
        let columns: Vec<Option<String>> = conn
            .prepare_cached("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")?
            .query_map([&index], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        if let Some(columns) = columns.into_iter().collect::<Option<Vec<_>>>() {
            if !columns.is_empty() {
                keys.push(columns);
            }
        }
    }
    Ok(keys)
}

/// The row the inverse of `(op, table, entity_id, before)` was trying to write, as column values:
/// the logged row itself for a re-insert, or the live row with the logged columns laid over it
/// for a column restore. `None` for every other inverse, which writes no UNIQUE-keyed row here.
fn attempted_row(
    conn: &Connection,
    op: &str,
    table: &str,
    entity_id: &str,
    before: Option<&Value>,
) -> Result<Option<AttemptedRow>> {
    let Some(entity) = Entity::parse(table) else {
        return Ok(None);
    };
    let columns = table_columns(conn, entity.as_str())?;
    let logged = column_map(op, table, before)
        .and_then(Value::as_object)
        .map(|fields| {
            fields
                .iter()
                .filter(|(c, _)| columns.contains(c.as_str()))
                .map(|(c, v)| (c.clone(), as_sql(v)))
                .collect::<std::collections::BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    match inverse_for(op, table) {
        Some(Inverse::ReinsertRow) => Ok(Some((logged, None))),
        Some(Inverse::Columns) => {
            let Ok(row) = entity_id.parse::<i64>() else {
                return Ok(None);
            };
            let names: Vec<&String> = columns.iter().collect();
            let sql = format!(
                "SELECT {} FROM {} WHERE rowid = ?1",
                names
                    .iter()
                    .map(|c| quoted(c))
                    .collect::<Vec<_>>()
                    .join(", "),
                quoted(entity.as_str())
            );
            let live = conn
                .prepare_cached(&sql)?
                .query_row([row], |r| {
                    (0..names.len())
                        .map(|i| r.get::<_, SqlValue>(i))
                        .collect::<std::result::Result<Vec<_>, _>>()
                })
                .optional()?;
            let Some(live) = live else {
                return Ok(None);
            };
            let mut merged: std::collections::BTreeMap<String, SqlValue> =
                names.into_iter().cloned().zip(live).collect();
            merged.extend(logged);
            Ok(Some((merged, Some(row))))
        }
        _ => Ok(None),
    }
}

/// Why the inverse of `(op, table, entity_id, before)` failed with `e`, for [`undo`]'s funnel.
///
/// A UNIQUE refusal has a holder, and the holder decides the next step: the later transaction that
/// wrote it, or the command that removes it ([`unique_refusal`]). A UNIQUE failure aborts only its
/// statement, so the connection can still be read here; if the lookup fails anyway, the plain error
/// is still a refusal. The database's own words stay either way: they name the constraint, and the
/// holder is read from the schema, so the two can be checked against each other.
fn apply_failure(
    conn: &Connection,
    txn_id: i64,
    op: &str,
    table: &str,
    entity_id: &str,
    before: Option<&str>,
    e: &Error,
) -> String {
    let held = if is_unique_violation(e) {
        unique_refusal(conn, txn_id, op, table, entity_id, before)
            .ok()
            .flatten()
    } else {
        None
    };
    match held {
        Some(held) => format!("reversing `{op}` on `{table}` failed: {e}; {held}"),
        None => format!("reversing `{op}` on `{table}` failed: {e}"),
    }
}

/// The row an inverse tried to write, as column values, and that row's own rowid when it already
/// exists (a column restore) — the one row a holder lookup must not find.
type AttemptedRow = (std::collections::BTreeMap<String, SqlValue>, Option<i64>);

/// Why the inverse of `(op, table, entity_id, before)` in transaction `txn_id` hit a UNIQUE index,
/// as a refusal naming the next step — or `None` when the holder cannot be found.
///
/// `blocker`'s pre-flight reads only the changelog, so it cannot see this coming (its own comment
/// says why it must not try); this is the apply-time half, run only after the database has
/// refused. The holder is the live row that already has the key the inverse writes: found by the
/// table's UNIQUE indexes ([`unique_keys`]) over the attempted row ([`attempted_row`]).
///
/// What to do about it depends on who wrote the holder. Its newest live work writer, by the very
/// query [`later_writer`] runs on the identical `(entity_type, holder id)` key, is named as the
/// transaction to undo first **only if it is later than `txn_id`**: only a later transaction may
/// block an earlier one, which is what keeps peeling finite. A holder with no such writer — put
/// back by an undo of an older removal, say — is named with the reversible command that removes it.
fn unique_refusal(
    conn: &Connection,
    txn_id: i64,
    op: &str,
    table: &str,
    entity_id: &str,
    before: Option<&str>,
) -> Result<Option<String>> {
    let Some(entity) = Entity::parse(table) else {
        return Ok(None);
    };
    let before = before.and_then(|b| serde_json::from_str::<Value>(b).ok());
    let Some((row, own)) = attempted_row(conn, op, table, entity_id, before.as_ref())? else {
        return Ok(None);
    };
    for key in unique_keys(conn, entity.as_str())? {
        let Some(values) = key
            .iter()
            .map(|c| row.get(c).filter(|v| **v != SqlValue::Null).cloned())
            .collect::<Option<Vec<_>>>()
        else {
            // A NULL never collides on a UNIQUE index, and an absent column is not this key.
            continue;
        };
        let sql = format!(
            "SELECT rowid FROM {} WHERE {} AND rowid IS NOT ? LIMIT 1",
            quoted(entity.as_str()),
            key.iter()
                .map(|c| format!("{} = ?", quoted(c)))
                .collect::<Vec<_>>()
                .join(" AND ")
        );
        let mut args = values;
        args.push(own.map_or(SqlValue::Null, SqlValue::Integer));
        let Some(holder) = conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(args), |r| r.get::<_, i64>(0))
            .optional()?
        else {
            continue;
        };
        let cols = key
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let held = format!("row {holder} of `{table}` already holds the same {cols}");
        if let Some(later) = newest_later_work_writer(conn, txn_id, table, holder)? {
            return Ok(Some(format!(
                "{held}, written by transaction {later} since. Undo transaction {later} first"
            )));
        }
        let remove = removal_command(conn, entity, holder)?.map_or_else(
            || format!("remove row {holder} of `{table}` first"),
            |command| format!("remove it first with `{command}`, which can itself be undone"),
        );
        return Ok(Some(format!(
            "{held}, and no later transaction wrote it to undo instead; {remove}"
        )));
    }
    Ok(None)
}

/// The newest live work transaction after `txn_id` with an entry on row `row` of `table` — the
/// [`later_writer_sql`] lookup on the identical key, without the column overlap: the holder is
/// in the way whole, whatever its writer changed.
fn newest_later_work_writer(
    conn: &Connection,
    txn_id: i64,
    table: &str,
    row: i64,
) -> Result<Option<i64>> {
    let later = conn
        .prepare_cached(&later_writer_sql())?
        .query_map(params![table, row.to_string(), txn_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(later
        .into_iter()
        .find(|(_, op)| is_work(op, table))
        .map(|(txn, _)| txn))
}

/// The `jkb` command that removes row `row` of `entity` reversibly (logged, so `jkb undo` can put
/// it back), where one exists.
fn removal_command(conn: &Connection, entity: Entity, row: i64) -> Result<Option<String>> {
    Ok(match entity {
        Entity::TagApplications => conn
            .prepare_cached(
                "SELECT i.uid, t.facet, t.value FROM tag_applications t
                   JOIN items i ON i.id = t.item_id WHERE t.id = ?1",
            )?
            .query_row([row], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .optional()?
            .map(|(uid, facet, value)| {
                format!(
                    "jkb task tag rm {} {}",
                    shell_word(&uid),
                    shell_word(&format!("{facet}={value}"))
                )
            }),
        Entity::Placements => conn
            .prepare_cached(
                "SELECT i.uid, n.path, p.role FROM placements p
                   JOIN items i ON i.id = p.item_id
                   JOIN namespaces n ON n.id = p.namespace_id WHERE p.id = ?1",
            )?
            .query_row([row], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .optional()?
            // Only a mirror has a removal; a primary placement is moved, never removed.
            .filter(|(_, _, role)| role == jkb_types::PlacementRole::Reference.as_str())
            .map(|(uid, path, _)| {
                format!(
                    "jkb task unplace {} {}",
                    shell_word(&uid),
                    shell_word(&path)
                )
            }),
        Entity::Edges => conn
            .prepare_cached(
                "SELECT s.uid, d.uid FROM edges e
                   JOIN items s ON s.id = e.src_item_id
                   JOIN items d ON d.id = e.dst_item_id
                  WHERE e.id = ?1 AND e.type = ?2",
            )?
            .query_row(params![row, jkb_types::EdgeType::DependsOn.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
            .map(|(src, dst)| {
                format!(
                    "jkb task undepend {} {}",
                    shell_word(&src),
                    shell_word(&dst)
                )
            }),
        _ => None,
    })
}

/// A refusal that a reader can act on: what is wrong, that nothing moved, and **which
/// transaction to try instead**.
///
/// The escape matters because `jkb undo <txn>` is the only way past a refusal and *nothing in the
/// CLI prints a transaction id* — `grep -n txn_id crates/jkb-cli/src` is empty — while raw
/// `sqlite3` against a jkb database is hook-blocked. Without the id, one `jkb tag rename` made
/// every later bare `jkb undo` refuse the same transaction with no way for the user to reach
/// anything older.
fn refusal(conn: &Connection, txn_id: i64, why: &str) -> Result<String> {
    let escape = match select_work_txn(conn, txn_id)? {
        Some(older) => format!(
            " The next older change is transaction {older} — `jkb undo {older}` reverts that one \
             instead."
        ),
        None => " There is no older change to revert instead.".to_owned(),
    };
    Ok(format!(
        "transaction {txn_id} cannot be undone: {why}. Nothing was changed.{escape}"
    ))
}

/// Where undo history begins — the newest transaction that existed when `V014` ran, or 0.
///
/// Everything at or below it was written under the **audit** contract, before
/// [`check_restorable`] held a writer to the *undo* contract, so its payloads were never
/// required to be able to restore anything. See `V014__undo_watermark.sql`: this is a date line
/// rather than a per-entry inference precisely because inferring whether a payload nobody
/// designed to be inverted happens to be invertible is the same mistake one level along.
fn watermark(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached("SELECT from_txn FROM undo_watermark WHERE id = 1")?
        .query_row([], |row| row.get(0))
        .optional()?
        .unwrap_or(0))
}

/// "This transaction has already been undone", as `SQL`, spelled **once**.
///
/// Three callers need it against different operands — [`select_work_txn`] correlates it with each
/// row it scans, [`already_undone`] asks it of one bound id, and `design::undo_would_lose` correlates
/// it with each design-owned row's `txn_id` (docs/foundation.md) — so the operand is
/// the only hole, and it is an identifier or a placeholder this module writes, never a value. Written out twice
/// the copies would answer differently, and the answer decides whether `DeleteRow` runs a second
/// time against row ids `SQLite` has since reissued.
pub(crate) fn undone_sql(operand: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM changelog u
                  WHERE u.op = 'undo' AND u.entity_id = CAST({operand} AS TEXT))"
    )
}

/// Whether `txn_id` already has an `undo` marker against it.
fn already_undone(conn: &Connection, txn_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!("SELECT {}", undone_sql("?1")))?
        .query_row([txn_id], |row| row.get(0))?)
}

/// The newest transaction containing **work**, below `below`, above the watermark, not already
/// undone — or `None`.
///
/// One implementation, two callers: [`undo_last`]'s selection and [`refusal`]'s escape hatch.
/// They must agree, because the escape is an instruction to run the command the selection would
/// have run had the refused transaction not been in the way.
fn select_work_txn(conn: &Connection, below: i64) -> Result<Option<i64>> {
    work_txn_after(conn, below, watermark(conn)?)
}

/// The same selection with the lower bound stated rather than taken from the [`watermark`].
///
/// The only caller that passes anything else is [`undo_last`], asking one question the watermark
/// makes unanswerable otherwise: *is there nothing to undo, or is everything there is below the
/// line?* Both come back as `None` from [`select_work_txn`], and "reverted 0 change(s)" on a
/// database with thousands of transactions reads as an empty one.
fn work_txn_after(conn: &Connection, below: i64, after: i64) -> Result<Option<i64>> {
    // Bookkeeping-only transactions are skipped, and nothing else is. The clauses are generated
    // from `BOOKKEEPING`, the same list `is_work` answers from, and every op and table name is
    // *bound* rather than interpolated — so this stays a parameterized query and cannot come to
    // disagree with the predicate about which entries are the user's work.
    let mut args: Vec<SqlValue> = Vec::with_capacity(BOOKKEEPING.len() * 2 + PASSED_OVER.len() + 2);
    for (op, table) in BOOKKEEPING {
        args.push(SqlValue::Text(op.as_str().to_owned()));
        args.push(SqlValue::Text(table.as_str().to_owned()));
    }
    // …and the entries of the tables a bare undo reaches past ([`PASSED_OVER`]).
    for table in PASSED_OVER {
        args.push(SqlValue::Text(table.as_str().to_owned()));
    }
    args.push(SqlValue::Integer(below));
    args.push(SqlValue::Integer(after));
    let sql = format!(
        "SELECT MAX(txn_id) FROM changelog c
          WHERE {}
            AND c.txn_id < ?
            AND c.txn_id > ?
            AND NOT {}",
        BOOKKEEPING
            .iter()
            .map(|_| "NOT (c.op = ? AND c.entity_type = ?)".to_owned())
            .chain(PASSED_OVER.iter().map(|_| "c.entity_type <> ?".to_owned()))
            .collect::<Vec<_>>()
            .join(" AND "),
        undone_sql("c.txn_id")
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params_from_iter(args), |row| row.get(0))
        .optional()?
        .flatten())
}

/// Revert transaction `txn_id` by inverting its changelog entries (most recent first).
/// Returns the number of rows changed and records an `undo` marker.
///
/// **All of it, or none of it.** A transaction containing work no [`Inverse`] covers is refused
/// before anything is written, and the refusal names every such entry rather than the first one.
/// The alternative — invert what we can and skip the rest — is what "reverted 3 change(s)" used
/// to mean when it had left the row you asked about untouched.
///
/// # Errors
/// Returns a validation error if the transaction contains work this module cannot invert, or if
/// an entry's before-state is unreadable; otherwise a database error.
pub fn undo(conn: &Connection, meta: &WriteMeta, txn_id: i64) -> Result<usize> {
    let mark = watermark(conn)?;
    if txn_id <= mark {
        return Err(TypeError::Validation(refusal(
            conn,
            txn_id,
            &format!(
                "it predates undo history, which begins after transaction {mark}. Entries older \
                 than that were written before `jkb undo` required a before-state that could \
                 restore anything, so reversing one would restore some of it and silently drop \
                 the rest"
            ),
        )?)
        .into());
    }
    // ONCE, AND THE SELECTION ALREADY KNEW IT. `select_work_txn` has never handed back a
    // transaction that has been undone; this form did not ask, so re-running `jkb undo <txn>`
    // re-executed the whole inversion — and `DeleteRow` addresses a row id, which `SQLite`
    // reissues for every table here except the `AUTOINCREMENT` ones (`items` since D40, `edges`
    // and `namespaces` since V027, `placements` and `tag_applications` since V029). The second run
    // therefore unplaced, untagged or unlinked whatever now holds that id. It became reachable
    // when refusals started printing transaction ids and recommending the explicit form.
    if already_undone(conn, txn_id)? {
        return Err(TypeError::Validation(refusal(
            conn,
            txn_id,
            "it has already been undone; reversing it a second time would address row ids that \
             belong to other rows now",
        )?)
        .into());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT op, entity_type, entity_id, before FROM changelog
         WHERE txn_id = ?1 ORDER BY id DESC",
    )?;
    let entries = stmt
        .query_map([txn_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    // A MARKER IS A RECORD THAT SOMETHING WAS REVERTED, SO THERE MUST BE SOMETHING. An id with no
    // entries at all is the one way through this function that reached the marker append having
    // touched nothing — and `jkb undo <n>` is what every refusal in this module recommends, so a
    // mistyped id is the expected way in. The marker is keyed on the id, not on a row that exists,
    // so one written for an id `SQLite` has not issued yet lies in wait: when the id is finally
    // used, `select_work_txn`'s `NOT undone_sql(...)` skips that transaction, a bare `jkb undo`
    // reverts the one before it, and the explicit form answers "already undone". That is the
    // silent retarget this module was rewritten to delete, arriving from the other end.
    //
    // It covers the harmless-looking case too: an id that *was* issued to a transaction logging
    // nothing (a derived-index write, see [`undo_last`]). Nothing is there to revert either way, and
    // the answer to "revert nothing" is to say so, not to record a reversal.
    if entries.is_empty() {
        return Err(TypeError::Validation(refusal(
            conn,
            txn_id,
            "it recorded no changes — either nothing has that id yet, or whatever made it logged \
             nothing, and marking an id undone before it exists would make `jkb undo` skip the \
             real transaction later",
        )?)
        .into());
    }

    let blocked: Vec<String> = entries
        .iter()
        .filter(|(op, table, _, _)| is_work(op, table))
        .filter_map(|(op, table, entity_id, before)| {
            blocker(conn, txn_id, op, table, entity_id, before.as_deref())
                .map(|why| format!("`{op}` on `{table}` ({why})"))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !blocked.is_empty() {
        return Err(TypeError::Validation(refusal(
            conn,
            txn_id,
            &format!(
                "`jkb undo` cannot reverse {}, and reversing the rest would leave the change \
                 half undone",
                blocked.join(", ")
            ),
        )?)
        .into());
    }

    // THE BACKSTOP THAT MAKES REFUSAL TOTAL. `blocker` above answers the questions that can be
    // answered by inspection; whether the database will *accept* an inverse is not one of them.
    // A well-formed `UPDATE tag_defs SET facet = 'size' WHERE rowid = ?` is refused by
    // `tag_defs.facet` when an unlogged `tag::define_facet` has re-taken the name since, and the
    // same shape exists on `namespaces.path` — an unlogged writer re-taking a UNIQUE value a
    // logged `Inverse::Columns` restore writes back. As a bare `?` that was a raw `SQLite` error
    // with no transaction id, no statement that nothing had moved and nothing to try instead;
    // and because it writes no `undo` marker the transaction is re-selected by the next
    // `jkb undo`, and the next, for ever.
    //
    // So every apply-time failure — UNIQUE, CHECK, foreign key, an unreadable payload, anything a
    // future inverse can hit — leaves through one funnel and reads as the refusal the pre-flight
    // would have produced. This covers the entries the scan never looked at as well: `blocker`
    // runs behind an `is_work` filter, so `sync_state` reaches `invert_entry` unexamined.
    // Extending `blocker` to predict constraint violations instead would mean re-implementing
    // the constraint checker, which is the prediction game the previous four rounds lost.
    // THE HISTORY HAS TO SEE THIS. `undo` restores `items.status` straight from the changelog,
    // and `task_transitions` is deliberately not changelogged (`V015`) — so undoing a close wrote
    // nothing there, `transition::resumed` could not tell the task had gone back to work, and the
    // next `jkb task close-merged` closed it again. A loop `undo` itself could not break.
    //
    // The statuses are read **before** the inversion and again after it, so what gets recorded is
    // what actually happened rather than what an entry said it would do.
    let statuses_before = task_statuses(conn, &entries)?;
    // An approval or a staging is announced on its design's topic when made; its reversal must be
    // too, or an open editor keeps drawing the span APPROVED or STAGED (D53.5).
    let spans = crate::design::spans_touched(conn, &entries)?;
    // So is a thread's start, reply or resolve: read which designs' threads the entries touch while
    // the items are still there, and announce on their topics once inverted.
    let threads = crate::design::threads::designs_touched(conn, &entries)?;

    let mut reverted = 0;
    for (op, table, entity_id, before) in entries {
        match invert_entry(conn, meta, &op, &table, &entity_id, before.as_deref()) {
            Ok(rows) => reverted += rows,
            Err(e) => {
                let why =
                    apply_failure(conn, txn_id, &op, &table, &entity_id, before.as_deref(), &e);
                // …and the funnel does not depend on the connection still being usable. If the
                // failure aborted the transaction, `refusal`'s own lookup for the escape hatch
                // fails too; say what happened plainly rather than replacing the original error
                // with a second one about the query that tried to describe it.
                let message = refusal(conn, txn_id, &why).unwrap_or_else(|_| {
                    format!("transaction {txn_id} cannot be undone: {why}. Nothing was changed.")
                });
                return Err(TypeError::Validation(message).into());
            }
        }
    }

    record_status_restores(conn, meta, &statuses_before)?;
    crate::design::announce_spans(conn, meta, &spans)?;
    crate::design::threads::announce_undone(conn, meta, &threads)?;

    changelog::append(
        conn,
        meta,
        Op::Undo,
        Entity::Changelog,
        &txn_id.to_string(),
        None,
        None,
    )?;
    Ok(reverted)
}

/// Append a transition for every task whose status this inversion actually moved.
///
/// **Only for a task that is still there.** Inverting an insert *deletes* the item, and
/// `task_transitions.item_id` is a foreign key onto `items` — so recording the disappearance
/// fails the whole `jkb undo` on a constraint, which is how this first went in. There is nothing
/// to record anyway: the row is gone, and `ON DELETE CASCADE` has just taken its history with it.
fn record_status_restores(
    conn: &Connection,
    meta: &WriteMeta,
    before: &[(i64, Option<String>)],
) -> Result<()> {
    for (id, was) in before {
        let now = task_status(conn, *id)?;
        if now.is_some() && *was != now {
            crate::transition::record_undo(
                conn,
                meta,
                ItemId::new(*id),
                was.as_deref().unwrap_or_default(),
                now.as_deref().unwrap_or_default(),
            )?;
        }
    }
    Ok(())
}

/// One item's `status`, or `None` if the row is gone.
fn task_status(conn: &Connection, id: i64) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT status FROM items WHERE id = ?1")?
        .query_row([id], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten())
}

/// The current status of every **task** this transaction's `items` entries name.
///
/// Restricted to rows that are tasks now: a status is what `transition::record_undo` records, and
/// a history row for a non-task item would be noise nothing reads. Unparseable ids and rows that
/// no longer exist are skipped rather than erroring — this is bookkeeping around the inversion,
/// and it must not be what makes an otherwise-good `jkb undo` fail.
fn task_statuses(
    conn: &Connection,
    entries: &[(String, String, String, Option<String>)],
) -> Result<Vec<(i64, Option<String>)>> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (_, table, entity_id, _) in entries {
        if table != Entity::Items.as_str() {
            continue;
        }
        let Ok(id) = entity_id.parse::<i64>() else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let is_task: bool = conn
            .prepare_cached("SELECT kind = 'task' FROM items WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?
            .unwrap_or(false);
        if is_task {
            out.push((id, task_status(conn, id)?));
        }
    }
    Ok(out)
}

/// Restore an item deleted by `item::remove` from its changelog snapshot: the item row
/// (with its original `id`, so every reference to it still resolves), then the placements,
/// tag applications, edges, and binding that cascaded away with it. Returns the number of
/// rows restored.
///
/// The item is inserted **first** so the children's foreign keys resolve. An edge or containment
/// row whose other endpoint was itself deleted and not restored simply cannot come back, and
/// skipping it is better than failing the whole undo — which is what the `WHERE EXISTS` guards in
/// [`restore_children`] are for, and they are the only sanctioned way a restore here reports zero.
fn restore_item(conn: &Connection, snapshot: &Value) -> Result<usize> {
    let item = snapshot
        .get("item")
        .ok_or_else(|| TypeError::Validation("item snapshot has no `item`".to_owned()))?;
    let id = item
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| TypeError::Validation("item snapshot has no `id`".to_owned()))?;

    // Driven by the snapshot's own keys, through the same `reinsert_row` every other deleter
    // uses. It was a hand-written 15-column list, which made `items` the only table with **two**
    // of them — one here and one in `item::snapshot` — and the next column added to the schema
    // would have been dropped by both on every restore, in silence. Now the columns come from
    // the payload and `check_restorable` requires the payload to name all of them.
    let mut put_back = reinsert_row(conn, DELETE, Entity::Items.as_str(), Some(snapshot))?;

    put_back += restore_children(conn, snapshot, id)?;
    Ok(put_back)
}

/// Restore the rows that `ON DELETE CASCADE` took with an item: its placements, tag
/// applications, edges, containment and binding. Split out of `restore_item` so each table's
/// column list stays readable.
///
/// **These hand-written INSERTs are deliberate, and re-deriving them from the schema is a change
/// that has already been tried and backed out.** Driving the snapshot and the re-insert off one
/// `SELECT *` is the obviously better factoring — it deletes ten column lists across two modules
/// — and it restored `edges.id` as a side effect. `edges.id` was then a plain `INTEGER PRIMARY
/// KEY` with no AUTOINCREMENT, so `SQLite` reissued a freed one: a restore that wrote the logged
/// id back collided with a live edge, and undoing the item delete became **permanently refused**.
/// The honest fix for this whole family is still mechanical before-images (`SQLite`'s session
/// extension), which is its own design pass, not another rule added here. Until then the lists are
/// held to the schema by a tripwire rather than a derivation:
/// `undoing_an_item_delete_restores_every_cascaded_row_whole` compares every cascaded row, every
/// column — `edges.id` included — before the delete and after the undo.
///
/// **A cascaded placement or tag application comes back under its own id**, captured by the
/// snapshot since V029 gave both tables an unreusable one. Before that neither id was captured,
/// and both were reusable rowids: a restored row came back under a new rowid while a later row had
/// been handed its old one, so undoing the transaction that created the original — keyed by that
/// old rowid — deleted the later row and reported success. No other row can hold a captured id
/// (it was never reissued), so these are plain inserts; a snapshot from before V029 names no id
/// and binds NULL, which takes a fresh one.
///
/// **A cascaded edge comes back under its own id when that id is free** — which, for an edge
/// created after V027 made `edges.id` AUTOINCREMENT, it always is: a freed id is never reissued,
/// so the only row that ever held it is the one being restored. That keeps the changelog rows
/// keyed by the edge's id (`edge::link_weighted`, `edge::unlink`) addressing the restored row.
///
/// The id is **not** always free on a database with history from before V027, when ids were
/// reused: an unlink logged `id = N`, a later link was handed N, and that edge then cascaded away
/// with an item. Undoing the old unlink out of order puts N back, and writing the snapshot's N
/// would then refuse the item-delete undo on `UNIQUE constraint failed: edges.id`. So
/// [`restore_edge`] checks, in the same statement, whether a row holds the id, and if one does the
/// edge takes a fresh id exactly as every restore did before ids were captured. This does **not**
/// fix the pre-V027 reused-id hazard: an older changelog row keyed by the logged id addresses
/// whatever row holds that id now — here the holder, not the restored edge — so undoing it acts
/// on the holder (an old `insert` inverse deletes it and reports success). A snapshot
/// written before the id was captured has no `id` on its edges and takes a fresh id the same way
/// — the changelog is replayed by undo indefinitely, so those rows must stay restorable.
///
/// **The `WHERE EXISTS` guards are the one sanctioned way a restore in this module reports zero**,
/// and they say exactly what they skip: a row whose *other* endpoint is not there to point at.
/// They are reached by undoing an older transaction **out of order** — `jkb undo <txn>`, the form
/// every refusal here recommends — where the endpoint was removed by a later transaction that has
/// not been undone. Without them that is a foreign-key failure taking the whole undo with it.
///
/// The scenario this doc used to give — "two items removed in one transaction produce two
/// snapshots naming the same edge" — is **false**, and a test built on it stayed green with the
/// edge guards emptied. `item::remove` snapshots and *then* deletes, so the first delete cascades
/// the edge away before the second item is snapshotted: only one snapshot ever names it, and it
/// is the one restored last.
///
/// Every insert here was `OR IGNORE`, on the rationale that "re-running an undo must not fail on
/// rows a previous attempt already put back". A *completed* undo is refused by [`already_undone`]
/// and a rolled-back one left nothing behind, so what the clause actually did was hide a UNIQUE
/// conflict as a silent zero — and it never did the foreign-key job the edge comment credited it
/// with, because `SQLite`'s ON CONFLICT clauses do not apply to FOREIGN KEY constraints at all.
/// Plain `INSERT`s now, so a conflict leaves through [`undo`]'s funnel as a named refusal.
fn restore_children(conn: &Connection, snapshot: &Value, id: i64) -> Result<usize> {
    let rows = |key: &str| -> Vec<&Value> {
        snapshot
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    };
    let mut put_back = 0;

    for placement in rows("placements") {
        put_back += conn
            .prepare_cached(
                "INSERT INTO placements (item_id, namespace_id, role, position, metadata, id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                id,
                placement.get("namespace_id").and_then(Value::as_i64),
                placement.get("role").and_then(Value::as_str),
                placement
                    .get("position")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                placement
                    .get("metadata")
                    .and_then(Value::as_str)
                    .unwrap_or("{}"),
                snapshot_row_id("a placement", placement)?,
            ])?;
    }
    for tag in rows("tags") {
        put_back += conn
            .prepare_cached(
                "INSERT INTO tag_applications (item_id, facet, value, props, id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                id,
                tag.get("facet").and_then(Value::as_str),
                tag.get("value").and_then(Value::as_str).unwrap_or(""),
                tag.get("props").and_then(Value::as_str).unwrap_or("{}"),
                snapshot_row_id("a tag application", tag)?,
            ])?;
    }
    for edge in rows("edges") {
        put_back += restore_edge(conn, edge)?;
    }
    // Containment, both directions. `child_item_id` is the PRIMARY KEY, so re-inserting the
    // row that named this item's container is one statement; the rows for the items it
    // contained are one each. The `EXISTS` guard skips a row whose other endpoint is gone,
    // exactly as the edges above do.
    if let Some(c) = snapshot.get("contained_by").filter(|c| !c.is_null()) {
        put_back += conn
            .prepare_cached(
                "INSERT INTO containment (child_item_id, parent_item_id, position)
                 SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM items WHERE id = ?2)",
            )?
            .execute(params![
                id,
                c.get("parent_item_id").and_then(Value::as_i64),
                c.get("position").and_then(Value::as_i64).unwrap_or(0),
            ])?;
    }
    for c in rows("contains") {
        put_back += conn
            .prepare_cached(
                "INSERT INTO containment (child_item_id, parent_item_id, position)
                 SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM items WHERE id = ?1)",
            )?
            .execute(params![
                c.get("child_item_id").and_then(Value::as_i64),
                id,
                c.get("position").and_then(Value::as_i64).unwrap_or(0),
            ])?;
    }
    if let Some(binding) = snapshot.get("binding").filter(|b| !b.is_null()) {
        put_back += conn
            .prepare_cached(
                "INSERT INTO bindings
                     (item_id, uri, sync_mode, serializer, last_synced_hash, last_synced_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                id,
                binding.get("uri").and_then(Value::as_str),
                binding.get("sync_mode").and_then(Value::as_str),
                binding.get("serializer").and_then(Value::as_str),
                binding.get("last_synced_hash").and_then(Value::as_str),
                binding.get("last_synced_at").and_then(Value::as_str),
            ])?;
    }
    Ok(put_back)
}

/// Re-insert one edge from a cascade snapshot, under its logged id if no row holds that id and
/// under a fresh one otherwise (see [`restore_children`] for when an id can be taken: only by
/// history from before V027).
fn restore_edge(conn: &Connection, edge: &Value) -> Result<usize> {
    // The `EXISTS` guards skip an edge whose other endpoint is gone — better than failing the
    // whole undo on a foreign key. They, not the removed `OR IGNORE`, are what does that: an
    // ON CONFLICT clause never applied to a FOREIGN KEY constraint.
    Ok(conn
        .prepare_cached(
            "INSERT INTO edges
                 (id, src_item_id, dst_item_id, type, props, weight, created_at)
             SELECT CASE WHEN EXISTS (SELECT 1 FROM edges WHERE id = ?7) THEN NULL ELSE ?7 END,
                    ?1, ?2, ?3, ?4, ?5, ?6
             WHERE EXISTS (SELECT 1 FROM items WHERE id = ?1)
               AND EXISTS (SELECT 1 FROM items WHERE id = ?2)",
        )?
        .execute(params![
            edge.get("src").and_then(Value::as_i64),
            edge.get("dst").and_then(Value::as_i64),
            edge.get("type").and_then(Value::as_str),
            edge.get("props").and_then(Value::as_str).unwrap_or("{}"),
            edge.get("weight").and_then(Value::as_f64),
            edge.get("created_at").and_then(Value::as_str),
            snapshot_row_id("an edge", edge)?,
        ])?)
}

/// The id a cascade snapshot logged for one cascaded row (`what` names its kind, for the
/// refusal), or `None` for a snapshot written before that table's ids were captured — bound as
/// NULL, which gives the restored row a fresh id.
///
/// An `id` that is present but not an integer is refused rather than read as absent: binding NULL
/// for it would restore the row under a new id while reporting the restore whole.
fn snapshot_row_id(what: &str, row: &Value) -> Result<Option<i64>> {
    match row.get("id") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().map(Some).ok_or_else(|| {
            TypeError::Validation(format!(
                "{what} in this item snapshot logs `id` as {v}, which is not a row id"
            ))
            .into()
        }),
    }
}

/// Undo the most recent transaction containing **work** that has not already been undone, and
/// return the number of rows it changed (0 if there is nothing to undo).
///
/// The selection asks one question — *which transaction is the user's last change?* — and asks
/// it of [`is_work`] alone. It deliberately does **not** ask whether that transaction can be
/// inverted: if it cannot, [`undo`] refuses and says so. That separation is the whole fix.
///
/// It used to conflate the two, selecting the newest transaction it *could* invert, which meant
/// every gap in [`INVERSES`] was a silent retarget onto somebody's older work. The gaps were
/// found one axis at a time — a missing table (`branch_records`), a wrongly chosen op
/// (`insert` on an upsert), an op with no inverse (`update` on `items`, which the op fix itself
/// created) — and closing each one left the retarget, so the next gap did the same damage
/// through a different hole. Now a gap is a refusal.
///
/// A transaction with no invertible entry at all — the delete-only one `jkb item rm` produces,
/// say — is therefore still selected, because it is still the user's last change; reaching past
/// it to revert unrelated earlier work is exactly the behaviour being removed.
///
/// **The one table it reaches past is [`PASSED_OVER`]: run requests.** Their entries are written by
/// transactions the user did not choose — another session's `exec.status` expiring an overdue
/// request, a session's end — so they are never "the user's last change", and selecting them would
/// make a bare `jkb undo` refuse the same transaction over and over. Naming one explicitly
/// (`jkb undo <txn>`) still refuses it by name: nothing un-runs a command.
///
/// **The claim is about transactions that logged something, and only those.** A transaction that
/// writes no changelog entry does not even take a transaction id (`write_txn` numbers from the
/// changelog), so nothing here could see it; the guarantee rests on every *content* mutation
/// logging. The writers that still log nothing are bookkeeping: the derived-index ones (the ingest
/// embed stage, `index_pending` and `jkb index --sweep` write vectors, rebuildable from the VFS),
/// the sync engine's archive of a file's bytes into the blob store before it overwrites them, and
/// the message queue, Claude-session registry and notification writers (a session's end that
/// expires its pending run requests logs those, and is reached past as above). None is a change the user
/// would take back, so reaching past them to the user's last change is the right answer. `ns::ensure`
/// was the content writer that did not: `jkb ns mk` logged nothing, and a bare `jkb undo` after it
/// reverted the change before it. It now logs every namespace it creates.
///
/// # Errors
/// Propagates any error from [`undo`], including its refusal; and says so rather than answering
/// 0 when there is work but all of it is at or below the [`watermark`].
pub fn undo_last(conn: &Connection, meta: &WriteMeta) -> Result<usize> {
    if let Some(txn_id) = select_work_txn(conn, meta.txn_id)? {
        return undo(conn, meta, txn_id);
    }
    // NOTHING TO UNDO, OR NOTHING UNDOABLE? Both are `None` above, and they are not the same
    // news: on a database whose whole history predates `V014`, "reverted 0 change(s)" is exactly
    // what an empty database prints. The difference between the two answers *is* the watermark,
    // so the same selection is re-run without it. No `mark > 0` short-circuit: with the watermark
    // at 0 the two queries are the same query, so it could never change the answer — and a
    // condition that cannot fire is a second model of the world rather than a saving.
    let mark = watermark(conn)?;
    if work_txn_after(conn, meta.txn_id, 0)?.is_some() {
        return Err(TypeError::Validation(format!(
            "nothing to undo: undo history begins after transaction {mark}, and every change on \
             this database that has not already been reverted was recorded before that. Entries \
             written then were not required to carry a before-state that could restore anything, \
             so reversing one would restore some of it and silently drop the rest"
        ))
        .into());
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::undo_last;
    use crate::item::{upsert, NewItem};
    use crate::Db;

    fn note(uid: &str) -> NewItem {
        NewItem {
            uid: uid.to_owned(),
            kind: "note".to_owned(),
            content: Some("body".to_owned()),
            content_hash: None,
            mime: None,
        }
    }

    /// Undoing a transaction that **re-saved** a view puts the previous query back.
    ///
    /// Two defects met here, one per round. `view::save` upserts, and it used to log the op
    /// `insert` unconditionally — so `undo` took the generic `DELETE … WHERE rowid = ?` and
    /// destroyed a saved query the transaction had merely edited. Deriving the op fixed that and
    /// produced an `update` nothing could invert, so `undo_last` skipped the whole transaction
    /// and reverted an older one in its place. The `Inverse::Columns` arm closes the second: the
    /// before-state `view::save` already had to record *is* the restoration.
    #[test]
    fn undoing_a_re_saved_view_restores_the_previous_query() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            crate::view::save(c, m, "bugs", "kind:task status:open")
        })
        .unwrap();
        db.write_txn("t", |c, m| {
            crate::view::save(c, m, "bugs", "kind:task status:done")
        })
        .unwrap();

        // Through the bare form — the only one any surface offers, and the one that used to
        // reach past this transaction entirely.
        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            db.read(|c| crate::view::get(c, "bugs")).unwrap().as_deref(),
            Some("kind:task status:open"),
            "undoing an edit to a view did not restore the query it replaced"
        );
    }

    /// Undoing a transaction that **re-placed** an existing mirror restores its old position.
    ///
    /// `placement::place` is idempotent on `(item, namespace, role)` and the sync engine re-places
    /// every mirror on every `apply_doc`, so logging that as an insert made `jkb undo` of an
    /// ordinary file sync unplace mirrors that long predated the transaction.
    #[test]
    fn undoing_a_re_placement_restores_its_position() {
        use jkb_types::PlacementRole;
        let db = Db::open_in_memory().unwrap();
        let id = db.write_txn("t", |c, m| upsert(c, m, &note("a"))).unwrap();
        let ns = db
            .write_txn("t", |c, m| crate::ns::ensure(c, m, "x/y"))
            .unwrap();
        db.write_txn("t", move |c, m| {
            crate::placement::place(c, m, id, ns, PlacementRole::Primary, 0)
        })
        .unwrap();
        db.write_txn("t", move |c, m| {
            crate::placement::place(c, m, id, ns, PlacementRole::Primary, 1)
        })
        .unwrap();

        db.write_txn("t", undo_last).unwrap();
        let placed: Vec<i64> = db
            .read(move |c| {
                let mut stmt =
                    c.prepare("SELECT position FROM placements WHERE item_id = ?1 ORDER BY rowid")?;
                let rows = stmt.query_map([id.get()], |r| r.get::<_, i64>(0))?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        assert_eq!(
            placed,
            vec![0],
            "the placement must survive with the position it had before the transaction"
        );
    }

    /// Undoing a transaction that **re-bound** an already-bound item puts the old uri back.
    ///
    /// Sync's re-attach path calls `binding::set` for items that were already bound; logging that
    /// as an insert had undo delete the binding row, leaving a file-backed item with no uri. With
    /// the op derived but no inverse for it, `undo_last` walked past the re-binding instead and
    /// reverted an older transaction: the wrong uri survived and the item ended up unbound anyway.
    #[test]
    fn undoing_a_re_binding_restores_the_previous_uri() {
        let db = Db::open_in_memory().unwrap();
        let id = db.write_txn("t", |c, m| upsert(c, m, &note("a"))).unwrap();
        db.write_txn("t", move |c, m| {
            crate::binding::set(c, m, id, "file:///tmp/a.md", None, None)
        })
        .unwrap();
        db.write_txn("t", move |c, m| {
            crate::binding::set(c, m, id, "file:///tmp/WRONG.md", None, None)
        })
        .unwrap();

        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            db.read(move |c| crate::binding::get(c, id))
                .unwrap()
                .map(|b| b.uri),
            Some("file:///tmp/a.md".to_owned()),
            "undoing a re-binding did not put the uri it replaced back"
        );
    }

    /// Undoing a transaction that **re-applied** an existing tag leaves the tag on the item.
    ///
    /// `tag::apply` is documented as idempotent, and its `ON CONFLICT` arm updates the row that is
    /// already there — logged as an insert, `undo` removed a tag application the transaction never
    /// created.
    #[test]
    fn undoing_a_re_applied_tag_does_not_remove_it() {
        let db = Db::open_in_memory().unwrap();
        let id = db.write_txn("t", |c, m| upsert(c, m, &note("a"))).unwrap();
        db.write_txn("t", move |c, m| {
            crate::tag::apply(c, m, id, "size", "small")
        })
        .unwrap();
        let second = db
            .write_txn("t", move |c, m| {
                crate::tag::apply(c, m, id, "size", "small")?;
                Ok(m.txn_id)
            })
            .unwrap();

        db.write_txn("t", move |c, m| super::undo(c, m, second))
            .unwrap();
        assert_eq!(
            db.read(move |c| crate::tag::applications(c, id)).unwrap(),
            vec![("size".to_owned(), "small".to_owned())],
            "undoing a re-application removed a tag the transaction had not created"
        );
    }

    #[test]
    fn undo_last_reverts_the_most_recent_transaction() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| upsert(c, m, &note("a"))).unwrap();
        db.write_txn("t", |c, m| upsert(c, m, &note("b"))).unwrap();

        let reverted = db.write_txn("t", undo_last).unwrap();
        assert_eq!(reverted, 1);

        let remaining: Vec<String> = db
            .read(|c| {
                let mut stmt = c.prepare("SELECT uid FROM items ORDER BY uid")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        assert_eq!(remaining, vec!["a".to_owned()]);

        // A second undo reverts the earlier transaction; a third finds nothing.
        assert_eq!(db.write_txn("t", undo_last).unwrap(), 1);
        assert_eq!(db.write_txn("t", undo_last).unwrap(), 0);
    }

    /// Undoing an `item::remove` must put back everything the cascade took — above all the
    /// **edges**, which carry the knowledge (what refuted what, what a unit depends on) and
    /// which no changelog entry of their own records, because a cascade bypasses the repos.
    #[test]
    fn undoing_an_item_delete_restores_its_placements_tags_and_edges() {
        use crate::{binding, edge, item, ns, placement, tag};
        use jkb_types::{EdgeType, PlacementRole};

        let db = Db::open_in_memory().unwrap();
        let (victim, neighbour) = db
            .write_txn("t", |c, m| {
                let victim = upsert(c, m, &note("doomed"))?;
                let neighbour = upsert(c, m, &note("neighbour"))?;
                let home = ns::ensure(c, m, "notes/home")?;
                let mirror = ns::ensure(c, m, "notes/mirror")?;
                placement::place(c, m, victim, home, PlacementRole::Primary, 3)?;
                placement::place(c, m, victim, mirror, PlacementRole::Reference, 0)?;
                tag::apply(c, m, victim, "size", "small")?;
                binding::set(c, m, victim, "managed:", None, None)?;
                // One edge in each direction, one of them weighted.
                edge::link_weighted(c, m, victim, neighbour, EdgeType::Supports, Some(2.5), None)?;
                edge::link(c, m, neighbour, victim, EdgeType::References, None)?;
                Ok((victim, neighbour))
            })
            .unwrap();

        let removed = db
            .write_txn("t", move |c, m| item::remove(c, m, victim, false))
            .unwrap();
        assert_eq!(removed.uid, "doomed");
        assert_eq!(removed.placements, 2);
        assert_eq!(removed.edges, 2);
        assert_eq!(removed.tags, 1);

        // Everything really is gone (the cascade fired).
        let gone = db
            .read(|c| {
                Ok((
                    item::id_for_uid(c, "doomed")?,
                    c.query_row("SELECT count(*) FROM placements", [], |r| {
                        r.get::<_, i64>(0)
                    })?,
                    c.query_row("SELECT count(*) FROM edges", [], |r| r.get::<_, i64>(0))?,
                    c.query_row("SELECT count(*) FROM tag_applications", [], |r| {
                        r.get::<_, i64>(0)
                    })?,
                ))
            })
            .unwrap();
        assert_eq!(gone, (None, 0, 0, 0));

        // Undo puts the item back with its ORIGINAL id, so every reference still resolves.
        db.write_txn("t", undo_last).unwrap();
        let restored = db
            .read(|c| item::id_for_uid(c, "doomed"))
            .unwrap()
            .expect("the item is back");
        assert_eq!(restored, victim, "the id is preserved, not reassigned");

        // …and with its placements, tag, binding, and both edges — weight included.
        let meta = db.read(move |c| item::get(c, restored)).unwrap().unwrap();
        assert_eq!(meta.kind, "note");
        assert_eq!(meta.content.as_deref(), Some("body"));
        let places = db
            .read(move |c| {
                let mut stmt = c.prepare(
                    "SELECT role, position FROM placements WHERE item_id = ?1 ORDER BY role",
                )?;
                let rows = stmt.query_map([restored.get()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        assert_eq!(
            places,
            vec![("primary".to_owned(), 3), ("reference".to_owned(), 0)],
            "both placements, with their roles and positions"
        );
        assert_eq!(
            db.read(move |c| tag::applications(c, restored)).unwrap(),
            vec![("size".to_owned(), "small".to_owned())]
        );
        assert!(db
            .read(move |c| binding::get(c, restored))
            .unwrap()
            .is_some());
        assert_eq!(
            db.read(move |c| edge::edges_from(c, restored, EdgeType::Supports))
                .unwrap(),
            vec![neighbour],
            "the outgoing edge is back"
        );
        assert_eq!(
            db.read(move |c| edge::edges_from(c, neighbour, EdgeType::References))
                .unwrap(),
            vec![restored],
            "the incoming edge is back too"
        );
        let weight = db.read(move |c| edge::evidence_for(c, neighbour)).unwrap();
        assert!(
            (weight - 2.5).abs() < 1e-9,
            "the edge weight survived the round trip, got {weight}"
        );
    }

    /// The guards: investigation memory and synced-file items are not deleted by accident.
    #[test]
    fn remove_refuses_investigation_memory_and_file_backed_items_without_force() {
        use crate::{binding, edge, item};
        use jkb_types::{EdgeType, Resolution};

        let db = Db::open_in_memory().unwrap();
        let (tombstone, killed, synced) = db
            .write_txn("t", |c, m| {
                let tombstone = upsert(c, m, &note("dead-end"))?;
                item::set_resolution(c, m, tombstone, Resolution::DeadEnd)?;

                // No resolution set, but an edge records that it was killed.
                let killed = upsert(c, m, &note("refuted"))?;
                let obstruction = upsert(c, m, &note("obstruction"))?;
                edge::link(c, m, obstruction, killed, EdgeType::Refutes, None)?;

                let synced = upsert(c, m, &note("from-a-file"))?;
                binding::set(c, m, synced, "file:///tmp/notes.md#abc", None, None)?;
                Ok((tombstone, killed, synced))
            })
            .unwrap();

        // A tombstone is the anti-retread record — refused, and the message says why.
        let err = db
            .write_txn("t", move |c, m| item::remove(c, m, tombstone, false))
            .unwrap_err()
            .to_string();
        assert!(err.contains("dead_end` tombstone"), "{err}");
        assert!(err.contains("--force"), "{err}");

        // So is a unit an edge records as killed, even with no resolution of its own.
        let err = db
            .write_txn("t", move |c, m| item::remove(c, m, killed, false))
            .unwrap_err()
            .to_string();
        assert!(err.contains("refutes` edge"), "{err}");

        // A synced-file item would just come back on the next sync, so deleting it is a lie.
        let err = db
            .write_txn("t", move |c, m| item::remove(c, m, synced, false))
            .unwrap_err()
            .to_string();
        assert!(err.contains("bound to the synced file"), "{err}");
        assert!(err.contains("source file"), "{err}");

        // Nothing was deleted by the refusals.
        for uid in ["dead-end", "refuted", "from-a-file"] {
            assert!(db
                .read(move |c| item::id_for_uid(c, uid))
                .unwrap()
                .is_some());
        }

        // `--force` gets through, and the delete is still undoable.
        db.write_txn("t", move |c, m| item::remove(c, m, tombstone, true))
            .unwrap();
        assert!(db
            .read(|c| item::id_for_uid(c, "dead-end"))
            .unwrap()
            .is_none());
        db.write_txn("t", undo_last).unwrap();
        assert!(
            db.read(|c| item::id_for_uid(c, "dead-end"))
                .unwrap()
                .is_some(),
            "even a forced delete of a tombstone is recoverable"
        );
    }

    /// Two items removed in ONE transaction come back with the edge between them, exactly once.
    ///
    /// Only ONE snapshot names that edge — `item::remove` snapshots and then deletes, so the
    /// first delete cascades it away before the second item is snapshotted — and entries are
    /// inverted newest-first, so the snapshot holding it is applied last, with both endpoints
    /// already back. This asserts the edge count rather than merely that the undo succeeded,
    /// because "restored twice" and "restored once" both leave it present.
    ///
    /// It is deliberately **not** the `WHERE EXISTS` guards' test: dropping them from the edge
    /// insert in [`restore_children`] leaves this green. See
    /// `an_edge_whose_other_endpoint_is_still_deleted_is_skipped_not_a_failure`.
    #[test]
    fn two_items_removed_together_come_back_with_one_edge_between_them() {
        use crate::edge;
        use crate::item;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                edge::link(c, m, a, b, EdgeType::References, None)?;
                Ok((a, b))
            })
            .unwrap();
        // ONE transaction removing both. Only `a`'s snapshot names the edge: removing `a`
        // cascades it away before `b` is snapshotted (see the doc above).
        db.write_txn("t", move |c, m| {
            item::remove(c, m, a, true)?;
            item::remove(c, m, b, true)?;
            Ok(())
        })
        .unwrap();

        db.write_txn("t", undo_last)
            .expect("restoring the first item raised on the edge whose other endpoint is not back");

        assert_eq!(
            db.read(move |c| edge::edges_from(c, a, EdgeType::References))
                .unwrap(),
            vec![b],
            "the edge between two items removed together did not come back exactly once"
        );
    }

    /// An item delete stays undoable however `SQLite` has since handed out `edges.id`.
    ///
    /// **The pin on this whole area's backed-out cascade work.** `edges.id` was a plain `INTEGER
    /// PRIMARY KEY` with no AUTOINCREMENT until V027, so the largest freed id was reissued —
    /// deleting the only edge and creating another gave the new one the dead one's id. A restore that
    /// wrote the *logged* id back therefore collided with a live row, and the item delete was
    /// refused with `UNIQUE constraint failed: edges.id` for as long as that row held the id: not
    /// a wrong number but a recovery path closed, and `jkb item rm` exists on the promise that it
    /// is open. [`restore_children`] therefore did not name `id`, and the restored edge took a
    /// free one — at the cost that undoing a *weight change* on an edge that had been through a
    /// delete/restore addressed a row id that no longer existed, and was refused.
    ///
    /// V027 made `edges.id` AUTOINCREMENT (the D40/V010 treatment `items` already had), so the
    /// later link below takes a fresh id, and [`restore_children`] now writes the logged id back:
    /// nothing can hold it. This test pins both that and the undo;
    /// `a_weight_change_stays_undoable_after_its_edge_is_restored` pins the cost being gone.
    #[test]
    fn an_item_delete_is_undoable_after_its_edge_id_has_been_reissued() {
        use crate::edge;
        use crate::item;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                edge::link(c, m, a, b, EdgeType::References, None)?;
                Ok((a, b))
            })
            .unwrap();
        // Removing `a` cascades the only edge away, freeing its id…
        let removed_a = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();
        // …and an ordinary later link — `jkb task depend`, a sync `apply_doc` — is handed it.
        let (c_id, d_id) = db
            .write_txn("t", |c, m| {
                let c_id = upsert(c, m, &note("c"))?;
                let d_id = upsert(c, m, &note("d"))?;
                edge::link(c, m, c_id, d_id, EdgeType::References, None)?;
                Ok((c_id, d_id))
            })
            .unwrap();
        let later = db
            .read(|c| {
                Ok(c.prepare("SELECT id FROM edges")?
                    .query_row([], |r| r.get::<_, i64>(0))?)
            })
            .unwrap();
        assert_ne!(
            later, 1,
            "the freed edge id was reissued to a later link: edges.id is reusable again (V027)"
        );

        // The explicit form, which is what every refusal in this module recommends.
        db.write_txn("t", move |c, m| super::undo(c, m, removed_a))
            .expect("undoing an item delete collided with an edge id SQLite had since reissued");

        assert!(
            db.read(|c| item::id_for_uid(c, "a")).unwrap().is_some(),
            "the item was not restored"
        );
        assert_eq!(
            db.read(move |c| edge::edges_from(c, a, EdgeType::References))
                .unwrap(),
            vec![b],
            "the item came back without the edge that cascaded away with it"
        );
        assert_eq!(
            db.read(move |c| edge::edges_from(c, c_id, EdgeType::References))
                .unwrap(),
            vec![d_id],
            "the live edge holding the reissued id was disturbed by the restore"
        );
    }

    /// Undoing a **weight change** still works after the edge has been through an item delete and
    /// its undo.
    ///
    /// `edge::link_weighted` keys its `update` entry by `edges.id`, so this is the cost the
    /// fresh-id restore used to carry: the restored edge had a new id, the inverse addressed the
    /// dead one, and the older undo was refused. Restoring the cascaded edge under its logged id
    /// is what makes this pass.
    #[test]
    fn a_weight_change_stays_undoable_after_its_edge_is_restored() {
        use crate::edge;
        use crate::item;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        let (a, b, edge_id) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                let e = edge::link_weighted(c, m, a, b, EdgeType::Supports, Some(1.0), None)?;
                Ok((a, b, e.get()))
            })
            .unwrap();
        let reweighed = db
            .write_txn("t", move |c, m| {
                edge::link_weighted(c, m, a, b, EdgeType::Supports, Some(2.0), None)?;
                Ok(m.txn_id)
            })
            .unwrap();
        db.write_txn("t", move |c, m| item::remove(c, m, b, true).map(|_| ()))
            .unwrap();
        db.write_txn("t", undo_last).unwrap();

        let restored_id = db
            .read(|c| Ok(c.query_row("SELECT id FROM edges", [], |r| r.get::<_, i64>(0))?))
            .unwrap();
        assert_eq!(
            restored_id, edge_id,
            "the cascaded edge came back under a new id"
        );

        db.write_txn("t", move |c, m| super::undo(c, m, reweighed))
            .expect("undoing the weight change addressed an edge id the restore did not put back");
        let weight = db
            .read(|c| {
                Ok(c.query_row("SELECT weight FROM edges", [], |r| {
                    r.get::<_, Option<f64>>(0)
                })?)
            })
            .unwrap();
        assert_eq!(weight, Some(1.0), "the weight change was not undone");
    }

    /// An item delete stays undoable when the id its snapshot logged for an edge is **held by
    /// another edge** — the shape only history from before V027 can produce, when an unlinked
    /// edge's id was reissued to a later link and that link then cascaded away with an item (and
    /// the old unlink was undone out of order). The restored edge takes a fresh id, as every
    /// restore did before ids were captured, and the edge holding the id is untouched.
    ///
    /// The holder is put in place by a direct insert: `SQLite` will not reissue the id any more,
    /// which is the point of V027, so this is the only way to reach the shape on a fresh database.
    #[test]
    fn an_item_delete_restores_its_edge_under_a_fresh_id_when_the_logged_one_is_taken() {
        use crate::edge;
        use crate::item;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        let (a, b, c_id, d_id) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                let c_id = upsert(c, m, &note("c"))?;
                let d_id = upsert(c, m, &note("d"))?;
                edge::link(c, m, a, b, EdgeType::References, None)?;
                Ok((a, b, c_id, d_id))
            })
            .unwrap();
        let logged = db
            .read(|c| Ok(c.query_row("SELECT id FROM edges", [], |r| r.get::<_, i64>(0))?))
            .unwrap();
        let removed = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();
        // The pre-V027 reissue: another edge now holds the id the snapshot names. Test fixture.
        db.write_txn("t", move |c, _| {
            c.execute(
                "INSERT INTO edges (id, src_item_id, dst_item_id, type, props, created_at)
                 VALUES (?1, ?2, ?3, 'supports', '{\"holder\":true}', '2001-01-01T00:00:00Z')",
                rusqlite::params![logged, c_id.get(), d_id.get()],
            )?;
            Ok(())
        })
        .unwrap();
        let holder_before = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT src_item_id, dst_item_id, type, props, created_at FROM edges
                      WHERE id = ?1",
                    [logged],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    },
                )?)
            })
            .unwrap();

        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .expect("the item-delete undo collided with the edge holding its logged edge id");

        assert_eq!(
            db.read(move |c| edge::edges_from(c, a, EdgeType::References))
                .unwrap(),
            vec![b],
            "the cascaded edge did not come back"
        );
        let restored = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT id FROM edges WHERE src_item_id = ?1",
                    [a.get()],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap();
        assert_ne!(
            restored, logged,
            "the restore took the id another edge holds"
        );
        let holder_after = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT src_item_id, dst_item_id, type, props, created_at FROM edges
                      WHERE id = ?1",
                    [logged],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    },
                )?)
            })
            .unwrap();
        assert_eq!(
            holder_after, holder_before,
            "the edge holding the logged id was disturbed by the restore"
        );
    }

    /// A cascade snapshot written **before edge ids were captured** still undoes: the edge comes
    /// back under a fresh id, as every restore did then.
    ///
    /// The changelog is replayed by undo for as long as it holds a row, so a snapshot in the old
    /// shape is a live input, not a migration artefact. The fixture strips `id` from the logged
    /// edges to make one.
    #[test]
    fn an_item_snapshot_without_edge_ids_still_undoes() {
        use crate::edge;
        use crate::item;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                edge::link(c, m, a, b, EdgeType::References, None)?;
                Ok((a, b))
            })
            .unwrap();
        let original = db
            .read(|c| Ok(c.query_row("SELECT id FROM edges", [], |r| r.get::<_, i64>(0))?))
            .unwrap();
        let removed = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();
        // Rewrite the logged snapshot into the old shape. Test fixture only.
        db.write_txn("t", move |c, _| {
            let (row, before): (i64, String) = c.query_row(
                "SELECT id, before FROM changelog
                  WHERE txn_id = ?1 AND entity_type = 'items' AND op = 'delete'",
                [removed],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut snapshot: serde_json::Value = serde_json::from_str(&before).unwrap();
            let edges = snapshot["edges"].as_array_mut().unwrap();
            assert!(!edges.is_empty(), "setup: the snapshot logs no edge");
            for e in edges {
                assert!(
                    e.as_object_mut().unwrap().remove("id").is_some(),
                    "setup: the snapshot did not log the edge id it is meant to lack"
                );
            }
            c.execute(
                "UPDATE changelog SET before = ?1 WHERE id = ?2",
                rusqlite::params![snapshot.to_string(), row],
            )?;
            Ok(())
        })
        .unwrap();

        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .expect("an item snapshot without edge ids was refused");

        assert_eq!(
            db.read(move |c| edge::edges_from(c, a, EdgeType::References))
                .unwrap(),
            vec![b],
            "the old-format snapshot's edge did not come back"
        );
        let restored = db
            .read(|c| Ok(c.query_row("SELECT id FROM edges", [], |r| r.get::<_, i64>(0))?))
            .unwrap();
        assert_ne!(
            restored, original,
            "an old-format snapshot cannot name the id, so the edge takes a fresh one"
        );
    }

    /// The same for placements and tag applications, whose ids a snapshot has captured only since
    /// V029 gave them unreusable ones: an older snapshot lacks them, and still undoes — each row
    /// back under a fresh id.
    #[test]
    fn an_item_snapshot_without_placement_or_tag_ids_still_undoes() {
        use crate::{item, ns, placement, tag};
        use jkb_types::PlacementRole;

        let db = Db::open_in_memory().unwrap();
        let home = db
            .write_txn("t", |c, m| ns::ensure(c, m, "x/home"))
            .unwrap();
        let a = db
            .write_txn("t", move |c, m| {
                let a = upsert(c, m, &note("a"))?;
                placement::place(c, m, a, home, PlacementRole::Primary, 2)?;
                tag::apply(c, m, a, "size", "small")?;
                Ok(a)
            })
            .unwrap();
        let removed = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();
        // Rewrite the logged snapshot into the old shape. Test fixture only.
        db.write_txn("t", move |c, _| {
            let (row, before): (i64, String) = c.query_row(
                "SELECT id, before FROM changelog
                  WHERE txn_id = ?1 AND entity_type = 'items' AND op = 'delete'",
                [removed],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut snapshot: serde_json::Value = serde_json::from_str(&before).unwrap();
            for key in ["placements", "tags"] {
                let rows = snapshot[key].as_array_mut().unwrap();
                assert!(!rows.is_empty(), "setup: the snapshot logs no {key}");
                for r in rows {
                    assert!(
                        r.as_object_mut().unwrap().remove("id").is_some(),
                        "setup: the snapshot did not log the {key} id it is meant to lack"
                    );
                }
            }
            c.execute(
                "UPDATE changelog SET before = ?1 WHERE id = ?2",
                rusqlite::params![snapshot.to_string(), row],
            )?;
            Ok(())
        })
        .unwrap();

        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .expect("an item snapshot without placement or tag ids was refused");
        assert_eq!(
            placed_and_tagged(&db, a, home, "size", "small"),
            (true, true),
            "the old-format snapshot's placement or tag did not come back"
        );
    }

    /// An item delete logged before V030 names neither `content_rev` nor `chunked_rev` — the
    /// columns did not exist — and still undoes, the item back at revision 0 and never cut. A
    /// writer logging one without them is still refused: the tolerance is replay's alone.
    #[test]
    fn an_item_snapshot_without_its_v030_revisions_still_undoes_and_a_writer_must_log_them() {
        use crate::item;

        let db = Db::open_in_memory().unwrap();
        let a = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                item::set_content(c, m, a, "edited once", None)?;
                Ok(a)
            })
            .unwrap();
        let removed = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();
        let old_shape = db
            .write_txn("t", move |c, _| {
                let (row, before): (i64, String) = c.query_row(
                    "SELECT id, before FROM changelog
                      WHERE txn_id = ?1 AND entity_type = 'items' AND op = 'delete'",
                    [removed],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let mut snapshot: serde_json::Value = serde_json::from_str(&before).unwrap();
                let fields = snapshot["item"].as_object_mut().unwrap();
                assert_eq!(
                    fields.remove("content_rev"),
                    Some(serde_json::json!(1)),
                    "setup: rev not logged"
                );
                assert!(
                    fields.remove("chunked_rev").is_some(),
                    "setup: chunked_rev not logged"
                );
                c.execute(
                    "UPDATE changelog SET before = ?1 WHERE id = ?2",
                    rusqlite::params![snapshot.to_string(), row],
                )?;
                Ok(snapshot)
            })
            .unwrap();

        let refused = db
            .read(move |c| {
                Ok(
                    super::check_restorable(c, "delete", "items", Some(&old_shape))
                        .expect_err("a writer may log an item delete without its revisions")
                        .to_string(),
                )
            })
            .unwrap();
        assert!(refused.contains("content_rev"), "{refused}");

        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .expect("an item snapshot logged before V030 was refused");
        let revs = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT content, content_rev, chunked_rev FROM items WHERE id = ?1",
                    [a.get()],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                        ))
                    },
                )?)
            })
            .unwrap();
        assert_eq!(revs, ("edited once".to_owned(), 0, None));
    }

    /// A placement or tag removal logged before V029 named no `id` — the column did not exist —
    /// and it still undoes: the row comes back whole, under a fresh id. The tolerance is for
    /// replay only; [`a_new_placement_or_tag_removal_must_log_its_id`] keeps the writer strict.
    #[test]
    fn a_placement_and_tag_removal_logged_before_v029_still_undoes() {
        use crate::{ns, placement, tag};
        use jkb_types::PlacementRole;

        let db = Db::open_in_memory().unwrap();
        let (a, mirror) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let mirror = ns::ensure(c, m, "x/mirror")?;
                placement::place(c, m, a, mirror, PlacementRole::Reference, 3)?;
                tag::apply(c, m, a, "f", "v")?;
                c.execute(
                    "UPDATE placements SET metadata = '{\"pinned\":true}' WHERE item_id = ?1",
                    [a.get()],
                )?;
                c.execute(
                    "UPDATE tag_applications SET props = '{\"p\":1}' WHERE item_id = ?1",
                    [a.get()],
                )?;
                Ok((a, mirror))
            })
            .unwrap();
        // Pre-V029 removals: each row deleted and logged with every column it had then, keyed as
        // the old writers keyed them. Written raw because `changelog::append` refuses this shape
        // now. Test fixture only.
        let removed = db
            .write_txn("t", move |c, m| {
                c.execute("DELETE FROM placements WHERE item_id = ?1", [a.get()])?;
                c.execute("DELETE FROM tag_applications WHERE item_id = ?1", [a.get()])?;
                for (table, key, before) in [
                    (
                        "placements",
                        "1",
                        serde_json::json!({
                            "item_id": a.get(), "namespace_id": mirror.get(),
                            "role": "reference", "position": 3, "metadata": "{\"pinned\":true}",
                        }),
                    ),
                    (
                        "tag_applications",
                        &*a.get().to_string(),
                        serde_json::json!({
                            "item_id": a.get(), "facet": "f", "value": "v", "props": "{\"p\":1}",
                        }),
                    ),
                ] {
                    c.execute(
                        "INSERT INTO changelog (txn_id, op, entity_type, entity_id, before, actor)
                         VALUES (?1, 'delete', ?2, ?3, ?4, 't')",
                        rusqlite::params![m.txn_id, table, key, before.to_string()],
                    )?;
                }
                Ok(m.txn_id)
            })
            .unwrap();

        let reverted = db
            .write_txn("t", move |c, m| super::undo(c, m, removed))
            .expect("a removal logged before V029 was refused");
        assert_eq!(reverted, 2, "both rows should have been put back");
        let rows = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT p.position, p.metadata, t.props
                       FROM placements p JOIN tag_applications t ON t.item_id = p.item_id
                      WHERE p.item_id = ?1 AND p.namespace_id = ?2 AND p.role = 'reference'
                        AND t.facet = 'f' AND t.value = 'v'",
                    [a.get(), mirror.get()],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )?)
            })
            .expect("the placement or the tag did not come back");
        assert_eq!(
            rows,
            (3, "{\"pinned\":true}".to_owned(), "{\"p\":1}".to_owned()),
            "the old removal came back without the columns it logged"
        );
    }

    /// …and the tolerance above is not a hole in the writer: a delete of either table logged
    /// **now** without its `id` is refused at the write, naming the column.
    #[test]
    fn a_new_placement_or_tag_removal_must_log_its_id() {
        use crate::changelog::{self, Entity, Op};

        let db = Db::open_in_memory().unwrap();
        for (entity, before) in [
            (
                Entity::Placements,
                serde_json::json!({
                    "item_id": 1, "namespace_id": 1, "role": "primary", "position": 0,
                    "metadata": "{}",
                }),
            ),
            (
                Entity::TagApplications,
                serde_json::json!({ "item_id": 1, "facet": "f", "value": "v", "props": "{}" }),
            ),
        ] {
            let err = db
                .write_txn("t", move |c, m| {
                    changelog::append(c, m, Op::Delete, entity, "1", Some(&before), None)
                })
                .expect_err("a delete was logged without the row's id");
            assert!(
                err.to_string().contains("does not name id"),
                "the refusal does not name the missing id: {err}"
            );
        }
    }

    /// An item delete's snapshot restores its placements and tags under their **own** ids, so the
    /// entries that created them still address them: undoing the transaction that added a mirror
    /// placement and a tag, after the item's removal was undone, takes exactly those two rows
    /// away. Restored under fresh ids, the two `DELETE … WHERE rowid = ?` match nothing — and an
    /// insert's inverse may honestly report zero, so that was a silent `Ok(0)` leaving both.
    #[test]
    fn rows_restored_from_an_item_snapshot_are_the_ones_their_inserts_name() {
        use crate::{item, ns, placement, tag};
        use jkb_types::PlacementRole;

        let db = Db::open_in_memory().unwrap();
        let (a, home, mirror) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let home = ns::ensure(c, m, "x/home")?;
                let mirror = ns::ensure(c, m, "x/mirror")?;
                placement::place(c, m, a, home, PlacementRole::Primary, 0)?;
                Ok((a, home, mirror))
            })
            .unwrap();
        let added = db
            .write_txn("t", move |c, m| {
                placement::place(c, m, a, mirror, PlacementRole::Reference, 0)?;
                tag::apply(c, m, a, "f", "v")?;
                Ok(m.txn_id)
            })
            .unwrap();
        let removed = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();
        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .unwrap();

        let reverted = db
            .write_txn("t", move |c, m| super::undo(c, m, added))
            .unwrap();
        assert_eq!(
            reverted, 2,
            "undoing the additions did not address the restored placement and tag"
        );
        assert_eq!(
            placed_and_tagged(&db, a, mirror, "f", "v"),
            (false, false),
            "the restored mirror placement or tag survived the undo of the transaction that added it"
        );
        assert!(
            placed_and_tagged(&db, a, home, "f", "v").0,
            "the home placement was disturbed"
        );
    }

    /// A snapshot edge whose `id` is present but not an integer is refused, not restored under a
    /// fresh id as if it had been absent.
    #[test]
    fn a_snapshot_edge_id_that_is_not_an_integer_is_refused() {
        assert_eq!(
            super::snapshot_row_id("an edge", &serde_json::json!({})).unwrap(),
            None
        );
        assert_eq!(
            super::snapshot_row_id("an edge", &serde_json::json!({ "id": null })).unwrap(),
            None
        );
        assert_eq!(
            super::snapshot_row_id("an edge", &serde_json::json!({ "id": 7 })).unwrap(),
            Some(7)
        );
        assert!(super::snapshot_row_id("an edge", &serde_json::json!({ "id": "7" })).is_err());
    }

    /// A restore skips an edge whose **other endpoint** is not there, rather than failing.
    ///
    /// Reached by undoing an older transaction out of order — `jkb undo <txn>` is the only form
    /// that can, and every refusal in this module recommends it. `b`'s snapshot names the edge
    /// (it was still there when `b` was removed); `a` is deleted by a later transaction that has
    /// not been undone, so the edge cannot come back, and a plain `INSERT` would fail the whole
    /// undo on a foreign key, taking `b` with it.
    #[test]
    fn an_edge_whose_other_endpoint_is_still_deleted_is_skipped_not_a_failure() {
        use crate::edge;
        use crate::item;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                edge::link(c, m, a, b, EdgeType::References, None)?;
                Ok((a, b))
            })
            .unwrap();
        let removed_b = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, b, true)?;
                Ok(m.txn_id)
            })
            .unwrap();
        db.write_txn("t", move |c, m| item::remove(c, m, a, true).map(|_| ()))
            .unwrap();

        db.write_txn("t", move |c, m| super::undo(c, m, removed_b))
            .expect("restoring an item raised on an edge whose other endpoint is still deleted");

        assert!(
            db.read(|c| item::id_for_uid(c, "b")).unwrap().is_some(),
            "the item was not restored"
        );
        assert!(
            db.read(move |c| edge::edges_from(c, a, EdgeType::References))
                .unwrap()
                .is_empty(),
            "an edge came back pointing at an item that is still deleted"
        );
    }

    /// A restore skips a **containment** row whose other endpoint is not there, rather than
    /// failing — the containment counterpart of
    /// `an_edge_whose_other_endpoint_is_still_deleted_is_skipped_not_a_failure`, one case per
    /// direction, because [`restore_children`] guards each direction with its own `EXISTS`.
    ///
    /// Both are reached only out of order, through `jkb undo <txn>`: the item is restored from a
    /// snapshot that names a container (or a child) which a later, not-undone transaction removed.
    /// Without the guard that is a foreign-key failure and the whole undo is refused.
    #[test]
    fn a_containment_row_whose_other_endpoint_is_still_deleted_is_skipped_not_a_failure() {
        use crate::{containment, item};

        // `first` is removed, then `second`, then `first`'s removal is undone on its own. The
        // assertions are the same whichever end of the containment row `first` was.
        let out_of_order = |first: &'static str, second: &'static str| {
            let db = Db::open_in_memory().unwrap();
            db.write_txn("t", |c, m| {
                let parent = upsert(c, m, &note("parent"))?;
                let kid = upsert(c, m, &note("kid"))?;
                containment::contain(c, m, kid, parent, 4)
            })
            .unwrap();
            let id = |uid: &'static str| {
                db.read(move |c| item::id_for_uid(c, uid))
                    .unwrap()
                    .expect("the item exists")
            };
            let (first_id, second_id) = (id(first), id(second));
            let removed_first = db
                .write_txn("t", move |c, m| {
                    item::remove(c, m, first_id, true)?;
                    Ok(m.txn_id)
                })
                .unwrap();
            db.write_txn("t", move |c, m| {
                item::remove(c, m, second_id, true).map(|_| ())
            })
            .unwrap();

            db.write_txn("t", move |c, m| super::undo(c, m, removed_first))
                .unwrap_or_else(|e| {
                    panic!(
                        "restoring `{first}` raised on a containment row whose other end \
                         (`{second}`) is still deleted: {e}"
                    )
                });

            assert!(
                db.read(move |c| item::id_for_uid(c, first))
                    .unwrap()
                    .is_some(),
                "`{first}` was not restored"
            );
            assert_eq!(
                db.read(
                    |c| Ok(c.query_row("SELECT count(*) FROM containment", [], |r| {
                        r.get::<_, i64>(0)
                    })?)
                )
                .unwrap(),
                0,
                "a containment row came back naming `{second}`, which is still deleted"
            );
        };

        // The kid's snapshot names its container (`contained_by`).
        out_of_order("kid", "parent");
        // The parent's snapshot names what it contained (`contains`).
        out_of_order("parent", "kid");
    }

    /// Re-linking an existing edge to change its weight is an UPDATE, not an insert. Undoing
    /// it must restore the old weight — not delete an edge that existed beforehand, taking
    /// the knowledge it carried with it.
    #[test]
    fn undoing_a_weight_change_restores_it_instead_of_deleting_the_edge() {
        use crate::edge;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        let (obs, hyp) = db
            .write_txn("t", |c, m| {
                let obs = upsert(c, m, &note("observation"))?;
                let hyp = upsert(c, m, &note("hypothesis"))?;
                edge::link_weighted(c, m, obs, hyp, EdgeType::Supports, Some(1.0), None)?;
                Ok((obs, hyp))
            })
            .unwrap();

        // A separate transaction that only strengthens the existing edge.
        db.write_txn("t", move |c, m| {
            edge::link_weighted(c, m, obs, hyp, EdgeType::Supports, Some(5.0), None)
        })
        .unwrap();
        assert!(
            (db.read(move |c| edge::evidence_for(c, hyp)).unwrap() - 5.0).abs() < 1e-9,
            "the weight was raised"
        );

        // Undo restores the previous weight, and the edge survives.
        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            db.read(move |c| edge::edges_from(c, obs, EdgeType::Supports))
                .unwrap(),
            vec![hyp],
            "the pre-existing edge must NOT be deleted by undoing a weight change"
        );
        let restored = db.read(move |c| edge::evidence_for(c, hyp)).unwrap();
        assert!(
            (restored - 1.0).abs() < 1e-9,
            "the previous weight is restored, got {restored}"
        );
    }

    /// `edge::link_weighted` logs its before- and after-states under the columns `edges` has.
    ///
    /// It logged `{src, dst, type, weight}` — the arguments it was called with — which is the
    /// shape [`check_restorable`] was written to reject. It escaped only because an edge update is
    /// inverted by the hand-written `EdgeWeight`, which [`row_shaped`] excludes from the check, so
    /// this asserts the payloads against the schema directly: under the generic column arm, where
    /// [`INVERSES`] says a new table belongs, the old payload is a refused write.
    #[test]
    fn link_weighted_logs_its_states_under_the_columns_edges_has() {
        use crate::edge;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            let a = upsert(c, m, &note("a"))?;
            let b = upsert(c, m, &note("b"))?;
            // The first call inserts the edge, the second updates its weight.
            edge::link_weighted(c, m, a, b, EdgeType::Supports, Some(1.0), None)?;
            edge::link_weighted(c, m, a, b, EdgeType::Supports, Some(5.0), None)?;
            Ok(())
        })
        .unwrap();

        let logged = db
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT op, before, after FROM changelog
                      WHERE entity_type = 'edges' ORDER BY id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        let ops: Vec<&str> = logged.iter().map(|(op, _, _)| op.as_str()).collect();
        assert_eq!(
            ops,
            ["insert", "update"],
            "setup: one insert, then one update"
        );

        for (op, before, after) in logged {
            for state in [before, after].into_iter().flatten() {
                let state: serde_json::Value = serde_json::from_str(&state).unwrap();
                let op = op.clone();
                db.read(move |c| super::check_columns(c, &op, "edges", Some(&state), false, &[]))
                    .unwrap_or_else(|e| panic!("`link_weighted` logged a non-column key: {e}"));
            }
        }
    }

    /// A delete-only transaction must be what `undo` picks: otherwise `jkb item rm` followed
    /// by `jkb undo` would silently revert somebody's earlier, unrelated work instead.
    #[test]
    fn undo_last_targets_a_delete_only_transaction() {
        use crate::item;

        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| upsert(c, m, &note("keep-me")))
            .unwrap();
        let doomed = db
            .write_txn("t", |c, m| upsert(c, m, &note("doomed")))
            .unwrap();
        // A separate transaction that only deletes.
        db.write_txn("t", move |c, m| item::remove(c, m, doomed, false))
            .unwrap();

        db.write_txn("t", undo_last).unwrap();
        assert!(
            db.read(|c| item::id_for_uid(c, "doomed"))
                .unwrap()
                .is_some(),
            "undo must reverse the delete, not skip past it"
        );
        assert!(
            db.read(|c| item::id_for_uid(c, "keep-me"))
                .unwrap()
                .is_some(),
            "and must not have reverted the unrelated earlier insert"
        );
    }

    /// A bare `jkb undo` must survive the most common transaction shape in the system.
    ///
    /// Every `jkb ingest` writes a `containment` row per chunk and every `task add --under`
    /// writes one, but `containment` had no inverse — so `undo` aborted with
    /// "cannot undo unknown table", and because an aborted undo rolls back without writing an
    /// `undo` marker, the very next `jkb undo` selected the same transaction and died again,
    /// permanently.
    #[test]
    fn undo_last_handles_a_transaction_that_contains_an_item() {
        use crate::{containment, item};

        let db = Db::open_in_memory().unwrap();
        let parent = db
            .write_txn("t", |c, m| upsert(c, m, &note("parent")))
            .unwrap();
        // One transaction that both creates the child and files it under its container.
        let child = db
            .write_txn("t", move |c, m| {
                let child = upsert(c, m, &note("child"))?;
                containment::contain(c, m, child, parent, 0)?;
                Ok(child)
            })
            .unwrap();
        assert_eq!(
            db.read(move |c| containment::children(c, parent)).unwrap(),
            vec![child]
        );

        assert!(db.write_txn("t", undo_last).unwrap() > 0);
        assert!(
            db.read(|c| item::id_for_uid(c, "child")).unwrap().is_none(),
            "the child and its containment row go together"
        );
        assert!(db
            .read(move |c| containment::children(c, parent))
            .unwrap()
            .is_empty());
        // And undo can still advance: the parent's own transaction is next, not the same one.
        assert_eq!(db.write_txn("t", undo_last).unwrap(), 1);
        assert!(db
            .read(|c| item::id_for_uid(c, "parent"))
            .unwrap()
            .is_none());
    }

    /// **The root of the three-pass family.** A transaction carrying work with no inverse is
    /// refused; it is never swapped for an older one.
    ///
    /// The transaction here does real work (it creates an item) *and* records something this
    /// module has never been taught to reverse. Before the refusal, `undo_last` skipped the whole
    /// transaction, found the older one that created `keep-me`, deleted that item and reported
    /// "reverted 1 change(s)" — with the newer item still there and nothing having been undone
    /// that anybody asked about.
    ///
    /// The unknown entry is written directly rather than through a repo, deliberately: every op
    /// any repo writes today *is* invertible, and a test keyed to whichever one happens not to be
    /// would go vacuously green the day that one gained an inverse. What is pinned is the policy
    /// — an entry kind nobody taught this module about costs a named message, never somebody
    /// else's work — and that has to survive the list growing.
    #[test]
    fn work_with_no_inverse_is_refused_rather_than_swapped_for_an_older_change() {
        use crate::changelog::Entity;
        use crate::item;

        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| upsert(c, m, &note("keep-me")))
            .unwrap();
        // Written with raw SQL, because `changelog::append` takes a closed `Op` and cannot
        // express this any more — which is the point: the entry being simulated is one a
        // **newer binary** wrote, exactly as `Entity::parse` handles a table this build does not
        // know. That is the state the policy is about, and it is still reachable at read time.
        db.write_txn("t", |c, m| {
            upsert(c, m, &note("newer"))?;
            c.execute(
                "INSERT INTO changelog (txn_id, op, entity_type, entity_id, actor)
                 VALUES (?1, 'transmute', ?2, '1', 't')",
                rusqlite::params![m.txn_id, Entity::Items.as_str()],
            )?;
            Ok(())
        })
        .unwrap();

        let err = db
            .write_txn("t", undo_last)
            .expect_err("the un-invertible transaction was skipped and an older one reverted");
        let err = err.to_string();
        assert!(
            err.contains("`transmute` on `items`"),
            "the refusal does not name what it cannot invert: {err}"
        );

        assert!(
            db.read(|c| item::id_for_uid(c, "keep-me"))
                .unwrap()
                .is_some(),
            "an older, unrelated transaction was reverted in its place"
        );
        assert!(
            db.read(|c| item::id_for_uid(c, "newer")).unwrap().is_some(),
            "the refusal reverted half of the transaction it refused"
        );
    }

    /// `jkb ns mv` moves a whole subtree, and undoing it must put **every** row back.
    ///
    /// It logged one entry naming the root's old `path`, which describes a fraction of what
    /// changed — so an undo would have left every descendant under the new path. That is why the
    /// refusal above found it uninvertible, and why the fix was to log what actually happened
    /// rather than to add a special case.
    #[test]
    fn undoing_a_namespace_move_restores_the_whole_subtree() {
        use crate::ns;

        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| ns::ensure(c, m, "notes/old/deep"))
            .unwrap();
        db.write_txn("t", |c, m| ns::move_subtree(c, m, "notes/old", "notes/new"))
            .unwrap();
        assert!(db.read(|c| ns::get(c, "notes/new/deep")).unwrap().is_some());

        db.write_txn("t", undo_last).unwrap();
        assert!(
            db.read(|c| ns::get(c, "notes/old/deep")).unwrap().is_some(),
            "the descendant was left under the new path, so the move was only half undone"
        );
        assert!(
            db.read(|c| ns::get(c, "notes/new/deep")).unwrap().is_none(),
            "the descendant is still under the path the move gave it"
        );
    }

    /// Undoing a **re-home** puts the item back in the namespace it came from, at its old
    /// position.
    ///
    /// `placement::set_primary` deletes the old primary and inserts the new one, so this exercises
    /// the delete inverse and the column restore in one transaction. The position matters: a
    /// placement put back in the right namespace at the wrong ordinal is a different placement,
    /// and it is what `jkb ls` orders by.
    #[test]
    fn undoing_a_re_home_restores_the_previous_placement() {
        use crate::{ns, placement};

        let db = Db::open_in_memory().unwrap();
        let id = db.write_txn("t", |c, m| upsert(c, m, &note("a"))).unwrap();
        let (from, to) = db
            .write_txn("t", |c, m| {
                Ok((ns::ensure(c, m, "x/from")?, ns::ensure(c, m, "x/to")?))
            })
            .unwrap();
        db.write_txn("t", move |c, m| placement::set_primary(c, m, id, from, 7))
            .unwrap();
        db.write_txn("t", move |c, m| placement::set_primary(c, m, id, to, 0))
            .unwrap();

        db.write_txn("t", undo_last).unwrap();
        let placed: Vec<(i64, i64)> = db
            .read(move |c| {
                let mut stmt = c.prepare(
                    "SELECT namespace_id, position FROM placements
                      WHERE item_id = ?1 AND role = 'primary'",
                )?;
                let rows = stmt.query_map([id.get()], |r| Ok((r.get(0)?, r.get(1)?)))?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        assert_eq!(
            placed,
            vec![(from.get(), 7)],
            "the re-home was not undone: the item should be back in its old namespace, at the \
             position it had"
        );
    }

    /// Every row of `table`, whole, in a form two dumps can be compared with.
    ///
    /// `SELECT *`, deliberately: the comparison then covers a column added to the schema later
    /// without anybody remembering to extend it — which is the failure mode a hand-written list of
    /// expected fields has, and the one this family keeps producing.
    fn dump(db: &Db, table: &'static str) -> Vec<Vec<String>> {
        db.read(move |c| {
            let mut stmt = c.prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))?;
            let width = stmt.column_count();
            let rows = stmt.query_map([], |r| {
                (0..width)
                    .map(|i| {
                        r.get::<_, rusqlite::types::Value>(i)
                            .map(|v| format!("{v:?}"))
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()
            })?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
        .unwrap()
    }

    /// Run `delete` and undo it, asserting `table` comes back **byte for byte**.
    ///
    /// The `assert_ne` is not decoration: without it a setup that deleted nothing would pass this
    /// trivially, which is exactly how a round-trip test goes vacuous.
    fn delete_round_trips(
        db: &Db,
        table: &'static str,
        delete: impl FnOnce(&rusqlite::Connection, &crate::WriteMeta) -> crate::Result<()>
            + Send
            + 'static,
    ) {
        let before = dump(db, table);
        db.write_txn("t", move |c, m| delete(c, m)).unwrap();
        assert_ne!(
            dump(db, table),
            before,
            "setup: nothing was actually deleted from `{table}`"
        );
        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            dump(db, table),
            before,
            "undoing a delete from `{table}` did not restore the row exactly as it was"
        );
    }

    /// **Every** deleter's before-state round-trips its whole row.
    ///
    /// One assertion shape for all five, comparing `SELECT *` before and after rather than the
    /// columns whoever wrote the test happened to think of. That matters because the gap it closes
    /// was precisely a *thought-of* column list: `tag::remove`'s `props`, `placement::unplace`'s
    /// `position` and `metadata`, `ns::remove`'s `kind`, `edge::unlink`'s `props` and
    /// `branch::forget`'s `created_at` were all added to the log this round and none of them was
    /// asserted anywhere — each could be poisoned to a wrong value with the whole workspace green.
    ///
    /// It also needs no row generators, which is what makes it proportionate: the rows are built
    /// by the ordinary repo API, so they are valid by construction, and `SELECT *` extends the
    /// comparison to any column added later. `check_restorable` covers the other half — a column
    /// *omitted* from the before-state, which this could only catch when the fixture happens to
    /// give it a non-default value.
    #[test]
    fn undoing_a_delete_restores_the_whole_row_for_every_deleter() {
        use crate::{edge, ns, placement, tag};
        use jkb_types::{EdgeType, PlacementRole};
        use serde_json::json;

        let db = Db::open_in_memory().unwrap();
        let (item, other, ns_id) = db
            .write_txn("t", |c, m| {
                let item = upsert(c, m, &note("a"))?;
                let other = upsert(c, m, &note("b"))?;
                let ns_id = ns::ensure(c, m, "x/y")?;
                Ok((item, other, ns_id))
            })
            .unwrap();

        // Each row is given a value that is NOT the column's default, so a before-state that
        // omits or fabricates the column cannot restore it by luck.
        db.write_txn("t", move |c, m| {
            tag::apply(c, m, item, "size", "small")?;
            placement::place(c, m, item, ns_id, PlacementRole::Reference, 5)?;
            edge::link_weighted(
                c,
                m,
                item,
                other,
                EdgeType::Supports,
                Some(2.5),
                Some(&json!({ "why": "evidence" })),
            )?;
            ns::ensure(c, m, "x/doomed")?;
            Ok(())
        })
        .unwrap();

        delete_round_trips(&db, "tag_applications", move |c, m| {
            tag::remove(c, m, item, "size", "small")
        });
        delete_round_trips(&db, "placements", move |c, m| {
            placement::unplace(c, m, item, ns_id).map(|_| ())
        });
        delete_round_trips(&db, "edges", move |c, m| {
            edge::unlink(c, m, item, other, EdgeType::Supports)
        });
        delete_round_trips(&db, "namespaces", |c, m| ns::remove(c, m, "x/doomed"));
    }

    /// The tables an item delete cascades through that [`restore_children`] puts back.
    const CASCADE_RESTORED: [&str; 5] = [
        "placements",
        "tag_applications",
        "edges",
        "containment",
        "bindings",
    ];

    /// The tables an item delete cascades through that undo does **not** put back, each for a
    /// stated reason. `task_transitions`: an item's history is not restored (the cost V015
    /// states). The `design_*` tables: they belong to a design, which `item::remove` refuses to
    /// delete, so no undo of an item delete ever needs them. `vector_sources`: derived index state
    /// (V030), like the vector it describes — the GC trigger deletes that vector with the item, so
    /// a restored item has neither and is pending.
    const CASCADE_NOT_RESTORED: [&str; 8] = [
        "task_transitions",
        "vector_sources",
        "design_updates",
        "design_snapshots",
        "design_doc_targets",
        "design_sources",
        "design_authorship",
        "design_self_approvals",
    ];

    /// Every row of `table`, every column, sorted — so two dumps compare equal when they hold the
    /// same rows in whatever order a restore inserted them. Columns come from the live schema, so a
    /// column added later is compared without anybody listing it. An `INTEGER PRIMARY KEY` is a
    /// column and is compared (`edges.id`); a hidden rowid is not.
    fn dump_rows(db: &Db, table: &'static str) -> Vec<Vec<String>> {
        db.read(move |c| {
            let columns: Vec<String> = super::table_columns(c, table)?
                .into_iter()
                .map(|col| format!("\"{col}\""))
                .collect();
            let mut stmt = c.prepare(&format!("SELECT {} FROM \"{table}\"", columns.join(", ")))?;
            let width = stmt.column_count();
            let rows = stmt.query_map([], |r| {
                (0..width)
                    .map(|i| {
                        r.get::<_, rusqlite::types::Value>(i)
                            .map(|v| format!("{v:?}"))
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()
            })?;
            let mut rows = rows.collect::<std::result::Result<Vec<_>, _>>()?;
            rows.sort();
            Ok(rows)
        })
        .unwrap()
    }

    /// Every table with an `ON DELETE CASCADE` onto `items` is listed in [`CASCADE_RESTORED`] or
    /// [`CASCADE_NOT_RESTORED`] — read from the live schema, so a table added later fails here until
    /// somebody decides whether undoing an item delete puts its rows back.
    fn assert_every_cascade_table_is_accounted_for() {
        use std::collections::BTreeSet;

        let cascading: BTreeSet<String> = Db::open_in_memory()
            .unwrap()
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT DISTINCT m.name FROM sqlite_master m,
                            pragma_foreign_key_list(m.name) f
                      WHERE m.type = 'table' AND f.\"table\" = 'items'
                        AND f.on_delete = 'CASCADE'",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<std::result::Result<BTreeSet<_>, _>>()?)
            })
            .unwrap();
        let accounted: BTreeSet<String> = CASCADE_RESTORED
            .iter()
            .chain(CASCADE_NOT_RESTORED.iter())
            .map(|t| (*t).to_owned())
            .collect();
        assert_eq!(
            cascading, accounted,
            "the tables an item delete cascades through changed: decide whether undo restores \
             each one, and list it in CASCADE_RESTORED or CASCADE_NOT_RESTORED"
        );
    }

    /// The `WHERE` clause matching a row of `table` that references item `?1` through any of its
    /// foreign keys onto `items`.
    fn naming_clause(c: &rusqlite::Connection, table: &str) -> crate::Result<String> {
        let mut stmt = c.prepare(
            "SELECT \"from\" FROM pragma_foreign_key_list(?1) WHERE \"table\" = 'items'",
        )?;
        let fks = stmt
            .query_map([table], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(fks
            .iter()
            .map(|col| format!("\"{col}\" = ?1"))
            .collect::<Vec<_>>()
            .join(" OR "))
    }

    /// How many rows of `table` reference item `id` through any of its foreign keys onto `items`.
    fn rows_naming(db: &Db, table: &'static str, id: i64) -> i64 {
        db.read(move |c| {
            let refs = naming_clause(c, table)?;
            Ok(c.query_row(
                &format!("SELECT count(*) FROM \"{table}\" WHERE {refs}"),
                [id],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .unwrap()
    }

    /// Each column's declared default, **evaluated now**, for every column of [`CASCADE_RESTORED`]
    /// that has one. Evaluated rather than compared as text because a default is an expression
    /// (`'{}'`, `0`, `strftime(… 'now')`); taken once before the fixture and once after, the two
    /// bound every value an unset column can have received — a time default included.
    fn evaluated_defaults(
        db: &Db,
    ) -> std::collections::BTreeMap<(String, String), rusqlite::types::Value> {
        db.read(|c| {
            let mut out = std::collections::BTreeMap::new();
            for table in CASCADE_RESTORED {
                let mut stmt = c.prepare(
                    "SELECT name, dflt_value FROM pragma_table_info(?1)
                      WHERE dflt_value IS NOT NULL",
                )?;
                let cols = stmt
                    .query_map([table], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                for (col, dflt) in cols {
                    // Schema text, not a value: a test reading its own fixture's DDL.
                    let value = c.query_row(&format!("SELECT {dflt}"), [], |r| {
                        r.get::<_, rusqlite::types::Value>(0)
                    })?;
                    out.insert((table.to_owned(), col), value);
                }
            }
            Ok(out)
        })
        .unwrap()
    }

    /// **The tripwire's own non-vacuity check**: every column of every [`CASCADE_RESTORED`] table
    /// holds, in at least one of `victim`'s rows, a value that is non-NULL and outside
    /// `[lo, hi]` — the column's default evaluated before and after the fixture was built.
    ///
    /// Without it a column added later passes the whole-row compare untouched: the fixture never
    /// sets it, so it holds NULL or its default before the delete, and a snapshot that omits it
    /// puts the same default back. V005 and V007 added exactly such columns.
    fn assert_every_column_is_set(
        db: &Db,
        victim: i64,
        lo: &std::collections::BTreeMap<(String, String), rusqlite::types::Value>,
        hi: &std::collections::BTreeMap<(String, String), rusqlite::types::Value>,
    ) {
        let (lo, hi) = (lo.clone(), hi.clone());
        let uncovered = db
            .read(move |c| {
                let mut uncovered = Vec::new();
                for table in CASCADE_RESTORED {
                    let refs = naming_clause(c, table)?;
                    for col in super::table_columns(c, table)? {
                        let key = (table.to_owned(), col.clone());
                        // A column the schema gained after `lo` was taken has only `hi`.
                        let set = match (lo.get(&key).or_else(|| hi.get(&key)), hi.get(&key)) {
                            (Some(lo), Some(hi)) => c.query_row(
                                &format!(
                                    "SELECT count(*) FROM \"{table}\" WHERE ({refs})
                                       AND \"{col}\" IS NOT NULL
                                       AND NOT (\"{col}\" BETWEEN ?2 AND ?3)"
                                ),
                                rusqlite::params![victim, lo, hi],
                                |r| r.get::<_, i64>(0),
                            )?,
                            _ => c.query_row(
                                &format!(
                                    "SELECT count(*) FROM \"{table}\" WHERE ({refs})
                                       AND \"{col}\" IS NOT NULL"
                                ),
                                [victim],
                                |r| r.get::<_, i64>(0),
                            )?,
                        };
                        if set == 0 {
                            uncovered.push(format!("{table}.{col}"));
                        }
                    }
                }
                Ok(uncovered)
            })
            .unwrap();
        assert!(
            uncovered.is_empty(),
            "a new column must be set to a non-default value in this fixture: {} holds only NULL \
             or its default in every row of the victim's, so the whole-row compare cannot tell a \
             restore that dropped it from one that kept it",
            uncovered.join(", ")
        );
    }

    /// **The tripwire on the item-delete cascade's hand-written column lists.**
    ///
    /// `item::snapshot` selects, and [`restore_children`] re-inserts, the rows `ON DELETE CASCADE`
    /// takes with an item through two separate hand-written column lists per table, and nothing
    /// else compares them: a column dropped from the snapshot comes back as its default, with the
    /// restore reporting success. That was verified by mutation — dropping `placements.metadata`
    /// and `bindings.serializer`/`last_synced_hash` from the snapshot left the suite green, and a
    /// synced item restored that way re-imports or re-exports its file at the next sync.
    ///
    /// So this compares **whole rows** — every column the live schema has, the same shape as
    /// `undoing_a_delete_restores_the_whole_row_for_every_deleter` — before the removal and after
    /// the undo. Three checks make that compare mean something for columns nobody has added yet:
    ///
    /// - the set of cascading tables is read from the schema, so a table added later with an
    ///   `ON DELETE CASCADE` onto `items` fails until somebody decides whether undo restores it
    ///   ([`assert_every_cascade_table_is_accounted_for`]);
    /// - every restored table must hold a row naming the victim;
    /// - every column of every restored table must be set, in at least one of the victim's rows,
    ///   to a value that is neither NULL nor its default ([`assert_every_column_is_set`]). A
    ///   compare alone cannot catch a new column: unset, it holds its default before the delete
    ///   and a snapshot that drops it restores the same default. With this check the new column
    ///   fails here until the fixture sets it — and then the compare catches a snapshot that
    ///   omits it. (Measured: adding `bindings.extra TEXT` or `placements.flag INTEGER NOT NULL
    ///   DEFAULT 0` passed before this check existed.)
    ///
    /// There is no exception: `edges.id` is compared too, so a restore that gave a cascaded edge a
    /// fresh id fails here.
    #[test]
    fn undoing_an_item_delete_restores_every_cascaded_row_whole() {
        use crate::{binding, containment, edge, item, ns, placement, tag};
        use jkb_types::{EdgeType, PlacementRole, SyncMode};
        use serde_json::json;

        assert_every_cascade_table_is_accounted_for();

        let db = Db::open_in_memory().unwrap();
        let defaults_before = evaluated_defaults(&db);
        let victim = db
            .write_txn("t", |c, m| {
                let victim = upsert(c, m, &note("victim"))?;
                let other = upsert(c, m, &note("other"))?;
                let parent = upsert(c, m, &note("parent"))?;
                let kid = upsert(c, m, &note("kid"))?;
                let home = ns::ensure(c, m, "notes/home")?;
                let mirror = ns::ensure(c, m, "notes/mirror")?;
                placement::place(c, m, victim, home, PlacementRole::Primary, 3)?;
                placement::place(c, m, victim, mirror, PlacementRole::Reference, 5)?;
                tag::apply(c, m, victim, "size", "small")?;
                edge::link_weighted(
                    c,
                    m,
                    victim,
                    other,
                    EdgeType::Supports,
                    Some(2.5),
                    Some(&json!({ "why": "evidence" })),
                )?;
                edge::link(c, m, other, victim, EdgeType::References, None)?;
                containment::contain(c, m, victim, parent, 4)?;
                containment::contain(c, m, kid, victim, 7)?;
                binding::set(
                    c,
                    m,
                    victim,
                    "file:///notes/victim.md",
                    Some(SyncMode::Bidirectional),
                    Some("document"),
                )?;
                binding::mark_synced(c, m, victim, "feedface")?;
                // Columns no repo call sets to anything but their default, set here so that a
                // snapshot omitting them cannot restore them by luck. Test fixture only.
                c.execute(
                    "UPDATE placements SET metadata = '{\"pinned\":true}' WHERE item_id = ?1",
                    [victim.get()],
                )?;
                c.execute(
                    "UPDATE tag_applications SET props = '{\"source\":\"fixture\"}'
                      WHERE item_id = ?1",
                    [victim.get()],
                )?;
                c.execute(
                    "UPDATE edges SET created_at = '2001-02-03T04:05:06.007Z'",
                    [],
                )?;
                Ok(victim)
            })
            .unwrap();

        let tables: Vec<&'static str> = std::iter::once("items").chain(CASCADE_RESTORED).collect();
        let before: Vec<_> = tables.iter().map(|t| dump_rows(&db, t)).collect();

        // Not vacuous: every restored table holds a row the removal takes.
        for table in CASCADE_RESTORED {
            let held = rows_naming(&db, table, victim.get());
            assert!(held > 0, "setup: the victim has no row in `{table}`");
        }
        assert_every_column_is_set(
            &db,
            victim.get(),
            &defaults_before,
            &evaluated_defaults(&db),
        );

        db.write_txn("t", move |c, m| {
            item::remove(c, m, victim, true).map(|_| ())
        })
        .unwrap();
        db.write_txn("t", undo_last).unwrap();

        for (table, before) in tables.iter().zip(before) {
            assert_eq!(
                dump_rows(&db, table),
                before,
                "undoing an item delete did not restore `{table}` row for row, column for column"
            );
        }
    }

    /// Undoing an edit to an item's body restores the body **and its hash**.
    ///
    /// `item::set_content` is the one column write this round changed whose before-state nothing
    /// read back: logging `{"content": "anything at all"}` passed validation, restored garbage,
    /// and left the whole workspace green. Both columns are asserted because restoring the content
    /// while leaving `content_hash` describing the replacement makes the item its own mismatch —
    /// which is worse than not undoing at all, since `content_hash` is globally unique and is what
    /// ingest dedups on.
    #[test]
    fn undoing_a_content_edit_restores_the_body_and_its_hash() {
        use crate::item;

        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| {
                upsert(
                    c,
                    m,
                    &NewItem {
                        uid: "doc".to_owned(),
                        kind: "document".to_owned(),
                        content: Some("the original body".to_owned()),
                        content_hash: Some("b3:original".to_owned()),
                        mime: None,
                    },
                )
            })
            .unwrap();
        db.write_txn("t", move |c, m| {
            item::set_content(c, m, id, "a replacement body", Some("b3:replacement"))
        })
        .unwrap();

        db.write_txn("t", undo_last).unwrap();
        let meta = db
            .read(move |c| item::get(c, id))
            .unwrap()
            .expect("the item survives");
        assert_eq!(
            (meta.content.as_deref(), meta.content_hash.as_deref()),
            (Some("the original body"), Some("b3:original")),
            "undoing a content edit did not restore the body and the hash it was logged with"
        );
    }

    /// A namespace's `metadata` and a binding's sync stamp both come back — the two writers that
    /// recorded **no** before-state at all.
    ///
    /// Neither is decorative: a file sync writes both on every reconcile, so with either one
    /// uninvertible `jkb undo` after a sync is refused outright, and before the refusal existed it
    /// silently reverted an older transaction instead.
    #[test]
    fn undoing_a_metadata_write_and_a_sync_stamp_restores_what_each_replaced() {
        use crate::{binding, ns};
        use serde_json::json;

        let db = Db::open_in_memory().unwrap();
        let id = db.write_txn("t", |c, m| upsert(c, m, &note("a"))).unwrap();
        let nsid = db.write_txn("t", |c, m| ns::ensure(c, m, "x/y")).unwrap();
        db.write_txn("t", move |c, m| {
            ns::set_metadata(c, m, nsid, &json!({ "layout": "first" }))?;
            binding::set(c, m, id, "file:///tmp/a.md", None, None)?;
            binding::mark_synced(c, m, id, "hash-one")
        })
        .unwrap();
        db.write_txn("t", move |c, m| {
            ns::set_metadata(c, m, nsid, &json!({ "layout": "second" }))?;
            binding::mark_synced(c, m, id, "hash-two")
        })
        .unwrap();

        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            db.read(move |c| ns::get_metadata(c, nsid)).unwrap(),
            Some(json!({ "layout": "first" })),
            "undoing a metadata write did not restore the JSON it replaced"
        );
        assert_eq!(
            db.read(move |c| binding::get(c, id))
                .unwrap()
                .and_then(|b| b.last_synced_hash),
            Some("hash-one".to_owned()),
            "undoing a sync stamp left the binding claiming it had settled on bytes the undo threw \
             away"
        );
    }

    /// Undoing a transaction that **removed** a tag application puts it back, with its props.
    ///
    /// A delete is inverted by re-inserting the row its before-state describes, which is the
    /// mirror image of the column restore — and the reason a file sync, which reconciles tags by
    /// removing the ones the file no longer declares, is undoable at all.
    #[test]
    fn undoing_a_tag_removal_puts_the_application_back() {
        let db = Db::open_in_memory().unwrap();
        let id = db.write_txn("t", |c, m| upsert(c, m, &note("a"))).unwrap();
        db.write_txn("t", move |c, m| {
            crate::tag::apply(c, m, id, "size", "small")
        })
        .unwrap();
        db.write_txn("t", move |c, m| {
            crate::tag::remove(c, m, id, "size", "small")
        })
        .unwrap();

        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            db.read(move |c| crate::tag::applications(c, id)).unwrap(),
            vec![("size".to_owned(), "small".to_owned())],
            "undoing a tag removal did not put the application back"
        );
    }

    /// …and an unlinked edge comes back **with its weight**, which is the knowledge it carried.
    #[test]
    fn undoing_an_unlink_restores_the_edge_and_its_weight() {
        use crate::edge;
        use jkb_types::EdgeType;

        let db = Db::open_in_memory().unwrap();
        let (obs, hyp) = db
            .write_txn("t", |c, m| {
                let obs = upsert(c, m, &note("observation"))?;
                let hyp = upsert(c, m, &note("hypothesis"))?;
                edge::link_weighted(c, m, obs, hyp, EdgeType::Supports, Some(2.5), None)?;
                Ok((obs, hyp))
            })
            .unwrap();
        db.write_txn("t", move |c, m| {
            edge::unlink(c, m, obs, hyp, EdgeType::Supports)
        })
        .unwrap();

        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            db.read(move |c| edge::edges_from(c, obs, EdgeType::Supports))
                .unwrap(),
            vec![hyp],
            "the unlinked edge did not come back"
        );
        let weight = db.read(move |c| edge::evidence_for(c, hyp)).unwrap();
        assert!(
            (weight - 2.5).abs() < 1e-9,
            "the edge came back without the weight it carried, got {weight}"
        );
    }

    /// An unlink stays undoable after a later link, and the edge comes back under its own id.
    ///
    /// `edges.id` was a plain `INTEGER PRIMARY KEY` until V027, so `SQLite` handed the freed id to
    /// the next edge, and the restore — which writes the logged row back, id included — failed
    /// with `UNIQUE constraint failed: edges.id` for as long as the new edge held it. With
    /// `AUTOINCREMENT` the new edge takes a fresh id and the undo has nothing to collide with.
    #[test]
    fn undoing_an_unlink_after_a_later_link_restores_the_edge_under_its_own_id() {
        use crate::edge;
        use jkb_types::EdgeType;

        let edge_id = |db: &Db, src: jkb_types::ItemId, dst: jkb_types::ItemId| {
            db.read(move |c| {
                Ok(
                    c.prepare("SELECT id FROM edges WHERE src_item_id = ?1 AND dst_item_id = ?2")?
                        .query_row([src.get(), dst.get()], |r| r.get::<_, i64>(0))?,
                )
            })
            .unwrap()
        };

        let db = Db::open_in_memory().unwrap();
        let (a, b, c_id, d_id) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                let c_id = upsert(c, m, &note("c"))?;
                let d_id = upsert(c, m, &note("d"))?;
                edge::link(c, m, a, b, EdgeType::References, None)?;
                Ok((a, b, c_id, d_id))
            })
            .unwrap();
        let original = edge_id(&db, a, b);
        let unlinked = db
            .write_txn("t", move |c, m| {
                edge::unlink(c, m, a, b, EdgeType::References)?;
                Ok(m.txn_id)
            })
            .unwrap();
        db.write_txn("t", move |c, m| {
            edge::link(c, m, c_id, d_id, EdgeType::References, None)?;
            Ok(())
        })
        .unwrap();
        let later = edge_id(&db, c_id, d_id);
        assert_ne!(
            later, original,
            "the later edge was handed the unlinked edge's id: edges.id is being reused"
        );

        db.write_txn("t", move |c, m| super::undo(c, m, unlinked))
            .expect("undoing the unlink collided with an edge id SQLite had reissued");

        assert_eq!(
            edge_id(&db, a, b),
            original,
            "the edge did not come back under its own id"
        );
        assert_eq!(
            edge_id(&db, c_id, d_id),
            later,
            "the later edge was disturbed by the restore"
        );
    }

    /// `jkb ns rm` then `jkb ns mk` leaves the removal undoable, and the namespace comes back
    /// under its own id. The `namespaces` half of the reuse V027 closed: before it, the new
    /// namespace took the removed one's id and the undo failed on `namespaces.id`.
    #[test]
    fn undoing_a_namespace_removal_after_a_later_mk_restores_it_under_its_own_id() {
        use crate::ns;

        let db = Db::open_in_memory().unwrap();
        let gone = db
            .write_txn("t", |c, m| ns::ensure(c, m, "x/gone"))
            .unwrap();
        let removed = db
            .write_txn("t", |c, m| {
                ns::remove(c, m, "x/gone")?;
                Ok(m.txn_id)
            })
            .unwrap();
        let other = db
            .write_txn("t", |c, m| ns::ensure(c, m, "x/other"))
            .unwrap();
        assert_ne!(
            other, gone,
            "the later namespace was handed the removed one's id: namespaces.id is being reused"
        );

        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .expect("undoing the removal collided with a namespace id SQLite had reissued");

        assert_eq!(
            db.read(|c| ns::get(c, "x/gone")).unwrap(),
            Some(gone),
            "the namespace did not come back under its own id"
        );
        assert_eq!(
            db.read(|c| ns::get(c, "x/other")).unwrap(),
            Some(other),
            "the later namespace was disturbed by the restore"
        );
    }

    /// Whether `item` is placed under `ns` (any role), and whether it carries `facet = value`.
    fn placed_and_tagged(
        db: &Db,
        item: jkb_types::ItemId,
        ns: jkb_types::NamespaceId,
        facet: &'static str,
        value: &'static str,
    ) -> (bool, bool) {
        db.read(move |c| {
            let placed = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM placements WHERE item_id = ?1 AND namespace_id = ?2)",
                [item.get(), ns.get()],
                |r| r.get(0),
            )?;
            let tagged = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM tag_applications
                                 WHERE item_id = ?1 AND facet = ?2 AND value = ?3)",
                rusqlite::params![item.get(), facet, value],
                |r| r.get(0),
            )?;
            Ok((placed, tagged))
        })
        .unwrap()
    }

    /// An item delete's restored placements and tags keep their row ids, so an older entry keyed
    /// by one still addresses them — not whichever later row `SQLite` handed the freed id to.
    ///
    /// The cascade snapshot used to capture no id for either table, and both were rowid tables
    /// whose freed rowids `SQLite` reissues. Placing A (rowid 1), removing A, then placing B (rowid
    /// 1 again) and undoing the removal put A back under rowid 2; undoing A's creation then ran
    /// its `DELETE … WHERE rowid = 1`, unplaced and untagged B, and reported success.
    #[test]
    fn undoing_an_item_creation_after_its_delete_was_undone_leaves_a_later_items_rows_alone() {
        use crate::{item, ns, placement, tag};
        use jkb_types::PlacementRole;

        let db = Db::open_in_memory().unwrap();
        let home = db
            .write_txn("t", |c, m| ns::ensure(c, m, "x/home"))
            .unwrap();
        let (a, created) = db
            .write_txn("t", move |c, m| {
                let a = upsert(c, m, &note("a"))?;
                placement::place(c, m, a, home, PlacementRole::Primary, 0)?;
                tag::apply(c, m, a, "size", "small")?;
                Ok((a, m.txn_id))
            })
            .unwrap();
        let removed = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();
        let b = db
            .write_txn("t", move |c, m| {
                let b = upsert(c, m, &note("b"))?;
                placement::place(c, m, b, home, PlacementRole::Primary, 0)?;
                tag::apply(c, m, b, "size", "small")?;
                Ok(b)
            })
            .unwrap();

        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .unwrap();
        assert_eq!(
            placed_and_tagged(&db, a, home, "size", "small"),
            (true, true),
            "setup: undoing the removal did not put A's placement and tag back"
        );
        db.write_txn("t", move |c, m| super::undo(c, m, created))
            .unwrap();

        assert_eq!(
            placed_and_tagged(&db, b, home, "size", "small"),
            (true, true),
            "undoing A's creation unplaced or untagged B, whose rows had been handed A's freed ids"
        );
    }

    /// The same reuse through the direct removals: `placement::unplace` and `tag::remove` log the
    /// row they delete, its undo puts it back, and an older insert entry keyed by the row's id
    /// must address the restored row rather than a later one holding the reissued id.
    #[test]
    fn undoing_a_placement_and_tag_after_their_removal_was_undone_leaves_a_later_items_rows_alone()
    {
        use crate::{ns, placement, tag};
        use jkb_types::PlacementRole;

        let db = Db::open_in_memory().unwrap();
        let (a, b, home, mirror) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                let home = ns::ensure(c, m, "x/home")?;
                let mirror = ns::ensure(c, m, "x/mirror")?;
                placement::place(c, m, a, home, PlacementRole::Primary, 0)?;
                placement::place(c, m, b, home, PlacementRole::Primary, 0)?;
                Ok((a, b, home, mirror))
            })
            .unwrap();
        let added = db
            .write_txn("t", move |c, m| {
                placement::place(c, m, a, mirror, PlacementRole::Reference, 0)?;
                tag::apply(c, m, a, "f", "v")?;
                Ok(m.txn_id)
            })
            .unwrap();
        let removed = db
            .write_txn("t", move |c, m| {
                placement::unplace(c, m, a, mirror)?;
                tag::remove(c, m, a, "f", "v")?;
                Ok(m.txn_id)
            })
            .unwrap();
        db.write_txn("t", move |c, m| {
            placement::place(c, m, b, mirror, PlacementRole::Reference, 0)?;
            tag::apply(c, m, b, "f", "v")
        })
        .unwrap();

        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .unwrap();
        db.write_txn("t", move |c, m| super::undo(c, m, added))
            .unwrap();

        assert_eq!(
            placed_and_tagged(&db, b, mirror, "f", "v"),
            (true, true),
            "undoing A's placement and tag removed B's, which had been handed A's freed ids"
        );
        assert_eq!(
            placed_and_tagged(&db, a, mirror, "f", "v"),
            (false, false),
            "undoing A's placement and tag did not remove A's restored rows"
        );
        assert!(
            placed_and_tagged(&db, a, home, "f", "v").0,
            "A's home placement was disturbed"
        );
    }

    /// Undoing a `jkb task start` puts the claim back the way it was, rather than refusing or —
    /// worse — reaching past the claim for somebody's earlier transaction.
    ///
    /// `claim`/`release`/`reclaim` are ops of their own whose before-states are ordinary `items`
    /// columns, so they are inverted by the same arm every other column write is.
    #[test]
    fn undoing_a_claim_hands_the_task_back_unclaimed() {
        use crate::{claim, item};
        use jkb_types::TaskStatus;

        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| upsert(c, m, &note("a-task")))
            .unwrap();
        db.write_txn("t", move |c, m| {
            crate::task::set_status(c, m, id, TaskStatus::Open)
        })
        .unwrap();
        assert!(db
            .write_txn("t", move |c, m| claim::claim(c, m, id, "host:1"))
            .unwrap());

        db.write_txn("t", undo_last).unwrap();
        assert!(
            db.read(claim::claimed).unwrap().is_empty(),
            "undoing a claim left the task claimed"
        );
        assert_eq!(
            db.read(move |c| item::get(c, id))
                .unwrap()
                .and_then(|m| m.status),
            Some("open".to_owned()),
            "undoing a claim left the task in the status the claim set"
        );
    }

    /// A bare undo after a status change restores the status — it does not reach past the status
    /// change and revert the task's creation instead.
    ///
    /// That was the retarget: `undo_last` picked the newest transaction it could invert, a status
    /// change had no inverse then, so `jkb undo` after `jkb task set --status` deleted the task
    /// and reported success. Selection now asks only which transaction is the newest work, and
    /// the status change is inverted by the generic column restore.
    #[test]
    fn undo_last_after_a_status_change_restores_the_status_and_keeps_the_task() {
        use crate::{item, task};
        use jkb_types::TaskStatus;

        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| {
                task::create(
                    c,
                    m,
                    &task::NewTask::from_quick_add(
                        "task:status-undo",
                        task::parse_quick_add("a task")?,
                        crate::task::Under::inbox_of("t"),
                    ),
                )
            })
            .unwrap();
        let set = db
            .write_txn("t", move |c, m| {
                task::set_status(c, m, id, TaskStatus::InProgress)?;
                Ok(m.txn_id)
            })
            .unwrap();

        db.write_txn("t", undo_last)
            .expect("undo after a status change refused instead of restoring the status");

        assert_eq!(
            db.read(move |c| item::get(c, id))
                .unwrap()
                .map(|t| t.status),
            Some(Some("open".to_owned())),
            "undo after a status change did not restore the status, or deleted the task"
        );
        assert!(
            db.read(move |c| super::already_undone(c, set)).unwrap(),
            "the transaction undone was not the status change"
        );
    }

    /// A before-state that could not restore the row fails **at the writer**, not at a later undo.
    ///
    /// Three ways to get it wrong, all silent if they reach the log. `item::set_content` logged
    /// `{"content_len": 12}` — a payload that reads like a before-state and names no column, so
    /// the inverse would have run, restored nothing and reported success. An absent one is the
    /// same thing one step further along. And a *deleted* row logged with only some of its columns
    /// is worse still, because there is no surviving row for the rest to keep their values in.
    ///
    /// This is the property that makes the generic inverses safe to apply without a hand-written
    /// statement per writer.
    #[test]
    fn a_before_state_that_could_not_restore_the_row_is_refused_at_the_writer() {
        use crate::changelog::{self, Entity, Op};

        let db = Db::open_in_memory().unwrap();
        let err = db
            .write_txn("t", |c, m| {
                changelog::append(
                    c,
                    m,
                    Op::Update,
                    Entity::Items,
                    "1",
                    Some(&serde_json::json!({ "content_len": 12 })),
                    None,
                )
            })
            .expect_err("a before-state naming no column was accepted");
        assert!(
            err.to_string().contains("`content_len` is not a column"),
            "the refusal does not name the offending key: {err}"
        );

        // A DELETED row's before-state must be the WHOLE row, not merely column-shaped: an
        // update leaves the row in place so its unnamed columns keep their values, but a delete
        // leaves nothing behind for them to keep. Refused by naming the missing column, because
        // the reinsert is a plain `INSERT`: a missing `NOT NULL` column raises loudly, but a
        // missing *nullable* one restores the row with the column's default silently substituted
        // for the value that was there, and reports success.
        let err = db
            .write_txn("t", |c, m| {
                changelog::append(
                    c,
                    m,
                    Op::Delete,
                    Entity::TagApplications,
                    "1",
                    Some(&serde_json::json!({
                        "id": 1, "item_id": 1, "facet": "size", "value": "small",
                    })),
                    None,
                )
            })
            .expect_err("a deleted row was logged without every column of its table");
        assert!(
            err.to_string().contains("does not name props"),
            "the refusal does not name the column that would not come back: {err}"
        );

        // …and an absent one is refused too: it is the same silent no-op one step further along.
        let err = db
            .write_txn("t", |c, m| {
                changelog::append(c, m, Op::Update, Entity::Items, "1", None, None)
            })
            .expect_err("an update with no before-state at all was accepted");
        assert!(
            err.to_string().contains("non-empty before-state"),
            "the refusal does not say what is missing: {err}"
        );
    }

    /// Re-parenting is an upsert, so undoing it must put the previous container back — not
    /// delete the row and leave the item contained by nothing.
    #[test]
    fn undoing_a_re_parent_restores_the_previous_container() {
        use crate::containment;

        let db = Db::open_in_memory().unwrap();
        let (a, b, kid) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                let kid = upsert(c, m, &note("kid"))?;
                containment::contain(c, m, kid, a, 0)?;
                Ok((a, b, kid))
            })
            .unwrap();
        // A separate transaction that only moves it.
        db.write_txn("t", move |c, m| containment::contain(c, m, kid, b, 3))
            .unwrap();
        assert_eq!(
            db.read(move |c| containment::parent(c, kid)).unwrap(),
            Some(b)
        );

        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            db.read(move |c| containment::parent(c, kid)).unwrap(),
            Some(a),
            "the previous container is restored, not removed"
        );
    }

    /// Undoing an item delete must restore its **containment** rows, not only the
    /// `parent_of` edge. `SUBTASK_CLAUSE` — the anti-join that holds a parent off the ready
    /// frontier — reads `containment`, so restoring the edge alone put the parent back as a
    /// pickable task with a live open child, and a restored document's chunks were
    /// unreachable from `jkb ls <doc>`.
    #[test]
    fn undoing_a_delete_restores_containment_both_ways() {
        use crate::{containment, item};

        let db = Db::open_in_memory().unwrap();
        let (parent, kid, grandkid) = db
            .write_txn("t", |c, m| {
                let parent = upsert(c, m, &note("parent"))?;
                let kid = upsert(c, m, &note("kid"))?;
                let grandkid = upsert(c, m, &note("grandkid"))?;
                containment::contain(c, m, kid, parent, 0)?;
                containment::contain(c, m, grandkid, kid, 0)?;
                Ok((parent, kid, grandkid))
            })
            .unwrap();

        db.write_txn("t", move |c, m| item::remove(c, m, kid, true))
            .unwrap();
        db.write_txn("t", undo_last).unwrap();

        let restored = db
            .read(|c| item::id_for_uid(c, "kid"))
            .unwrap()
            .expect("the item is back");
        assert_eq!(
            db.read(move |c| containment::parent(c, restored)).unwrap(),
            Some(parent),
            "it is contained by its parent again"
        );
        assert_eq!(
            db.read(move |c| containment::children(c, restored))
                .unwrap(),
            vec![grandkid],
            "and it contains its own child again"
        );
    }

    /// An entry whose inverse **exists but cannot run** is a named refusal, not a mid-apply error.
    ///
    /// The scan used to ask only whether an inverse existed. A payload written under the old,
    /// audit-only contract — `item::set_content`'s `{"content_len": 12}` is the real one — has an
    /// inverse, passes an existence check, and then dies inside `restore_columns` with the
    /// writer's own validation message: no transaction id, no statement that nothing moved, and
    /// no way onward, since **nothing in the CLI prints a txn id** and raw `sqlite3` against a jkb
    /// database is hook-blocked. The entry is written straight into the log here because
    /// `changelog::write` now refuses it at the door: what is being pinned is what `undo` does
    /// with the rows already in the table.
    #[test]
    fn an_entry_whose_inverse_cannot_run_is_refused_by_name_with_a_way_onward() {
        use crate::item;

        let db = Db::open_in_memory().unwrap();
        let older = db
            .write_txn("t", |c, m| {
                upsert(c, m, &note("keep-me"))?;
                Ok(m.txn_id)
            })
            .unwrap();
        let bad = db
            .write_txn("t", |c, m| {
                let newer = upsert(c, m, &note("newer"))?;
                // The legacy shape, inserted past the writer's guard — against this transaction's own
                // item. Against `keep-me` it would be a later write to that row, and undoing
                // `keep-me`'s creation would then wait for it rather than be the way out.
                c.execute(
                    "INSERT INTO changelog (txn_id, op, entity_type, entity_id, before, actor)
                     VALUES (?1, 'update', 'items', ?2, '{\"content_len\": 12}', 't')",
                    rusqlite::params![m.txn_id, newer.get().to_string()],
                )?;
                Ok(m.txn_id)
            })
            .unwrap();

        let err = db
            .write_txn("t", undo_last)
            .expect_err("an unrunnable inverse was applied rather than refused")
            .to_string();
        assert!(
            err.contains(&format!("transaction {bad} cannot be undone")),
            "the failure is not the pre-flight refusal — it died part-way through applying: {err}"
        );
        assert!(
            err.contains("`update` on `items`") && err.contains("content_len"),
            "the refusal does not name the entry it cannot run, or why: {err}"
        );
        // Every refusal has to be escapable, and the escape is the only one there is.
        assert!(
            err.contains(&format!("`jkb undo {older}`")),
            "the refusal names no older transaction to revert instead: {err}"
        );
        assert!(
            db.read(|c| item::id_for_uid(c, "newer")).unwrap().is_some()
                && db
                    .read(|c| item::id_for_uid(c, "keep-me"))
                    .unwrap()
                    .is_some(),
            "the refusal reverted something"
        );
        // …and the escape it named actually works.
        db.write_txn("t", move |c, m| super::undo(c, m, older))
            .unwrap();
        assert!(
            db.read(|c| item::id_for_uid(c, "keep-me"))
                .unwrap()
                .is_none(),
            "`jkb undo <older>`, the way out the refusal advertises, did nothing"
        );
    }

    /// Undo history begins at the watermark, and nothing below it is reverted.
    ///
    /// The entries below were written under the **audit** contract, before a before-state was
    /// required to be able to restore anything — so whether any one of them happens to be
    /// invertible is a guess, and guessing per entry is the same mistake that produced them.
    /// `undo_last` does not select below the line; an explicit `jkb undo <txn>` below it says so.
    #[test]
    fn nothing_at_or_below_the_watermark_is_reverted() {
        use crate::item;

        let db = Db::open_in_memory().unwrap();
        // A fresh database excludes nothing: the seed is `MAX(txn_id)` over an empty changelog.
        assert_eq!(db.read(super::watermark).unwrap(), 0);
        // …and with nothing recorded at all, nothing to undo is simply that.
        assert_eq!(db.write_txn("t", undo_last).unwrap(), 0);

        let txn = db
            .write_txn("t", |c, m| {
                upsert(c, m, &note("historic"))?;
                Ok(m.txn_id)
            })
            .unwrap();
        db.write_txn("t", move |c, _| {
            c.execute("UPDATE undo_watermark SET from_txn = ?1", [txn])?;
            Ok(())
        })
        .unwrap();

        // A BARE `jkb undo` DOES NOT REACH BELOW THE LINE — and says which of the two silences
        // this is. Answering 0 here prints "reverted 0 change(s)", which is what an empty
        // database prints, on a database that may hold thousands of transactions.
        let hidden = db
            .write_txn("t", undo_last)
            .expect_err("a bare `jkb undo` reached below the watermark")
            .to_string();
        assert!(
            hidden.contains("nothing to undo")
                && hidden.contains(&format!("undo history begins after transaction {txn}")),
            "a database whose whole history predates the watermark reads as an empty one: {hidden}"
        );
        let err = db
            .write_txn("t", move |c, m| super::undo(c, m, txn))
            .expect_err("an explicit undo below the watermark was performed")
            .to_string();
        assert!(
            err.contains("predates undo history") && err.contains(&format!("transaction {txn}")),
            "the refusal does not say the transaction predates undo history: {err}"
        );
        assert!(
            db.read(|c| item::id_for_uid(c, "historic"))
                .unwrap()
                .is_some(),
            "the pre-watermark transaction was reverted anyway"
        );
    }

    /// An id that names no transaction is refused, so no marker lies in wait for it.
    ///
    /// Every refusal in this module recommends `jkb undo <n>`, so a mistyped id is the expected
    /// user error — and the marker is keyed on the id, not on a row that exists. Written for an id
    /// `SQLite` has not issued yet, it makes `select_work_txn` skip that transaction once the id is
    /// finally used: the bare form reverts somebody's earlier work instead and the explicit form
    /// answers "already undone". Here that is `old`, which nobody asked about, being deleted while
    /// `new` — the change the user actually made last — survives.
    #[test]
    fn an_id_that_names_no_transaction_is_refused_rather_than_marked_undone() {
        use crate::item;

        let db = Db::open_in_memory().unwrap();
        let first = db
            .write_txn("t", |c, m| {
                upsert(c, m, &note("old"))?;
                Ok(m.txn_id)
            })
            .unwrap();
        // `txn_id` is `MAX(txn_id) + 1` over the changelog, so a marker-only transaction consumes
        // `first + 1` and the next real change lands on exactly this id.
        let unissued = first + 2;

        // The attempt's own result is checked LAST, after the harm. Asserting the refusal first
        // would make a build with the guard removed fail on `expect_err` — true, but it is the
        // wrong sentence: what matters is which transaction the next `jkb undo` reverts.
        let attempt = db.write_txn("t", move |c, m| super::undo(c, m, unissued));

        db.write_txn("t", |c, m| upsert(c, m, &note("new")).map(|_| ()))
            .unwrap();
        db.write_txn("t", undo_last).unwrap();

        assert!(
            db.read(|c| item::id_for_uid(c, "new")).unwrap().is_none(),
            "a bare `jkb undo` skipped the user's last change, because a marker had been written \
             for the id it was about to be given"
        );
        assert!(
            db.read(|c| item::id_for_uid(c, "old")).unwrap().is_some(),
            "`jkb undo` reverted an older, unrelated change instead"
        );

        let err = attempt
            .expect_err("an id with no changelog entries was accepted and marked undone")
            .to_string();
        assert!(
            err.contains("recorded no changes") && err.contains(&format!("transaction {unissued}")),
            "the refusal does not say the id names no transaction: {err}"
        );
    }

    /// An inverse the **database** refuses is a named refusal, and stays one on the next attempt.
    ///
    /// The pre-flight passes this entry on every question it can ask: `("update", "tag_defs")` has
    /// an inverse, the entity resolves, the before-state `{"facet":"size"}` names a real column,
    /// the key is a row id. Then `UPDATE tag_defs SET facet = 'size' WHERE rowid = ?` meets a
    /// UNIQUE index, because `tag::define_facet` re-declared `size` in a later transaction and
    /// **logs nothing** — so no amount of reading the log foresees it. As a bare `?` that was a
    /// raw `SQLite` error, and since a hard error writes no `undo` marker the same transaction was
    /// re-selected and failed identically for ever. The same shape exists on `namespaces.path`.
    #[test]
    fn an_inverse_the_database_refuses_is_a_named_refusal_not_a_wedge() {
        use crate::tag;

        let db = Db::open_in_memory().unwrap();
        let (oldest, a) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                tag::apply(c, m, a, "size", "small")?;
                Ok((m.txn_id, a))
            })
            .unwrap();
        // The way out the refusal will name: the next older change, which the rename did not touch.
        // (The tag's own creation is no way out — the rename is a later write to its row, so undoing
        // it waits for the rename; asserted at the end.)
        let unrelated = db
            .write_txn("t", |c, m| {
                upsert(c, m, &note("unrelated"))?;
                Ok(m.txn_id)
            })
            .unwrap();
        let renamed = db
            .write_txn("t", |c, m| {
                tag::rename_facet(c, m, "size", "scale")?;
                Ok(m.txn_id)
            })
            .unwrap();
        // Re-takes the old name. `define_facet` writes no changelog entry, so the log still says
        // `size` is free.
        db.write_txn("t", |c, m| {
            let b = upsert(c, m, &note("b"))?;
            tag::apply(c, m, b, "size", "tiny")
        })
        .unwrap();

        // The newest change reverts normally; `size` survives it, unlogged.
        db.write_txn("t", undo_last).unwrap();

        let first = db
            .write_txn("t", undo_last)
            .expect_err("an inverse the database refuses was applied rather than refused")
            .to_string();
        assert!(
            first.contains(&format!("transaction {renamed} cannot be undone"))
                && first.contains("Nothing was changed."),
            "an apply-time constraint failure is a raw error, not a named refusal: {first}"
        );
        assert!(
            first.contains("`update` on `tag_defs`") && first.contains("UNIQUE"),
            "the refusal does not name the entry that failed, or why: {first}"
        );
        assert!(
            first.contains(&format!("`jkb undo {unrelated}`")),
            "the refusal names no older transaction to revert instead: {first}"
        );
        assert_eq!(
            db.read(move |c| tag::applications(c, a)).unwrap(),
            vec![("scale".to_owned(), "small".to_owned())],
            "the refused undo moved something before it failed"
        );
        // …and it is a refusal every time, not something that degrades on the second run.
        let second = db
            .write_txn("t", undo_last)
            .expect_err("the second attempt did something")
            .to_string();
        assert_eq!(first, second, "the refusal is not stable across attempts");
        // The way out it advertises works.
        db.write_txn("t", move |c, m| super::undo(c, m, unrelated))
            .unwrap();
        assert!(
            db.read(|c| crate::item::id_for_uid(c, "unrelated"))
                .unwrap()
                .is_none(),
            "`jkb undo <older>`, the way out the refusal advertises, did nothing"
        );
        // Undoing the tag's creation would delete the row the rename — still live, however wedged —
        // has written since; it waits for the rename, as it does for any later writer.
        let blocked = db
            .write_txn("t", move |c, m| super::undo(c, m, oldest))
            .expect_err("the tag's creation was undone under a live later rename of it")
            .to_string();
        assert!(
            blocked.contains(&format!("Undo transaction {renamed} first")),
            "{blocked}"
        );
        assert_eq!(
            db.read(move |c| tag::applications(c, a)).unwrap(),
            vec![("scale".to_owned(), "small".to_owned())]
        );
    }

    /// A re-insert whose key a **later** writer has re-taken refuses, and the retry works once the
    /// obstruction is cleared.
    ///
    /// The finding's exact sequence: `jkb ns mk probe/zone` → `jkb ns rm probe/zone` (logging the
    /// whole row) → `jkb ns mk probe/zone` again, re-taking the UNIQUE `namespaces.path` → `jkb undo
    /// <the rm>`. (At the time `ns::ensure` logged nothing, so a bare `jkb undo` reached the rm; it
    /// logs the re-creation now, but the explicit form still meets the same conflict.) The reinsert was
    /// `INSERT OR IGNORE`, so the conflict vanished, the arm answered `Ok(0)`, and the CLI printed
    /// "reverted 0 change(s)" and exited 0. **The marker was then written**, so clearing the
    /// conflicting namespace and re-running the documented recovery met "it has already been
    /// undone" and the original row's `metadata` — its type, a file's sync structure, a repo's
    /// gate — was gone for good.
    ///
    /// Both halves are asserted, and the second is the one that shows recoverability came back:
    /// a refusal that still marked the transaction would pass the first assertion alone.
    #[test]
    fn a_reinsert_whose_key_was_re_taken_refuses_and_the_retry_works_once_it_is_cleared() {
        use crate::ns;
        use serde_json::json;

        let db = Db::open_in_memory().unwrap();
        let zone = db
            .write_txn("t", |c, m| ns::ensure(c, m, "probe/zone"))
            .unwrap();
        // Something worth losing, on the row the delete snapshots.
        db.write_txn("t", move |c, m| {
            ns::set_metadata(c, m, zone, &json!({ "gate": "scripts/check.sh" }))
        })
        .unwrap();
        let removed = db
            .write_txn("t", |c, m| {
                ns::remove(c, m, "probe/zone")?;
                Ok(m.txn_id)
            })
            .unwrap();
        // …and a later writer takes the path back. Nothing about the rm's own entries foresees
        // the conflict.
        db.write_txn("t", |c, m| ns::ensure(c, m, "probe/zone"))
            .unwrap();

        let err = db
            .write_txn("t", move |c, m| super::undo(c, m, removed))
            .expect_err("a swallowed UNIQUE conflict was reported as a successful undo")
            .to_string();
        assert!(
            err.contains(&format!("transaction {removed} cannot be undone"))
                && err.contains("Nothing was changed.")
                && err.contains("UNIQUE"),
            "the swallowed conflict is not a named refusal naming the constraint: {err}"
        );

        // The user clears what is in the way and runs the documented recovery again.
        db.write_txn("t", |c, m| ns::remove(c, m, "probe/zone"))
            .unwrap();
        db.write_txn("t", move |c, m| super::undo(c, m, removed))
            .expect("the retry was refused, so the refused undo had marked the transaction anyway");

        let restored = db
            .read(|c| ns::get(c, "probe/zone"))
            .unwrap()
            .expect("the namespace did not come back");
        assert_eq!(
            restored, zone,
            "the namespace came back under a different id, so nothing that referenced it resolves"
        );
        assert_eq!(
            db.read(move |c| ns::get_metadata(c, zone)).unwrap(),
            Some(json!({ "gate": "scripts/check.sh" })),
            "the row came back without the metadata the delete had snapshotted"
        );
    }

    /// A column restore whose target row is **gone** refuses, and the retry works once the row is
    /// back.
    ///
    /// The other half of the same lie. `UPDATE … SET … WHERE rowid = ?` matching nothing wrote the
    /// before-state nowhere, and `Ok(0)` said it had — so `jkb undo` reported success, marked the
    /// transaction undone, and the edit was unrecoverable even after the deleted item was itself
    /// restored. The order matters and is the ordinary one: you undo the delete first, *then* the
    /// edit before it.
    #[test]
    fn a_column_restore_whose_row_is_gone_refuses_and_the_retry_works_once_it_is_back() {
        use crate::item;

        let db = Db::open_in_memory().unwrap();
        let a = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                item::set_content(c, m, a, "the original body", Some("b3:original"))?;
                Ok(a)
            })
            .unwrap();
        let edited = db
            .write_txn("t", move |c, m| {
                item::set_content(c, m, a, "the edited body", Some("b3:edited"))?;
                Ok(m.txn_id)
            })
            .unwrap();
        let deleted = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();

        // The delete is a later write to the same row, so the pre-flight names it before the
        // restore is ever tried; the cascade variant below reaches the restore's own refusal.
        let err = db
            .write_txn("t", move |c, m| super::undo(c, m, edited))
            .expect_err("an update whose row is gone was reported as a successful undo")
            .to_string();
        assert!(
            err.contains(&format!("transaction {edited} cannot be undone"))
                && err.contains(&format!("Undo transaction {deleted} first")),
            "the vanished row is not a named refusal naming the delete: {err}"
        );

        // Put the row back the ordinary way, then reach the edit behind it.
        db.write_txn("t", move |c, m| super::undo(c, m, deleted))
            .unwrap();
        db.write_txn("t", move |c, m| super::undo(c, m, edited))
            .expect("the retry was refused, so the refused undo had marked the transaction anyway");
        assert_eq!(
            db.read(move |c| item::get_content(c, a)).unwrap(),
            Some("the original body".to_owned()),
            "the edit was not reverted once its row was back"
        );
    }

    /// The same, for a row taken by a **cascade**: the later delete is logged against the item, not
    /// the placement, so the later-writer pre-flight (keyed on the identical row) does not see it,
    /// and the restore's own row count is what refuses — still nothing marked, and the retry works
    /// once the item and its placement are back.
    #[test]
    fn a_column_restore_whose_row_was_cascaded_away_refuses_and_the_retry_works() {
        use crate::{item, ns, placement};
        use jkb_types::PlacementRole;

        let db = Db::open_in_memory().unwrap();
        let (a, zone) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let zone = ns::ensure(c, m, "x/y")?;
                placement::place(c, m, a, zone, PlacementRole::Primary, 0)?;
                Ok((a, zone))
            })
            .unwrap();
        let moved = db
            .write_txn("t", move |c, m| {
                placement::place(c, m, a, zone, PlacementRole::Primary, 5)?;
                Ok(m.txn_id)
            })
            .unwrap();
        let deleted = db
            .write_txn("t", move |c, m| {
                item::remove(c, m, a, true)?;
                Ok(m.txn_id)
            })
            .unwrap();

        let err = db
            .write_txn("t", move |c, m| super::undo(c, m, moved))
            .expect_err("an update whose row was cascaded away was reported as undone")
            .to_string();
        assert!(
            err.contains(&format!("transaction {moved} cannot be undone"))
                && err.contains("restored nothing"),
            "the cascaded-away row is not a named refusal: {err}"
        );

        db.write_txn("t", move |c, m| super::undo(c, m, deleted))
            .unwrap();
        db.write_txn("t", move |c, m| super::undo(c, m, moved))
            .expect("the retry was refused, so the refused undo had marked the transaction anyway");
        let position: i64 = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT position FROM placements WHERE item_id = ?1",
                    [a.get()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            position, 0,
            "the re-placement was not reverted once its row was back"
        );
    }

    /// A partially-applied undo is **rolled back**, and the failing entry is not the first applied.
    ///
    /// `an_inverse_the_database_refuses_is_a_named_refusal_not_a_wedge` above cannot show this:
    /// `tag::rename_facet` logs its `tag_applications` entries *before* its `tag_defs` entry and
    /// the loop applies `ORDER BY id DESC`, so the entry that fails is the **first** one applied —
    /// nothing has been applied to roll back, and its "the refused undo moved something" assertion
    /// would hold with `write_txn`'s rollback disabled. Round 8's funnel is the first mechanism
    /// under which a partially-applied undo exists at all.
    ///
    /// So: one transaction whose highest-id entry (`item::set_content`, applied first) inverts
    /// cleanly and whose next entry (the rename's `tag_defs` row) hits the UNIQUE index. Read
    /// through the failing transaction's own connection, the content is at its **pre**-transaction
    /// value — the first inverse ran — and once `write_txn` has rolled back it is at its
    /// **post**-transaction value again.
    #[test]
    fn a_partly_applied_undo_is_rolled_back_whole() {
        use crate::{item, tag};

        let db = Db::open_in_memory().unwrap();
        let a = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                tag::apply(c, m, a, "size", "small")?;
                item::set_content(c, m, a, "before the change", None)?;
                Ok(a)
            })
            .unwrap();
        // ONE transaction, two invertible entries. The content edit is logged last, so `ORDER BY
        // id DESC` applies its inverse first — cleanly — and the rename's `tag_defs` row second.
        let mixed = db
            .write_txn("t", move |c, m| {
                tag::rename_facet(c, m, "size", "scale")?;
                item::set_content(c, m, a, "after the change", None)?;
                Ok(m.txn_id)
            })
            .unwrap();
        // The unlogged re-declaration that makes the rename's inverse violate the UNIQUE index.
        db.write_txn("t", |c, m| {
            let b = upsert(c, m, &note("b"))?;
            tag::apply(c, m, b, "size", "tiny")
        })
        .unwrap();

        // WHAT THE FAILED UNDO LEFT ON ITS OWN CONNECTION, read inside the same transaction before
        // `write_txn` rolls it back. Without this probe the test cannot tell "an inverse ran and
        // was rolled back" from "no inverse ran at all": if the log order or the loop order ever
        // changed so that the failing entry came first, nothing would be applied, the content
        // would still read "after the change" below, and the rollback would have no test.
        let seen_mid_txn = std::sync::Arc::new(std::sync::Mutex::new(None::<Option<String>>));
        let probe = std::sync::Arc::clone(&seen_mid_txn);
        let err = db
            .write_txn("t", move |c, m| {
                let refused = super::undo(c, m, mixed);
                *probe.lock().unwrap() = Some(item::get_content(c, a)?);
                refused
            })
            .expect_err("the mixed transaction was undone despite an inverse the database refuses")
            .to_string();
        assert!(
            err.contains("Nothing was changed."),
            "the refusal does not claim nothing moved: {err}"
        );
        assert_eq!(
            seen_mid_txn.lock().unwrap().clone(),
            Some(Some("before the change".to_owned())),
            "no inverse had been applied when the failing one ran, so there was nothing to roll \
             back and this test no longer exercises the rollback"
        );
        assert_eq!(
            db.read(move |c| item::get_content(c, a)).unwrap(),
            Some("after the change".to_owned()),
            "the inverse that ran before the failing one was left applied, so `Nothing was \
             changed.` is false and half the transaction is undone"
        );
    }

    /// A bare `jkb undo` straight after `jkb ns mk` takes back the namespace, not the change
    /// before it.
    ///
    /// `ns::ensure` used to log nothing, and `write_txn` numbers transactions from the changelog,
    /// so `jkb ns mk` was invisible to [`undo_last`]: it reverted the user's previous change —
    /// here, deleting the note — reported success, and left the namespace standing.
    #[test]
    fn a_bare_undo_after_making_a_namespace_takes_back_the_namespace() {
        use crate::{item, ns};

        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| upsert(c, m, &note("my-last-change")))
            .unwrap();
        // Exactly what `NsCmd::Mk` runs.
        db.write_txn("cli", |c, m| ns::ensure(c, m, "media/photos"))
            .unwrap();

        let reverted = db.write_txn("cli", undo_last).unwrap();
        assert_eq!(reverted, 2, "both rows `ensure` created are deleted");
        assert!(
            db.read(|c| item::id_for_uid(c, "my-last-change"))
                .unwrap()
                .is_some(),
            "`jkb undo` reached past the namespace and reverted the change before it"
        );
        for path in ["media/photos", "media"] {
            assert!(
                db.read(move |c| ns::get(c, path)).unwrap().is_none(),
                "`{path}` survived the undo of the transaction that made it"
            );
        }
    }

    /// Ensuring a namespace that already exists writes nothing, so it logs nothing — it is not a
    /// change `jkb undo` should find, and logging it would make the undo delete a namespace that
    /// predates the transaction.
    #[test]
    fn ensuring_an_existing_namespace_logs_nothing() {
        use crate::ns;

        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| ns::ensure(c, m, "a/b")).unwrap();
        let count = || {
            db.read(|c| {
                Ok(c.query_row("SELECT count(*) FROM changelog", [], |r| r.get::<_, i64>(0))?)
            })
            .unwrap()
        };
        let logged = count();
        db.write_txn("t", |c, m| ns::ensure(c, m, "a/b")).unwrap();
        assert_eq!(count(), logged, "re-ensuring an existing path was logged");
    }

    /// Re-stamping a reserved root whose type was cleared is a change to an existing row, logged
    /// as one: undoing it puts the cleared type back rather than deleting the root.
    #[test]
    fn re_stamping_a_cleared_reserved_type_is_undone_as_an_update() {
        use crate::ns;

        let db = Db::open_in_memory().unwrap();
        let tasks = db.write_txn("t", |c, m| ns::ensure(c, m, "tasks")).unwrap();
        db.write_txn("t", move |c, m| ns::clear_type(c, m, tasks))
            .unwrap();
        db.write_txn("t", |c, m| ns::ensure(c, m, "tasks")).unwrap();
        assert!(db.read(|c| ns::get_type(c, "tasks")).unwrap().is_some());

        db.write_txn("t", undo_last).unwrap();
        assert_eq!(db.read(|c| ns::get(c, "tasks")).unwrap(), Some(tasks));
        assert_eq!(
            db.read(|c| ns::get_type(c, "tasks")).unwrap(),
            None,
            "the undo did not take back the re-stamp"
        );
    }

    /// Undoing a namespace's creation **keeps** the namespace while later work lives in it, and
    /// still undoes everything else — rather than refusing, or letting `ON DELETE CASCADE` take
    /// that work away with it.
    ///
    /// The everyday shape: the first `task add` into a fresh namespace creates (and logs) it, the
    /// second finds it and logs nothing. An explicit `jkb undo <the first>` worked before
    /// namespaces were logged, and must keep working.
    #[test]
    fn undoing_a_namespace_creation_keeps_it_while_later_work_lives_in_it() {
        use crate::{item, ns, placement};
        use jkb_types::PlacementRole;

        let db = Db::open_in_memory().unwrap();
        let (first, at) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let at = ns::ensure(c, m, "notes/newproj")?;
                placement::place(c, m, a, at, PlacementRole::Primary, 0)?;
                Ok((m.txn_id, at))
            })
            .unwrap();
        let (second, b) = db
            .write_txn("t", |c, m| {
                let b = upsert(c, m, &note("b"))?;
                let at = ns::ensure(c, m, "notes/newproj")?;
                placement::place(c, m, b, at, PlacementRole::Primary, 0)?;
                Ok((m.txn_id, b))
            })
            .unwrap();

        db.write_txn("t", move |c, m| super::undo(c, m, first))
            .expect(
                "undoing the first transaction was refused because later work used its namespace",
            );
        assert!(db.read(|c| item::id_for_uid(c, "a")).unwrap().is_none());
        assert_eq!(
            db.read(|c| ns::get(c, "notes/newproj")).unwrap(),
            Some(at),
            "the namespace the later work lives in was deleted"
        );
        assert_eq!(
            db.read(move |c| placement::items_directly_in(c, at))
                .unwrap(),
            vec![b],
            "the later placement did not survive, or the undone one did"
        );

        // The skipped entry is never revisited. Undoing the later work leaves the namespace (its
        // own entries never logged it), and the first transaction is not undone a second time.
        db.write_txn("t", move |c, m| super::undo(c, m, second))
            .unwrap();
        assert_eq!(db.read(|c| ns::get(c, "notes/newproj")).unwrap(), Some(at));
        let err = db
            .write_txn("t", move |c, m| super::undo(c, m, first))
            .expect_err("the first transaction was undone twice")
            .to_string();
        assert!(err.contains("already"), "{err}");
        assert_eq!(db.read(|c| ns::get(c, "notes/newproj")).unwrap(), Some(at));

        // A child made by later work keeps its parent the same way.
        let made = db
            .write_txn("t", |c, m| {
                ns::ensure(c, m, "x/y")?;
                Ok(m.txn_id)
            })
            .unwrap();
        db.write_txn("t", |c, m| ns::ensure(c, m, "x/y/z")).unwrap();
        db.write_txn("t", move |c, m| super::undo(c, m, made))
            .expect("undoing a namespace's creation was refused because a later child lives in it");
        assert!(db.read(|c| ns::get(c, "x/y/z")).unwrap().is_some());
        assert!(db.read(|c| ns::get(c, "x/y")).unwrap().is_some());
    }

    /// Undoing `jkb ns mv` onto a new parent also removes the parent the move created.
    #[test]
    fn undoing_a_move_removes_the_parent_it_created() {
        use crate::ns;

        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| ns::ensure(c, m, "a/b")).unwrap();
        db.write_txn("t", |c, m| ns::move_subtree(c, m, "a/b", "fresh/parent/b"))
            .unwrap();
        db.write_txn("t", undo_last).unwrap();
        assert!(db.read(|c| ns::get(c, "a/b")).unwrap().is_some());
        for path in ["fresh/parent", "fresh"] {
            assert!(
                db.read(move |c| ns::get(c, path)).unwrap().is_none(),
                "`{path}`, made by the move, survived its undo"
            );
        }
    }

    /// A transaction is undone **once**. Asked again, it refuses.
    ///
    /// `select_work_txn` has never handed back a transaction carrying an `undo` marker, so a bare
    /// `jkb undo` could not reach one; the explicit form did not ask at all, and refusals now
    /// print transaction ids and recommend it. Every table an insert is inverted on except
    /// `items` is a plain rowid table, so `SQLite` reissues the id — and the second run deletes
    /// whatever holds it now.
    #[test]
    fn a_transaction_is_not_undone_twice() {
        use jkb_types::PlacementRole;

        let db = Db::open_in_memory().unwrap();
        let ns = db
            .write_txn("t", |c, m| crate::ns::ensure(c, m, "x/y"))
            .unwrap();
        let mine = db
            .write_txn("t", |c, m| upsert(c, m, &note("mine")))
            .unwrap();
        let placed = db
            .write_txn("t", move |c, m| {
                crate::placement::place(c, m, mine, ns, PlacementRole::Primary, 0)?;
                Ok(m.txn_id)
            })
            .unwrap();
        db.write_txn("t", move |c, m| super::undo(c, m, placed))
            .unwrap();

        // Somebody else's placement takes the row id the undone one gave up.
        let yours = db
            .write_txn("t", |c, m| upsert(c, m, &note("yours")))
            .unwrap();
        db.write_txn("t", move |c, m| {
            crate::placement::place(c, m, yours, ns, PlacementRole::Primary, 0)
        })
        .unwrap();

        let err = db
            .write_txn("t", move |c, m| super::undo(c, m, placed))
            .expect_err("a transaction was undone a second time")
            .to_string();
        assert!(
            err.contains("already been undone") && err.contains(&format!("transaction {placed}")),
            "the second undo does not say the transaction was already undone: {err}"
        );
        let survivors: Vec<i64> = db
            .read(|c| {
                let mut stmt = c.prepare("SELECT item_id FROM placements")?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        assert_eq!(
            survivors,
            vec![yours.get()],
            "undoing the same transaction twice unplaced a row that reused the deleted row id"
        );
    }

    /// `jkb tag rename` is undoable — the definition **and** every application come back.
    ///
    /// It logged one entry against `tag_defs` keyed on the facet *name*: not a row id, and
    /// describing none of the applications it had just rewritten. So `undo` had no inverse for it
    /// and one rename made every later bare `jkb undo` refuse that transaction for good.
    #[test]
    fn undoing_a_facet_rename_puts_the_definition_and_every_application_back() {
        use crate::tag;

        let db = Db::open_in_memory().unwrap();
        let (a, b) = db
            .write_txn("t", |c, m| {
                let a = upsert(c, m, &note("a"))?;
                let b = upsert(c, m, &note("b"))?;
                tag::apply(c, m, a, "size", "small")?;
                tag::apply(c, m, b, "size", "large")?;
                Ok((a, b))
            })
            .unwrap();
        assert_eq!(
            db.write_txn("t", |c, m| tag::rename_facet(c, m, "size", "scale"))
                .unwrap(),
            2
        );

        db.write_txn("t", undo_last).unwrap();
        assert_eq!(
            db.read(move |c| tag::applications(c, a)).unwrap(),
            vec![("size".to_owned(), "small".to_owned())],
            "the renamed application was not put back"
        );
        assert_eq!(
            db.read(move |c| tag::applications(c, b)).unwrap(),
            vec![("size".to_owned(), "large".to_owned())],
            "only some of the renamed applications were put back"
        );
        assert!(
            db.read(tag::facets)
                .unwrap()
                .iter()
                .any(|(f, _)| f == "size"),
            "the facet definition kept the new name"
        );
    }

    /// An item delete's before-state must name **every** column of `items`, exactly as every
    /// other deleter's must.
    ///
    /// Its inverse is a cascade snapshot, so `row_shaped` declines to shape it — which left the
    /// one table carrying a bespoke inverse as the one table nothing validated, and `items`
    /// carried **two** hand-written column lists as a result. The next column added to the schema
    /// would have been dropped by both, on every restore, in silence.
    #[test]
    fn an_item_snapshot_missing_a_column_is_refused_at_the_writer() {
        use crate::changelog::{self, Entity, Op};

        let db = Db::open_in_memory().unwrap();
        let err = db
            .write_txn("t", |c, m| {
                changelog::append(
                    c,
                    m,
                    Op::Delete,
                    Entity::Items,
                    "1",
                    Some(&serde_json::json!({ "item": { "id": 1, "uid": "x", "kind": "note" } })),
                    None,
                )
            })
            .expect_err("an item snapshot missing most of the row was accepted")
            .to_string();
        assert!(
            err.contains("does not name") && err.contains("content_hash"),
            "the refusal does not name the columns that would not come back: {err}"
        );
    }

    /// The bare `jkb undo` — the only form any surface offers — must reverse a mount **edit**.
    /// `undo(txn)` grew that inverse while `undo_last`'s eligibility predicate did not, so the
    /// mount transaction was invisible to it: `MAX(txn_id)` landed on the earlier *create* and
    /// took the generic insert inverse, deleting the mount instead of restoring its config.
    #[test]
    fn undo_last_reverses_a_mount_edit_rather_than_deleting_the_mount() {
        use crate::{mount, ns};
        use jkb_types::{ConflictPolicy, SyncMode};

        let db = Db::open_in_memory().unwrap();
        let ns_id = db
            .write_txn("t", |c, m| ns::ensure(c, m, "repos/x/docs"))
            .unwrap();
        db.write_txn("t", move |c, m| {
            mount::create(
                c,
                m,
                ns_id,
                "file:///tmp/x",
                SyncMode::Bidirectional,
                "tasks",
                Some("**/tasks.md"),
                None,
                ConflictPolicy::Manual,
            )
        })
        .unwrap();
        // A second `mount create` is the update command: it only changes the policy.
        db.write_txn("t", move |c, m| {
            mount::create(
                c,
                m,
                ns_id,
                "file:///tmp/x",
                SyncMode::Bidirectional,
                "tasks",
                Some("**/tasks.md"),
                None,
                ConflictPolicy::DiskWins,
            )
        })
        .unwrap();

        db.write_txn("t", undo_last).unwrap();
        let mount = db
            .read(move |c| mount::get(c, ns_id))
            .unwrap()
            .expect("the mount must survive: the edit is what was undone, not the mount");
        assert_eq!(mount.conflict_policy, ConflictPolicy::Manual.as_str());
        assert_eq!(mount.include_glob.as_deref(), Some("**/tasks.md"));
    }
}

#[cfg(test)]
mod selection_tests {
    use super::{is_work, undo_last};
    use crate::changelog::{self, Entity, Op};
    use crate::item::{self, upsert, NewItem};
    use crate::Db;

    /// A bare `jkb undo` must reach past **exactly** what `is_work` calls bookkeeping, and nothing
    /// else.
    ///
    /// `undo_last`'s SQL spells the two pairs out as bound parameters, so this is what stops that
    /// query and `is_work` drifting into disagreement — and it asserts the *consequence* rather
    /// than the predicate, so it cannot be satisfied by the function under test agreeing with
    /// itself.
    ///
    /// The two members earn their place differently. Several sync transactions write nothing but
    /// the journal — flagging `needs_attention`, re-settling a stale base, populating a legacy row
    /// — and once `sync_state` gained an inverse those became "the last invertible transaction",
    /// so `jkb undo` meaning to take back a `task add` rewound a journal flag, reported "reverted
    /// 1 change(s)" and left the task untouched. An `undo` marker is the record that a transaction
    /// was reverted, and treating it as work would make every `jkb undo` after the first refuse
    /// (nothing inverts an undo), which is a stuck command rather than a wrong one.
    #[test]
    fn a_bookkeeping_only_transaction_is_not_the_last_change() {
        for (op, entity) in [
            (Op::Update, Entity::SyncState),
            (Op::Undo, Entity::Changelog),
        ] {
            let db = Db::open_in_memory().unwrap();
            db.write_txn("t", |c, m| {
                upsert(
                    c,
                    m,
                    &NewItem {
                        uid: "target".to_owned(),
                        kind: "note".to_owned(),
                        content: None,
                        content_hash: None,
                        mime: None,
                    },
                )
            })
            .unwrap();
            db.write_txn("t", move |c, m| {
                changelog::append(c, m, op, entity, "file:///x", None, None)
            })
            .unwrap();

            db.write_txn("t", undo_last).unwrap();
            assert!(
                db.read(|c| item::id_for_uid(c, "target"))
                    .unwrap()
                    .is_none(),
                "a transaction of nothing but {}/{} was taken as the user's last change, so \
                 `jkb undo` rewound bookkeeping and left the real one standing",
                op.as_str(),
                entity.as_str()
            );
            // Asserted *after* the consequence, so a mutation to either half fails on the
            // behaviour rather than on this line: the predicate agreeing with itself is not what
            // the test is for.
            assert!(
                !is_work(op.as_str(), entity.as_str()),
                "{}/{} is treated as the user's work",
                op.as_str(),
                entity.as_str()
            );
        }
    }

    /// Everything else is work — including the kinds this module has no inverse for. That is the
    /// point: they make their transaction selectable, and `undo` then refuses it by name rather
    /// than reaching past it.
    #[test]
    fn real_work_still_selects_a_transaction() {
        for (op, table) in [
            ("insert", "items"),
            ("delete", "items"),
            ("update", "edges"),
            ("update", "mounts"),
            ("update", "containment"),
            ("update", "tag_defs"),
            ("claim", "items"),
        ] {
            assert!(is_work(op, table), "{op}/{table} stopped counting as work");
        }
    }
}

/// `jkb undo <txn>` of an early transaction waits for every later transaction that wrote the same
/// row — see [`later_writer`].
#[cfg(test)]
mod later_writer_tests {
    use super::undo_last;
    use crate::item::{upsert, NewItem};
    use crate::Db;

    fn note(uid: &str) -> NewItem {
        NewItem {
            uid: uid.to_owned(),
            kind: "note".to_owned(),
            content: Some("body".to_owned()),
            content_hash: None,
            mime: None,
        }
    }

    /// A task created in its own transaction, with nothing else in it.
    fn later_writer_task(db: &Db, uid: &'static str) -> jkb_types::ItemId {
        use crate::task;
        db.write_txn("t", move |c, m| {
            task::create(
                c,
                m,
                &task::NewTask::from_quick_add(
                    uid,
                    task::parse_quick_add("a task")?,
                    task::Under::inbox_of("t"),
                ),
            )
        })
        .unwrap()
    }

    /// Run `f` in its own transaction and hand back that transaction's id.
    fn txn<F>(db: &Db, f: F) -> i64
    where
        F: FnOnce(&rusqlite::Connection, &crate::store::WriteMeta) -> crate::Result<()>
            + Send
            + 'static,
    {
        db.write_txn("t", move |c, m| {
            f(c, m)?;
            Ok(m.txn_id)
        })
        .unwrap()
    }

    fn try_undo(db: &Db, txn_id: i64) -> std::result::Result<usize, String> {
        db.write_txn("t", move |c, m| super::undo(c, m, txn_id))
            .map_err(|e| e.to_string())
    }

    fn status_of(db: &Db, id: jkb_types::ItemId) -> Option<String> {
        db.read(move |c| crate::item::get(c, id))
            .unwrap()
            .and_then(|t| t.status)
    }

    /// The transaction a later-writer refusal says to undo first.
    fn named_later(message: &str) -> Option<i64> {
        let rest = &message[message.find("Undo transaction ")? + "Undo transaction ".len()..];
        rest.split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    }

    /// The lost update. Undoing `open -> in_progress` wrote `open` straight over the later `done`,
    /// and an undo cannot itself be undone, so the close was gone for good. Now the earlier change
    /// waits for the later one; undone newest first, both come back.
    #[test]
    fn undoing_an_earlier_status_change_waits_for_a_later_one() {
        use jkb_types::TaskStatus;
        let db = Db::open_in_memory().unwrap();
        let id = later_writer_task(&db, "task:lost-update");
        let t1 = txn(&db, move |c, m| {
            crate::task::set_status(c, m, id, TaskStatus::InProgress)
        });
        let t2 = txn(&db, move |c, m| {
            crate::task::set_status(c, m, id, TaskStatus::Done)
        });

        let refused = try_undo(&db, t1).expect_err("the earlier status change was reverted");
        assert_eq!(
            named_later(&refused),
            Some(t2),
            "the refusal must name the later change to undo first: {refused}"
        );
        assert!(refused.contains("`status`"), "{refused}");
        assert_eq!(status_of(&db, id).as_deref(), Some("done"));
        assert!(!db.read(move |c| super::already_undone(c, t1)).unwrap());

        try_undo(&db, t2).unwrap();
        try_undo(&db, t1).unwrap();
        assert_eq!(status_of(&db, id).as_deref(), Some("open"));
    }

    /// A later change undone by a bare `jkb undo` no longer blocks the one before it.
    #[test]
    fn an_undone_later_change_no_longer_blocks() {
        use jkb_types::TaskStatus;
        let db = Db::open_in_memory().unwrap();
        let id = later_writer_task(&db, "task:undone-later");
        let t1 = txn(&db, move |c, m| {
            crate::task::set_status(c, m, id, TaskStatus::InProgress)
        });
        txn(&db, move |c, m| {
            crate::task::set_status(c, m, id, TaskStatus::Done)
        });
        db.write_txn("t", undo_last).unwrap();
        try_undo(&db, t1).unwrap();
        assert_eq!(status_of(&db, id).as_deref(), Some("open"));
    }

    /// Two column writes to one row on disjoint columns do not overlap: undoing a priority change
    /// leaves a later status change alone, and is not refused for it.
    #[test]
    fn a_later_change_to_other_columns_does_not_block() {
        use jkb_types::TaskStatus;
        let db = Db::open_in_memory().unwrap();
        let id = later_writer_task(&db, "task:disjoint");
        let priority = move |db: &Db| {
            db.read(move |c| crate::item::get(c, id))
                .unwrap()
                .and_then(|t| t.priority)
        };
        let original = priority(&db);
        let t1 = txn(&db, move |c, m| {
            crate::task::set_priority(c, m, id, Some(7))
        });
        txn(&db, move |c, m| {
            crate::task::set_status(c, m, id, TaskStatus::InProgress)
        });

        try_undo(&db, t1).expect("a later write to other columns blocked the undo");
        assert_eq!(priority(&db), original);
        assert_eq!(status_of(&db, id).as_deref(), Some("in_progress"));
    }

    /// The lost history. Undoing an item's creation deleted it with every later edit, and unlike
    /// `jkb item rm` nothing snapshotted it. Now it waits for the edit, and says how to remove the
    /// item reversibly instead.
    #[test]
    fn undoing_an_items_creation_waits_for_later_edits_to_it() {
        let db = Db::open_in_memory().unwrap();
        let (id, t0) = db
            .write_txn("t", |c, m| {
                Ok((upsert(c, m, &note("note:history"))?, m.txn_id))
            })
            .unwrap();
        let t1 = txn(&db, move |c, m| {
            crate::item::set_content(c, m, id, "edited later", None)
        });

        let refused = try_undo(&db, t0).expect_err("the creation was undone over a later edit");
        assert_eq!(named_later(&refused), Some(t1), "{refused}");
        assert!(
            refused.contains("`jkb item rm note:history`"),
            "the refusal must offer the reversible removal: {refused}"
        );
        assert!(db.read(move |c| crate::item::get(c, id)).unwrap().is_some());

        try_undo(&db, t1).unwrap();
        try_undo(&db, t0).unwrap();
        assert!(db.read(move |c| crate::item::get(c, id)).unwrap().is_none());
    }

    /// The wrong row. `ingestions` has no `AUTOINCREMENT`, so once a later transaction deletes a
    /// row and another inserts one, `SQLite` hands the new row the old id — and undoing an update
    /// of the old row wrote its before-state into the new, unrelated one.
    #[test]
    fn a_reissued_rowid_is_not_restored_into() {
        use crate::ingestion::{self, Key};
        let key = |hash: &'static str| Key {
            source_hash: hash,
            pipeline_version: 1,
            strategy: "s",
            embedder_model: "m",
        };
        let rowid = |db: &Db, hash: &'static str| -> i64 {
            db.read(move |c| {
                Ok(c.query_row(
                    "SELECT rowid FROM ingestions WHERE source_hash = ?1",
                    [hash],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
        };
        let db = Db::open_in_memory().unwrap();
        txn(&db, move |c, m| {
            ingestion::record_capture(c, m, key("one"))?;
            ingestion::mark_complete(c, key("one"))
        });
        // T: a re-capture, logged as an update whose before-state is `complete`.
        let t = txn(&db, move |c, m| ingestion::record_capture(c, m, key("one")));
        let r = rowid(&db, "one");
        // L1 deletes the row (a stand-in for any deleter), L2 inserts another that takes its id.
        db.write_txn("t", |c, _| {
            c.execute("DELETE FROM ingestions WHERE source_hash = 'one'", [])?;
            Ok(())
        })
        .unwrap();
        let l2 = txn(&db, move |c, m| ingestion::record_capture(c, m, key("two")));
        assert_eq!(rowid(&db, "two"), r, "setup: the rowid was not reissued");

        let refused = try_undo(&db, t).expect_err("an undo wrote into a reissued row");
        assert_eq!(named_later(&refused), Some(l2), "{refused}");
        assert_eq!(
            db.read(move |c| ingestion::status(c, key("two")))
                .unwrap()
                .as_deref(),
            Some("captured"),
            "the unrelated row was changed"
        );
    }

    /// Resurrection order. Undoing an insert whose row a later transaction removed matched nothing
    /// and marked it undone; undoing the removal afterwards then restored a row whose creation was
    /// recorded as undone. Now the insert waits for the removal.
    #[test]
    fn undoing_an_insert_waits_for_a_later_delete_of_it() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| upsert(c, m, &note("note:tagged")))
            .unwrap();
        let t = txn(&db, move |c, m| {
            crate::tag::apply(c, m, id, "size", "small")
        });
        let l = txn(&db, move |c, m| {
            crate::tag::remove(c, m, id, "size", "small")
        });

        let refused = try_undo(&db, t).expect_err("an insert was undone after its row's removal");
        assert_eq!(named_later(&refused), Some(l), "{refused}");
        assert!(refused.contains("the whole row"), "{refused}");

        try_undo(&db, l).unwrap();
        assert_eq!(
            db.read(move |c| crate::tag::applications(c, id)).unwrap(),
            vec![("size".to_owned(), "small".to_owned())]
        );
        try_undo(&db, t).unwrap();
        assert!(db
            .read(move |c| crate::tag::applications(c, id))
            .unwrap()
            .is_empty());
    }

    /// Apply, remove, re-apply. The re-application is a new row (`tag_applications` is
    /// `AUTOINCREMENT`) with the removed row's UNIQUE key, so the changelog key match sees no later
    /// writer of the removed row, and undoing the removal used to die on a bare UNIQUE error naming
    /// no transaction. It must name the re-application, and peeling that first must work.
    #[test]
    fn undoing_a_tag_removal_names_the_later_reapplication() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| upsert(c, m, &note("note:reapplied")))
            .unwrap();
        let _t1 = txn(&db, move |c, m| {
            crate::tag::apply(c, m, id, "size", "small")
        });
        let t2 = txn(&db, move |c, m| {
            crate::tag::remove(c, m, id, "size", "small")
        });
        let t3 = txn(&db, move |c, m| {
            crate::tag::apply(c, m, id, "size", "small")
        });

        let refused = try_undo(&db, t2).expect_err("the removal was undone over a re-applied tag");
        assert_eq!(named_later(&refused), Some(t3), "{refused}");
        assert!(refused.contains("`item_id`, `facet`, `value`"), "{refused}");

        try_undo(&db, t3).unwrap();
        try_undo(&db, t2).unwrap();
        assert_eq!(
            db.read(move |c| crate::tag::applications(c, id)).unwrap(),
            vec![("size".to_owned(), "small".to_owned())]
        );
    }

    /// The same shape on `placements`: a mirror removed and placed again.
    #[test]
    fn undoing_an_unplace_names_the_later_replacement() {
        use jkb_types::PlacementRole;
        let db = Db::open_in_memory().unwrap();
        let (id, ns) = db
            .write_txn("t", |c, m| {
                Ok((
                    upsert(c, m, &note("note:replaced"))?,
                    crate::ns::ensure(c, m, "refs/mirror")?,
                ))
            })
            .unwrap();
        let _t1 = txn(&db, move |c, m| {
            crate::placement::place(c, m, id, ns, PlacementRole::Reference, 0)
        });
        let t2 = txn(&db, move |c, m| {
            crate::placement::unplace(c, m, id, ns).map(drop)
        });
        let t3 = txn(&db, move |c, m| {
            crate::placement::place(c, m, id, ns, PlacementRole::Reference, 0)
        });

        let refused = try_undo(&db, t2).expect_err("the unplace was undone over a re-placement");
        assert_eq!(named_later(&refused), Some(t3), "{refused}");

        try_undo(&db, t3).unwrap();
        try_undo(&db, t2).unwrap();
        let mirrors: i64 = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM placements WHERE item_id = ?1 AND namespace_id = ?2 \
                     AND role = 'reference'",
                    rusqlite::params![id.get(), ns.get()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(mirrors, 1);
    }

    /// The holder's own writer is EARLIER than the transaction being undone, so naming it would
    /// break "only a later transaction blocks an earlier one" (and peeling would loop). T1 apply,
    /// T2 remove, T3 apply, T4 remove, then undo T2 puts T1's row back; undoing T4 now collides
    /// with that row, whose newest live writer is T1. The refusal names the reversible removal.
    #[test]
    fn a_holder_with_no_later_writer_is_named_with_its_removal() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| upsert(c, m, &note("note:held")))
            .unwrap();
        let apply = move |c: &rusqlite::Connection, m: &crate::store::WriteMeta| {
            crate::tag::apply(c, m, id, "size", "small")
        };
        let remove = move |c: &rusqlite::Connection, m: &crate::store::WriteMeta| {
            crate::tag::remove(c, m, id, "size", "small")
        };
        let t1 = txn(&db, apply);
        let t2 = txn(&db, remove);
        txn(&db, apply);
        let t4 = txn(&db, remove);
        try_undo(&db, t2).unwrap();

        let refused = try_undo(&db, t4).expect_err("the removal was undone over a held key");
        assert_eq!(named_later(&refused), None, "{refused}");
        assert!(
            !refused.contains(&format!("transaction {t1} since")),
            "{refused}"
        );
        assert!(
            refused.contains("remove it first with `jkb task tag rm note:held size=small`"),
            "{refused}"
        );

        // Doing what it says (the core of `jkb task tag rm`) clears the way.
        txn(&db, remove);
        try_undo(&db, t4).unwrap();
        assert_eq!(
            db.read(move |c| crate::tag::applications(c, id)).unwrap(),
            vec![("size".to_owned(), "small".to_owned())]
        );
    }

    /// A collision through a COLUMN restore, which a re-insert-only check would miss. A rename
    /// between the removal and its undo moves the re-applied row off the key, so undoing the
    /// removal succeeds; undoing the rename then writes `facet = 'size'` back onto that row, which
    /// collides with the row the first undo restored.
    #[test]
    fn undoing_a_facet_rename_names_the_holder_of_the_restored_key() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| upsert(c, m, &note("note:renamed")))
            .unwrap();
        txn(&db, move |c, m| {
            crate::tag::apply(c, m, id, "size", "small")
        });
        let t2 = txn(&db, move |c, m| {
            crate::tag::remove(c, m, id, "size", "small")
        });
        txn(&db, move |c, m| {
            crate::tag::apply(c, m, id, "size", "small")
        });
        let t4 = txn(&db, move |c, m| {
            crate::tag::rename_facet(c, m, "size", "sz").map(drop)
        });
        try_undo(&db, t2).unwrap();

        let refused = try_undo(&db, t4).expect_err("the rename was undone over a held key");
        assert_eq!(named_later(&refused), None, "{refused}");
        assert!(
            refused.contains("remove it first with `jkb task tag rm note:renamed size=small`"),
            "{refused}"
        );
    }

    /// A later transaction that is itself an undo is not work, even where it carries an entry on
    /// the same row: its forward writes are the reversal of something, not a change anyone made.
    #[test]
    fn a_later_undo_transaction_does_not_block() {
        use crate::changelog::{self, Entity, Op};
        use jkb_types::TaskStatus;
        let db = Db::open_in_memory().unwrap();
        let unrelated = db
            .write_txn("t", |c, m| {
                upsert(c, m, &note("note:unrelated"))?;
                Ok(m.txn_id)
            })
            .unwrap();
        let id = later_writer_task(&db, "task:undo-later");
        let t1 = txn(&db, move |c, m| {
            crate::task::set_status(c, m, id, TaskStatus::InProgress)
        });
        // A later transaction writing the same column, and carrying an `undo` marker.
        txn(&db, move |c, m| {
            crate::task::set_status(c, m, id, TaskStatus::Done)?;
            changelog::append(
                c,
                m,
                Op::Undo,
                Entity::Changelog,
                &unrelated.to_string(),
                None,
                None,
            )
        });
        try_undo(&db, t1).expect("a transaction carrying an undo marker blocked an undo");
    }

    /// The query the guard runs for every entry is served by the index `V036` adds; without it an
    /// old transaction's undo scans most of the log once per entry.
    #[test]
    fn the_later_writer_query_uses_the_entity_index() {
        let db = Db::open_in_memory().unwrap();
        let plan: Vec<String> = db
            .read(|c| {
                let mut stmt =
                    c.prepare(&format!("EXPLAIN QUERY PLAN {}", super::later_writer_sql()))?;
                let rows = stmt.query_map(rusqlite::params!["items", "1", 0_i64], |r| {
                    r.get::<_, String>(3)
                })?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        assert!(
            plan.iter()
                .any(|d| d.contains("idx_changelog_entity") && d.starts_with("SEARCH l ")),
            "the later-writer query does not search by the entity index: {plan:?}"
        );
    }

    #[derive(Clone, Debug)]
    enum Step {
        Status(usize, u8),
        Priority(usize, i64),
        Tag(usize, bool),
        Content(usize, u8),
    }

    fn arb_step() -> impl proptest::strategy::Strategy<Value = Step> {
        use proptest::prelude::*;
        prop_oneof![
            (0..3usize, 0..3u8).prop_map(|(i, s)| Step::Status(i, s)),
            (0..3usize, 0..4i64).prop_map(|(i, p)| Step::Priority(i, p)),
            (0..3usize, any::<bool>()).prop_map(|(i, on)| Step::Tag(i, on)),
            (0..3usize, 0..3u8).prop_map(|(i, n)| Step::Content(i, n)),
        ]
    }

    /// A history of one transaction per step over three tasks, and the ids of the transactions
    /// that logged anything.
    fn play(steps: &[Step]) -> (Db, Vec<i64>) {
        use jkb_types::TaskStatus;
        let db = Db::open_in_memory().unwrap();
        let ids = [
            later_writer_task(&db, "task:p0"),
            later_writer_task(&db, "task:p1"),
            later_writer_task(&db, "task:p2"),
        ];
        for step in steps.iter().cloned() {
            db.write_txn("t", move |c, m| match step {
                Step::Status(i, s) => crate::task::set_status(
                    c,
                    m,
                    ids[i],
                    [TaskStatus::Open, TaskStatus::InProgress, TaskStatus::Done][usize::from(s)],
                ),
                Step::Priority(i, p) => crate::task::set_priority(c, m, ids[i], Some(p)),
                Step::Tag(i, true) => crate::tag::apply(c, m, ids[i], "size", "small"),
                Step::Tag(i, false) => crate::tag::remove(c, m, ids[i], "size", "small"),
                Step::Content(i, n) => {
                    crate::item::set_content(c, m, ids[i], &format!("body {n}"), None)
                }
            })
            .unwrap();
        }
        let txns = db
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT DISTINCT txn_id FROM changelog WHERE op <> 'undo' ORDER BY txn_id",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        (db, txns)
    }

    /// Undo `t`, first peeling back whatever later transaction each refusal names. Every named
    /// transaction must be later than the one it blocks — which is what makes the peeling end.
    fn peel(db: &Db, t: i64, budget: &mut usize) -> std::result::Result<(), String> {
        loop {
            if db.read(move |c| super::already_undone(c, t)).unwrap() {
                return Ok(());
            }
            match try_undo(db, t) {
                Ok(_) => return Ok(()),
                Err(refused) => {
                    let later = named_later(&refused)
                        .ok_or_else(|| format!("refused for another reason: {refused}"))?;
                    if later <= t {
                        return Err(format!("{t} was blocked by an earlier {later}: {refused}"));
                    }
                    if *budget == 0 {
                        return Err(format!("peeling {t} did not terminate"));
                    }
                    *budget -= 1;
                    peel(db, later, budget)?;
                }
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(32))]

        /// The newest work transaction is never blocked, so a bare `jkb undo` drains any history.
        #[test]
        fn undo_last_is_never_blocked_by_later_writers(
            steps in proptest::collection::vec(arb_step(), 1..12)
        ) {
            let (db, txns) = play(&steps);
            for _ in 0..=txns.len() {
                if db.read(|c| super::select_work_txn(c, i64::MAX)).unwrap().is_none() {
                    break;
                }
                let undone = db.write_txn("t", undo_last);
                proptest::prop_assert!(undone.is_ok(), "bare undo refused: {:?}", undone.err());
            }
            proptest::prop_assert!(db.read(|c| super::select_work_txn(c, i64::MAX)).unwrap().is_none());
        }

        /// Any transaction either undoes, or names a strictly later one, and undoing the named ones
        /// in turn always ends with it undoable: no cycle, no permanent block.
        #[test]
        fn an_explicit_undo_is_reachable_by_peeling_later_writers(
            steps in proptest::collection::vec(arb_step(), 1..12),
            pick in proptest::prelude::any::<proptest::sample::Index>(),
        ) {
            let (db, txns) = play(&steps);
            let t = txns[pick.index(txns.len())];
            let mut budget = txns.len();
            let peeled = peel(&db, t, &mut budget);
            proptest::prop_assert!(peeled.is_ok(), "{}", peeled.unwrap_err());
            proptest::prop_assert!(db.read(move |c| super::already_undone(c, t)).unwrap());
        }
    }
}
