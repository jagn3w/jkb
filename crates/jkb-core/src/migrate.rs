//! Schema migrations.
//!
//! Migrations live as `V<n>__<name>.sql` files under `src/migrations/` and are
//! embedded into the binary at compile time by `refinery`. Refinery applies each
//! pending migration in a transaction and records it (with a checksum) in its
//! `refinery_schema_history` table — so a previously-applied migration that is
//! later edited is detected rather than silently ignored.

use rusqlite::Connection;

use crate::extension::{history_table, Conn, Registry, HISTORY_PREFIX, KERNEL};
use crate::{Error, Result};

// `embed_migrations!` generates a `migrations` module from the SQL files. It is
// machine-generated, so we relax the pedantic lints for just this module.
#[allow(clippy::pedantic)]
mod embedded {
    refinery::embed_migrations!("src/migrations");
}

/// The newest schema version this build's migrations produce.
///
/// Compared with [`applied_version`] — refinery's highest applied migration — by [`refuse_newer`],
/// which every write transaction asks: a newer binary may have migrated the database underneath a
/// long-running process, and writing with this code's queries is how it would put rows a newer schema
/// does not expect.
#[must_use]
pub fn supported_version() -> i64 {
    static SUPPORTED: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        embedded::migrations::runner()
            .get_migrations()
            .iter()
            .map(|m| i64::from(m.version()))
            .max()
            .unwrap_or(0)
    })
}

/// The newest migration applied to this database, from refinery's history table — which each
/// migration writes inside its own transaction, unlike `PRAGMA user_version`, stamped only after all
/// of them (and the foreign-key check) finish. 0 for a database never migrated.
///
/// # Errors
/// [`crate::Error::Sqlite`] if the history cannot be read.
pub fn applied_version(conn: &Connection) -> Result<i64> {
    let has_history: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' \
             AND name = 'refinery_schema_history')",
        )?
        .query_row([], |row| row.get(0))?;
    if !has_history {
        return Ok(0);
    }
    Ok(conn
        .prepare_cached("SELECT COALESCE(MAX(version), 0) FROM refinery_schema_history")?
        .query_row([], |row| row.get(0))?)
}

/// Refuse a misnumbered migration list: two entries with one version, a gap between versions, a
/// first version other than 1, or an unversioned (`U`) migration. `list` holds `(version, file
/// name)` pairs in any order; the message names the files involved and the number to use.
///
/// Parallel branches each pick the next free number on their own base, so two of them can add the
/// same `V<n>`, or one can skip a number another still holds. refinery reports a repeat as
/// `RepeatedVersion` naming only one file, and accepts a gap until a later migration fills it, when
/// every database that applied the higher number refuses to open with `MissingVersion`. This rule
/// refuses both on the tree itself, before any database sees them.
///
/// # Errors
/// The refusal, as the message [`crate::Error::MigrationNumbering`] carries.
pub fn check_numbering(list: &[(i64, String)]) -> std::result::Result<(), String> {
    if let Some((_, name)) = list.iter().find(|(_, name)| !name.starts_with('V')) {
        return Err(format!(
            "{name} is not a versioned migration: jkb numbers every migration V<n>__<name>.sql — \
             rename it to the next free V number"
        ));
    }
    let mut sorted: Vec<&(i64, String)> = list.iter().collect();
    sorted.sort();
    let Some((first, first_name)) = sorted.first() else {
        return Ok(());
    };
    if *first != 1 {
        return Err(format!(
            "migrations start at {first_name}, not V001 — renumber it to V001"
        ));
    }
    for pair in sorted.windows(2) {
        let ((low, low_name), (high, high_name)) = (pair[0], pair[1]);
        if low == high {
            return Err(format!(
                "two migrations are V{low:03}: {low_name} and {high_name} — renumber the one that \
                 landed second to V{:03} or later",
                low + 1
            ));
        }
        if *high != low + 1 {
            return Err(format!(
                "migrations jump from {low_name} to {high_name}: V{missing:03} is missing — \
                 renumber {high_name} to V{missing:03}",
                missing = low + 1
            ));
        }
    }
    Ok(())
}

/// The `(version, file name)` list [`check_numbering`] reads, from a runner's migrations. The name
/// is rebuilt as `V<nnn>__<name>.sql`, the zero-padded form every file under `src/migrations` uses.
fn listing(migrations: &[refinery::Migration]) -> Vec<(i64, String)> {
    migrations
        .iter()
        .map(|m| {
            (
                i64::from(m.version()),
                format!("{}{:03}__{}.sql", m.prefix(), m.version(), m.name()),
            )
        })
        .collect()
}

/// [`check_numbering`]'s verdict on this build's embedded migrations, computed once per process:
/// the list is compiled in, so it cannot change while the process runs.
fn embedded_numbering() -> &'static std::result::Result<(), String> {
    static VERDICT: std::sync::OnceLock<std::result::Result<(), String>> =
        std::sync::OnceLock::new();
    VERDICT
        .get_or_init(|| check_numbering(&listing(embedded::migrations::runner().get_migrations())))
}

/// Refuse a database a newer jkb has migrated. [`crate::Db::write_txn`] asks this inside its
/// IMMEDIATE transaction, so no migration can commit between the question and the write — a
/// long-lived process (the daemon, the sync watcher) must not write this build's row shapes into a
/// schema it does not know.
///
/// Asked of every sequence: the kernel's (`refinery_schema_history`) and each registered
/// extension's (`jkb_migrations_<name>`). A history for an extension this database was not opened
/// with is refused too: its tables are that extension's, and this build would write past it.
///
/// # Errors
/// [`crate::Error::SchemaNewer`] naming the newer sequence, [`crate::Error::Extension`] for an
/// unknown history, or [`crate::Error::Sqlite`] if a history cannot be read.
pub fn refuse_newer(conn: &Conn<'_>) -> Result<()> {
    refuse_newer_in(conn, conn.registry())
}

/// [`refuse_newer`] over a bare connection and the registry it is being opened with.
pub(crate) fn refuse_newer_in(conn: &Connection, registry: &Registry) -> Result<()> {
    let (found, supported) = (applied_version(conn)?, supported_version());
    if found > supported {
        return Err(Error::SchemaNewer {
            found,
            supported,
            sequence: KERNEL.name,
        });
    }
    let histories: Vec<String> = conn
        .prepare_cached(
            "SELECT name FROM sqlite_master WHERE type = 'table' \
             AND substr(name, 1, length(?1)) = ?1 ORDER BY name",
        )?
        .query_map([HISTORY_PREFIX], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for history in histories {
        let name = &history[HISTORY_PREFIX.len()..];
        // AN UNKNOWN HISTORY IS AN UNREGISTERED EXTENSION'S; A NEWER ONE IS A NEWER BINARY'S. A
        // registered extension with no migrations is a sequence this binary supports to version 0,
        // so a history of it is newer, not foreign — `SchemaNewer`, which every surface reads as
        // "a newer jkb migrated this, run that one", rather than an `Extension` refusal claiming the
        // extension is missing when it is not.
        let Some(ext) = registry.extensions().iter().find(|e| e.name == name) else {
            return Err(Error::Extension(format!(
                "the database holds migration history `{history}`, but it was opened without a \
                 registered extension `{name}` — open it with that extension"
            )));
        };
        let found: i64 = conn
            .prepare(&format!(
                "SELECT COALESCE(MAX(version), 0) FROM {}",
                crate::extension::quoted(&history)
            ))?
            .query_row([], |row| row.get(0))?;
        let supported = ext.migrations.as_ref().map_or(0, |m| newest(&(m.runner)()));
        if found > supported {
            return Err(Error::SchemaNewer {
                found,
                supported,
                sequence: ext.name,
            });
        }
    }
    Ok(())
}

/// The newest version in `runner`'s migrations, 0 for none.
fn newest(runner: &refinery::Runner) -> i64 {
    runner
        .get_migrations()
        .iter()
        .map(|m| i64::from(m.version()))
        .max()
        .unwrap_or(0)
}

/// Apply all pending migrations, then stamp `PRAGMA user_version` with the highest
/// applied version as a human-readable marker for `jkb doctor`. Refinery's history
/// table remains the authoritative record.
///
/// Migrations run with `PRAGMA foreign_keys = OFF` so a migration that rebuilds a table
/// (create-new / copy / `DROP` old / rename) is not tripped by the implicit *cascading*
/// delete that FK enforcement performs when `DROP TABLE` empties a table with
/// `ON DELETE CASCADE` children. `PRAGMA foreign_keys` is a no-op inside a transaction and
/// refinery wraps each migration in one, so the toggle must live here, outside any
/// transaction. Enforcement is restored (and a `foreign_key_check` run) afterward — the
/// SQLite-recommended way to run schema migrations.
///
/// Before any of it, the embedded migrations' numbering is checked ([`check_numbering`], once per
/// process), so a tree with a repeated or skipped version fails every open naming both files.
///
/// **Sequences.** The kernel's sequence (the frozen legacy migrations, and any kernel migration
/// after them, in `refinery_schema_history`) runs in full first; then each registered extension's
/// own sequence, in the registry's dependency order, each in its own `jkb_migrations_<name>`
/// history. All of it inside the one `foreign_keys = OFF` window and the one `foreign_key_check`,
/// so a dependent's migration sees every migration of what it depends on.
///
/// # Errors
/// Returns [`crate::Error::MigrationNumbering`] when this build's migrations are misnumbered,
/// [`crate::Error::SchemaNewer`] for a database already past this build's migrations,
/// [`crate::Error::Extension`] for a history of an extension not registered,
/// [`crate::Error::Migration`] if a migration fails to apply,
/// [`crate::Error::ForeignKeyViolation`] if a migration left a dangling foreign-key
/// reference, or [`crate::Error::Sqlite`] if a PRAGMA or the version marker fails.
pub fn run_registered(conn: &mut Connection, registry: &Registry) -> Result<()> {
    let sequences: Vec<refinery::Runner> = extension_runners(registry)?
        .into_iter()
        .map(|(_, runner)| runner)
        .collect();
    run_sequences(
        conn,
        &embedded::migrations::runner(),
        embedded_numbering(),
        &sequences,
        registry,
    )
}

/// Each registered extension's migration runner, by its name, in the order [`run_registered`]
/// runs them after the kernel's: the registry's dependency order, each numbering checked and its
/// history table set to `jkb_migrations_<name>`.
///
/// # Errors
/// [`crate::Error::MigrationNumbering`] when an extension's migrations are misnumbered.
fn extension_runners(registry: &Registry) -> Result<Vec<(&'static str, refinery::Runner)>> {
    let mut sequences = Vec::new();
    for ext in registry.extensions() {
        let Some(migrations) = &ext.migrations else {
            continue;
        };
        let mut runner = (migrations.runner)();
        check_numbering(&listing(runner.get_migrations()))
            .map_err(|msg| Error::MigrationNumbering(format!("extension `{}`: {msg}", ext.name)))?;
        // The name is validated `[a-z][a-z0-9_]*` by the registry, so it is never empty and
        // refinery's empty-name panic is unreachable.
        runner.set_migration_table_name(history_table(ext.name));
        sequences.push((ext.name, runner));
    }
    Ok(sequences)
}

/// One migration as [`run_registered`] applies it: its sequence's owner, its file (`V067__x.sql`
/// for the kernel's, `exec/V001__x.sql` for an extension's), its SQL, and whether it is in the
/// frozen legacy set.
#[cfg(test)]
pub(crate) struct Planned {
    pub owner: &'static str,
    pub file: String,
    pub sql: String,
    pub legacy: bool,
}

/// Every migration `registry`'s open runs, in the order it runs them: the kernel runner's, then
/// each extension's from [`extension_runners`], each sequence by version. The one order the
/// migration-ownership check replays, so the replay and the real open cannot disagree on it.
#[cfg(test)]
pub(crate) fn sequence(registry: &Registry) -> Vec<Planned> {
    let legacy: std::collections::BTreeSet<&str> = crate::extension::tests::LEGACY
        .lines()
        .filter_map(|l| l.split_once("  ").map(|(_, n)| n))
        .collect();
    let sorted = |runner: &refinery::Runner| {
        let mut list: Vec<refinery::Migration> = runner.get_migrations().clone();
        list.sort_by_key(refinery::Migration::version);
        list
    };
    let mut out = Vec::new();
    for m in sorted(&embedded::migrations::runner()) {
        let file = format!("V{:03}__{}.sql", m.version(), m.name());
        out.push(Planned {
            owner: KERNEL.name,
            legacy: legacy.contains(file.as_str()),
            file,
            sql: m.sql().unwrap_or_default().to_owned(),
        });
    }
    let runners = extension_runners(registry).unwrap_or_else(|e| panic!("{e}"));
    for (owner, runner) in runners {
        for m in sorted(&runner) {
            out.push(Planned {
                owner,
                file: format!("{owner}/V{:03}__{}.sql", m.version(), m.name()),
                sql: m.sql().unwrap_or_default().to_owned(),
                legacy: false,
            });
        }
    }
    out
}

/// [`run_registered`] with every in-tree extension, as [`crate::Db::open`] migrates.
///
/// # Errors
/// As [`run_registered`].
#[cfg(test)]
pub fn run(conn: &mut Connection) -> Result<()> {
    run_registered(conn, &*crate::in_tree_registry()?)
}

/// The kernel's embedded runner: the frozen legacy sequence every pre-split binary applied.
#[cfg(test)]
pub(crate) fn kernel_runner() -> refinery::Runner {
    embedded::migrations::runner()
}

/// [`run_registered`] over a given kernel runner and its numbering verdict, with no extension
/// sequence, so a test can feed a synthetic list.
#[cfg(test)]
pub(crate) fn run_with(
    conn: &mut Connection,
    runner: &refinery::Runner,
    numbering: &std::result::Result<(), String>,
) -> Result<()> {
    run_sequences(conn, runner, numbering, &[], &Registry::new(&[])?)
}

/// The kernel runner, then each extension's, inside one foreign-key window.
fn run_sequences(
    conn: &mut Connection,
    runner: &refinery::Runner,
    numbering: &std::result::Result<(), String>,
    extensions: &[refinery::Runner],
    registry: &Registry,
) -> Result<()> {
    numbering.clone().map_err(Error::MigrationNumbering)?;
    refuse_newer_in(conn, registry)?;
    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;

    let migrate_result = runner.run(conn).and_then(|_| {
        extensions
            .iter()
            .try_for_each(|ext| ext.run(conn).map(|_| ()))
    });

    // Verify referential integrity only when the migrations applied cleanly, then restore
    // enforcement regardless of outcome so the connection is never left with FKs off.
    let violations = if migrate_result.is_ok() {
        count_foreign_key_violations(conn)?
    } else {
        0
    };
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;

    migrate_result?;
    if violations > 0 {
        return Err(Error::ForeignKeyViolation(violations));
    }

    let version: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM refinery_schema_history",
        [],
        |row| row.get(0),
    )?;
    // Only stamp when it actually changed. `pragma_update` writes the database header — a
    // WAL write in WAL mode — and `run` executes on *every* `Db::open`, so stamping
    // unconditionally would make every read-only command (e.g. `jkb ls`) a writer. That
    // churns the WAL and trips file-watchers on reads (it made the VS Code explorer's live
    // refresh loop on its own queries). On a fully-migrated database this is now a no-op.
    let current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current != version {
        conn.pragma_update(None, "user_version", version)?;
    }
    Ok(())
}

/// Count rows returned by `PRAGMA foreign_key_check` — one per dangling foreign-key
/// reference in the database (0 = clean).
fn count_foreign_key_violations(conn: &Connection) -> Result<usize> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let mut rows = stmt.query([])?;
    let mut count = 0usize;
    while rows.next()?.is_some() {
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use crate::db::open_in_memory;

    #[test]
    fn status_check_allows_null_and_valid_rejects_invalid() {
        // `open_in_memory` applies every migration, including V006's rebuild + CHECK.
        let conn = open_in_memory().unwrap();

        // A non-task item with NULL status inserts.
        conn.execute(
            "INSERT INTO items (uid, kind, status) VALUES ('n1', 'text', NULL)",
            [],
        )
        .unwrap();

        // Every status the enum has inserts. Walking the generated list rather than naming a
        // case is what makes a new `TaskStatus` variant fail HERE, naming itself, when the
        // migrations' hand-written CHECK set was not widened to match — instead of passing
        // every test and failing at runtime on a bare CHECK violation.
        for status in jkb_types::TaskStatus::ALL {
            let status = status.as_str();
            conn.execute(
                "INSERT INTO items (uid, kind, status) VALUES (?1, 'task', ?2)",
                rusqlite::params![format!("t-{status}"), status],
            )
            .unwrap_or_else(|e| panic!("status {status:?} must pass the items CHECK: {e}"));
        }

        // An out-of-set status is rejected by the DB (the CHECK), not just the Rust layer.
        assert!(
            conn.execute(
                "INSERT INTO items (uid, kind, status) VALUES ('t2', 'task', 'bogus')",
                [],
            )
            .is_err(),
            "invalid status should violate the CHECK constraint"
        );

        // The derived `blocked` state is never stored, so it must be rejected too.
        assert!(
            conn.execute(
                "INSERT INTO items (uid, kind, status) VALUES ('t3', 'task', 'blocked')",
                [],
            )
            .is_err(),
            "derived 'blocked' status must be rejected"
        );
    }
}

#[cfg(test)]
mod high_water_tests {
    use super::embedded;
    use refinery::Target;
    use rusqlite::Connection;

    /// V010 claimed to stop `items.id` reuse and did not; V011 is the fix (design D42.1).
    ///
    /// This has to migrate a database **in two steps** — up to V010, populate it the way a real
    /// store gets populated, then apply V011 — so it cannot use `Db::open`, which runs every
    /// migration at once. `mod migrate` and `mod db` are private, so it also cannot live in
    /// `tests/`; it belongs here, beside the runner it drives.
    ///
    /// Asserts the harm, not a counter: an id that was issued and freed must never be handed to
    /// a later item, because a `vec_items_<dim>` row outlives its item and the new item would
    /// inherit its embedding.
    #[test]
    fn v011_restores_the_high_water_mark_v010_lost() {
        let mut conn = Connection::open_in_memory().unwrap();
        // The harness owns this toggle because `PRAGMA foreign_keys` is a no-op inside the
        // transaction refinery wraps each migration in, and V010 rebuilds a table with
        // `ON DELETE CASCADE` children.
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();

        // 1. Migrate to V009 — BEFORE the AUTOINCREMENT rebuild. This ordering is the whole
        //    fixture: V010 reseeds `sqlite_sequence` from the *surviving* maximum, so the ids
        //    have to already exist and already be deleted when it runs. Populating after V010
        //    instead sets the sequence via the explicit-id inserts themselves and masks the bug
        //    entirely — which is exactly what an earlier version of this test did, leaving the
        //    only regression pin for an id-reuse corruption passing against a no-op migration.
        embedded::migrations::runner()
            .set_target(Target::Version(9))
            .run(&mut conn)
            .unwrap();

        // 2. Five items, then delete the top two — what `jkb ingest` + `jkb undo` leaves behind,
        //    with vector rows for 4 and 5 still in `vec_items_<dim>`.
        for i in 1..=5 {
            conn.execute(
                "INSERT INTO items (id, uid, kind) VALUES (?1, ?2, 'chunk')",
                rusqlite::params![i, format!("u{i}")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO changelog (txn_id, actor, op, entity_type, entity_id)
                 VALUES (1, 't', 'insert', 'items', ?1)",
                [i.to_string()],
            )
            .unwrap();
        }
        conn.execute("DELETE FROM items WHERE id IN (4, 5)", [])
            .unwrap();

        // 3. Now V010 runs on that database and does its damage: it reseeds the counter to the
        //    surviving maximum (3) and leaves a duplicate row behind.
        embedded::migrations::runner()
            .set_target(Target::Version(10))
            .run(&mut conn)
            .unwrap();
        let seq_after_v010: i64 = conn
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'items' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            seq_after_v010, 3,
            "the fixture must actually reproduce V010's damage, or this test pins nothing"
        );

        // 4. Apply V011.
        embedded::migrations::runner().run(&mut conn).unwrap();

        // 5. The HARM first, so a regression reports the thing that matters rather than a
        //    bookkeeping detail: a new item must not land on 4 or 5.
        conn.execute(
            "INSERT INTO items (uid, kind) VALUES ('fresh', 'chunk')",
            [],
        )
        .unwrap();
        let fresh: i64 = conn
            .query_row("SELECT id FROM items WHERE uid = 'fresh'", [], |r| r.get(0))
            .unwrap();
        assert!(
            fresh > 5,
            "id {fresh} was reissued after 4 and 5 were freed — a new item would inherit a \
             deleted item's embedding"
        );

        // Then the hygiene: exactly one sequence row, so V010's duplicate is gone.
        let seq_rows: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_sequence WHERE name = 'items'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            seq_rows, 1,
            "V011 must leave exactly one row, not add a third"
        );
    }

    /// An id V010 reissued reaches head with no vector provenance, which is what repairs it: the
    /// vector it inherited from the deleted item has no `vector_provenance` row, so
    /// `jkb_index::pending_predicate` lists the item pending and the next `jkb index` replaces the
    /// inherited embedding with one of the item's own text (pinned with a real vec0 table in
    /// `jkb-ingest`'s pipeline tests). Plain SQL here: this crate cannot register `sqlite-vec`.
    ///
    /// Migrated in two stages like the test above, so the reuse actually happens: the items exist
    /// and are deleted before V010 runs, and the new item is created between V010 and V011.
    #[test]
    fn a_v010_reused_id_reaches_head_with_no_vector_provenance() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(9))
            .run(&mut conn)
            .unwrap();
        for i in 1..=5 {
            conn.execute(
                "INSERT INTO items (id, uid, kind, content) VALUES (?1, ?2, 'note', ?3)",
                rusqlite::params![i, format!("u{i}"), format!("note {i}")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO changelog (txn_id, actor, op, entity_type, entity_id)
                 VALUES (1, 't', 'insert', 'items', ?1)",
                [i.to_string()],
            )
            .unwrap();
        }
        conn.execute("DELETE FROM items WHERE id IN (4, 5)", [])
            .unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(10))
            .run(&mut conn)
            .unwrap();

        // A V010-only binary creates an item: it lands on a freed id, where the deleted item's
        // vector still is.
        let reused: i64 = conn
            .query_row(
                "INSERT INTO items (uid, kind, content) VALUES ('reused', 'note', 'unrelated text')
                 RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            reused == 4 || reused == 5,
            "the fixture must reproduce V010's reuse (got id {reused}), or this test pins nothing"
        );

        embedded::migrations::runner().run(&mut conn).unwrap();

        let provenance: i64 = conn
            .query_row(
                "SELECT count(*) FROM vector_provenance WHERE item_id = ?1",
                [reused],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            provenance, 0,
            "a reused id must reach head with no provenance, so its inherited vector is pending"
        );
        let (content_rev, chunked_rev): (i64, Option<i64>) = conn
            .query_row(
                "SELECT content_rev, chunked_rev FROM items WHERE id = ?1",
                [reused],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((content_rev, chunked_rev), (0, None));
    }
}

#[cfg(test)]
mod reviews_migration_tests {
    use super::embedded;
    use refinery::Target;
    use rusqlite::Connection;

    /// V023 moves the land gate's review facts out of tags (design D52.7). Migrated in two steps, like
    /// the V011 test beside it, so the tags exist in the shapes a real store holds before V023 runs:
    /// several rounds with one head, a head with no round, a waiver, and an unrelated tag to leave.
    #[test]
    #[allow(clippy::too_many_lines)] // one migration scenario, seeded and read back top to bottom
    fn v023_moves_review_facets_into_reviews_and_leaves_other_tags() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(22))
            .run(&mut conn)
            .unwrap();
        for (id, uid, priority) in [
            (1, "task:a", None),
            (2, "task:b", None),
            (3, "task:c", None),
            (4, "task:backlog", Some(2)),
            (5, "task:f-old", Some(1)),
            (6, "task:f-new", Some(3)),
        ] {
            conn.execute(
                "INSERT INTO items (id, uid, kind, priority) VALUES (?1, ?2, 'task', ?3)",
                rusqlite::params![id, uid, priority],
            )
            .unwrap();
        }
        // Each round's findings: the older round's is a must-fix.
        for (ns_id, path, item) in [
            (101, "codereviews/20260820-1/must-fix", 5),
            (102, "codereviews/20260821-2/nit", 6),
        ] {
            conn.execute(
                "INSERT INTO namespaces (id, path, kind) VALUES (?1, ?2, 'logical')",
                rusqlite::params![ns_id, path],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO placements (item_id, namespace_id, role) VALUES (?1, ?2, 'home')",
                rusqlite::params![item, ns_id],
            )
            .unwrap();
        }
        for (item, facet, value) in [
            (1, "review", "codereviews/20260821-2"),
            (1, "review", "codereviews/20260820-1"),
            (1, "reviewed", "51c459a"),
            (1, "repo", "jkb"),
            (2, "reviewed", "abc"),
            (3, "review-waived", "def"),
            // A backlog finding's trail back to the review that found it: no `reviewed=` beside
            // it, so it records no review — and it stays, as the ordinary tag it always was.
            (4, "review", "codereviews/20260821-2"),
        ] {
            conn.execute(
                "INSERT INTO tag_applications (item_id, facet, value) VALUES (?1, ?2, ?3)",
                rusqlite::params![item, facet, value],
            )
            .unwrap();
        }
        super::run(&mut conn).unwrap();

        let rows: Vec<(i64, String, Option<String>, String)> = conn
            .prepare("SELECT item_id, kind, ns, sha FROM reviews ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let s = |v: &str| v.to_owned();
        assert_eq!(
            rows,
            vec![
                (
                    1,
                    s("recorded"),
                    Some(s("codereviews/20260820-1")),
                    s("51c459a")
                ),
                (
                    1,
                    s("recorded"),
                    Some(s("codereviews/20260821-2")),
                    s("51c459a")
                ),
                (2, s("recorded"), None, s("abc")),
                (3, s("waived"), None, s("def")),
            ],
            "rounds in name (date) order, a bare head kept, the waiver kept"
        );
        let left: Vec<String> = conn
            .prepare("SELECT facet FROM tag_applications ORDER BY facet")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            left,
            vec!["repo".to_owned(), "review".to_owned()],
            "only the migrated review facets go; the backlog trail stays"
        );
        let trail: i64 = conn
            .query_row(
                "SELECT count(*) FROM tag_applications WHERE item_id = 4 AND facet = 'review'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(trail, 1);

        let rounds: Vec<(String, i64)> = conn
            .prepare(
                "SELECT r.ns, coalesce(sum(f.must_fix), 0) FROM review_rounds r
                 LEFT JOIN review_round_findings f ON f.round_id = r.id
                 GROUP BY r.id ORDER BY r.id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rounds,
            vec![
                (s("codereviews/20260820-1"), 1),
                (s("codereviews/20260821-2"), 0)
            ],
            "every migrated round snapshotted, in filing order, with its must-fix count"
        );
    }
}

#[cfg(test)]
mod design_exports_migration_tests {
    use super::embedded;
    use refinery::Target;
    use rusqlite::{params, Connection};

    /// V026 moves a design's `doc_target` and `sources` metadata keys into rows of their own and
    /// strips them from the metadata, leaving other keys and other kinds alone. And undo
    /// history ends at the newest transaction that wrote those keys, so none of them can be undone
    /// into a blob nothing reads, while later work stays undoable.
    #[test]
    #[allow(clippy::too_many_lines)] // one migration scenario, seeded and read back top to bottom
    fn v026_moves_doc_targets_and_sources_out_of_design_metadata() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(25))
            .run(&mut conn)
            .unwrap();
        let h = "a".repeat(64);
        for (id, uid, kind, metadata, ns) in [
            (
                1,
                "design:a",
                "design",
                format!(
                    r#"{{"doc_target":"docs/a.md","sources":[{{"path":"README.md","blake3":"{h}"}}],"keep":1}}"#
                ),
                Some("designs/jkb"),
            ),
            (
                2,
                "design:b",
                "design",
                r#"{"doc_target":"docs/a.md"}"#.to_owned(),
                Some("designs/jkb"),
            ),
            (
                3,
                "design:c",
                "design",
                r#"{"doc_target":"docs/a.md"}"#.to_owned(),
                Some("designs/web/sub"),
            ),
            (
                4,
                "note:x",
                "note",
                r#"{"doc_target":"docs/x.md"}"#.to_owned(),
                None,
            ),
        ] {
            conn.execute(
                "INSERT INTO items (id, uid, kind, metadata) VALUES (?1, ?2, ?3, ?4)",
                params![id, uid, kind, metadata],
            )
            .unwrap();
            if let Some(ns) = ns {
                conn.execute(
                    "INSERT OR IGNORE INTO namespaces (path, kind) VALUES (?1, 'logical')",
                    [ns],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO placements (item_id, namespace_id, role)
                     SELECT ?1, id, 'primary' FROM namespaces WHERE path = ?2",
                    params![id, ns],
                )
                .unwrap();
            }
        }
        // The 872aec5 build logged its target write as a design metadata update (txn 7); txn 9 is
        // later, unrelated work; txn 8 writes another item's metadata with the same key.
        let meta_entry = |before: &str, after: &str| serde_json::json!({ "b": { "metadata": before }, "a": { "metadata": after } });
        let target = meta_entry("{}", r#"{"doc_target":"docs/a.md"}"#);
        let note = meta_entry("{}", r#"{"doc_target":"docs/x.md"}"#);
        for (txn, entity, before, after) in [
            (7, "1", target["b"].to_string(), target["a"].to_string()),
            (8, "4", note["b"].to_string(), note["a"].to_string()),
            (
                9,
                "1",
                r#"{"content":"x"}"#.to_owned(),
                r#"{"content":"y"}"#.to_owned(),
            ),
        ] {
            conn.execute(
                "INSERT INTO changelog (txn_id, op, entity_type, entity_id, before, after)
                 VALUES (?1, 'update', 'items', ?2, ?3, ?4)",
                params![txn, entity, before, after],
            )
            .unwrap();
        }
        super::run(&mut conn).unwrap();

        let targets: Vec<(i64, String)> = conn
            .prepare("SELECT design_id, path FROM design_doc_targets ORDER BY design_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // Every design's target moves; two of one repo on one file is `exports`' refusal to make.
        assert_eq!(
            targets,
            vec![
                (1, "docs/a.md".to_owned()),
                (2, "docs/a.md".to_owned()),
                (3, "docs/a.md".to_owned()),
            ]
        );
        let sources: Vec<(i64, String, String)> = conn
            .prepare("SELECT design_id, path, blake3 FROM design_sources")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(sources, vec![(1, "README.md".to_owned(), h)]);
        let metadata = |id: i64| -> String {
            conn.query_row("SELECT metadata FROM items WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(metadata(1), r#"{"keep":1}"#);
        assert_eq!(metadata(2), "{}");
        assert_eq!(metadata(4), r#"{"doc_target":"docs/x.md"}"#, "not a design");
        let watermark: i64 = conn
            .query_row("SELECT from_txn FROM undo_watermark", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            watermark, 7,
            "history ends at the design's key write, not the note's or later work"
        );
    }

    /// A database that never wrote those keys keeps its watermark.
    #[test]
    fn v026_leaves_the_watermark_of_a_database_without_the_keys() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(25))
            .run(&mut conn)
            .unwrap();
        conn.execute(
            "INSERT INTO changelog (txn_id, op, entity_type, entity_id, before, after)
             VALUES (4, 'update', 'items', '1', '{\"content\":\"x\"}', 'not json')",
            [],
        )
        .unwrap();
        super::run(&mut conn).unwrap();
        let watermark: i64 = conn
            .query_row("SELECT from_txn FROM undo_watermark", [], |r| r.get(0))
            .unwrap();
        assert_eq!(watermark, 0);
    }
}

#[cfg(test)]
mod edges_namespaces_autoincrement_tests {
    use super::embedded;
    use refinery::Target;
    use rusqlite::types::Value;
    use rusqlite::{params, Connection};

    /// Every row of `table`, every column, in id order.
    fn rows(conn: &Connection, table: &str) -> Vec<Vec<Value>> {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let width = stmt.column_count();
        stmt.query_map([], |r| (0..width).map(|i| r.get::<_, Value>(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Every placement, by the columns V027 saw. Not `rows`: the harness below runs every later
    /// migration too, and V029 gives `placements` an `id` column (its old rowid) that V027 did not
    /// see, so `SELECT *` would differ for a reason that is not V027's.
    fn placement_rows(conn: &Connection) -> Vec<Vec<Value>> {
        let mut stmt = conn
            .prepare(
                "SELECT item_id, namespace_id, role, position, metadata FROM placements
                  ORDER BY rowid",
            )
            .unwrap();
        stmt.query_map([], |r| (0..5).map(|i| r.get::<_, Value>(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The indexes on `table`, as `(name, sql)` — `sql` is NULL for a constraint's own index.
    fn indexes(conn: &Connection, table: &str) -> Vec<(String, Option<String>)> {
        conn.prepare(
            "SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name = ?1
              ORDER BY name",
        )
        .unwrap()
        .query_map([table], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// The foreign keys every table declares, as `(table, from, to-table, to, on_delete)`.
    fn foreign_keys(conn: &Connection) -> Vec<(String, String, String, String, String)> {
        conn.prepare(
            "SELECT m.name, f.\"from\", f.\"table\", f.\"to\", f.on_delete
               FROM sqlite_master m, pragma_foreign_key_list(m.name) f
              WHERE m.type = 'table' ORDER BY 1, 2",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// V027 rebuilds `edges` and `namespaces` as AUTOINCREMENT without changing anything a reader
    /// can see — rows, ids, indexes, foreign keys, cascades — and sets each table's high-water
    /// mark above every id the database has ever issued, including ids deleted off the top of the
    /// range that a pending `undo` would write back.
    ///
    /// Migrated in two steps, like the V011 test, so the ids exist and are already deleted when
    /// V027 runs: populating afterwards would let the explicit-id inserts set the sequence
    /// themselves and hide a missing high-water mark.
    #[test]
    #[allow(clippy::too_many_lines)] // one migration scenario, seeded and read back top to bottom
    fn v027_makes_edge_and_namespace_ids_unreusable_and_changes_nothing_else() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(26))
            .run(&mut conn)
            .unwrap();

        for i in 1..=4 {
            conn.execute(
                "INSERT INTO items (id, uid, kind) VALUES (?1, ?2, 'note')",
                params![i, format!("u{i}")],
            )
            .unwrap();
        }
        // Namespaces 20 and 21 (a child), a mount and a placement referencing them, and 23 —
        // the top of the range — removed by `ns rm`, which logged the whole row.
        conn.execute_batch(
            "INSERT INTO namespaces (id, path, parent_id, kind, metadata)
                  VALUES (20, 'a', NULL, 'mount', '{\"k\":1}');
             INSERT INTO namespaces (id, path, parent_id, kind) VALUES (21, 'a/b', 20, 'logical');
             INSERT INTO mounts (namespace_id, backing_uri, sync_mode)
                  VALUES (20, 'file:///tmp/a', 'bidirectional');
             INSERT INTO placements (item_id, namespace_id, role) VALUES (1, 21, 'primary');
             INSERT INTO namespaces (id, path, parent_id, kind) VALUES (23, 'a/gone', 20, 'logical');
             DELETE FROM namespaces WHERE id = 23;
             INSERT INTO changelog (txn_id, op, entity_type, entity_id, before)
                  VALUES (1, 'delete', 'namespaces', '23', '{\"id\":23,\"path\":\"a/gone\"}');",
        )
        .unwrap();
        // Edges 1-3 survive; 5 was unlinked (logged with its row, `entity_id` is `src->dst`);
        // 7 left by cascade with an item, so only its insert remembers it.
        conn.execute_batch(
            "INSERT INTO edges (id, src_item_id, dst_item_id, type) VALUES (1, 1, 2, 'references');
             INSERT INTO edges (id, src_item_id, dst_item_id, type, props, weight)
                  VALUES (2, 2, 3, 'supports', '{\"p\":true}', 0.5);
             INSERT INTO edges (id, src_item_id, dst_item_id, type) VALUES (3, 3, 4, 'depends_on');
             INSERT INTO changelog (txn_id, op, entity_type, entity_id, before)
                  VALUES (2, 'delete', 'edges', '4->1', '{\"id\":5,\"src_item_id\":4}');
             INSERT INTO changelog (txn_id, op, entity_type, entity_id, after)
                  VALUES (3, 'insert', 'edges', '7', '{}');",
        )
        .unwrap();

        let before = (
            rows(&conn, "edges"),
            rows(&conn, "namespaces"),
            rows(&conn, "mounts"),
            placement_rows(&conn),
            indexes(&conn, "edges"),
            indexes(&conn, "namespaces"),
            foreign_keys(&conn),
        );

        // The harness, so its `foreign_key_check` runs over the rebuild.
        super::run(&mut conn).expect("V027 applied, with no dangling foreign key");

        // The harness runs every later migration too, and one that adds a table of its own adds
        // that table's foreign keys (V069's `vector_provenance`); only the keys of tables that were
        // already there are V027's.
        let after = (
            rows(&conn, "edges"),
            rows(&conn, "namespaces"),
            rows(&conn, "mounts"),
            placement_rows(&conn),
            indexes(&conn, "edges"),
            indexes(&conn, "namespaces"),
            foreign_keys(&conn)
                .into_iter()
                .filter(|fk| before.6.iter().any(|b| b.0 == fk.0))
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            after, before,
            "the rebuild changed a row, an id, an index or a foreign key"
        );

        for table in ["edges", "namespaces"] {
            let sql: String = conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(
                sql.contains("AUTOINCREMENT"),
                "{table} is not AUTOINCREMENT: {sql}"
            );
            let seq_rows: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_sequence WHERE name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(seq_rows, 1, "{table} has {seq_rows} sequence rows, not one");
        }

        // The harm: a new row must not land on an id that was issued and freed.
        conn.execute(
            "INSERT INTO namespaces (path, kind) VALUES ('fresh', 'logical')",
            [],
        )
        .unwrap();
        let fresh_ns: i64 = conn
            .query_row("SELECT id FROM namespaces WHERE path = 'fresh'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(
            fresh_ns > 23,
            "namespace id {fresh_ns} was reissued, so undoing `ns rm a/gone` would collide"
        );
        conn.execute(
            "INSERT INTO edges (src_item_id, dst_item_id, type) VALUES (4, 1, 'references')",
            [],
        )
        .unwrap();
        let fresh_edge: i64 = conn
            .query_row("SELECT id FROM edges WHERE src_item_id = 4", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(
            fresh_edge > 7,
            "edge id {fresh_edge} was reissued, so undoing an unlink would collide"
        );

        // The constraints still hold on the rebuilt tables: the harness turned enforcement back
        // on, so the cascades fire and a dangling parent is refused.
        conn.execute("DELETE FROM items WHERE id = 2", []).unwrap();
        let edges_left: Vec<i64> = conn
            .prepare("SELECT id FROM edges ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            edges_left,
            vec![3, fresh_edge],
            "edges did not cascade with item 2"
        );
        conn.execute("DELETE FROM placements WHERE namespace_id = 21", [])
            .unwrap();
        conn.execute("DELETE FROM namespaces WHERE id = 21", [])
            .unwrap();
        conn.execute("DELETE FROM namespaces WHERE id = 20", [])
            .unwrap();
        let mounts_left: i64 = conn
            .query_row("SELECT count(*) FROM mounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            mounts_left, 0,
            "the mount did not cascade with its namespace"
        );
        assert!(
            conn.execute(
                "INSERT INTO namespaces (path, parent_id, kind) VALUES ('orphan', 999, 'logical')",
                [],
            )
            .is_err(),
            "the parent_id foreign key is no longer enforced"
        );
        let unique_kept = conn.execute(
            "INSERT INTO edges (src_item_id, dst_item_id, type) VALUES (3, 4, 'depends_on')",
            [],
        );
        assert!(
            unique_kept.is_err(),
            "the (src, dst, type) uniqueness was lost"
        );
    }

    /// V028 drops `idx_task_transitions_branch`, which nothing read: the table's one read
    /// (`transition::history`) goes by item, through `idx_task_transitions_item`.
    #[test]
    fn v028_drops_the_unread_branch_index_and_history_still_reads_by_item() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::run(&mut conn).unwrap();

        let mut names: Vec<String> = indexes(&conn, "task_transitions")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        names.sort();
        // The history read's index, V058's for each actor's newest event (a read V058 added), and
        // work's V1 for a branch's landings (`staging::ci_state`).
        assert_eq!(
            names,
            vec![
                "idx_task_transitions_agent_at".to_owned(),
                "idx_task_transitions_item".to_owned(),
                "idx_task_transitions_landings".to_owned()
            ],
            "task_transitions should keep only the indexes its reads use"
        );

        let plan: Vec<String> = conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT id, txn_id, at, event, from_status, to_status, agent_id,
                        branch, onto, ref_commit, pr_number, evidence
                   FROM task_transitions WHERE item_id = ?1 ORDER BY id",
            )
            .unwrap()
            .query_map([1], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|d| d.contains("USING INDEX idx_task_transitions_item")),
            "the history read no longer uses its index: {plan:?}"
        );
    }

    /// V029 gives `placements` and `tag_applications` an AUTOINCREMENT `id` equal to each row's old
    /// rowid — so every changelog entry already keyed by one still names the same row — keeps the
    /// natural key unique and the cascades firing, and sets each high-water mark above every rowid
    /// the changelog names for the table, including ones deleted off the top of the range.
    ///
    /// Seeded at V028 so the rowids exist and are already deleted when V029 runs.
    #[test]
    #[allow(clippy::too_many_lines)] // one migration scenario, seeded and read back top to bottom
    fn v029_makes_placement_and_tag_ids_unreusable_and_keeps_their_rowids() {
        let mut conn = Connection::open_in_memory().unwrap();
        // V027 rebuilds tables other rows reference, so the partial run needs the harness's
        // `foreign_keys = OFF` as well; the full run below is the harness itself.
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(28))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO items (id, uid, kind) VALUES (1, 'u1', 'note'), (2, 'u2', 'note');
             INSERT INTO namespaces (id, path, kind) VALUES (30, 'p', 'logical'), (31, 'q', 'logical');
             INSERT INTO placements (rowid, item_id, namespace_id, role, position, metadata)
                  VALUES (4, 1, 30, 'primary', 2, '{\"m\":1}'), (6, 2, 31, 'reference', 0, '{}');
             INSERT INTO tag_applications (rowid, item_id, facet, value, props)
                  VALUES (3, 1, 'size', 'small', '{\"p\":1}');
             -- Placement 9 and tag application 8 were inserted, then deleted off the top: only
             -- the changelog remembers them.
             INSERT INTO changelog (txn_id, op, entity_type, entity_id, after)
                  VALUES (1, 'insert', 'placements', '9', '{}'),
                         (1, 'update', 'tag_applications', '8', '{}');",
        )
        .unwrap();
        let placements = rows(&conn, "placements");
        let tags = rows(&conn, "tag_applications");

        super::run(&mut conn).expect("V029 applied, with no dangling foreign key");

        // Each row's id is its old rowid, followed by the columns it had.
        let with_id = |old: Vec<Vec<Value>>, ids: &[i64]| -> Vec<Vec<Value>> {
            old.into_iter()
                .zip(ids)
                .map(|(row, id)| std::iter::once(Value::Integer(*id)).chain(row).collect())
                .collect()
        };
        assert_eq!(
            rows(&conn, "placements"),
            with_id(placements, &[4, 6]),
            "a placement's id is not its old rowid, or a column changed"
        );
        assert_eq!(
            rows(&conn, "tag_applications"),
            with_id(tags, &[3]),
            "a tag application's id is not its old rowid, or a column changed"
        );

        for (table, issued) in [("placements", 9), ("tag_applications", 8)] {
            let sql: String = conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(
                sql.contains("AUTOINCREMENT"),
                "{table} is not AUTOINCREMENT: {sql}"
            );
            let seq: i64 = conn
                .query_row(
                    "SELECT seq FROM sqlite_sequence WHERE name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(
                seq >= issued,
                "{table}'s high-water mark {seq} is below the id {issued} the changelog names"
            );
        }
        let names = |table: &str| -> Vec<String> {
            indexes(&conn, table).into_iter().map(|(n, _)| n).collect()
        };
        assert!(names("placements").contains(&"idx_placements_ns".to_owned()));
        assert!(names("placements").contains(&"idx_placements_item".to_owned()));
        assert!(names("tag_applications").contains(&"idx_tag_applications_facet".to_owned()));
        assert!(names("tag_applications").contains(&"idx_tag_applications_item".to_owned()));

        // A new row is not handed an id the changelog still names.
        let fresh: i64 = conn
            .query_row(
                "INSERT INTO placements (item_id, namespace_id, role) VALUES (2, 30, 'primary')
                 RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(fresh > 9, "placement id {fresh} was reissued");
        let fresh: i64 = conn
            .query_row(
                "INSERT INTO tag_applications (item_id, facet, value) VALUES (2, 'size', 'big')
                 RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(fresh > 8, "tag application id {fresh} was reissued");

        // The natural keys stay unique, and the upserts that name them still resolve.
        assert!(conn
            .execute(
                "INSERT INTO placements (item_id, namespace_id, role) VALUES (1, 30, 'primary')",
                [],
            )
            .is_err());
        conn.execute(
            "INSERT INTO tag_applications (item_id, facet, value) VALUES (1, 'size', 'small')
             ON CONFLICT(item_id, facet, value) DO UPDATE SET value = value",
            [],
        )
        .unwrap();

        // …and the cascades still fire: enforcement is back on after the harness.
        conn.execute("DELETE FROM items WHERE id = 1", []).unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM placements WHERE item_id = 1)
                      + (SELECT count(*) FROM tag_applications WHERE item_id = 1)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            left, 0,
            "placements or tags did not cascade with their item"
        );
    }

    /// V030 adds each item's content revision and the provenance table, and changes nothing
    /// else a reader sees: every item starts at revision 0, documents that already have chunks
    /// record they were cut at 0 (so they are not re-cut) — or at -1 when their `content_hash` no
    /// longer matches their `b3:` uid, the mark of an edit since capture, so they are re-cut —
    /// nothing else is marked as cut, and no
    /// vector has a provenance row — so every vector written before the upgrade reads as pending
    /// until it is replaced. Then the trigger: a content change bumps the revision, an identical
    /// write does not, the count cannot be lowered, and FTS stays consistent through the bump.
    #[test]
    fn v030_starts_every_item_at_rev_zero_and_records_only_existing_chunk_cuts() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(29))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO items (id, uid, kind, content, content_hash) VALUES
                 (1, 'b3:cut', 'document', 'a chunked document', 'cut'),
                 (2, 'b3:cut:0', 'chunk', 'a chunked document', NULL),
                 (3, 'doc:synced', 'document', 'a synced document', NULL),
                 (4, 'n:note', 'note', 'a note', NULL),
                 (5, 'b3:other', 'document', 'linked to a note, not a chunk', 'other'),
                 -- Ingested, then edited before the upgrade: `set_content` cleared its hash, and
                 -- its chunk still holds the captured text.
                 (6, 'b3:edited', 'document', 'what it says now', NULL),
                 (7, 'b3:edited:0', 'chunk', 'what it said when captured', NULL),
                 -- Ingested, then re-synced with another hash.
                 (8, 'b3:synced', 'document', 'resynced text', 'f00d'),
                 (9, 'b3:synced:0', 'chunk', 'the captured text', NULL);
             INSERT INTO edges (src_item_id, dst_item_id, type) VALUES
                 (2, 1, 'derived_from'), (4, 5, 'derived_from'), (7, 6, 'derived_from'),
                 (9, 8, 'derived_from');",
        )
        .unwrap();

        super::run(&mut conn).expect("V030 applied, with no dangling foreign key");

        let revs: Vec<(i64, i64, Option<i64>)> = conn
            .prepare("SELECT id, content_rev, chunked_rev FROM items ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            revs,
            [
                (1, 0, Some(0)),
                (2, 0, None),
                (3, 0, None),
                (4, 0, None),
                (5, 0, None),
                (6, 0, Some(-1)),
                (7, 0, None),
                (8, 0, Some(-1)),
                (9, 0, None)
            ]
        );
        let sources: i64 = conn
            .query_row("SELECT count(*) FROM vector_provenance", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sources, 0, "a pre-upgrade vector must not read as current");

        let rev = |conn: &Connection| -> i64 {
            conn.query_row("SELECT content_rev FROM items WHERE id = 4", [], |r| {
                r.get(0)
            })
            .unwrap()
        };
        conn.execute(
            "UPDATE items SET content = 'a changed note' WHERE id = 4",
            [],
        )
        .unwrap();
        assert_eq!(rev(&conn), 1);
        conn.execute(
            "UPDATE items SET content = 'a changed note' WHERE id = 4",
            [],
        )
        .unwrap();
        assert_eq!(rev(&conn), 1, "an identical write bumped the revision");
        conn.execute("UPDATE items SET content = NULL WHERE id = 4", [])
            .unwrap();
        assert_eq!(rev(&conn), 2, "text to NULL is a change");
        conn.execute(
            "UPDATE items SET metadata = '{\"k\":1}', priority = 2 WHERE id = 4",
            [],
        )
        .unwrap();
        assert_eq!(
            rev(&conn),
            2,
            "a write of another column bumped the revision"
        );
        let lowered = conn
            .execute("UPDATE items SET content_rev = 0 WHERE id = 4", [])
            .expect_err("the revision was lowered")
            .to_string();
        assert!(lowered.contains("never decreases"), "{lowered}");
        conn.execute_batch("INSERT INTO fts_items(fts_items) VALUES('integrity-check')")
            .expect("FTS is consistent after content edits through the revision trigger");
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM fts_items WHERE fts_items MATCH 'changed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 0, "FTS still indexes the note's old text");
    }

    /// A transition row's id, its tier read back, `gate_tier` and `check_run`.
    type TransitionTier = (i64, Option<String>, Option<String>, Option<i64>);

    /// Work's V2 adds the landing tier `recorded` and the check run beside `task_transitions`' rows:
    /// seeded at work's V1 with landing rows of every earlier tier, every row and index survives, an
    /// old row reads its tier from `gate`, and the new columns take only what a recorded landing
    /// writes (`gate = 'fast'`, `gate_tier = 'recorded'`, a run id on that row alone).
    #[test]
    fn work_v2_adds_the_recorded_tier_beside_a_populated_transition_log() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let registry = crate::in_tree_registry().unwrap();
        for (name, runner) in super::extension_runners(&registry).unwrap() {
            let runner = if name == "work" {
                runner.set_target(Target::Version(1))
            } else {
                runner
            };
            runner.run(&mut conn).unwrap();
        }
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO items (id, uid, kind, content) VALUES (1, 'task:a', 'task', 'a');
             INSERT INTO task_transitions (id, txn_id, item_id, at, event, to_status, onto, gate,
                     post, gate_secs)
                 VALUES (1, 't1', 1, '2026-12-20T00:00:00.000Z', 'start', 'in_progress', NULL,
                         NULL, NULL, NULL),
                        (2, 't2', 1, '2026-12-20T00:01:00.000Z', 'land', 'done', 'fleet/x',
                         'fast', 'ab', 60),
                        (3, 't3', 1, '2026-12-20T00:02:00.000Z', 'observed_landed', 'done',
                         'fleet/x', 'full', 'cd', 600),
                        (4, 't4', 1, '2026-12-20T00:03:00.000Z', 'observed_landed', 'done',
                         'fleet/x', NULL, 'ef', NULL);",
        )
        .unwrap();
        super::run(&mut conn).expect("work's V2 applied");
        let rows: Vec<TransitionTier> = conn
            .prepare(
                "SELECT id, coalesce(gate_tier, gate), gate_tier, check_run FROM task_transitions
                  ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (1, None, None, None),
                (2, Some("fast".into()), None, None),
                (3, Some("full".into()), None, None),
                (4, None, None, None),
            ]
        );
        let mut idx: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'task_transitions' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        idx.sort();
        assert_eq!(
            idx,
            [
                "idx_task_transitions_agent_at",
                "idx_task_transitions_item",
                "idx_task_transitions_landings"
            ]
        );
        let put = |gate: Option<&str>, tier: Option<&str>, run: Option<i64>| {
            conn.execute(
                "INSERT INTO task_transitions (txn_id, item_id, at, event, to_status, onto, gate,
                     gate_tier, check_run)
                 VALUES ('t', 1, '2026-12-21T00:00:00.000Z', 'land', 'done', 'fleet/x', ?1, ?2,
                     ?3)",
                rusqlite::params![gate, tier, run],
            )
        };
        put(Some("fast"), Some("recorded"), Some(5)).expect("a recorded landing");
        put(Some("full"), Some("full"), None).expect("a full landing");
        put(Some("fast"), Some("fast"), None).expect("a fast landing");
        for (gate, tier, run) in [
            (Some("full"), Some("recorded"), Some(5)),
            (None, Some("recorded"), Some(5)),
            (Some("fast"), Some("full"), None),
            (Some("fast"), Some("bogus"), None),
            (Some("fast"), Some("fast"), Some(5)),
            (Some("fast"), None, Some(5)),
            (Some("fast"), Some("recorded"), Some(0)),
        ] {
            assert!(
                put(gate, tier, run).is_err(),
                "{gate:?} {tier:?} {run:?} was admitted"
            );
        }
    }

    /// V069 keys vector provenance by `(item_id, table_name)`. A store whose catalog names exactly
    /// one vec table has every vector in it, so its rows are attributed to that table and nothing
    /// re-embeds; a store whose catalog names two cannot say which table a row described, so its
    /// rows are dropped and it re-embeds once; with no catalog row there is nothing to attribute.
    /// Afterwards an item holds one row per table, and a delete still cascades to all of them.
    #[test]
    fn v069_attributes_provenance_to_the_only_table_or_drops_it() {
        let migrate_with = |catalog: &[(&str, i64, &str)]| -> Vec<(i64, String, i64, i64)> {
            let mut conn = Connection::open_in_memory().unwrap();
            conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
            embedded::migrations::runner()
                .set_target(Target::Version(68))
                .run(&mut conn)
                .unwrap();
            conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
            conn.execute_batch(
                "INSERT INTO items (id, uid, kind, content) VALUES
                     (1, 'n:a', 'note', 'a'), (2, 'n:b', 'note', 'b');
                 INSERT INTO vector_sources (item_id, content_rev, seq) VALUES (1, 0, 1), (2, 3, 2);",
            )
            .unwrap();
            for (model, dim, table) in catalog {
                conn.execute(
                    "INSERT INTO embeddings_meta (model, dim, table_name) VALUES (?1, ?2, ?3)",
                    rusqlite::params![model, dim, table],
                )
                .unwrap();
            }
            super::run(&mut conn).expect("V069 applied, with no dangling foreign key");
            let rows = conn
                .prepare(
                    "SELECT item_id, table_name, content_rev, seq FROM vector_provenance
                      ORDER BY item_id, table_name",
                )
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();

            if rows.is_empty() {
                return rows;
            }
            // One row per table: a second table's row sits beside the first, and a delete of the
            // item cascades to both.
            conn.execute(
                "INSERT INTO vector_provenance (item_id, table_name, content_rev, seq)
                 VALUES (1, 'vec_items_8', 0, 3)",
                [],
            )
            .unwrap();
            let duplicate = conn.execute(
                "INSERT INTO vector_provenance (item_id, table_name, content_rev, seq)
                 VALUES (1, 'vec_items_8', 0, 4)",
                [],
            );
            assert!(duplicate.is_err(), "two rows for one item in one table");
            conn.execute("DELETE FROM items WHERE id = 1", []).unwrap();
            let left: i64 = conn
                .query_row(
                    "SELECT count(*) FROM vector_provenance WHERE item_id = 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(left, 0, "a delete did not cascade to every table's row");
            rows
        };

        assert_eq!(
            migrate_with(&[("m", 16, "vec_items_16")]),
            [
                (1, "vec_items_16".to_owned(), 0, 1),
                (2, "vec_items_16".to_owned(), 3, 2)
            ],
            "the one table's rows are kept"
        );
        assert_eq!(
            migrate_with(&[("m", 16, "vec_items_16"), ("n", 8, "vec_items_8")]),
            [],
            "rows no one table can claim are dropped"
        );
        assert_eq!(
            migrate_with(&[]),
            [],
            "no catalog, no table to attribute to"
        );
    }

    /// V033 tags every review finding filed before `task.review_file` tagged them: what a filing
    /// recorded, and a task placed under a repository's `codereviews/` (a mounted round), and nothing
    /// else — not a task under `tasks/`, nor one under a `codereviews` that is not a repository's.
    #[test]
    fn v033_tags_the_findings_filed_before_filings_were_tagged() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(32))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO items (id, uid, kind, content) VALUES
                 (1, 'task:filed', 'task', 'a filed finding'),
                 (2, 'task:mounted', 'task', 'a mounted round''s finding'),
                 (3, 'task:work', 'task', 'ordinary work'),
                 (4, 'task:elsewhere', 'task', 'under a codereviews that is no repository''s'),
                 (5, 'n:note', 'note', 'a note in a round'),
                 (6, 'task:tagged', 'task', 'already tagged');
             INSERT INTO namespaces (id, path, kind) VALUES
                 (101, 'repos/jkb/codereviews/r1/must-fix', 'logical'),
                 (102, 'repos/jkb/codereviews/r0/tasks.md/concern', 'logical'),
                 (103, 'tasks/repos/jkb/inbox', 'logical'),
                 (104, 'notes/codereviews/x', 'logical'),
                 (105, 'repos/codereviews/x', 'logical');
             INSERT INTO placements (item_id, namespace_id, role) VALUES
                 (1, 101, 'home'), (2, 102, 'home'), (3, 103, 'home'), (4, 104, 'home'),
                 (4, 105, 'ref'), (5, 102, 'home'), (6, 101, 'home');
             INSERT INTO review_filings (ns, item_id, filed_by) VALUES
                 ('repos/jkb/codereviews/r1', 1, 'operator'),
                 ('repos/jkb/codereviews/r1', 6, 'operator'),
                 ('repos/jkb/codereviews/r1', 99, 'operator');
             INSERT INTO tag_applications (item_id, facet, value) VALUES (6, 'finding', 'review');",
        )
        .unwrap();

        super::run(&mut conn).expect("V033 applied");

        let tagged: Vec<i64> = conn
            .prepare(
                "SELECT item_id FROM tag_applications WHERE facet = 'finding' AND value = 'review'
                 ORDER BY item_id",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(tagged, [1, 2, 6]);
        let kind: String = conn
            .query_row(
                "SELECT value_kind FROM tag_defs WHERE facet = 'finding'",
                [],
                |r| r.get(0),
            )
            .expect("the facet is declared");
        assert_eq!(kind, "string");
    }

    /// V034 links every finding of a recorded round to each task that recorded it with a
    /// `found_in` edge: an edge already present is kept once (IGNORE), a deleted finding and a
    /// finding that is its own recording task are skipped, and a filing never recorded links
    /// nothing.
    #[test]
    fn v034_links_recorded_findings_to_the_tasks_that_recorded_them() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(33))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO items (id, uid, kind, content) VALUES
                 (1, 'task:a', 'task', 'reviewed task A'),
                 (2, 'task:b', 'task', 'reviewed task B'),
                 (3, 'task:f1', 'task', 'a must-fix'),
                 (4, 'task:f2', 'task', 'a nit, already linked'),
                 (5, 'task:unrecorded', 'task', 'filed, never recorded'),
                 (6, 'task:c', 'task', 'records a round holding itself');
             INSERT INTO review_rounds (id, ns, actor, recorded_at) VALUES
                 (1, 'repos/jkb/codereviews/r1', 'op', '2026-01-01T00:00:00Z'),
                 (2, 'repos/jkb/codereviews/r2', 'op', '2026-01-02T00:00:00Z');
             INSERT INTO review_round_findings (round_id, item_id, must_fix) VALUES
                 (1, 3, 1), (1, 4, 0), (1, 99, 1), (2, 6, 0);
             INSERT INTO reviews (item_id, kind, ns, sha, actor, txn_id, at) VALUES
                 (1, 'recorded', 'repos/jkb/codereviews/r1', 'aaa', 'op', 1, 'x'),
                 (2, 'recorded', 'repos/jkb/codereviews/r1', 'aaa', 'op', 1, 'x'),
                 (1, 'recorded', 'repos/jkb/codereviews/r1', 'bbb', 'op', 1, 'x'),
                 (6, 'recorded', 'repos/jkb/codereviews/r2', 'ccc', 'op', 1, 'x'),
                 (98, 'recorded', 'repos/jkb/codereviews/r1', 'ddd', 'op', 1, 'x'),
                 (2, 'waived', NULL, 'eee', 'op', 1, 'x');
             INSERT INTO review_filings (ns, item_id, filed_by) VALUES
                 ('repos/jkb/codereviews/r3', 5, 'op');
             INSERT INTO edges (src_item_id, dst_item_id, type) VALUES (4, 1, 'found_in');",
        )
        .unwrap();

        super::run(&mut conn).expect("V034 applied");

        let edges: Vec<(i64, i64)> = conn
            .prepare(
                "SELECT src_item_id, dst_item_id FROM edges WHERE type = 'found_in'
                 ORDER BY src_item_id, dst_item_id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(edges, [(3, 1), (3, 2), (4, 1), (4, 2)]);
    }

    /// V035 counts every request that ended before it as delivered (`backfill`), so an upgrade does
    /// not flood sessions with old results — but one still pending or running is `waiting`, so its
    /// session hears it end. An ended output counts as streamed whole, so its message does not claim
    /// the output reached jkb only in part; a running one's does, because its earlier chunks were never
    /// scanned.
    #[test]
    fn v035_backfills_ended_requests_as_delivered_and_waits_for_the_rest() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(34))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO exec_requests (id, created_at, expires_at, session, role, target, dir,
                 dir_side, argv, reason, timeout_ms, state, ended_at, note, runner, started_at,
                 outcome, exit_status)
             VALUES (1, 10, 20, 's', 'implementer', 'host', '/w', 'host', '[\"a\"]', '', 1000,
                     'finished', 15, NULL, 'app', 12, 'exited', 0),
                    (2, 11, 21, 's', 'implementer', 'host', '/w', 'host', '[\"b\"]', '', 1000,
                     'pending', NULL, NULL, NULL, NULL, NULL, NULL),
                    (3, 11, 21, 's', 'implementer', 'host', '/w', 'host', '[\"c\"]', '', 1000,
                     'running', NULL, NULL, 'app', 12, NULL, NULL);
             INSERT INTO exec_output (request_id, total_bytes, chunks) VALUES (1, 500, 3), (3, 0, 2);",
        )
        .unwrap();

        super::run(&mut conn).expect("V035 applied");

        let rows: Vec<(i64, String, Option<String>, Option<i64>)> = conn
            .prepare(
                "SELECT request_id, state, via, delivered_at FROM exec_delivery ORDER BY request_id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (
                    1,
                    "delivered".to_owned(),
                    Some("backfill".to_owned()),
                    Some(15)
                ),
                (2, "waiting".to_owned(), None, None),
                (3, "waiting".to_owned(), None, None),
            ]
        );
        let outputs: Vec<(i64, String, i64)> = conn
            .prepare(
                "SELECT request_id, warnings, streamed_bytes FROM exec_output ORDER BY request_id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            outputs,
            [(1, "[]".to_owned(), 500), (3, "[]".to_owned(), 0)]
        );
    }

    /// V056 rebuilds `exec_requests` and `exec_delivery` for chains: every request keeps its id,
    /// columns and state, the sequence continues past the highest id ever issued, each delivery row
    /// keeps its id and kind, and the foreign keys still hold.
    #[test]
    #[allow(clippy::too_many_lines)] // one fixture, then each thing the rebuild must keep
    fn v056_keeps_every_request_its_sequence_and_its_delivery() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(55))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO exec_requests (id, created_at, expires_at, session, role, target, dir,
                 dir_side, argv, reason, timeout_ms, state, ended_at, runner, started_at,
                 outcome, exit_status, pin_head, pin_changes)
             VALUES (3, 10, 20, 's', 'implementer', 'host', '/w', 'host', '[\"a\"]', 'r', 1000,
                     'finished', 15, 'app', 12, 'exited', 0, NULL, NULL),
                    (7, 11, 21, 's', 'implementer', 'container', '/w', 'container', '[\"b\"]',
                     '', 2000, 'pending', NULL, NULL, NULL, NULL, NULL,
                     printf('%040d', 1), printf('%064d', 2));
             INSERT INTO exec_requests (id, created_at, expires_at, session, role, target, dir,
                 dir_side, argv, reason, timeout_ms, state, ended_at, expire_reason, note)
             VALUES (9, 12, 22, 's', 'implementer', 'host', '/w', 'host', '[\"c\"]', '', 1000,
                     'expired', 30, 'withdrawn', 'gone');
             UPDATE sqlite_sequence SET seq = 40 WHERE name = 'exec_requests';
             INSERT INTO exec_output (request_id, total_bytes, chunks) VALUES (3, 5, 1);
             INSERT INTO exec_delivery (id, kind, request_id, state, via, delivered_at)
             VALUES (3, 'exec_result', 3, 'delivered', 'hook', 16);
             INSERT INTO exec_delivery (id, kind, request_id, state) VALUES (7, 'exec_result', 7, 'waiting');
             INSERT INTO exec_delivery (id, kind, session, body, created_at, state)
             VALUES (50, 'operator_request', 's', 'take these', 5, 'waiting');",
        )
        .unwrap();
        let before: Vec<String> = conn
            .prepare("SELECT json_object('id', id, 'state', state, 'argv', argv, 'pin_head', pin_head, \
                      'timeout_ms', timeout_ms, 'expire_reason', expire_reason, 'outcome', outcome) \
                      FROM exec_requests ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();

        super::run(&mut conn).expect("V056 applied");

        let after: Vec<String> = conn
            .prepare("SELECT json_object('id', id, 'state', state, 'argv', argv, 'pin_head', pin_head, \
                      'timeout_ms', timeout_ms, 'expire_reason', expire_reason, 'outcome', outcome) \
                      FROM exec_requests ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(before, after);
        let chained: i64 = conn
            .query_row(
                "SELECT count(*) FROM exec_requests WHERE chain_id IS NOT NULL OR pin_mode IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(chained, 0);
        let seq: i64 = conn
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'exec_requests'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            seq, 40,
            "the sequence continues past the highest id ever issued"
        );
        let next: i64 = conn
            .query_row(
                "INSERT INTO exec_requests (created_at, expires_at, session, role, target, dir,
                     dir_side, argv, reason, timeout_ms, state)
                 VALUES (1, 2, 's', 'r', 'host', '/w', 'host', '[\"d\"]', '', 1000, 'pending')
                 RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(next, 41);
        let deliveries: Vec<(i64, String, Option<i64>, Option<i64>)> = conn
            .prepare("SELECT id, kind, request_id, chain_id FROM exec_delivery ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            deliveries,
            [
                (3, "exec_result".to_owned(), Some(3), None),
                (7, "exec_result".to_owned(), Some(7), None),
                (50, "operator_request".to_owned(), None, None),
            ]
        );
        let violations: i64 = conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(violations, 0);
        // The foreign keys point at the rebuilt tables.
        let refs: Vec<String> = conn
            .prepare(
                "SELECT m.name || '>' || f.\"table\" FROM sqlite_master m, \
                 pragma_foreign_key_list(m.name) f \
                 WHERE m.name IN ('exec_output', 'exec_delivery', 'task_assignments') ORDER BY 1",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            refs,
            [
                "exec_delivery>exec_chains",
                "exec_delivery>exec_requests",
                "exec_output>exec_requests",
                "task_assignments>exec_delivery",
                "task_assignments>items",
            ]
        );
    }

    /// V051 ends every subagent whose end a later activity hid (the trailing `PostToolUse` of its
    /// `SubagentHandback` revived it) at that activity; a visible end and a subagent with no end are
    /// untouched. A genuine resume misread so heals itself: its next tool call reopens it.
    #[test]
    fn v051_ends_a_hidden_end_at_its_activity_and_a_later_call_reopens_it() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(45))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO claude_subagent_activity (session, agent_id, agent_type, started_at,
                 last_active)
             VALUES ('s', 'hidden', 'implementer', 10, 50),
                    ('s', 'visible', 'implementer', 10, 20),
                    ('s', 'endless', 'implementer', 10, 30);
             INSERT INTO claude_subagent_ends (session, agent_id, ended_at)
             VALUES ('s', 'hidden', 40), ('s', 'visible', 25);",
        )
        .unwrap();
        let running = |c: &Connection| crate::claude_session::running_subagents(c).unwrap();
        assert_eq!(
            running(&conn),
            ["endless", "hidden"],
            "before: the hidden end runs"
        );

        super::run(&mut conn).expect("V051 applied");

        let ends = crate::claude_session::subagent_ends(&conn, "s").unwrap();
        assert_eq!(ends.len(), 2, "no end is invented: {ends:?}");
        assert_eq!(ends["hidden"], 50, "ended at its activity");
        assert_eq!(ends["visible"], 25, "a visible end is unchanged");
        assert_eq!(
            running(&conn),
            ["endless"],
            "the lost stop is not this migration's"
        );

        // The self-heal: a later tool call reopens the row.
        let meta = crate::WriteMeta::for_test(0, "test");
        crate::claude_session::subagent_active(&conn, &meta, "s", "hidden", None, 60).unwrap();
        assert_eq!(
            running(&conn),
            ["endless", "hidden"],
            "resumed: running again"
        );
    }

    /// V053 names each expiry's reason: a note saying the session ended is `session_ended`, any other
    /// expiry `unanswered`, and a request not expired has none. Its CHECK runs one way only, because
    /// the other way cannot be added over existing rows — measured here on the bundled `SQLite`.
    #[test]
    fn v053_backfills_each_expiry_s_reason() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(52))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO exec_requests (id, created_at, expires_at, session, role, target, dir,
                 dir_side, argv, reason, timeout_ms, state, ended_at, note)
             VALUES (1, 10, 20, 's', 'implementer', 'host', '/w', 'host', '[\"a\"]', '', 1000,
                     'expired', 21, 'expired: nobody answered it in a day'),
                    (2, 10, 20, 's', 'implementer', 'host', '/w', 'host', '[\"b\"]', '', 1000,
                     'expired', 21, 'expired: the requesting session ended'),
                    (3, 10, 20, 's', 'implementer', 'host', '/w', 'host', '[\"c\"]', '', 1000,
                     'pending', NULL, NULL),
                    (4, 10, 20, 's', 'implementer', 'host', '/w', 'host', '[\"d\"]', '', 1000,
                     'declined', 21, 'the session ended its work, ask again');",
        )
        .unwrap();

        // The measurement the migration's header records: a CHECK requiring a reason of every
        // expired row cannot be added while expired rows exist.
        let two_way = conn
            .execute_batch(
                "CREATE TEMP TABLE probe AS SELECT id, state FROM exec_requests;
                 ALTER TABLE probe ADD COLUMN r TEXT CHECK (state <> 'expired' OR r IS NOT NULL);",
            )
            .unwrap_err();
        assert!(two_way.to_string().contains("CHECK"), "{two_way}");
        conn.execute_batch("DROP TABLE IF EXISTS temp.probe;")
            .unwrap();

        super::run(&mut conn).expect("V053 applied");

        let reasons: Vec<(i64, Option<String>)> = conn
            .prepare("SELECT id, expire_reason FROM exec_requests ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            reasons,
            [
                (1, Some("unanswered".to_owned())),
                (2, Some("session_ended".to_owned())),
                (3, None),
                (4, None),
            ]
        );
        let e = conn
            .execute(
                "UPDATE exec_requests SET expire_reason = 'withdrawn' WHERE id = 3",
                [],
            )
            .unwrap_err();
        assert!(e.to_string().contains("CHECK"), "{e}");
    }

    /// V054 gives every subagent row a `last_seen`, backfilled with its `last_active`, the newest
    /// activity the row held.
    #[test]
    fn v054_backfills_last_seen_with_the_activity() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(53))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "INSERT INTO claude_subagent_activity (session, agent_id, agent_type, started_at,
                 last_active)
             VALUES ('s', 'a', 'implementer', 10, 50), ('s', 'b', NULL, 20, 20);",
        )
        .unwrap();

        super::run(&mut conn).expect("V054 applied");

        let act = crate::claude_session::subagent_activity(&conn, "s").unwrap();
        assert_eq!((act["a"].last_active, act["a"].last_seen), (50, 50));
        assert_eq!((act["b"].last_active, act["b"].last_seen), (20, 20));
    }

    /// V061 rebuilds `role_grants`, `agent_role_map` and `workflow_agents` to widen their role
    /// CHECKs, and keeps every row, every column, every id and the grant sequence's high-water mark:
    /// a grant id issued and gone off the top of the range is never issued again. Seeded before
    /// V061 runs, as the V027 test is, so the copy cannot set the sequence itself.
    #[test]
    fn v061_widens_the_role_checks_and_keeps_every_grant_row_and_its_sequence() {
        let mut conn = Connection::open_in_memory().unwrap();
        // As the harness does: the earlier rebuilds (V027, V029) run with enforcement off.
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(60))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        // Grants 1 and 2 (2 minted by 1, revoked, scoped, the container's), and 7, issued and gone.
        conn.execute_batch(
            "INSERT INTO role_grants (id, token_hash, role, agent, item_id, parent_id, granted_at,
                                      txn_id, revoked_at, container)
                  VALUES (1, 'h1', 'coordinator', 'c', NULL, NULL, 't1', 3, NULL, 1);
             INSERT INTO role_grants (id, token_hash, role, agent, item_id, parent_id, granted_at,
                                      txn_id, revoked_at, container)
                  VALUES (2, 'h2', 'implementer', 'i', 9, 1, 't2', 4, 't3', 0);
             INSERT INTO role_grants (id, token_hash, role, agent, granted_at)
                  VALUES (7, 'h7', 'reviewer', 'r', 't4');
             DELETE FROM role_grants WHERE id = 7;
             INSERT INTO agent_role_map (agent_type, role) VALUES ('jkb-reviewer', 'reviewer');
             INSERT INTO workflow_agents (name, version, workflow, role, fragment, describe,
                                          template, permissions, hands_off_to, based_on, defined_at)
                  VALUES ('mine', 2, 'task-swarm', 'designer', 0, 'd', 'tpl', '{}', '[]',
                          'swarm-designer@5', 't5');",
        )
        .unwrap();
        let before = (
            rows(&conn, "role_grants"),
            rows(&conn, "agent_role_map"),
            rows(&conn, "workflow_agents"),
            indexes(&conn, "role_grants"),
        );

        super::run(&mut conn).expect("V061 applied, with no dangling foreign key");

        let after = (
            rows(&conn, "role_grants"),
            rows(&conn, "agent_role_map"),
            rows(&conn, "workflow_agents"),
            indexes(&conn, "role_grants"),
        );
        assert_eq!(
            after, before,
            "the rebuild changed a row, a column, an id or an index"
        );
        // The new roles fit every table the rebuild widened.
        conn.execute_batch(
            "INSERT INTO agent_role_map (agent_type, role) VALUES ('jkb-judge', 'judge');
             INSERT INTO workflow_agents (name, version, workflow, role, describe, template,
                                          permissions, hands_off_to, defined_at)
                  VALUES ('a', 1, 'deliberation', 'advocate', 'd', 't', '{}', '[]', 't');",
        )
        .unwrap();
        // The next grant continues past 7, the highest id ever issued.
        conn.execute(
            "INSERT INTO role_grants (token_hash, role, agent, granted_at)
                  VALUES ('h8', 'investigator', 'x', 't6')",
            [],
        )
        .unwrap();
        let fresh: i64 = conn
            .query_row(
                "SELECT id FROM role_grants WHERE token_hash = 'h8'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fresh, 8, "the grant sequence fell back below an issued id");
        // A grant's parent is still enforced on the rebuilt table.
        assert!(conn
            .execute(
                "INSERT INTO role_grants (token_hash, role, agent, parent_id, granted_at)
                      VALUES ('h9', 'judge', 'x', 999, 't7')",
                [],
            )
            .is_err());
    }

    /// V063 reads a CI row's run id back from its page, so a waiver recorded before rows named their
    /// run still counts for its run; a page naming no run, and a local row, keep NULL.
    #[test]
    fn v063_backfills_each_ci_row_s_run_from_its_page() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(62))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        let sha = "a".repeat(40);
        for (url, source, tree) in [
            (
                Some("https://github.com/o/n/actions/runs/123456/job/789"),
                "ci",
                None,
            ),
            (Some("https://ci/elsewhere/1"), "ci", None),
            (None, "local", Some("b".repeat(40))),
        ] {
            conn.execute(
                "INSERT INTO check_runs (repo, source, command, cwd, commit_sha, tree, clean,
                     outcome, url, recorder, recorder_role, started_at, recorded_at)
                 VALUES ('jkb', ?1, 'CI/test', '', ?2, ?3, 1, 'fail', ?4, 'op', 'operator', 't', 't')",
                params![source, sha, tree, url],
            )
            .unwrap();
        }

        super::run(&mut conn).expect("V063 applied");

        let mut rows =
            crate::check_run::show(&conn, "jkb", &[crate::check_run::Selector::Commit(&sha)])
                .unwrap();
        rows.sort_by_key(|r| r.id);
        let ids: Vec<Option<u64>> = rows.iter().map(|r| r.report.run_id).collect();
        assert_eq!(ids, [Some(123_456), None, None]);
    }

    /// V065 rebuilds `check_runs` for allocated rows: every row it finds is kept, as finished, and
    /// the id sequence is carried, so an id deleted off the top is never handed out again.
    #[test]
    fn v065_keeps_every_run_as_finished_and_carries_the_id_sequence() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        embedded::migrations::runner()
            .set_target(Target::Version(64))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        let sha = "a".repeat(40);
        for n in 0..3 {
            conn.execute(
                "INSERT INTO check_runs (repo, source, command, cwd, commit_sha, tree, clean,
                     outcome, recorder, recorder_role, started_at, recorded_at, scope)
                 VALUES ('jkb', 'local', ?1, '', ?2, ?2, 1, 'pass', 'op', 'operator', 't', 't', '[]')",
                params![format!("cmd {n}"), sha],
            )
            .unwrap();
        }
        // Ids up to 10 were handed out and the top ones deleted since: none may come back.
        conn.execute(
            "UPDATE sqlite_sequence SET seq = 10 WHERE name = 'check_runs'",
            [],
        )
        .unwrap();

        super::run(&mut conn).expect("V065 applied");

        let rows =
            crate::check_run::show(&conn, "jkb", &[crate::check_run::Selector::Commit(&sha)])
                .unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows
            .iter()
            .all(|r| r.state == jkb_types::check::RunState::Finished
                && r.finished_via.is_none()
                && r.report.scope.as_deref() == Some(&[][..])));
        let next: i64 = conn
            .query_row(
                "INSERT INTO check_runs (repo, source, command, cwd, commit_sha, tree, clean,
                     outcome, recorder, recorder_role, started_at, recorded_at)
                 VALUES ('jkb', 'local', 'x', '', ?1, ?1, 1, 'pass', 'op', 'operator', 't', 't')
                 RETURNING id",
                [&sha],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            next, 11,
            "the sequence was carried past the deleted top ids"
        );
        assert!(
            crate::check_run::get(&conn, 11).unwrap().is_some(),
            "a row recorded whole defaults to finished"
        );
    }
}

#[cfg(test)]
mod numbering_tests {
    use super::{check_numbering, embedded, listing, run_with};
    use crate::Error;
    use refinery::{error::Kind, Migration, Runner};
    use rusqlite::Connection;

    fn list(entries: &[(i64, &str)]) -> Vec<(i64, String)> {
        entries.iter().map(|(v, n)| (*v, (*n).to_owned())).collect()
    }

    #[test]
    fn a_contiguous_list_from_one_passes() {
        let ok = list(&[(1, "V001__a.sql"), (2, "V002__b.sql"), (3, "V003__c.sql")]);
        assert_eq!(check_numbering(&ok), Ok(()));
    }

    #[test]
    fn an_empty_list_passes() {
        assert_eq!(check_numbering(&[]), Ok(()));
    }

    #[test]
    fn a_repeated_version_names_both_files() {
        let dup = list(&[
            (57, "V057__scope.sql"),
            (58, "V058__summary_fast.sql"),
            (58, "V058__session_grant.sql"),
        ]);
        let msg = check_numbering(&after_fillers(&dup)).unwrap_err();
        assert!(msg.contains("two migrations are V058"), "{msg}");
        assert!(msg.contains("V058__session_grant.sql"), "{msg}");
        assert!(msg.contains("V058__summary_fast.sql"), "{msg}");
        assert!(msg.contains("to V059 or later"), "{msg}");
    }

    #[test]
    fn a_repeat_in_unsorted_input_is_still_caught() {
        let dup = list(&[
            (2, "V002__b.sql"),
            (1, "V001__a.sql"),
            (3, "V003__c.sql"),
            (2, "V002__x.sql"),
        ]);
        let msg = check_numbering(&dup).unwrap_err();
        assert!(msg.starts_with("two migrations are V002: "), "{msg}");
        assert!(
            msg.contains("V002__b.sql") && msg.contains("V002__x.sql"),
            "{msg}"
        );
    }

    #[test]
    fn a_gap_names_both_sides_and_the_missing_number() {
        let gap = list(&[(1, "V001__a.sql"), (2, "V002__b.sql"), (4, "V004__d.sql")]);
        let msg = check_numbering(&gap).unwrap_err();
        assert_eq!(
            msg,
            "migrations jump from V002__b.sql to V004__d.sql: V003 is missing — renumber \
             V004__d.sql to V003"
        );
    }

    #[test]
    fn a_list_not_starting_at_one_is_refused() {
        let late = list(&[(2, "V002__b.sql"), (3, "V003__c.sql")]);
        let msg = check_numbering(&late).unwrap_err();
        assert!(msg.contains("start at V002__b.sql"), "{msg}");
    }

    #[test]
    fn an_unversioned_migration_is_refused() {
        let unversioned = list(&[(1, "V001__a.sql"), (2, "U002__b.sql")]);
        let msg = check_numbering(&unversioned).unwrap_err();
        assert!(
            msg.contains("U002__b.sql is not a versioned migration"),
            "{msg}"
        );
    }

    #[test]
    fn the_embedded_migrations_are_numbered_contiguously() {
        let embedded = listing(embedded::migrations::runner().get_migrations());
        assert!(!embedded.is_empty());
        assert_eq!(check_numbering(&embedded), Ok(()));
        // The rebuilt name is the file's own name, so a refusal points at a real file.
        let dir = crate::manifest_dir().join("src/migrations");
        for (_, name) in &embedded {
            assert!(
                dir.join(name).is_file(),
                "{name} is not a file under src/migrations"
            );
        }
    }

    #[test]
    fn a_repeated_version_fails_the_open_with_numbering_not_refinery() {
        let sql = "CREATE TABLE IF NOT EXISTS t (x INTEGER);";
        let migrations = [
            Migration::unapplied("V1__first", sql).unwrap(),
            Migration::unapplied("V2__summary_fast", sql).unwrap(),
            Migration::unapplied("V2__session_grant", sql).unwrap(),
        ];
        let runner = Runner::new(&migrations);

        // Unchecked, refinery names neither file usefully (measured against refinery 0.10.1): on a
        // fresh database it applies the first V002 and dies on the history table's UNIQUE(version)
        // at the second, and on a database that already applied one V002 it reports nothing at
        // all — the other V002 silently never runs.
        let mut bare = Connection::open_in_memory().unwrap();
        let err = runner.run(&mut bare).unwrap_err();
        assert!(
            matches!(err.kind(), Kind::Connection(..))
                && !err.to_string().contains("session_grant"),
            "{err:?}"
        );
        let mut applied = Connection::open_in_memory().unwrap();
        Runner::new(&migrations[..2]).run(&mut applied).unwrap();
        let report = runner.run(&mut applied).unwrap();
        assert!(report.applied_migrations().is_empty(), "{report:?}");

        // Checked, the open fails first, naming both.
        let mut conn = Connection::open_in_memory().unwrap();
        let verdict = check_numbering(&listing(runner.get_migrations()));
        match run_with(&mut conn, &runner, &verdict) {
            Err(Error::MigrationNumbering(msg)) => {
                assert!(msg.starts_with("two migrations are V002: "), "{msg}");
                assert!(msg.contains("V002__summary_fast.sql"), "{msg}");
                assert!(msg.contains("V002__session_grant.sql"), "{msg}");
            }
            other => panic!("expected MigrationNumbering, got {other:?}"),
        }
        let touched: i64 = conn
            .query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))
            .unwrap();
        assert_eq!(touched, 0, "a misnumbered list must not apply anything");
    }

    /// Prepend fillers V001…V056 to a list from V057 on, so a test can quote the incident's own
    /// file names without listing every earlier migration.
    fn after_fillers(entries: &[(i64, String)]) -> Vec<(i64, String)> {
        let mut out: Vec<(i64, String)> = (1..57).map(|v| (v, format!("V{v:03}__x.sql"))).collect();
        out.extend(entries.iter().filter(|(v, _)| *v >= 57).cloned());
        out
    }
}
