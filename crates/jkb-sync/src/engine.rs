//! The reconciliation engine: one-shot `sync` over a `file://` mount.
//!
//! Each bound file is reconciled independently inside one `write_txn` (atomic +
//! audited). Direction is decided from the **journal** (`sync_state`, one row per
//! file uri) using a **three-way** comparison against the last-synced **base** bytes:
//! `disk` vs `base` and `kb` (the current KB rendered through the serializer) vs
//! `base`, never `disk` vs `kb`. This is what lets a multi-item file distinguish "the
//! KB changed task A" from "the disk changed task B" and auto-merge disjoint edits
//! instead of declaring a whole-file conflict (design D25).
//!
//! A file's items are gathered by the bindings `file://<path>` and
//! `file://<path>#<local_id>` (design D24); the serializer maps those bytes to a
//! [`SyncDoc`] and back. On a `tasks` parse failure the file is **quarantined** — its
//! last-good items are left intact, the failing bytes are stashed, and the journal is
//! flagged `needs_attention` — rather than overwritten.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use globset::{Glob, GlobMatcher};
use serde_json::json;
use walkdir::WalkDir;

use jkb_core::design::plan;
use jkb_core::item::NewItem;
use jkb_core::{
    binding, blob, containment, edge, item, mount, ns, placement, sync_state, tag, task, Db,
    WriteMeta,
};
use jkb_types::{
    ConflictPolicy, EdgeType, Error as TypeError, ItemId, NamespaceId, PlacementRole, SyncMode,
    TaskStatus,
};
use rusqlite::{Connection, OptionalExtension};

use crate::lifecycle::{FileEvent, FileState};
use crate::serializers::{
    resolve, SyncBlock, SyncDoc, SyncEdge, SyncItem, SyncSection, SyncSerializer,
};
use crate::{Error, Result};

/// What happened when reconciling one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A new file on disk was imported for the first time (items created).
    Created,
    /// Changed disk content was imported into the KB (disk → KB).
    Imported,
    /// A changed item was rendered back to its file (KB → disk).
    Exported,
    /// Disjoint disk and KB edits were merged three-way (both sides reconciled).
    Merged,
    /// Both sides changed the same unit and the policy is `manual`: nothing modified.
    Conflict,
    /// The file failed to parse and was quarantined (last-good items kept, bytes stashed).
    Quarantined,
    /// Neither side changed in substance, but the stored bytes were not today's canonical
    /// rendering, so the file and the base were re-settled to it. Reported separately from
    /// `UpToDate` because it does write the file.
    Normalized,
    /// Neither side changed since the last sync.
    UpToDate,
    /// The mount's `sync_mode` does not permit the needed direction.
    Skipped,
    /// A both-changed file was resolved by the conflict policy in favour of **disk**; the
    /// KB side was discarded. Reported apart from `Imported` because a policy resolution
    /// throws work away, and that should never be indistinguishable from an ordinary import.
    ResolvedFromDisk,
    /// A both-changed file was resolved in favour of the **KB**; the on-disk bytes were
    /// overwritten. The losing bytes are blobbed first, so `jkb blob ls --contains` can still
    /// recover them.
    ResolvedFromKb,
    /// Exporting would have deleted item lines, so nothing was written (design D45.5).
    /// Journalled `needs_attention`.
    ///
    /// **Two causes, and they want opposite remedies** — [`FileResult::reason`] carries which one,
    /// and it must be read rather than assumed:
    ///
    /// - *Still bound, no primary placement* ([`dropped_items`]). Restore the placement
    ///   (`jkb task place <uid> <ns> --home`), or delete those lines from the file if the items
    ///   really are meant to go — an item absent from disk stops being expected and `apply_doc`
    ///   detaches it. An earlier version judged expectation from the *base* rather than from disk,
    ///   which made the refusal unclearable from the file.
    /// - *Nothing bound at all* ([`wholesale_loss`], on an export-only mount, which cannot heal
    ///   itself). Here the file is the only good copy, so deleting lines from it destroys the very
    ///   thing being protected and does not clear the refusal — the count comes from disk, so it
    ///   stays non-zero. Re-read the file instead.
    Refused,
    /// Reconciling this file errored. Reported rather than propagated, so one bad file cannot
    /// end the run — or, under the watcher, silently kill a mount's thread for good.
    Failed,
}

/// The result of reconciling one file.
#[derive(Debug, Clone)]
pub struct FileResult {
    /// The absolute file path.
    pub path: PathBuf,
    /// What happened.
    pub outcome: Outcome,
    /// Why, when the outcome alone does not say — a refusal's reason, as written to the
    /// journal.
    ///
    /// The engine computes the reason once, for the journal; the printers render it rather
    /// than restating the rule — a printer that restates it drifts from the engine, which is
    /// how a refused file came to be told to exclude a sibling that did not exist.
    pub reason: Option<String>,
    /// What the serializer read in the file without taking it at face value (see
    /// [`SyncSerializer::parse_with_warnings`]) — reported on every outcome, every time the file
    /// is read, until the file no longer says it.
    pub warnings: Vec<String>,
}

/// The outcome of a one-shot [`sync`] over a mount.
#[derive(Debug, Clone, Default)]
pub struct SyncReport {
    /// One entry per reconciled file.
    pub results: Vec<FileResult>,
}

impl SyncReport {
    /// The paths that reported a [`Outcome::Conflict`].
    #[must_use]
    pub fn conflicts(&self) -> Vec<&Path> {
        self.paths_with(Outcome::Conflict)
    }

    /// The paths that were [`Outcome::Quarantined`].
    #[must_use]
    pub fn quarantined(&self) -> Vec<&Path> {
        self.paths_with(Outcome::Quarantined)
    }

    /// Every warning a file's parse raised, as `(path, warning)`, in file order.
    #[must_use]
    pub fn warnings(&self) -> Vec<(&Path, &str)> {
        self.results
            .iter()
            .flat_map(|r| r.warnings.iter().map(|w| (r.path.as_path(), w.as_str())))
            .collect()
    }

    /// The paths that were three-way [`Outcome::Merged`].
    #[must_use]
    pub fn merged(&self) -> Vec<&Path> {
        self.paths_with(Outcome::Merged)
    }

    /// The paths a conflict policy resolved, and which side won. A resolution discards the
    /// other side's edits, so it is reported per file rather than folded into the counts.
    #[must_use]
    pub fn resolved(&self) -> Vec<(&Path, &'static str)> {
        self.results
            .iter()
            .filter_map(|r| match r.outcome {
                Outcome::ResolvedFromDisk => {
                    Some((r.path.as_path(), "disk won, KB edits discarded"))
                }
                Outcome::ResolvedFromKb => Some((
                    r.path.as_path(),
                    "KB won, on-disk edits overwritten (blobbed first)",
                )),
                _ => None,
            })
            .collect()
    }

    /// Files whose reconcile **errored**, with the error text. Distinct from
    /// [`SyncReport::refused`]: a refusal is a deliberate decision not to write; a failure is
    /// something going wrong.
    #[must_use]
    pub fn failed(&self) -> Vec<(&Path, &str)> {
        self.results
            .iter()
            .filter(|r| r.outcome == Outcome::Failed)
            .map(|r| {
                (
                    r.path.as_path(),
                    r.reason.as_deref().unwrap_or("unknown error"),
                )
            })
            .collect()
    }

    /// Files an export refused because it would have deleted item lines (design D45.5). Each
    /// carries the engine's own reason in [`FileResult::reason`], and the reason matters: the two
    /// causes want opposite remedies. `dropped_items` fires when the items are **still bound** but
    /// have lost their primary placement, and points at re-homing them; `wholesale_loss` fires
    /// when the KB holds nothing for the file at all — bindings included — and points at reading
    /// the file back in. Do not paraphrase this as one or the other.
    #[must_use]
    pub fn refused(&self) -> Vec<(&Path, &str)> {
        self.results
            .iter()
            .filter(|r| r.outcome == Outcome::Refused)
            .map(|r| {
                (
                    r.path.as_path(),
                    r.reason.as_deref().unwrap_or("refused; see `jkb doctor`"),
                )
            })
            .collect()
    }

    fn paths_with(&self, outcome: Outcome) -> Vec<&Path> {
        self.results
            .iter()
            .filter(|r| r.outcome == outcome)
            .map(|r| r.path.as_path())
            .collect()
    }

    /// How many files reported `outcome`.
    #[must_use]
    pub fn count(&self, outcome: Outcome) -> usize {
        self.results.iter().filter(|r| r.outcome == outcome).count()
    }
}

/// The mount configuration needed to reconcile a file, owned so it can move into the
/// writer-thread closure.
#[derive(Debug, Clone)]
struct Ctx {
    mount_ns: String,
    dir: PathBuf,
    sync_mode: String,
    conflict_policy: String,
    serializer: String,
}

impl Ctx {
    fn imports(&self) -> bool {
        self.sync_mode == "import" || self.sync_mode == "bidirectional"
    }
    fn exports(&self) -> bool {
        self.sync_mode == "export" || self.sync_mode == "bidirectional"
    }
}

/// Run a one-shot sync over the mount at `mount_ns`.
///
/// # Errors
/// Returns an error if there is no mount at `mount_ns`, its backing uri is not a
/// `file://` path, its serializer is unknown, or a filesystem/database operation
/// fails. Conflicts and quarantines are reported in the [`SyncReport`], not as errors.
pub fn sync(db: &Db, mount_ns: &str) -> Result<SyncReport> {
    sync_with_policy(db, mount_ns, None)
}

/// Run a one-shot sync, optionally overriding the mount's conflict policy **for this run
/// only** (design D25: the policy is a mount property, but resolving one stuck file should
/// not require editing the mount).
///
/// Before this existed, the only way to resolve a conflict was to re-create the mount with a
/// different `--policy` — a write that also reset every property the caller did not restate,
/// which is how a mount's include glob was dropped and 62 files were overwritten. A per-run
/// override means the mount is never edited to get a sync unstuck.
///
/// # Errors
/// Same as [`sync`].
pub fn sync_with_policy(
    db: &Db,
    mount_ns: &str,
    policy: Option<ConflictPolicy>,
) -> Result<SyncReport> {
    let mut ctx = load_ctx(db, mount_ns)?;
    let _ = resolve(&ctx.serializer)?; // fail fast on an unknown mount serializer
    if let Some(p) = policy {
        // Typed, so there is no string to re-validate: the caller already has the enum, and
        // passing it as text meant a third hand-written spelling that could disagree.
        p.as_str().clone_into(&mut ctx.conflict_policy);
    }

    let filter = Filter::for_mount(db, &ctx)?;
    settle_out_of_scope(db, &ctx, &filter)?;
    let paths = discover(db, &ctx, &filter)?;
    reconcile_all(db, &ctx, paths)
}

/// Clear the flag on any file under this mount that it no longer syncs.
///
/// Driven off the **journal**, not off bindings. A file that failed to parse on its first
/// sync has a `needs_attention` row and no bindings at all — `apply_doc` never ran — so a
/// bindings-driven sweep could not see it, and once the user deleted the unparseable file
/// nothing could ever clear the flag: `jkb doctor` reported a parse failure for a file that
/// did not exist, forever. That is the stuck state this function exists to close.
///
/// A row is settled when the mount no longer selects the file **and** there is nothing left
/// on disk or in the KB for it — an excluded file, a deleted one, or both. The row is settled
/// rather than deleted so its base survives if the file comes back.
///
/// Only the full [`sync`] does this: a watch-driven `sync_paths` sees a few event paths and
/// cannot tell "out of scope" from "not in this batch".
fn settle_out_of_scope(db: &Db, ctx: &Ctx, filter: &Filter) -> Result<usize> {
    let dir = ctx.dir.clone();
    let flagged = db.read(move |conn| sync_state::flagged_under(conn, &dir))?;
    if flagged.is_empty() {
        return Ok(0);
    }
    let bound = bound_paths(db, ctx)?;
    let stale: Vec<String> = flagged
        .into_iter()
        .filter(|row| {
            let Some(path) = row.uri.strip_prefix("file://").map(PathBuf::from) else {
                return false;
            };
            // A nested mount's file is never this mount's to settle: its flag is that mount's.
            if filter.nested_owns(&path) {
                return false;
            }
            // Two ways this mount is finished with a file, and only these two:
            //   - the globs no longer select it, or
            //   - it is gone from disk AND nothing in the KB is bound to it, so `discover`
            //     will never yield it again and no reconcile will ever revisit its row.
            // Anything else is still syncing, and its own reconcile owns the flag.
            //
            // Which "the globs no longer select it" means depends on whether the file is
            // bound, exactly as `discover` decides: `accepts_bound` ignores `include`, because
            // narrowing it must not orphan a file the KB already syncs — but an *unbound*
            // file has nothing to orphan, and that is the case this sweep exists for (a first
            // parse failure quarantines before `apply_doc` runs, so it has no bindings at
            // all). Using `accepts_bound` for it left a narrowed `--include` unable to clear
            // the very row it was narrowed to escape.
            //
            // And an unbound file reached through a link below the mount is out of scope, as it is
            // for `discover`, whose walk never enters a link — kept in scope, its flag could never
            // be reconciled or cleared. A bound one stays in scope, so its refusal stays reported.
            let in_scope = if bound.contains(&path) {
                filter.accepts_bound(&ctx.dir, &path)
            } else {
                filter.accepts(&ctx.dir, &path) && !through_link(&ctx.dir, &path)
            };
            //
            // A third: an unbound path that is a directory. `discover` yields only files, so no
            // reconcile revisits it — a row a watch event once journalled for a `mkdir` (before
            // `sync_paths` skipped directories) was otherwise flagged for good, in `jkb doctor` but
            // never in `jkb sync`'s report. A bound one stays: its reconcile owns the refusal.
            !in_scope || (!bound.contains(&path) && (!path.exists() || is_dir_nofollow(&path)))
        })
        .map(|row| row.uri)
        .collect();
    if stale.is_empty() {
        return Ok(0);
    }
    db.write_txn_with::<usize, Error, _>(sync_state::SYNC_ACTOR, move |conn, meta| {
        let mut cleared = 0;
        for uri in &stale {
            if sync_state::settle(conn, meta, uri)? {
                cleared += 1;
            }
        }
        Ok(cleared)
    })
}

/// Reconcile only the given `paths` (e.g. the paths named by filesystem-watch events),
/// deduplicated and scoped to the mount's directory and include/exclude globs.
///
/// # Errors
/// Same as [`sync`].
pub fn sync_paths(db: &Db, mount_ns: &str, paths: &[PathBuf]) -> Result<SyncReport> {
    let ctx = load_ctx(db, mount_ns)?;
    let _ = resolve(&ctx.serializer)?;

    let filter = Filter::for_mount(db, &ctx)?;
    let mut relevant: Vec<PathBuf> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut bound: Option<BTreeSet<PathBuf>> = None;
    for path in paths {
        // A watch event names directories too (a created or renamed folder whose name the
        // globs happen to accept). [`discover`] keeps only files, so this does too; a path
        // that no longer exists is kept, since a deleted file must still reconcile.
        if !filter.accepts(&ctx.dir, path) || seen.contains(path) || is_dir_nofollow(path) {
            continue;
        }
        if through_link(&ctx.dir, path) {
            if bound.is_none() {
                bound = Some(bound_paths(db, &ctx)?);
            }
            if !bound.as_ref().is_some_and(|b| b.contains(path)) {
                continue;
            }
        }
        seen.insert(path.clone());
        relevant.push(path.clone());
    }
    reconcile_all(db, &ctx, relevant)
}

/// What a caller of [`sync_kb_changes`] last judged each **flagged** bound file on, so a file that
/// stays flagged is reconciled once per change to it rather than on every pass.
///
/// A flagged file's knowledge-base side cannot be judged against its last-synced hash — the refusal or
/// failure that flagged it is why that hash is stale — so it was reconciled on every pass: re-archived,
/// refused again and logged, about once a second for as long as a fleet kept writing (stage-6.3a review
/// 2). Keyed on everything a refusal reads from the database — the render's hash (or the check's error),
/// each bound item with whether it has a primary placement, and the mount's direction — so any remedy
/// is re-judged: restoring the placement, unbinding or removing the item it names, or switching the
/// mount (review 3; the render alone missed the last two). An entry is kept only for a file the pass left
/// flagged, so it never stands in for a flag raised later by another process. Kept by the watcher for as
/// long as it runs; a fresh one re-judges every flagged file once. Other routes that re-judge a flag —
/// the watcher's backed-off full-sync retry — still reconcile it; `sync_state::upsert` makes their
/// unchanged re-flag write nothing.
#[derive(Debug, Default)]
pub struct FlaggedJudgements {
    seen: HashMap<PathBuf, String>,
}

/// Reconcile the bound files under `mount_ns` whose knowledge-base side has changed since they were last
/// synced — a task edited by `jkb task` on the host, or by a dev container through `jkb serve` — and
/// no others.
///
/// A file watcher hears only the filesystem. A change made in the database raises no event, so before
/// this the edit sat in the knowledge base until that file happened to change on disk or the watcher
/// restarted, while the file went on showing the old line: an F1 edited on the host through `jkb` never
/// reached the `tasks.md` the dev container was reading. [`crate::watch`] runs this when the changelog
/// shows a write by anyone but sync.
///
/// Which files is decided read-only, one short read per file so writers interleave, by the file's
/// journal state ([`FileState::from_journal`]):
/// - `Settled`: its knowledge-base render hashed against its last-synced hash; reconciled if they differ,
///   so a write elsewhere costs a render per bound file, not an archive and a transaction each.
/// - `Untracked` (never synced): reconciled.
/// - `Blocked` — a refusal, or a failure: reconciled when what it is judged on (its render's hash, or
///   its check's error) differs from `judged`'s record of the last time. Its remedy is a database write
///   (`jkb task place … --home` after an undo dropped a placement), so skipping it outright left the flag
///   standing after the user did what it said; reconciling it every time re-flagged it every pass.
/// - `Conflicted`, `Quarantined`: left to a disk change or a full sync, whose remedies are on disk.
///
/// A `Settled` file whose check fails is judged like a flagged one, so the reconcile records the failure
/// against it once, rather than the pass ending before the files after it.
///
/// # Errors
/// As [`sync`]. Per-file failures are in the report.
pub fn sync_kb_changes(
    db: &Db,
    mount_ns: &str,
    judged: &mut FlaggedJudgements,
) -> Result<SyncReport> {
    let ctx = load_ctx(db, mount_ns)?;
    if !ctx.exports() {
        return Ok(SyncReport::default());
    }
    let filter = Filter::for_mount(db, &ctx)?;
    let bound: Vec<PathBuf> = bound_paths(db, &ctx)?
        .into_iter()
        .filter(|path| filter.accepts_bound(&ctx.dir, path))
        .collect();
    let mut changed = Vec::new();
    for path in bound {
        let (at, file) = (ctx.clone(), path.clone());
        let verdict =
            db.read_with::<KbSide, Error, _>(move |conn| Ok(judge_kb_side(conn, &at, &file)))?;
        match verdict {
            KbSide::Unchanged => {
                judged.seen.remove(&path);
            }
            // Recorded as it is reconciled: if the reconcile flags it, the next pass judging it on the
            // same render leaves it alone rather than reconciling it once more.
            KbSide::Changed(key) => {
                judged.seen.insert(path.clone(), key);
                changed.push(path);
            }
            KbSide::Flagged(key) => {
                if judged.seen.get(&path) != Some(&key) {
                    judged.seen.insert(path.clone(), key);
                    changed.push(path);
                }
            }
        }
    }
    if changed.is_empty() {
        return Ok(SyncReport::default());
    }
    let report = reconcile_all(db, &ctx, changed)?;
    for result in &report.results {
        let still_flagged = matches!(
            result.outcome,
            Outcome::Failed | Outcome::Refused | Outcome::Conflict | Outcome::Quarantined
        );
        if !still_flagged {
            judged.seen.remove(&result.path);
        }
    }
    Ok(report)
}

/// What a database pass concludes about one bound file's knowledge-base side.
enum KbSide {
    /// Nothing to reconcile.
    Unchanged,
    /// Reconcile it; judged on this key.
    Changed(String),
    /// Flagged, or its check failed: reconcile it if this key differs from the last judgement's.
    Flagged(String),
}

/// Judge `path`'s knowledge-base side — see [`sync_kb_changes`].
fn judge_kb_side(conn: &Connection, ctx: &Ctx, path: &Path) -> KbSide {
    let bare_uri = file_uri(path);
    let render = |journal: Option<&sync_state::SyncState>| -> Result<String> {
        let (_, serializer) = resolve_serializer(conn, ctx, &bare_uri)?;
        let kb_doc = assemble_kb_doc(conn, ctx, path, &bare_uri, journal)?;
        Ok(hash(&serializer.render(&kb_doc)?))
    };
    let key = |rendered: Result<String>| {
        let judged = match rendered {
            Ok(hash) => format!("render {hash}"),
            Err(e) => format!("error {e}"),
        };
        // What else a refusal reads from the database: which items are bound to the file, whether each
        // still has a primary placement, and which way the mount syncs.
        let bindings = (|| -> Result<String> {
            let uris = binding::synced_uris_for_file(conn, &bare_uri)?;
            let ids = binding::items_for_uris(conn, &uris)?;
            let items: Vec<ItemId> = ids.values().copied().collect();
            let placed = primary_placements_for(conn, &items)?;
            Ok(uris
                .iter()
                .map(|uri| {
                    let homed = ids.get(uri).is_some_and(|id| placed.contains_key(id));
                    format!("{uri}={homed}")
                })
                .collect::<Vec<_>>()
                .join(" "))
        })()
        .unwrap_or_else(|e| format!("error {e}"));
        format!("{judged} | {bindings} | {}", ctx.sync_mode)
    };
    let journal = match sync_state::get(conn, &bare_uri) {
        Ok(journal) => journal,
        Err(e) => return KbSide::Flagged(key(Err(e.into()))),
    };
    let state = FileState::from_journal(
        journal.as_ref().map(|j| j.status.as_str()),
        journal
            .as_ref()
            .is_some_and(|j| j.quarantine_blob_hash.is_some()),
    );
    match state {
        FileState::Untracked => KbSide::Changed(key(render(None))),
        FileState::Conflicted | FileState::Quarantined => KbSide::Unchanged,
        FileState::Blocked => KbSide::Flagged(key(render(journal.as_ref()))),
        FileState::Settled => match render(journal.as_ref()) {
            Ok(rendered)
                if journal.as_ref().and_then(|j| j.last_synced_hash.as_deref())
                    == Some(rendered.as_str()) =>
            {
                KbSide::Unchanged
            }
            Ok(rendered) => KbSide::Changed(key(Ok(rendered))),
            Err(e) => KbSide::Flagged(key(Err(e))),
        },
    }
}

/// Reconcile each path in its own audited transaction, collecting the outcomes.
///
/// **Never discards a result.** Every per-file transaction, the `tasks/**` mirror derivation
/// included, is a result in the report; nothing runs after them that could turn the report into an
/// `Err`. The mirror derivation used to be one trailing transaction after every file had committed,
/// propagated with `?`: its failure threw away every file's outcome — refusals, conflicts,
/// `disk_wins` resolutions the caller exists to report — and left the imported tasks unmirrored
/// while their files read as settled, so the retry found nothing to do and never derived them.
fn reconcile_all(db: &Db, ctx: &Ctx, paths: Vec<PathBuf>) -> Result<SyncReport> {
    let mut results = Vec::with_capacity(paths.len());
    for path in paths {
        // ARCHIVE FIRST, in its own committed transaction, before the reconcile that may
        // overwrite the file (design D25's recovery story: "blobs are content-addressed and
        // never garbage-collected… the store is a complete history of every synced file").
        //
        // Placed here rather than at a `write_file` call site for two reasons the previous
        // hand-placed version got wrong. There are FOUR sites that overwrite a synced file
        // (`Normalized`, `finish_import`, `finish_export`, the merge arm) and only one carried
        // the rule, so three could destroy bytes no blob held. And the one that did carry it
        // ran inside the reconcile's transaction, so a later failure rolled the archive back
        // while the file stayed overwritten — losing exactly the bytes it existed to keep.
        // A settled file — bytes equal to the journal's archived base — costs one hash and one
        // read, and no write transaction (`sync_state::base_is_archived`).
        // A failed archive STOPS this file. Dropping the error meant the guarantee degraded to
        // best-effort exactly when the database is contended — the reconcile went on to
        // overwrite bytes that were in no blob, with nothing printed and nothing journalled.
        // Leaving the file alone is strictly better: nothing is lost, and the next pass retries.
        let archived = match archive_current_bytes(db, &path) {
            Ok(bytes) => bytes,
            Err(e) => {
                let reason = format!("could not archive the current bytes before syncing: {e}");
                results.push(failed_file(db, ctx, path, reason));
                continue;
            }
        };
        let txn_ctx = ctx.clone();
        let p = path.clone();
        // A per-file failure is a RESULT, not a run-ending error. `reconcile_all` used to
        // propagate with `?`, so a single unreadable file — a PNG dropped into a `document`
        // mount, whose serializer does not quarantine — returned `Err` out of the watcher
        // thread. `watch_all` then blocked joining the other threads until stop, launchd never
        // restarted the still-alive process, and that mount silently stopped syncing forever.
        let outcome = db.write_txn_with::<(Outcome, Vec<String>), Error, _>(
            sync_state::SYNC_ACTOR,
            move |conn, meta| {
                let mut warnings = Vec::new();
                let outcome = reconcile(conn, meta, &txn_ctx, &p, archived, &mut warnings)?;
                // Tasks this file just brought in from `repos/<repo>/…/tasks.md` get their
                // `tasks/…` mirror IN THE SAME TRANSACTION, so `tasks/**` stays the complete task
                // index. Atomic with the import, a failure rolls the import back and journals the
                // file as failed, and the retry re-imports it and derives the mirrors again. Only
                // when items came in: a no-op reconcile must not write, or the watcher would
                // re-fire on its own commit and spin (the file-watch feedback loop).
                //
                // Only THIS file's tasks — the items bound to it, a superset of the ones this
                // pass brought in. Not every task in the database: that was a full scan per
                // importing file, and any unrelated task whose mirror cannot be derived rolled
                // back every import until it was fixed.
                if brought_items_in(outcome) {
                    let uris = binding::synced_uris_for_file(conn, &file_uri(&p))?;
                    let items: Vec<ItemId> = binding::items_for_uris(conn, &uris)?
                        .into_values()
                        .collect();
                    task::ensure_mirrors_for(conn, meta, &items)?;
                }
                Ok((outcome, warnings))
            },
        );
        match outcome {
            Ok((outcome, warnings)) => results.push(FileResult {
                reason: outcome_reason(db, &path)?,
                path,
                outcome,
                warnings,
            }),
            Err(e) => results.push(failed_file(db, ctx, path, e.to_string())),
        }
    }
    Ok(SyncReport { results })
}

/// A file that failed before or during its reconcile: flag its journal `needs_attention` with
/// `reason` in a transaction of its OWN, and report it [`Outcome::Failed`].
///
/// Its own transaction because the failure may have rolled the reconcile's back: without it the
/// row keeps `status='ok'` and the failure is invisible to `jkb doctor`, one stderr line under the
/// watcher its only trace. The flag is best-effort — the database that just failed the file may
/// fail this too — and the result is reported whether or not it lands.
fn failed_file(db: &Db, ctx: &Ctx, path: PathBuf, reason: String) -> FileResult {
    let (p, msg, ser) = (path.clone(), reason.clone(), ctx.serializer.clone());
    let _ = db.write_txn_with::<(), Error, _>(sync_state::SYNC_ACTOR, move |conn, meta| {
        let uri = file_uri(&p);
        let prev = sync_state::get(conn, &uri)?;
        flag(conn, meta, &uri, &ser, prev.as_ref(), Flag::Blocked(&msg))
    });
    FileResult {
        path,
        outcome: Outcome::Failed,
        reason: Some(reason),
        warnings: Vec::new(),
    }
}

/// Store the file's current bytes in the blob archive, in their own transaction.
///
/// A **precondition**, not a safety net: if this fails the caller skips the file rather than
/// overwriting bytes no blob holds. The previous doc said the opposite — "a failure here must
/// not stop the reconcile" — which is the instruction that produced the `let _ =` a review had
/// to remove, so it is corrected rather than left to mislead the next reader.
///
/// Committed separately so it survives a rollback of the reconcile that follows.
///
/// Returns the bytes it archived, so the caller reconciles **those exact bytes** rather than
/// reading the file a second time. Two reads meant a save landing between them was overwritten
/// with only the older version archived, and the window widened when the archive moved into its
/// own transaction.
///
/// # Errors
/// Returns an error if the file cannot be read (other than not existing) or the blob write
/// fails. A missing file is `Ok(None)`: there is nothing to lose.
fn archive_current_bytes(db: &Db, path: &Path) -> Result<Option<Vec<u8>>> {
    // A file that is not there has nothing to lose. Anything ELSE that stops us reading it —
    // permissions, an I/O error — is a failure, because the reconcile is about to overwrite
    // bytes we could not copy. Swallowing every `fs::read` error put the hole back one layer
    // below where the caller just closed it.
    // Never through a symlink (`jkb_core::nofollow`): a link planted at a bound file would otherwise
    // have its target archived here and overwritten below.
    let Some(bytes) = jkb_core::nofollow::read(path)? else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(Some(bytes));
    }
    // A settled file — its bytes are the journal's base, whose blob is stored — needs no write: a
    // read answers it, where the unconditional store cost every file a write transaction on every
    // pass (the watcher's startup pass, and each backed-off retry of a mount with one failing
    // file) to insert nothing. Anything else is stored, so the archive-before-overwrite guarantee
    // is unchanged: a skip happens only when these exact bytes are already in a blob.
    let hash = blob::hash_bytes(&bytes);
    let (uri, base) = (file_uri(path), hash.clone());
    if db.read(move |conn| sync_state::base_is_archived(conn, &uri, &base))? {
        return Ok(Some(bytes));
    }
    #[cfg(test)]
    archive_probe::ARCHIVE_WRITES.with(|n| n.set(n.get() + 1));
    let stored = bytes.clone();
    db.write_txn_with::<(), Error, _>(sync_state::SYNC_ACTOR, move |conn, _meta| {
        blob::store(conn, &hash, &stored, None)?;
        Ok(())
    })?;
    Ok(Some(bytes))
}

/// Counts the archive's write transactions on this thread, so a test can show a settled pass opens
/// none. A write that inserts nothing changes no row a test could read back.
#[cfg(test)]
mod archive_probe {
    use std::cell::Cell;

    thread_local! {
        pub(super) static ARCHIVE_WRITES: Cell<usize> = const { Cell::new(0) };
    }
}

/// Whether this outcome may have brought items **in** from disk, so the `tasks/**` mirrors
/// need re-deriving.
///
/// Written as "everything that is not one of these", so a new import-shaped variant counts by
/// default and only a deliberate addition to the list opts out. The allowlist spelling failed
/// exactly once, and silently: splitting `disk_wins` out of `Imported` into
/// `ResolvedFromDisk` — for the good reason that a policy resolution throws work away and
/// should not read as an ordinary import — dropped it from here, so a conflict-resolved task
/// was homed under `repos/<repo>/…` with no `tasks/<repo>` mirror, and `jkb task next`, which
/// scopes to `tasks/<repo>/**`, never saw it.
fn brought_items_in(outcome: Outcome) -> bool {
    match outcome {
        // Nothing was read from disk, or nothing changed at all.
        Outcome::UpToDate
        | Outcome::Skipped
        | Outcome::Conflict
        | Outcome::Quarantined
        // Nothing was written at all.
        | Outcome::Refused
        | Outcome::Failed
        // KB → disk: the items were already in the KB, and already mirrored.
        | Outcome::Exported
        | Outcome::ResolvedFromKb
        | Outcome::Normalized => false,
        Outcome::Created | Outcome::Imported | Outcome::Merged | Outcome::ResolvedFromDisk => true,
    }
}

#[cfg(test)]
mod seam_guard {
    use super::{wholesale_loss, SyncDoc, SyncItem};

    fn doc(items: usize) -> SyncDoc {
        SyncDoc {
            items: (0..items)
                .map(|i| SyncItem::new(format!("i{i}"), "task", "t"))
                .collect(),
            ..SyncDoc::default()
        }
    }

    /// The harm: the KB has lost everything bound to a file that still declares work.
    #[test]
    fn an_empty_kb_side_may_not_overwrite_a_file_that_declares_items() {
        let reason = wholesale_loss(&doc(0), &doc(3))
            .expect("an item-less render over a populated file must be refused");
        assert!(
            reason.contains('3'),
            "the reason must say how much: {reason}"
        );
    }

    /// Deleting the last task in a file is an ordinary edit, and an export-only mount is
    /// *supposed* to overwrite hand-added lines. Neither is wholesale loss, and refusing either
    /// would wedge the mount on every run.
    #[test]
    fn an_ordinary_export_is_not_refused() {
        assert!(
            wholesale_loss(&doc(2), &doc(3)).is_none(),
            "fewer items is an edit"
        );
        assert!(
            wholesale_loss(&doc(1), &doc(0)).is_none(),
            "the KB adding one is an export"
        );
        assert!(
            wholesale_loss(&doc(0), &doc(0)).is_none(),
            "both empty loses nothing"
        );
    }
}

#[cfg(test)]
mod write_seam {
    use super::write_file;

    /// The write seam refuses when the file is no longer what the pass reconciled.
    ///
    /// `reconcile` decides direction from bytes read by `archive_current_bytes`, which commits
    /// its own transaction and then queues behind the writer thread — so under load the snapshot
    /// can be seconds stale, and a save landing in that window used to be overwritten with only
    /// the older bytes archived. Driven directly here because the window is inside one `sync`
    /// call and cannot be opened deterministically from outside it.
    #[test]
    fn refuses_when_the_file_changed_since_the_snapshot() {
        let dir =
            tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let path = dir.path().join("tasks.md");
        std::fs::write(&path, b"v2").unwrap();

        // The pass read "v1"; the file now says "v2".
        let err = write_file(&path, b"render", Some(b"v1")).unwrap_err();
        assert!(
            err.to_string().contains("changed on disk"),
            "must refuse a stale write: {err}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"v2",
            "and must not have written anything"
        );

        // Matching snapshot: the write goes ahead.
        write_file(&path, b"render", Some(b"v2")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"render");
    }

    /// A file that was ABSENT when the pass began, and exists now, is the one overwrite that
    /// would be recoverable from nothing — the archive stored no bytes for it.
    #[test]
    fn refuses_when_an_absent_file_has_appeared() {
        let dir =
            tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let path = dir.path().join("restored.md");
        std::fs::write(&path, b"git restored me").unwrap();

        let err = write_file(&path, b"render", None).unwrap_err();
        assert!(err.to_string().contains("changed on disk"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), b"git restored me");

        // Still absent: writing it is the ordinary create.
        let fresh = dir.path().join("new.md");
        write_file(&fresh, b"render", None).unwrap();
        assert_eq!(std::fs::read(&fresh).unwrap(), b"render");
    }
}

#[cfg(test)]
mod mirror_predicate {
    use super::{brought_items_in, Outcome};

    /// The `match` is exhaustive, so adding an outcome stops this compiling until someone
    /// decides which side it falls on — which is the whole point: the previous shape was an
    /// allowlist a new variant could simply miss.
    #[test]
    fn every_outcome_that_reads_from_disk_triggers_the_mirror_pass() {
        for o in [
            Outcome::Created,
            Outcome::Imported,
            Outcome::Merged,
            Outcome::ResolvedFromDisk,
        ] {
            assert!(brought_items_in(o), "{o:?} imports items");
        }
        for o in [
            Outcome::Exported,
            Outcome::ResolvedFromKb,
            Outcome::Normalized,
            Outcome::UpToDate,
            Outcome::Skipped,
            Outcome::Conflict,
            Outcome::Quarantined,
            Outcome::Refused,
            Outcome::Failed,
        ] {
            assert!(!brought_items_in(o), "{o:?} does not import items");
        }
    }
}

/// The absolute backing directory of the mount at `mount_ns` (for the watcher).
///
/// # Errors
/// Returns an error if there is no mount there or its backing uri is not `file://`.
pub fn backing_dir(db: &Db, mount_ns: &str) -> Result<PathBuf> {
    Ok(load_ctx(db, mount_ns)?.dir)
}

/// If `home_ns` — or an ancestor of it — is a `tasks`-serializer `file://` mount, return the
/// bare binding uri of that mount's root tasks file (`file://<backing_dir>/tasks.md`). A task
/// homed under such a mount can bind to `<that>#<local_id>` and round-trip via [`sync`]
/// (design D26.5). Returns `None` when no `tasks` mount covers the home namespace, so the
/// caller keeps the task `managed:`. The first mount encountered while walking up stops the
/// search: a non-`tasks` mount covering the home yields `None` rather than crossing it.
///
/// # Errors
/// Returns an error if a database read fails.
pub fn tasks_mount_file(db: &Db, home_ns: &str) -> Result<Option<String>> {
    let home = home_ns.to_owned();
    Ok(db.read(move |conn| mount::tasks_file_for(conn, &home))?)
}

/// Why the task `item` would not come back from the tasks.md it is written into as the knowledge base
/// now holds it — `None` when it would, or when it is in no tasks file. Its line is assembled exactly as
/// an export would assemble it ([`assemble_kb_doc`]: its real local id, text, status, due date, tags,
/// out-of-file placements and in-file dependencies) and asked of [`crate::task_line_problem`].
///
/// Asked by `jkb_api` after every task write, inside the write's transaction, so a value the file
/// cannot carry is refused whichever field it arrived in. Checking only the text let `task set --due
/// "2026-07-15 17:00"` through, and the next import from the file cleared the due date and rewrote the
/// title.
///
/// # Errors
/// Returns an error if a read fails.
pub fn filed_task_problem(conn: &Connection, item: ItemId) -> Result<Option<String>> {
    problem_with(conn, item, &mut HashMap::new())
}

/// [`filed_task_problem`] for each of `items`, rendering each tasks.md they are filed in once: a
/// caller judging many tasks of one file (a namespace move) otherwise renders the whole file per task.
///
/// # Errors
/// Returns an error if a read fails.
pub fn filed_task_problems(conn: &Connection, items: &[ItemId]) -> Result<Vec<Option<String>>> {
    let mut docs = HashMap::new();
    items
        .iter()
        .map(|item| problem_with(conn, *item, &mut docs))
        .collect()
}

/// [`filed_task_problem`], with the files already rendered in `docs`.
fn problem_with(
    conn: &Connection,
    item: ItemId,
    docs: &mut HashMap<PathBuf, SyncDoc>,
) -> Result<Option<String>> {
    if binding::serializer_for(conn, item)?.as_deref() != Some("tasks") {
        return Ok(None);
    }
    let Some(bound) = binding::get(conn, item)? else {
        return Ok(None);
    };
    let Some(file) = binding::file_of(conn, &bound.uri)? else {
        return Ok(None);
    };
    // Nothing keeps a uri to one item, and the assembly below finds a line by uri: bound onto a uri
    // another task holds, this task's line would be judged by that task's.
    let holders: i64 = conn
        .prepare_cached("SELECT count(*) FROM bindings WHERE uri = ?1")?
        .query_row([&bound.uri], |r| r.get(0))?;
    if holders > 1 {
        return Ok(Some(format!(
            "its binding `{}` is already another task's line",
            bound.uri
        )));
    }
    let path = PathBuf::from(file);
    let Some((mount_ns, mount)) = mount::covering(conn, &path, Some("tasks"))? else {
        return Ok(None);
    };
    let Some(dir) = mount.backing_uri.strip_prefix("file://") else {
        return Ok(None);
    };
    let ctx = Ctx {
        mount_ns,
        dir: PathBuf::from(dir.trim_end_matches('/')),
        sync_mode: mount.sync_mode,
        conflict_policy: mount.conflict_policy,
        serializer: "tasks".to_owned(),
    };
    let bare = file_uri(&path);
    let local = local_of(&bare, &bound.uri);
    let journal = sync_state::get(conn, &bare)?;
    let kb = match docs.entry(path.clone()) {
        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(assemble_kb_doc(conn, &ctx, &path, &bare, journal.as_ref())?)
        }
    };
    let Some(line) = kb.items.iter().find(|i| i.local_id == local) else {
        return Ok(None);
    };
    let deps: Vec<String> = kb
        .edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::DependsOn && e.src == local)
        .map(|e| e.dst.clone())
        .collect();
    Ok(crate::task_line_problem(line, &deps))
}

/// Load the mount configuration into an owned [`Ctx`].
fn load_ctx(db: &Db, mount_ns: &str) -> Result<Ctx> {
    let path = mount_ns.to_owned();
    db.read_with::<Ctx, Error, _>(move |conn| {
        let ns_id = ns::get(conn, &path)?
            .ok_or_else(|| Error::Types(TypeError::NotFound(format!("namespace `{path}`"))))?;
        let m = mount::get(conn, ns_id)?
            .ok_or_else(|| Error::Types(TypeError::NotFound(format!("mount at `{path}`"))))?;
        let dir = m.backing_uri.strip_prefix("file://").ok_or_else(|| {
            Error::Types(TypeError::Validation(format!(
                "mount `{path}` backing uri `{}` is not a file:// path",
                m.backing_uri
            )))
        })?;
        Ok(Ctx {
            mount_ns: path.clone(),
            dir: PathBuf::from(dir),
            sync_mode: m.sync_mode,
            conflict_policy: m.conflict_policy,
            serializer: m.serializer,
        })
    })
}

/// The mount's `(include_glob, exclude_glob)`.
fn read_globs(db: &Db, mount_ns: &str) -> Result<(Option<String>, Option<String>)> {
    let path = mount_ns.to_owned();
    let m = db.read(move |conn| {
        let ns_id = ns::get(conn, &path)?;
        match ns_id {
            Some(id) => mount::get(conn, id),
            None => Ok(None),
        }
    })?;
    Ok(m.map_or((None, None), |m| (m.include_glob, m.exclude_glob)))
}

/// The directories of the `file://` mounts nested below this one: every other mount whose backing
/// directory is strictly inside this mount's. Judged by the backing uri alone — where a mount's
/// files are — never by where its items are homed, which a move or an undo can change.
fn nested_dirs(db: &Db, ctx: &Ctx) -> Result<Vec<PathBuf>> {
    let dir = ctx.dir.clone();
    Ok(db.read(move |conn| {
        Ok(mount::all(conn)?
            .into_iter()
            .filter_map(|(_, m)| {
                m.backing_uri
                    .strip_prefix("file://")
                    .map(|d| PathBuf::from(d.trim_end_matches('/')))
            })
            .filter(|d| d != &dir && d.starts_with(&dir))
            .collect())
    })?)
}

/// **The one rule for nested mounts:** a path under a nested mount's directory belongs to that mount,
/// and the mount above never reconciles, discovers, settles or watches it. A repo's root `document`
/// mount over a checkout holding a `tasks` mount further down otherwise read the task file with the
/// wrong serializer whenever its globs or its bindings reached it, and reported a conflict on every
/// sync. [`Filter::accepts`], [`Filter::accepts_bound`], [`bound_paths`] and [`settle_out_of_scope`]
/// all ask it, so the full sync, the watcher's `sync_paths` and the database pass agree.
fn owned_by_nested(nested: &[PathBuf], path: &Path) -> bool {
    nested.iter().any(|d| path.starts_with(d))
}

/// The mount's compiled include/exclude globs, and the directories of the mounts nested below it.
#[derive(Clone)]
struct Filter {
    include: Option<GlobMatcher>,
    exclude: Option<GlobMatcher>,
    nested: Vec<PathBuf>,
}

impl Filter {
    /// The filter of the mount `ctx` names: its globs, and the mounts nested below it.
    fn for_mount(db: &Db, ctx: &Ctx) -> Result<Self> {
        let mut filter = Self::build(&read_globs(db, &ctx.mount_ns)?)?;
        filter.nested = nested_dirs(db, ctx)?;
        Ok(filter)
    }

    fn build(globs: &(Option<String>, Option<String>)) -> Result<Self> {
        let compile = |g: &Option<String>| -> Result<Option<GlobMatcher>> {
            Ok(g.as_ref()
                .map(|g| Glob::new(g))
                .transpose()?
                .map(|g| g.compile_matcher()))
        };
        Ok(Self {
            include: compile(&globs.0)?,
            exclude: compile(&globs.1)?,
            nested: Vec::new(),
        })
    }

    /// Whether `path` belongs to a mount nested below this one ([`owned_by_nested`]).
    fn nested_owns(&self, path: &Path) -> bool {
        owned_by_nested(&self.nested, path)
    }

    /// Whether an absolute `path` under `dir` is in scope.
    fn accepts(&self, dir: &Path, path: &Path) -> bool {
        if !path.starts_with(dir) || self.nested_owns(path) {
            return false;
        }
        let rel = rel_str(dir, path);
        self.include.as_ref().is_none_or(|m| m.is_match(&rel))
            && !self.exclude.as_ref().is_some_and(|m| m.is_match(&rel))
            && !is_temp(path)
    }

    /// Like [`Self::accepts`] but ignoring `include` — for already-bound files.
    fn accepts_bound(&self, dir: &Path, path: &Path) -> bool {
        path.starts_with(dir)
            && !self.nested_owns(path)
            && !self
                .exclude
                .as_ref()
                .is_some_and(|m| m.is_match(rel_str(dir, path)))
            && !is_temp(path)
    }
}

/// Whether `path` is one of `nofollow::write`'s temporary files, which sync never takes up: an
/// interrupted write leaves one, and importing it duplicated every task in the file it was replacing.
fn is_temp(path: &Path) -> bool {
    path.file_name()
        .is_some_and(jkb_core::nofollow::is_temp_name)
}

/// Whether `path` is a directory itself, not following a symlink at its leaf (a link is
/// [`through_link`]'s question). A path that cannot be read, including one just deleted, is not.
fn is_dir_nofollow(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

/// Whether `path` (under `dir`) is reached through a symlink below the mount directory.
///
/// Asked of paths nothing is bound to, by the watch filter and by the full sync's out-of-scope sweep
/// (which settles such a row, since `discover` never yields it). The watcher no longer follows links,
/// but an event can still name such a path, and reconciling one only to have `nofollow` refuse it
/// wrote a `needs_attention` row per event for files outside the mount. A **bound** file reached
/// through a link is reconciled, never skipped — `nofollow` refuses it and the journal names the link,
/// where skipping it had the full sync's out-of-scope sweep settle its row to `ok` and the file stop
/// syncing with nothing reported. A full sync's walk needs no such check: `WalkDir` does not follow
/// links, so every path it yields is link-free below the (canonical) mount directory.
fn through_link(dir: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(dir) else {
        return false;
    };
    let mut at = dir.to_path_buf();
    rel.components().any(|component| {
        at.push(component);
        // A component that does not exist yet (a file about to be created) is not a link.
        std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink())
    })
}

/// The set of files to reconcile: those on disk matching the globs, unioned with the
/// backing files of items already bound under the mount. Binding uris may carry a
/// `#<local_id>` fragment (multi-item files), so they are stripped back to the file
/// path and deduplicated (design D24 — one file, many item bindings).
fn discover(db: &Db, ctx: &Ctx, filter: &Filter) -> Result<Vec<PathBuf>> {
    let mut set: BTreeSet<PathBuf> = BTreeSet::new();

    for entry in WalkDir::new(&ctx.dir)
        .into_iter()
        .filter_map(std::result::Result::ok)
    {
        if entry.file_type().is_file() && filter.accepts(&ctx.dir, entry.path()) {
            set.insert(entry.path().to_path_buf());
        }
    }

    for path in bound_paths(db, ctx)? {
        if filter.accepts_bound(&ctx.dir, &path) {
            set.insert(path);
        }
    }

    Ok(set.into_iter().collect())
}

/// Every **file** the KB already syncs under this mount, deduplicated.
///
/// The one place binding uris are turned into paths. There were verbatim copies at each call
/// site — [`discover`] and [`settle_out_of_scope`] today — each running its own read and its own
/// `strip_prefix`/`split_once` parsing, so whoever adds percent-encoding or a second fragment
/// form would have to find every one of them, and a caller left behind sees a different set of
/// synced files from the rest of the engine.
///
/// Deduplicated per file, not per binding: the `tasks` serializer binds one uri per checkbox
/// line, so a file with 262 tasks yielded 262 identical paths to whatever came next.
///
/// A file under a mount nested below this one is that mount's ([`owned_by_nested`]), whatever
/// namespace its items are homed in.
fn bound_paths(db: &Db, ctx: &Ctx) -> Result<BTreeSet<PathBuf>> {
    let nested = nested_dirs(db, ctx)?;
    let mount_ns = ctx.mount_ns.clone();
    Ok(db.read(move |conn| {
        let mut out = BTreeSet::new();
        for uri in binding::synced_uris_under(conn, &mount_ns)? {
            if let Some(path) = binding::file_of(conn, &uri)? {
                let path = PathBuf::from(path);
                if !owned_by_nested(&nested, &path) {
                    out.insert(path);
                }
            }
        }
        Ok(out)
    })?)
}

/// The journal's explanation for `path`, when it has one — the reason a reconcile refused.
fn outcome_reason(db: &Db, path: &Path) -> Result<Option<String>> {
    let uri = file_uri(path);
    Ok(db
        .read(move |conn| sync_state::get(conn, &uri))?
        .filter(|j| j.status != "ok")
        .and_then(|j| j.parse_error))
}

/// Reconcile a single file within the current transaction.
fn reconcile(
    conn: &Connection,
    meta: &WriteMeta,
    ctx: &Ctx,
    path: &Path,
    disk_bytes: Option<Vec<u8>>,
    warnings: &mut Vec<String>,
) -> Result<Outcome> {
    let mut cycles = Vec::new();
    let outcome = reconcile_sides(conn, meta, ctx, path, disk_bytes, warnings, &mut cycles)?;
    // A parked need left parked because it would close a cycle is judged on the store the pass
    // starts from, and an import can drop it (the disk edit that breaks the cycle) or park one
    // (`apply_doc`, for a `needs:` the disk declares that closes a cycle through an edge the file
    // does not own), so the warning is judged again on the store the import left. Only then: the
    // common pass reads nothing more.
    if brought_items_in(outcome) {
        let bare_uri = file_uri(path);
        let journal = sync_state::get(conn, &bare_uri)?;
        cycles = assemble_kb_doc_parts(conn, ctx, path, &bare_uri, journal.as_ref())?
            .1
            .warnings;
    }
    warnings.extend(cycles);
    Ok(outcome)
}

/// [`reconcile`], with the warnings for parked needs left parked because they would close a cycle
/// in `cycles`, judged on the store the pass started from.
// A linear pipeline — read disk, assemble KB, decide direction, act — ending in one arm per
// direction. Splitting it further would mean threading the same seven parameters through more
// helpers than it saves; the stages that carry real logic (`decide_direction`, `export_or_skip`)
// are already extracted and separately testable.
#[allow(clippy::too_many_lines)]
fn reconcile_sides(
    conn: &Connection,
    meta: &WriteMeta,
    ctx: &Ctx,
    path: &Path,
    // The bytes the archive already read and stored, so the version reconciled is exactly the
    // version preserved. Reading the file again here left a window in which a save could land
    // between the two reads and be overwritten with only the older bytes archived.
    disk_bytes: Option<Vec<u8>>,
    // Filled with the disk parse's warnings, for the file's `FileResult`.
    warnings: &mut Vec<String>,
    cycles: &mut Vec<String>,
) -> Result<Outcome> {
    let bare_uri = file_uri(path);
    let (ser_name, serializer) = resolve_serializer(conn, ctx, &bare_uri)?;
    let journal = sync_state::get(conn, &bare_uri)?;
    // A row written before D45 has its structure in the namespace tree, not here. Populate it
    // ONCE, from the file's own base blob (or the file on disk) — both are per-file by
    // construction, unlike the pre-D39 directory namespace, which is shared by every file in the
    // directory and whose ambiguity is what seven earlier guards failed to resolve.
    //
    // Placed before the quarantine early-return below, or a file that fails to parse would never
    // be populated at all.
    let journal = populate_document(conn, meta, &bare_uri, serializer.as_ref(), path, journal)?;
    let base_hash = journal.as_ref().and_then(|j| j.last_synced_hash.clone());

    // Parse the disk side (if the file exists). A quarantining serializer turns a parse
    // failure into a journal flag instead of a hard error, protecting last-good items.
    let disk = if let Some(bytes) = disk_bytes {
        match serializer.parse_with_warnings(&bytes) {
            Ok((doc, raised)) => {
                *warnings = raised;
                Some((bytes, doc))
            }
            Err(e) => {
                if serializer.quarantine_on_parse_error() {
                    return quarantine(
                        conn,
                        meta,
                        &bare_uri,
                        &ser_name,
                        &bytes,
                        &e,
                        journal.as_ref(),
                    );
                }
                return Err(e);
            }
        }
    } else {
        None
    };

    // Everything the reconcile helpers need about this file, bundled once. `snapshot` is the
    // bytes read above — the single authoritative answer to "what did this pass see on disk",
    // which the write seam re-checks before overwriting.
    let f = FileCtx {
        ctx,
        path,
        bare_uri: &bare_uri,
        ser_name: &ser_name,
        serializer: serializer.as_ref(),
        journal: journal.as_ref(),
        snapshot: disk.as_ref().map(|(bytes, _)| bytes.as_slice()),
    };

    // Assemble the KB side and render it, so we can hash it against the base.
    // A parked `needs:^id` this file now defines becomes the dependency it names, here and in the
    // store, before anything is decided from the KB side (see `assemble_kb_doc_parts`).
    let (kb_doc, resolution) = assemble_kb_doc_parts(conn, ctx, path, &bare_uri, journal.as_ref())?;
    record_resolved_needs(conn, meta, &resolution.heals)?;
    *cycles = resolution.warnings;
    let kb_bytes = serializer.render(&kb_doc)?;
    let kb_hash = hash(&kb_bytes);

    let Some((disk_bytes, disk_doc)) = disk.as_ref() else {
        return export_or_skip(conn, meta, &f, &kb_doc);
    };

    let disk_hash = hash(disk_bytes);

    // First sight of this file (no journal row yet).
    if journal.is_none() {
        if ctx.imports() {
            return finish_import(conn, meta, &f, disk_doc, Outcome::Created);
        }
        return export_or_skip(conn, meta, &f, &kb_doc);
    }

    // The KB contributes nothing to a file that still declares items. Whatever the direction
    // machinery would conclude from the hashes, the disk is the good copy — that is this guard's
    // own reasoning — so import it where the mount can, and refuse to write where it cannot.
    //
    // Decided **here, above the direction dispatch**, because every arm below gets it wrong on
    // its own and each would need its own gate:
    //
    // - `(false, true)` exports, blanking the file; on an import-only mount it instead `Skipped`
    //   and left the KB permanently empty while reporting nothing at all.
    // - The three-way arm refused *before* `apply_doc`, so the refusal blocked the very import
    //   that heals — and since a refusal never advances the base, the next sync re-entered the
    //   same arm. Refused, refused, refused, while the message recommended an edit that could not
    //   work because the edit is what routes the file into that arm.
    //
    // One condition above all of them replaces a gate in each, which is the whole point: the
    // previous placement could only ever *refuse*, and refusing is the wrong answer on two of the
    // three mount modes.
    if let Some(reason) = wholesale_loss(&kb_doc, disk_doc) {
        // ...but an empty *document* is not proof of an empty *store*. `assemble_kb_doc` also
        // omits an item that is still bound and merely lost its primary placement, so a file whose
        // items are ALL in that state renders empty and looks identical to one whose items are
        // gone. A `document` mount is one item per file, so any single dropped placement gets
        // there. The two need opposite handling and the difference is only visible in the store:
        //
        // - still bound → `jkb undo` after a re-home. The items and their edits are alive; the
        //   remedy is one command (`jkb task place <uid> <ns> --home`) and importing over them
        //   would overwrite content, status and priority from disk, destroying un-exported work.
        //   Fall through, and `finish_export`'s `dropped_items` refuses with that remedy on every
        //   mount mode — as it did before this guard was hoisted above the dispatch.
        // - nothing bound → the items really are gone, and re-reading the file is the recovery.
        //
        // So the emptiness question is asked of the store as well as of the document.
        let still_bound = dropped_items(
            conn,
            &bare_uri,
            serializer.as_ref(),
            journal.as_ref(),
            Some(disk_doc),
        )?;
        if still_bound.is_empty() {
            if ctx.imports() {
                return finish_import(conn, meta, &f, disk_doc, Outcome::Imported);
            }
            flag(
                conn,
                meta,
                &bare_uri,
                &ser_name,
                journal.as_ref(),
                Flag::Blocked(&reason),
            )?;
            return Ok(Outcome::Refused);
        }
    }

    let (disk_changed, kb_changed, base_doc) = decide_direction(
        conn,
        serializer.as_ref(),
        journal.as_ref(),
        base_hash.as_deref(),
        Sides {
            disk: (disk_doc, &disk_hash),
            kb: (&kb_bytes, &kb_hash),
        },
    )?;
    let was_flagged = journal.as_ref().is_some_and(|j| j.status != "ok");

    match (disk_changed, kb_changed) {
        (false, false) => {
            // Nothing changed in substance. If either side's bytes are not what today's
            // serializer renders, settle that skew ONCE rather than re-deriving it on every
            // future sync: a stale base means the byte fast path can never hit again, so an
            // upgraded serializer would leave a permanent per-file cost behind it.
            let stale = base_hash.as_deref() != Some(kb_hash.as_str())
                || base_hash.as_deref() != Some(disk_hash.as_str());
            if stale && ctx.exports() {
                // The three renderings are equal here by construction (that is what
                // `(false, false)` means), so writing `kb_bytes` cannot change the document —
                // only its formatting.
                if kb_bytes != *disk_bytes {
                    write_file(path, &kb_bytes, Some(disk_bytes))?;
                }
                mark_ok(
                    conn,
                    meta,
                    &bare_uri,
                    &ser_name,
                    &kb_hash,
                    &kb_bytes,
                    journal.as_ref().and_then(|j| j.document.as_deref()),
                )?;
                return Ok(Outcome::Normalized);
            }
            if was_flagged {
                // A previously quarantined/conflicted file is now clean again.
                mark_ok(
                    conn,
                    meta,
                    &bare_uri,
                    &ser_name,
                    &kb_hash,
                    &kb_bytes,
                    journal.as_ref().and_then(|j| j.document.as_deref()),
                )?;
            }
            Ok(Outcome::UpToDate)
        }
        (true, false) => finish_import(conn, meta, &f, disk_doc, Outcome::Imported),
        (false, true) => finish_export(conn, meta, &f, &kb_doc, Some(disk_doc)),
        (true, true) => three_way_resolve(
            conn,
            meta,
            &f,
            disk_doc,
            &kb_doc,
            &base_doc.unwrap_or_default(),
        ),
    }
}

/// Nothing can be imported (the file is gone, or the mount is export-only). If the KB still
/// has items bound to this path, export to write it — that covers a previously-synced file
/// deleted on disk and a KB-created binding not yet written (`task add --sync`). Otherwise
/// there is nothing to reconcile.
#[allow(clippy::too_many_arguments)]
/// There is no importable disk document for this file — either it is absent, or the mount does
/// not import and has no journal row yet. Export the KB side if the mount exports, else skip.
///
/// `disk` is what the pass actually read: `None` when the file is absent, `Some(bytes)` when it
/// exists but was not imported. It has to be threaded through as the export's snapshot, and
/// getting that wrong is not cosmetic — this function was once named for the absent case alone
/// and hardcoded `None`, so the export-only first sight of an EXISTING file told `write_file` to
/// expect no file at all. The write seam then refused with "changed on disk while it was being
/// synced": a failure where an export was correct, and a false account of why.
fn export_or_skip(
    conn: &Connection,
    meta: &WriteMeta,
    f: &FileCtx<'_>,
    kb_doc: &SyncDoc,
) -> Result<Outcome> {
    let FileCtx {
        ctx,
        path,
        bare_uri,
        ser_name,
        serializer,
        journal,
        snapshot,
    } = *f;
    let _ = (path, bare_uri, ser_name, serializer, journal, snapshot);
    // The emptiness test below is what makes THIS route wholesale-safe, and it is load-bearing
    // rather than an optimisation. `wholesale_loss` sits above the direction dispatch in
    // `reconcile`, which is *after* both of this function's call sites, so it does not cover them
    // — and this arm is reached only when the file is absent or has never been synced, where an
    // empty KB side is nothing to write rather than something to refuse. Without the test an
    // absent file with an empty KB side would be *created* empty by the export below.
    if ctx.exports() && !kb_doc.items.is_empty() {
        // No disk document to compare against, so expectation falls back to the base.
        return finish_export(conn, meta, f, kb_doc, None);
    }
    Ok(Outcome::Skipped)
}

/// The two sides a direction decision compares against the base.
#[derive(Clone, Copy)]
struct Sides<'a> {
    /// The parsed disk document and its raw byte hash.
    disk: (&'a SyncDoc, &'a str),
    /// The rendered KB bytes and their hash.
    kb: (&'a [u8], &'a str),
}

/// Decide which side(s) changed, and return the parsed base alongside so a three-way merge
/// does not have to load it twice.
///
/// The comparison is between **documents, not bytes**. `kb` bytes are what *today's*
/// serializer renders; the stored base is bytes some earlier version of it wrote. Comparing
/// those directly conflates "the content changed" with "the renderer changed" — and the
/// second manufactures a phantom edit on every file in a mount at once, which has silently
/// exported over real work and, where the disk had also moved, produced a wall of conflicts
/// that were not conflicts. Re-rendering the base through today's serializer puts every side
/// in the same vocabulary, so only genuine differences survive.
///
/// Byte equality stays the fast path: identical bytes cannot be a changed document, so a
/// settled file still costs two hashes and no parse.
fn decide_direction(
    conn: &Connection,
    serializer: &dyn SyncSerializer,
    journal: Option<&sync_state::SyncState>,
    base_hash: Option<&str>,
    sides: Sides<'_>,
) -> Result<(bool, bool, Option<SyncDoc>)> {
    let (disk_doc, disk_hash) = sides.disk;
    let (kb_bytes, kb_hash) = sides.kb;
    let disk_bytes_differ = base_hash != Some(disk_hash);
    let kb_bytes_differ = base_hash != Some(kb_hash);
    if !disk_bytes_differ && !kb_bytes_differ {
        return Ok((false, false, None));
    }

    // A base that no longer parses compares as bytes, like a missing one, rather than failing the
    // file: the KB can export text its own parser refuses (a parked `needs:^id` on each of two tasks
    // naming the other is an in-file cycle once both are in the file), and the disk edit that breaks
    // the cycle is the remedy, which a failed reconcile would never import.
    let base_doc = load_base_bytes(conn, journal)?.and_then(|bytes| serializer.parse(&bytes).ok());
    match &base_doc {
        Some(doc) => {
            let canonical = serializer.render(doc)?;
            Ok((
                serializer.render(disk_doc)? != canonical,
                kb_bytes != canonical,
                base_doc,
            ))
        }
        // No base document to compare against: the blob is gone (a journal predating the
        // blob store, or one whose blob was pruned). The byte comparison is then all the
        // information there is.
        None => Ok((disk_bytes_differ, kb_bytes_differ, None)),
    }
}

/// Resolve the effective serializer for a file: a per-file `bindings.serializer`
/// override if any item bound to this file carries one, else the mount's (design D24).
fn resolve_serializer(
    conn: &Connection,
    ctx: &Ctx,
    bare_uri: &str,
) -> Result<(String, Box<dyn SyncSerializer>)> {
    let mut name = ctx.serializer.clone();
    let uris = binding::synced_uris_for_file(conn, bare_uri)?;
    if let Some(first) = uris.first() {
        if let Some(id) = binding::item_for_uri(conn, first)? {
            if let Some(over) = binding::get(conn, id)?.and_then(|b| b.serializer) {
                name = over;
            }
        }
    }
    let serializer = resolve(&name)?;
    Ok((name, serializer))
}

/// Import `doc` into the KB, write the canonical rendered bytes back if they differ
/// from what is on disk (persisting minted `^ids`), and record the base + journal.
#[allow(clippy::too_many_arguments)]
fn finish_import(
    conn: &Connection,
    meta: &WriteMeta,
    f: &FileCtx<'_>,
    doc: &SyncDoc,
    outcome: Outcome,
) -> Result<Outcome> {
    let FileCtx {
        ctx,
        path,
        bare_uri,
        ser_name,
        serializer,
        journal,
        snapshot,
    } = *f;
    let disk_bytes = snapshot.unwrap_or_default();
    let _ = journal;
    if !ctx.imports() {
        return Ok(Outcome::Skipped);
    }
    let Applied { items, doc } = apply_doc(conn, meta, f, doc)?;
    let rendered = serializer.render(&doc)?;
    // Persist identity / normalization back to disk (the rendered form is authoritative). On an
    // import-only mount too: a minted `^id` is the line's identity, and without it on disk a line
    // retitled there would read as a new task beside a cancelled one (file-sync, "Stable in-file
    // identity"; kept by the operator's decision for repo onboarding).
    if rendered != disk_bytes {
        // `snapshot`, not `Some(disk_bytes)`: they differ exactly when the file was absent,
        // where the first says "expect nothing there" and the second "expect an empty file".
        // Constructing a snapshot at the call site is what this refactor exists to stop.
        write_file(path, &rendered, snapshot)?;
    }
    // An import is one of the two ways a file's structure legitimately changes, so this is
    // where the journal learns it (D45.4).
    settle(
        conn,
        meta,
        bare_uri,
        ser_name,
        &rendered,
        &items,
        Some(&document_json(&doc)),
    )?;
    Ok(outcome)
}

/// Export the KB side to the file and record the base + journal.
///
/// Takes the **document**, not the bytes, and renders it here. Every export therefore writes the
/// render of the document the guard below just judged; there is no way for a caller to have
/// judged one thing and written another. That was not hypothetical — the guard's whole job is to
/// vet what reaches `write_file`, and it was reading live bindings while the bytes came from
/// somewhere else entirely (design D45.5).
#[allow(clippy::too_many_arguments)]
fn finish_export(
    conn: &Connection,
    meta: &WriteMeta,
    f: &FileCtx<'_>,
    kb_doc: &SyncDoc,
    expected: Option<&SyncDoc>,
) -> Result<Outcome> {
    let FileCtx {
        ctx,
        path,
        bare_uri,
        ser_name,
        serializer,
        journal,
        snapshot,
    } = *f;
    if !ctx.exports() {
        return Ok(Outcome::Skipped);
    }

    // The guard lives HERE, not at the call site, because two other callers reach this function
    // — `export_or_skip` and `three_way_resolve`'s `kb_wins` — and a guard at the `(false, true)`
    // arm would let both past (design D45.5).
    if let Some(reason) = export_blocker(conn, f, expected)? {
        flag(
            conn,
            meta,
            bare_uri,
            ser_name,
            journal,
            Flag::Blocked(&reason),
        )?;
        return Ok(Outcome::Refused);
    }

    let kb_bytes = &serializer.render(kb_doc)?;
    write_file(path, kb_bytes, snapshot)?;
    let resolved = current_bindings(conn, bare_uri)?;
    // An export CARRIES the structure forward rather than authoring it: `apply_doc` is the only
    // writer of a file's structure, and an export does not call it. That is the property the
    // whole model buys (D45.4).
    let document = journal.and_then(|j| j.document.clone());
    settle(
        conn,
        meta,
        bare_uri,
        ser_name,
        kb_bytes,
        &resolved,
        document.as_deref(),
    )?;
    Ok(Outcome::Exported)
}

/// Why this file must not be written from the KB side, or `None` if it may be.
///
/// Two conditions, both of which pass-10 review found the first version missing:
///
/// 1. **Items would vanish.** See [`dropped_items`].
/// 2. **The structure is unknown while the file has content.** [`dropped_items`] alone returns
///    "nothing dropped" when there is no base document, which made the guard *vacuous* on the
///    `export_or_skip` path: a file that exists on disk but has never been imported has no journal
///    document, so `assemble_kb_doc` yields no layout and no sections, and the export wrote a
///    headerless, prose-free dump over it. "No base" means unconstrained only when there is also
///    nothing on disk to lose.
///
/// The third — *the KB contributes nothing at all* — is [`wholesale_loss`], and it is deliberately
/// **not** here. Here it could only refuse, and on a mount that can import, refusing is the wrong
/// answer: it blocks the import that heals. It runs in [`reconcile`] above the direction dispatch
/// instead. It covers the arms below that dispatch, **not** [`export_or_skip`], which runs earlier
/// and carries its own emptiness test for that reason.
///
/// Both conditions here read the store, and the store is what the incidents this guards against
/// damage. That is the limitation `wholesale_loss` exists to cover, and the reason it judges
/// documents rather than bindings.
fn export_blocker(
    conn: &Connection,
    f: &FileCtx<'_>,
    disk_doc: Option<&SyncDoc>,
) -> Result<Option<String>> {
    let FileCtx {
        ctx,
        path,
        bare_uri,
        ser_name,
        serializer,
        journal,
        snapshot,
    } = *f;
    let _ = (ser_name, snapshot);
    let dropped = dropped_items(conn, bare_uri, serializer, journal, disk_doc)?;
    if !dropped.is_empty() {
        // Name the items by their real uid, LOOKED UP rather than derived. A sync-created item's
        // uid happens to be its binding uri, but one created by `jkb task add --sync` keeps its
        // `task:<slug>` uid and is merely *bound* to the file — so deriving the uri produced a
        // `jkb task place <uid>` line that fails as typed for exactly those tasks, and in the
        // file-is-gone branch that was the only remedy on offer.
        let uids = uids_of(conn, bare_uri, &dropped)?;
        // The remedy depends on whether there is a file to edit. Naming the on-disk fix for a
        // file that is gone is advice nobody can follow.
        let remedy = if path.exists() {
            "Restore their primary placements (`jkb task place <uid> <ns> --home`), or delete \
             their lines from the file if the items are meant to go."
        } else {
            "This file is gone from disk, so restore their primary placements \
             (`jkb task place <uid> <ns> --home`) — there is no line to delete."
        };
        return Ok(Some(format!(
            "{} item(s) bound to this file are missing from the assembled document ({}). \
             Exporting would delete their lines, so nothing was written. Their placements are \
             gone — `jkb undo` after a re-home does this. {remedy}",
            uids.len(),
            uids.join(", ")
        )));
    }
    // Only for a mount that can import. On an export-only mount the file is a projection of the
    // KB and there is no import to recover through, so refusing would wedge it on every run
    // while telling the user to perform an operation the mount's mode forbids.
    let structure_known = journal.and_then(|j| j.document.as_deref()).is_some();
    let disk_has_content = jkb_core::nofollow::read(path)
        .ok()
        .flatten()
        .is_some_and(|b| !b.trim_ascii().is_empty());
    if ctx.imports() && !structure_known && disk_has_content {
        return Ok(Some(
            "this file has content on disk but no recorded structure, so exporting would write \
             a headerless, prose-free render over it. Nothing was written. Sync it once from \
             disk (an import) before exporting."
                .to_owned(),
        ));
    }
    Ok(None)
}

/// The seam guard: the export would delete **every** item line the file declares, because the
/// document assembled from the KB has none at all.
///
/// D45 states the single mechanism behind every sync data-loss incident this project has had — *an
/// unverified KB render reached `write_file`*. Each incident was then fixed at its route: pass 21
/// at `finish_export`'s `(false, true)` arm, pass 22 at `three_way_resolve`'s `!ctx.imports()` arm.
/// Both fixes were correct and neither was the last one, because the routes are not the cause.
///
/// This is the same question asked of the **two documents** — the KB's and the one just parsed off
/// disk — rather than of the store. That matters because the store is what the incidents damage:
/// `jkb undo` of a sync deletes the items *and* their bindings, so [`dropped_items`], which walks
/// bindings, correctly reports that nothing was dropped. There is nothing left to drop. One
/// condition covers undo, `jkb item rm`, a half-applied migration, an emptied binding table, and
/// whatever produces the same shape next.
///
/// **Detecting it is not the same as refusing it.** [`reconcile`] calls this above the direction
/// dispatch and then decides by mount mode: a mount that can import re-imports the file, because
/// the disk being the good copy is this function's own premise; only an export-only mount, which
/// has no way to read the file back, refuses. Sited inside [`export_blocker`] the answer was
/// always "refuse", which protected the file and left the KB permanently empty.
///
/// **Not** a general "fewer items than the disk" rule. On an export-only mount the file is a
/// projection and hand-added lines are legitimately removed; on any mount, deleting the last task
/// in a file is an ordinary edit. The distinguishable case is *total* loss: a file that declares
/// items against a KB side that declares none is not an edit anyone made.
///
/// **Pure, and reads nothing.** [`dropped_items`] falls back to the stored base when there is no
/// disk document; this deliberately does not. A guard whose thesis is *do not trust the store*
/// should not need the store to decide — and its one caller has a parsed disk document by
/// construction, because a file that is absent or unparsed never reaches the dispatch this sits
/// above. It took an `Option` while it lived at the export seam, where one caller had no disk
/// document; after the move that argument could only ever be `Some`, so it is gone rather than
/// left as an input no code path can produce.
fn wholesale_loss(kb_doc: &SyncDoc, disk_doc: &SyncDoc) -> Option<String> {
    if !kb_doc.items.is_empty() {
        return None;
    }
    let declared = disk_doc.items.len();
    if declared == 0 {
        return None;
    }
    // Written for the one caller that surfaces it: an export-only mount, which cannot heal
    // itself. A mount that imports never sees this text, because it re-imports instead.
    Some(format!(
        "this file declares {declared} item(s) and the KB side of it has none, so exporting would \
         delete every one of their lines. Nothing was written, and this mount cannot import, so \
         it cannot recover on its own. The file on disk is still the good copy: re-read it with \
         `jkb mount create <ns> <dir> --mode bidirectional` followed by `jkb sync <ns>`, or if \
         the items really were meant to go, delete the file."
    ))
}

/// The real `items.uid` for each `local_id`, falling back to the binding uri if the row is gone.
fn uids_of(conn: &Connection, bare_uri: &str, locals: &[String]) -> Result<Vec<String>> {
    let bound = existing_by_local(conn, bare_uri)?;
    let mut out = Vec::with_capacity(locals.len());
    for local in locals {
        let uid = match bound.get(local) {
            Some(id) => item::get(conn, *id)?.map(|m| m.uid),
            None => None,
        };
        out.push(uid.unwrap_or_else(|| item_uri(bare_uri, local)));
    }
    Ok(out)
}

/// Items the base declared, whose binding still exists, that `assemble_kb_doc` would silently
/// drop — the `local_id`s whose lines an export is about to delete.
///
/// `assemble_kb_doc` skips any bound item with no row **or no primary placement**
/// (engine.rs, `build_sync_item`'s guard), and the export arm then writes that render over the
/// file. It is reachable through a documented verb: `placement::set_primary` logs the old
/// primary's removal as `op="delete"` on `placements`, which has no inverse, while the
/// replacement is an invertible `insert` — so `jkb undo` after any re-home leaves the item with
/// no primary placement at all.
///
/// Deliberately NOT a constraint on KB-owned state: an item deleted in the KB loses its binding
/// and is legitimately absent.
fn dropped_items(
    conn: &Connection,
    bare_uri: &str,
    serializer: &dyn SyncSerializer,
    journal: Option<&sync_state::SyncState>,
    disk_doc: Option<&SyncDoc>,
) -> Result<Vec<String>> {
    // What the file is EXPECTED to contain: the disk document when we have one, and only the
    // base when the file is gone.
    //
    // Judging from the base alone made a refusal unclearable, which is the wedge this was
    // written to avoid: the message says "delete the line", the user deletes it, and every later
    // reconcile re-read the *base* — where the item still is — and refused again, so the edit
    // was never imported. An item absent from disk is one the user removed; `apply_doc` detaches
    // it, which is correct and is not a drop.
    let owned;
    let expected = match disk_doc {
        Some(doc) => doc,
        None => match load_base_doc(conn, journal, serializer)? {
            Some(doc) => {
                owned = doc;
                &owned
            }
            // Never synced and no disk document: nothing was ever declared, nothing can be lost.
            None => return Ok(Vec::new()),
        },
    };
    let bound = existing_by_local(conn, bare_uri)?;
    let declared: Vec<(String, ItemId)> = expected
        .items
        .iter()
        .filter_map(|it| bound.get(&it.local_id).map(|id| (it.local_id.clone(), *id)))
        .collect();
    if declared.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<ItemId> = declared.iter().map(|(_, id)| *id).collect();
    let rows = item_rows_for(conn, &ids)?;
    let placements = primary_placements_for(conn, &ids)?;
    Ok(declared
        .into_iter()
        .filter(|(_, id)| !rows.contains_key(id) || !placements.contains_key(id))
        .map(|(local, _)| local)
        .collect())
}

/// Fill in a journal row's `document` if it predates D45, returning the row as it now stands.
///
/// Sources, in order, both per-file: the base blob (the exact bytes this file last synced), then
/// the file on disk. Deliberately **not** the namespace metadata — the post-D39 file namespace
/// does not exist on a legacy store, and the pre-D39 directory namespace is shared, so reading it
/// is the `openspec` collapse restated as a migration.
///
/// A row with no base and no readable file is left alone: it has never synced, so there is no
/// structure to recover and the export path treats it as unconstrained.
fn populate_document(
    conn: &Connection,
    meta: &WriteMeta,
    bare_uri: &str,
    serializer: &dyn SyncSerializer,
    path: &Path,
    journal: Option<sync_state::SyncState>,
) -> Result<Option<sync_state::SyncState>> {
    let Some(row) = journal else {
        return Ok(None);
    };
    if row.document.is_some() {
        return Ok(Some(row));
    }
    let recovered = match load_base_doc(conn, Some(&row), serializer) {
        Ok(Some(doc)) => Some(doc),
        // A base that will not parse is not a reason to abort the whole run; fall through to the
        // file, and if that fails too the export guard refuses rather than writing.
        Ok(None) | Err(_) => match jkb_core::nofollow::read(path) {
            Ok(Some(bytes)) => serializer.parse(&bytes).ok(),
            Ok(None) | Err(_) => None,
        },
    };
    let Some(doc) = recovered else {
        return Ok(Some(row));
    };
    let document = document_json(&doc);
    sync_state::upsert(
        conn,
        meta,
        &sync_state::SyncStateWrite {
            uri: bare_uri,
            serializer: &row.serializer,
            status: &row.status,
            last_synced_hash: row.last_synced_hash.as_deref(),
            base_blob_hash: row.base_blob_hash.as_deref(),
            parse_error: row.parse_error.as_deref(),
            quarantine_blob_hash: row.quarantine_blob_hash.as_deref(),
            document: Some(&document),
        },
    )?;
    Ok(Some(sync_state::SyncState {
        document: Some(document),
        ..row
    }))
}

/// Why [`flag`] marks a file, and so what it writes to the journal's two flag columns.
#[derive(Clone, Copy)]
enum Flag<'a> {
    /// A refusal or a failure: nothing was written, and `jkb doctor` must be able to say why.
    /// `needs_attention` with the reason; a stash an earlier quarantine left is kept.
    Blocked(&'a str),
    /// The bytes did not parse: the reason, and the hash of the stashed bytes.
    ParseFailed { error: &'a str, stash: &'a str },
    /// A `manual` conflict: neither side overwritten. No reason, and no stash.
    Conflicted,
}

/// Flag a file's journal, carrying the last-good fields forward.
///
/// The ONE spelling of this write. A flag learns nothing about the file — not its synced hash,
/// not its base, not its structure — so those come forward from `journal` unchanged, and only
/// the status and the two flag columns depend on [`Flag`]. The full
/// [`sync_state::SyncStateWrite`] field list has already been got wrong once — an earlier version
/// of the undo snapshot dropped `parse_error` and `quarantine_blob_hash` — and refusal,
/// quarantine and conflict each used to hand-write it, three chances to drop a field.
fn flag(
    conn: &Connection,
    meta: &WriteMeta,
    bare_uri: &str,
    ser_name: &str,
    journal: Option<&sync_state::SyncState>,
    why: Flag<'_>,
) -> Result<()> {
    let carried_stash = journal.and_then(|j| j.quarantine_blob_hash.as_deref());
    let (event, parse_error, quarantine_blob_hash) = match why {
        Flag::Blocked(reason) => (FileEvent::WriteBlocked, Some(reason), carried_stash),
        Flag::ParseFailed { error, stash } => (FileEvent::ParseFailed, Some(error), Some(stash)),
        Flag::Conflicted => (FileEvent::Conflicted, None, None),
    };
    sync_state::upsert(
        conn,
        meta,
        &sync_state::SyncStateWrite {
            uri: bare_uri,
            serializer: ser_name,
            status: journal_status(conn, bare_uri, event)?,
            last_synced_hash: journal.and_then(|j| j.last_synced_hash.as_deref()),
            base_blob_hash: journal.and_then(|j| j.base_blob_hash.as_deref()),
            parse_error,
            quarantine_blob_hash,
            // A flag keeps the last-good structure exactly as it keeps the last-good hashes:
            // nothing was learned about the file's shape.
            document: journal.and_then(|j| j.document.as_deref()),
        },
    )?;
    Ok(())
}

/// Both sides changed: attempt a three-way merge of disjoint edits, else resolve by the
/// mount's `conflict_policy`.
#[allow(clippy::too_many_arguments)]
fn three_way_resolve(
    conn: &Connection,
    meta: &WriteMeta,
    f: &FileCtx<'_>,
    disk_doc: &SyncDoc,
    kb_doc: &SyncDoc,
    base_doc: &SyncDoc,
) -> Result<Outcome> {
    let FileCtx {
        ctx,
        path,
        bare_uri,
        ser_name,
        serializer,
        journal,
        snapshot,
    } = *f;
    match three_way(base_doc, disk_doc, kb_doc) {
        ThreeWay::Merged(merged) => {
            // An export-only mount never takes item edits from disk, so there is nothing to
            // merge INTO the KB — the KB is authoritative and the file is an output. Resolve it
            // the way a KB-only change resolves: export over the file. Without this the arm fell
            // through to `apply_doc` and cancelled the tasks whose lines the disk edit removed.
            if !ctx.imports() {
                return finish_export(conn, meta, f, kb_doc, Some(disk_doc));
            }
            // The merge writes the file AND cancels items the merged doc lacks, so it reaches
            // the same harm `finish_export` guards. It was left ungated on the reasoning that a
            // merge incorporates disk-side *structure* by design — true, and irrelevant: this
            // check is about **items**, which is exactly the distinction D45.5 draws.
            //
            // It mattered because the refusal's own advice is "edit the file", and that edit is
            // what routes a refused file into this arm. Following the tool's instructions
            // deleted the line the refusal had just protected.
            if let Some(reason) = export_blocker(conn, f, Some(disk_doc))? {
                flag(
                    conn,
                    meta,
                    bare_uri,
                    ser_name,
                    journal,
                    Flag::Blocked(&reason),
                )?;
                return Ok(Outcome::Refused);
            }
            let Applied { items, doc: merged } = apply_doc(conn, meta, f, &merged)?;
            let rendered = serializer.render(&merged)?;
            if ctx.exports() {
                write_file(path, &rendered, snapshot)?;
            }
            settle(
                conn,
                meta,
                bare_uri,
                ser_name,
                &rendered,
                &items,
                Some(&document_json(&merged)),
            )?;
            Ok(Outcome::Merged)
        }
        ThreeWay::Conflict => match ctx.conflict_policy.as_str() {
            "disk_wins" => finish_import(conn, meta, f, disk_doc, Outcome::ResolvedFromDisk),
            // Only a completed export is a resolution. `finish_export` also answers `Skipped`
            // (an import-only mount may not write the file) and `Refused`; reporting either as
            // `ResolvedFromKb` would announce a destructive resolution that never happened.
            "kb_wins" => Ok(
                match finish_export(conn, meta, f, kb_doc, Some(disk_doc))? {
                    Outcome::Exported => Outcome::ResolvedFromKb,
                    other => other,
                },
            ),
            _ => {
                // manual: overwrite neither side; flag the file so `doctor` can surface it.
                flag(conn, meta, bare_uri, ser_name, journal, Flag::Conflicted)?;
                Ok(Outcome::Conflict)
            }
        },
    }
}

/// Stash the failing bytes and flag the journal `needs_attention`, keeping the KB items
/// and the existing base untouched (design D25 quarantine-don't-destroy).
fn quarantine(
    conn: &Connection,
    meta: &WriteMeta,
    bare_uri: &str,
    ser_name: &str,
    bytes: &[u8],
    err: &Error,
    journal: Option<&sync_state::SyncState>,
) -> Result<Outcome> {
    let qhash = blob::hash_bytes(bytes);
    blob::store(conn, &qhash, bytes, None)?;
    let error = err.to_string();
    flag(
        conn,
        meta,
        bare_uri,
        ser_name,
        journal,
        Flag::ParseFailed {
            error: &error,
            stash: &qhash,
        },
    )?;
    Ok(Outcome::Quarantined)
}

/// Record a clean sync: store the base blob, stamp each item's binding (back-compat),
/// and upsert the journal `ok`.
fn settle(
    conn: &Connection,
    meta: &WriteMeta,
    bare_uri: &str,
    ser_name: &str,
    base_bytes: &[u8],
    items: &[ItemId],
    document: Option<&str>,
) -> Result<()> {
    let base_hash = blob::hash_bytes(base_bytes);
    blob::store(conn, &base_hash, base_bytes, None)?;
    for id in items {
        binding::mark_synced(conn, meta, *id, &base_hash)?;
    }
    sync_state::upsert(
        conn,
        meta,
        &sync_state::SyncStateWrite {
            uri: bare_uri,
            serializer: ser_name,
            status: "ok",
            last_synced_hash: Some(&base_hash),
            base_blob_hash: Some(&base_hash),
            parse_error: None,
            quarantine_blob_hash: None,
            document,
        },
    )?;
    Ok(())
}

/// Re-affirm an `ok` journal for a file whose quarantine/conflict has cleared with no
/// remaining drift.
fn mark_ok(
    conn: &Connection,
    meta: &WriteMeta,
    bare_uri: &str,
    ser_name: &str,
    hash: &str,
    bytes: &[u8],
    document: Option<&str>,
) -> Result<()> {
    blob::store(conn, hash, bytes, None)?;
    sync_state::upsert(
        conn,
        meta,
        &sync_state::SyncStateWrite {
            uri: bare_uri,
            serializer: ser_name,
            status: journal_status(conn, bare_uri, FileEvent::Unchanged)?,
            last_synced_hash: Some(hash),
            base_blob_hash: Some(hash),
            parse_error: None,
            quarantine_blob_hash: None,
            document,
        },
    )?;
    Ok(())
}

/// The journal status this conclusion settles on, asked of `crate::lifecycle`.
///
/// The **one** place `sync_state.status` gets a value. It had four hand-written spellings, and
/// two of them were the same string for two different states — a quarantine and a blocked write
/// are both `needs_attention`, and `Outcome::Refused`'s own doc warns that the reason "must be
/// read rather than assumed". The state set says which; this maps it back to the column.
///
/// # Errors
/// Errors if the journal cannot be read, or if the conclusion is one the machine does not
/// declare from this file's current state.
fn journal_status(conn: &Connection, bare_uri: &str, event: FileEvent) -> Result<&'static str> {
    let row = sync_state::get(conn, bare_uri)?;
    let from = FileState::from_journal(
        row.as_ref().map(|r| r.status.as_str()),
        row.as_ref()
            .is_some_and(|r| r.quarantine_blob_hash.is_some()),
    );
    crate::lifecycle::status_for(from, event)
        .map_err(|e| Error::Types(TypeError::Validation(format!("{bare_uri}: {e}"))))
}

/// Everything about the file being reconciled that does not change during the pass.
///
/// These six values were threaded as positional arguments through five helpers — ten to
/// thirteen parameters each, six of them the same six every time, four of those `&str` or
/// `Option<&...>` and so interchangeable without a type error. `snapshot` is the one that
/// matters: it is the bytes this pass read from disk, which the write seam re-checks before
/// overwriting, and passing the wrong one means writing over an edit that landed mid-pass.
/// It had already been passed wrongly once — `export_or_skip` hardcoded `None` on a path
/// reachable with the file present, so an export-only mount refused its own first write and
/// blamed a disk change that never happened.
///
/// Bundling them makes that specific mistake unspellable: there is one snapshot, it belongs to
/// the file, and no call site chooses it. `Copy`, so passing it costs a pointer and nothing
/// reads as a move.
#[derive(Clone, Copy)]
struct FileCtx<'a> {
    ctx: &'a Ctx,
    path: &'a Path,
    bare_uri: &'a str,
    ser_name: &'a str,
    serializer: &'a dyn SyncSerializer,
    journal: Option<&'a sync_state::SyncState>,
    /// What this pass read from disk: `None` when the file is absent.
    snapshot: Option<&'a [u8]>,
}

// ---------------------------------------------------------------------------
// Multi-item apply (KB write side)
// ---------------------------------------------------------------------------

/// Apply `doc` to the KB (create/update items, place them under their section
/// namespaces, reconcile tags and edges, cancel removed tasks). Two passes so edges
/// resolve after every item exists. Returns the item ids the doc now maps to, and the doc as
/// recorded ([`Applied`]).
///
/// **This is the only path by which the disk side reaches the KB**, so the "does this mount
/// import?" rule lives here rather than at each caller. `finish_import` had it and the
/// three-way `Merged` arm did not, which let a hand edit to a file on an export-only mount
/// cancel and detach the KB tasks whose lines it removed — silently, and in flat contradiction
/// of the guarantee that mount makes. Two callers, one of them wrong, is the shape this
/// codebase has repeatedly paid for; a caller that reaches here without checking is now a loud
/// failure rather than a quiet deletion.
fn apply_doc(
    conn: &Connection,
    meta: &WriteMeta,
    f: &FileCtx<'_>,
    doc: &SyncDoc,
) -> Result<Applied> {
    let FileCtx {
        ctx,
        path,
        bare_uri,
        serializer,
        ..
    } = *f;
    if !ctx.imports() {
        return Err(Error::Types(TypeError::Validation(format!(
            "refusing to write the disk side of {} into the KB: this mount does not import. \
             This is a bug in the caller — it should have resolved the file without importing.",
            path.display()
        ))));
    }
    let file_ns_path = namespace_for(ctx, path);
    let file_ns = ns::ensure(conn, meta, &file_ns_path)?;

    // Sections → namespaces, carrying only their header text. Their ORDER (and the file's
    // prose) lives in the layout stored on the file namespace below — one sequence, so
    // nothing can drift against anything else.
    let mut section_ns: HashMap<String, NamespaceId> = HashMap::new();
    for s in &doc.sections {
        let full = format!("{file_ns_path}/{}", s.path);
        let id = ns::ensure(conn, meta, &full)?;
        // `sync_section` marks a namespace as this file's, so `retire_undeclared_sections` can
        // find it later. `header_line` is kept **only** as a human label in the tree — since D45
        // the authority for both the header text and the block order is the journal row, and
        // nothing reads these back to decide what the document looks like.
        //
        // MERGED, not replaced: `ns::set_metadata` writes the whole object, so assigning a fresh
        // one silently dropped every other key the namespace carried — `type` among them, which
        // is the namespace-contract mechanism (D33).
        let mut md = ns::get_metadata(conn, id)?
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| json!({}));
        if let Some(map) = md.as_object_mut() {
            map.insert("header_line".to_owned(), json!(s.header_line));
            map.insert("sync_section".to_owned(), json!(true));
        }
        ns::set_metadata(conn, meta, id, &md)?;
        section_ns.insert(s.path.clone(), id);
    }
    // A section the file no longer declares must stop being a section. Its namespace can
    // legitimately survive — it may still hold cancelled tasks, which are deliberate history
    // — but leaving `header_line` on it makes `assemble_kb_doc` re-emit a `##` header the
    // file does not have, so the KB render disagrees with the disk forever and every later
    // disk edit is resolved as a conflict (see `memory/sync-export-wins`).
    retire_undeclared_sections(conn, meta, &file_ns_path, doc)?;

    // Existing items bound to this file, by local_id.
    let existing = existing_by_local(conn, bare_uri)?;

    // Pass 1 — items only (no edges yet).
    let mut resolved: HashMap<String, ItemId> = HashMap::new();
    let mut declared_mirrors: HashMap<ItemId, HashSet<NamespaceId>> = HashMap::new();
    for it in &doc.items {
        let uri = item_uri(bare_uri, &it.local_id);
        let (home, home_path) = it
            .section
            .as_ref()
            .and_then(|s| {
                section_ns
                    .get(s)
                    .map(|&id| (id, format!("{file_ns_path}/{s}")))
            })
            .unwrap_or_else(|| (file_ns, file_ns_path.clone()));
        let id = match existing.get(&it.local_id) {
            Some(&id) => {
                update_item(conn, meta, id, it, home)?;
                id
            }
            None => create_item(conn, meta, ctx, it, &uri, (home, &home_path), &file_ns_path)?,
        };
        let declared = declared_mirrors.entry(id).or_default();
        for m in &it.mirrors {
            let mns = ns::ensure(conn, meta, m)?;
            placement::place(conn, meta, id, mns, PlacementRole::Reference, 0)?;
            declared.insert(mns);
        }
        resolved.insert(it.local_id.clone(), id);
    }

    // A mirror the file stopped declaring is a mirror the user removed. Placing is not enough
    // on its own: without this the placement survived, the next render wrote `+ns` back onto
    // the line, and the user's deletion was overwritten by the very sync that imported it.
    //
    // The removable set is exactly what the render would write — [`mirror_rows_for`], the one
    // query both sides share — so a `tasks/…` index placement (`task::ensure_mirrors_for`) or a
    // placement inside the file's own subtree, which the file never shows and so can never
    // stop declaring, is untouched. A format that does not carry mirrors at all (`document`)
    // declares nothing by omission, so it removes nothing.
    if serializer.carries_mirrors() {
        let ids: Vec<ItemId> = declared_mirrors.keys().copied().collect();
        for (id, mns, _) in mirror_rows_for(conn, &ids, &file_ns_path)? {
            if !declared_mirrors.get(&id).is_some_and(|d| d.contains(&mns)) {
                placement::unplace(conn, meta, id, mns)?;
            }
        }
    }

    // Items that vanished from the file are detached (rebound to `managed:`) so they are
    // not re-exported, and tasks are additionally marked `cancelled` — non-destructive:
    // the item, its edges, and its history survive (design D25).
    for (lid, &id) in &existing {
        if resolved.contains_key(lid) {
            continue;
        }
        if item_kind(conn, id)?.as_deref() == Some("task") {
            // Attributed to the file, because the file is what said so: the line is gone.
            task::set_status_from_file(conn, meta, id, TaskStatus::Cancelled)?;
        }
        binding::set(conn, meta, id, "managed:", None, None)?;
    }

    // Pass 2 — reconcile edges now that every local_id resolves to an item.
    let parked = reconcile_edges(conn, meta, doc, &resolved, &existing, &file_ns_path)?;
    let mut doc = doc.clone();
    park_cycle_closing_needs(conn, meta, &mut doc, &resolved, &parked)?;

    Ok(Applied {
        items: resolved.into_values().collect(),
        doc,
    })
}

/// What [`apply_doc`] recorded: the items the doc maps to, and the doc as the store now holds it.
struct Applied {
    items: Vec<ItemId>,
    /// The doc applied, with each `needs:^id` that would have closed a cycle parked on its task
    /// rather than an edge. What the caller renders and settles, so the base and the file say
    /// what the store says and the next pass does not read the parking as a KB edit.
    doc: SyncDoc,
}

/// Park each declared `depends_on` that [`reconcile_edges`] could not record because it closes a
/// cycle: drop it from `doc`'s edges and put its `^id` on its task's parked needs, ahead of the
/// needs the parse parked (an edge's `needs:` renders before them), in the store and in `doc`.
fn park_cycle_closing_needs(
    conn: &Connection,
    meta: &WriteMeta,
    doc: &mut SyncDoc,
    resolved: &HashMap<String, ItemId>,
    parked: &[(String, String)],
) -> Result<()> {
    if parked.is_empty() {
        return Ok(());
    }
    doc.edges.retain(|e| {
        e.edge_type != EdgeType::DependsOn
            || !parked.iter().any(|(s, d)| *s == e.src && *d == e.dst)
    });
    for item in &mut doc.items {
        let mut needs: Vec<String> = parked
            .iter()
            .filter(|(s, _)| *s == item.local_id)
            .map(|(_, d)| d.clone())
            .collect();
        if needs.is_empty() {
            continue;
        }
        needs.append(&mut item.unresolved_needs);
        item.unresolved_needs = needs;
        if let Some(&id) = resolved.get(&item.local_id) {
            item::set_unresolved_needs(conn, meta, id, &item.unresolved_needs)?;
        }
    }
    Ok(())
}

/// A file's document **structure** — block order and section headers — as the JSON stored on its
/// journal row (design D45.2).
///
/// This is the whole of what used to live in `namespaces.metadata`, moved somewhere keyed
/// one-per-file. Items are deliberately absent: they are KB-owned and come from bindings.
fn document_json(doc: &SyncDoc) -> String {
    json!({
        "layout": layout_json(doc),
        "sections": doc
            .sections
            .iter()
            .map(|s| json!({ "path": s.path, "header_line": s.header_line }))
            .collect::<Vec<_>>(),
    })
    .to_string()
}

/// Read a stored structure back. A row with no document, or unreadable JSON, yields an empty
/// structure — which the export guard (D45.5) turns into a refusal rather than a stripped file.
fn read_document(stored: Option<&str>) -> (Vec<SyncBlock>, Vec<SyncSection>) {
    let Some(value) = stored.and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok()) else {
        return (Vec::new(), Vec::new());
    };
    let layout = value.get("layout").map_or_else(Vec::new, read_layout_value);
    let sections = value
        .get("sections")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    let text = |k: &str| s.get(k).and_then(serde_json::Value::as_str);
                    Some(SyncSection {
                        path: text("path")?.to_owned(),
                        header_line: text("header_line")?.to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (layout, sections)
}

/// Serialize a document's layout for the structure stored on the file's journal row
/// ([`document_json`], design D45.2).
fn layout_json(doc: &SyncDoc) -> serde_json::Value {
    let blocks: Vec<serde_json::Value> = doc
        .layout
        .iter()
        .map(|b| match b {
            SyncBlock::Section(path) => json!({ "section": path }),
            SyncBlock::Item(id) => json!({ "item": id }),
            SyncBlock::Prose(text) => json!({ "prose": text }),
        })
        .collect();
    serde_json::Value::Array(blocks)
}

/// Decode a layout array (the shape [`layout_json`] produces).
fn read_layout_value(value: &serde_json::Value) -> Vec<SyncBlock> {
    let Some(blocks) = value.as_array() else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|b| {
            let text = |k: &str| {
                b.get(k)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            };
            if let Some(p) = text("section") {
                Some(SyncBlock::Section(p))
            } else if let Some(i) = text("item") {
                Some(SyncBlock::Item(i))
            } else {
                text("prose").map(SyncBlock::Prose)
            }
        })
        .collect()
}

/// Clear the section metadata of every namespace under the file that the document no longer
/// declares, so it stops being rendered as a `##` header. The namespace and everything in it
/// are left alone — this only retires its *section* role.
fn retire_undeclared_sections(
    conn: &Connection,
    meta: &WriteMeta,
    file_ns_path: &str,
    doc: &SyncDoc,
) -> Result<()> {
    let declared: std::collections::HashSet<&str> =
        doc.sections.iter().map(|s| s.path.as_str()).collect();
    for (ns_id, ns_path) in ns::subtree(conn, file_ns_path)? {
        if ns_path == file_ns_path {
            continue;
        }
        if declared.contains(relative(file_ns_path, &ns_path).as_str()) {
            continue;
        }
        let Some(mut metadata) = ns::get_metadata(conn, ns_id)? else {
            continue;
        };
        let Some(map) = metadata.as_object_mut() else {
            continue;
        };
        // Keyed on `sync_section`, NOT on `header_line`. Since D45 the header text is a label
        // rather than the authority, and a `header_line` key alone would be gone from every
        // namespace the moment the structure moved — so this function would `continue` on every
        // iteration and retire nothing, forever, and invisibly, because nothing renders from
        // namespaces any more for a render test to catch.
        if map.remove("sync_section").is_none() {
            continue; // not a section to begin with
        }
        map.remove("position");
        map.remove("header_line");
        map.remove("prose");
        ns::set_metadata(conn, meta, ns_id, &metadata)?;
    }
    Ok(())
}

/// Create a new item for a [`SyncItem`], placing it under its home namespace (`home`, with its
/// path) and binding it to `uri`. `content_hash` is left `None` so two identical-title tasks do
/// not dedup-collapse into one item (their `local_id`/uri is the real identity).
///
/// A task goes through [`task::create`], the one creator of a task, filed under the default step for
/// its home ([`plan::step_for_home`]): a step its section or file is mapped to, else the Open work ›
/// Inbox of the repo the file is in. An indented line is moved under its file parent afterwards, by
/// [`reconcile_containment`]. A file in no repo with no mapping is refused, naming how to map it.
fn create_item(
    conn: &Connection,
    meta: &WriteMeta,
    ctx: &Ctx,
    it: &SyncItem,
    uri: &str,
    (home, home_path): (NamespaceId, &str),
    file_ns_path: &str,
) -> Result<ItemId> {
    // A line deleted from the file is detached, not deleted (design D25) — and it keeps its
    // file-derived uid. Re-adding that same line mints the same uid, so a plain insert hits
    // the UNIQUE constraint and the whole sync fails. Re-attaching instead is both the fix
    // and the better semantics: deleting a line and putting it back restores the same item,
    // with its edges, tags and history intact, rather than a stranger wearing its name.
    let existing = item::id_for_uid(conn, uri)?;
    if existing.is_none() && it.kind == "task" {
        return create_task(conn, meta, ctx, it, uri, (home, home_path), file_ns_path);
    }
    let id = match existing {
        Some(id) => id,
        None => item::upsert(
            conn,
            meta,
            &NewItem {
                uid: uri.to_owned(),
                kind: it.kind.clone(),
                content: Some(it.content.clone()),
                content_hash: None,
                mime: None,
            },
        )?,
    };
    // The binding is written **before** the columns, because it is what makes this item
    // file-backed and the status write below is attributed to the file
    // (`task::set_status_from_file`), which declines to act for a task the file does not back.
    // Written afterwards, a brand-new task's very first status came from an authority the store
    // could not yet see.
    binding::set(
        conn,
        meta,
        id,
        uri,
        Some(sync_mode_of(&ctx.sync_mode)),
        None,
    )?;
    if existing.is_some() {
        update_item(conn, meta, id, it, home)?;
    } else {
        set_task_columns(conn, meta, id, it)?;
        placement::place(conn, meta, id, home, PlacementRole::Primary, it.position)?;
    }
    // The same call the update path makes, so a file's tags reach the store by exactly one
    // route whether the line is new or re-attached. It was two — a bare `apply` loop here and a
    // reconcile there — and a rule that has to hold at both is a rule one of them will
    // eventually not have.
    tag::reconcile_tags(conn, meta, id, &it.tags)?;
    Ok(id)
}

/// [`create_item`] for a new task: [`task::create`] writes the row, its home, its binding (before
/// any status, so [`set_task_columns`]' status write is the file's), and its step; the position in
/// the home, the tags and the columns follow as for any line.
fn create_task(
    conn: &Connection,
    meta: &WriteMeta,
    ctx: &Ctx,
    it: &SyncItem,
    uri: &str,
    (home, home_path): (NamespaceId, &str),
    file_ns_path: &str,
) -> Result<ItemId> {
    check_has_step(conn, home_path, file_ns_path)?;
    let mut spec = task::NewTask::new(
        uri,
        it.content.clone(),
        task::Under::Default { ambient_repo: None },
    );
    home_path.clone_into(&mut spec.home);
    uri.clone_into(&mut spec.binding);
    // The user's own line in a file jkb mirrors: not held to the title limit, which would
    // quarantine the whole file over a style rule.
    spec.title_source = task::TitleSource::Existing;
    let id = task::create(conn, meta, &spec)?;
    binding::set(
        conn,
        meta,
        id,
        uri,
        Some(sync_mode_of(&ctx.sync_mode)),
        None,
    )?;
    task::set_primary_home(conn, meta, id, home, it.position)?;
    set_task_columns(conn, meta, id, it)?;
    tag::reconcile_tags(conn, meta, id, &it.tags)?;
    Ok(id)
}

/// The step a file task homed at `home` goes to by default ([`plan::step_for_home`]), or `None`
/// when its home names no repo and is mapped to no step.
fn default_step(conn: &Connection, meta: &WriteMeta, home: &str) -> Result<Option<ItemId>> {
    #[cfg(test)]
    step_probe::LOOKUPS.with(|n| n.set(n.get() + 1));
    if mount::repo_of_namespace(home).is_none() && plan::mapped_step(conn, home)?.is_none() {
        return Ok(None);
    }
    Ok(Some(plan::step_for_home(conn, meta, home, None)?))
}

/// How many default-step lookups ran, on this (the writer's) thread: what proves a pass looks each
/// home up once.
#[cfg(test)]
mod step_probe {
    use std::cell::Cell;

    thread_local! {
        pub(super) static LOOKUPS: Cell<usize> = const { Cell::new(0) };
    }
}

/// Refuse a file task homed at `home_path` that no step could be found for — no mapping at or above
/// its namespace, and no repo — with the refusal every new task gets, plus how to map the file.
fn check_has_step(conn: &Connection, home_path: &str, file_ns_path: &str) -> Result<()> {
    if mount::repo_of_namespace(home_path).is_none()
        && plan::mapped_step(conn, home_path)?.is_none()
    {
        return Err(Error::Types(TypeError::Validation(format!(
            "{} — or map this file's tasks to a step: `jkb ns mk {file_ns_path}`, then `jkb ns step \
             {file_ns_path} <step>`",
            plan::NO_REPO
        ))));
    }
    Ok(())
}

/// Update an existing item to match a [`SyncItem`]: content, task columns, tags, and
/// primary placement — each only when it actually differs, to keep the changelog quiet.
fn update_item(
    conn: &Connection,
    meta: &WriteMeta,
    id: ItemId,
    it: &SyncItem,
    home: NamespaceId,
) -> Result<()> {
    if item::get_content(conn, id)?.as_deref() != Some(it.content.as_str()) {
        item::set_content(conn, meta, id, &it.content, None)?;
    }
    set_task_columns(conn, meta, id, it)?;
    tag::reconcile_tags(conn, meta, id, &it.tags)?;
    task::set_primary_home(conn, meta, id, home, it.position)?;
    Ok(())
}

/// Set the `status`/`priority`/`due` columns for a task item, each only when changed.
fn set_task_columns(conn: &Connection, meta: &WriteMeta, id: ItemId, it: &SyncItem) -> Result<()> {
    if it.kind != "task" {
        return Ok(());
    }
    let (status, priority, due): (Option<String>, Option<i64>, Option<String>) = conn
        .prepare_cached("SELECT status, priority, due FROM items WHERE id = ?1")?
        .query_row([id.get()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    if it.status != status {
        if let Some(s) = &it.status {
            // The file is the authority here, not an operator — so this is a reconciliation
            // with a guard on it (the file may only speak for a task it backs), and
            // `jkb task why` records it as the file's doing.
            task::set_status_str_from_file(conn, meta, id, s)?;
        }
    }
    if it.priority != priority {
        task::set_priority(conn, meta, id, it.priority)?;
    }
    if it.due != due {
        task::set_due(conn, meta, id, it.due.as_deref())?;
    }
    // Writes nothing when unchanged. Stored with the task's columns because it is read back with
    // them (`assemble_kb_doc`), so the KB render carries the `needs:^id` the file does.
    item::set_unresolved_needs(conn, meta, id, &it.unresolved_needs)?;
    Ok(())
}

/// Reconcile the `parent_of` and `depends_on` edges this file owns, and its tasks' containment
/// rows, to exactly what `doc` declares. Returns each declared `depends_on` that was NOT recorded
/// because it would close a cycle, as `(dependent, dependency)` local ids, for [`apply_doc`] to
/// park.
///
/// **The file owns an edge between two of its tasks** — tasks in `doc`, or bound to the file until
/// this import (`existing`, a line just removed) — as [`FileEdges::owns`] decides per type. Those
/// are the edges a line can express or has just stopped expressing. An edge to a task that was
/// never in the file (a `jkb task depend` from a filed task to a task in no file, or in another
/// file) is left alone: this used to reset each filed task's outgoing edges to the in-file ones, so
/// the next import of the file silently dropped every such dependency and put the task back on the
/// frontier.
///
/// A removed task is cancelled and detached and keeps its edges and history (D25), so a
/// `depends_on` FROM it is never touched: reopened, it still waits on what it waited on. The one
/// exception is a `parent_of` from a removed parent to a task still in the file, which goes with
/// its containment row — left in place, it kept the open child inside a cancelled parent that
/// every listing hides, so the child was reachable nowhere.
///
/// An edge the file does not own can close a cycle with one it declares: `^ghost` depends, through
/// a task outside the file, on `^fix`, and the file says `^fix needs:^ghost`. `edge::link` refuses
/// that, and refusing it here failed the file on every pass with nothing in the file to edit away.
/// The need is kept parked instead, as [`resolve_parked_needs`] keeps one it cannot resolve, and
/// the pass after the import warns about it from there.
fn reconcile_edges(
    conn: &Connection,
    meta: &WriteMeta,
    doc: &SyncDoc,
    resolved: &HashMap<String, ItemId>,
    existing: &HashMap<String, ItemId>,
    file_ns_path: &str,
) -> Result<Vec<(String, String)>> {
    // The file's items in file order, so which of two cycle-closing needs is parked does not
    // depend on a hash map's order.
    let ids: Vec<ItemId> = doc
        .items
        .iter()
        .filter_map(|i| resolved.get(&i.local_id).copied())
        .collect();
    let in_doc: HashSet<ItemId> = ids.iter().copied().collect();
    let removed = existing
        .values()
        .copied()
        .filter(|id| !in_doc.contains(id))
        .collect();
    let file = FileEdges { in_doc, removed };
    // Sources: the doc's tasks, then the removed ones, whose edges INTO the doc are owned.
    let mut srcs = ids.clone();
    srcs.extend(file.removed.iter().copied());
    let local: HashMap<ItemId, &str> = resolved.iter().map(|(l, &id)| (id, l.as_str())).collect();
    let mut parked = Vec::new();
    for kind in [EdgeType::ParentOf, EdgeType::DependsOn] {
        let mut want: HashSet<(ItemId, ItemId)> = HashSet::new();
        let mut adds = Vec::new();
        for e in doc.edges.iter().filter(|e| e.edge_type == kind) {
            if let (Some(&s), Some(&d)) = (resolved.get(&e.src), resolved.get(&e.dst)) {
                if s != d && want.insert((s, d)) {
                    adds.push((s, d));
                }
            }
        }
        let mut gone: Vec<(ItemId, ItemId)> = Vec::new();
        let mut have: HashSet<(ItemId, ItemId)> = HashSet::new();
        for (src, dsts) in edge::edges_from_many(conn, &srcs, kind)? {
            for dst in dsts.into_iter().filter(|&d| file.owns(kind, src, d)) {
                have.insert((src, dst));
                if !want.contains(&(src, dst)) {
                    gone.push((src, dst));
                }
            }
        }
        gone.sort_unstable();
        for (src, dst) in gone {
            edge::unlink(conn, meta, src, dst, kind)?;
        }
        // Every removal before any addition: `edge::link` refuses an edge that closes a cycle
        // with the edges present, so a file that swaps a parent and its child (or reverses a
        // dependency) would be refused against the old edge it is about to drop.
        for (src, dst) in adds {
            if have.contains(&(src, dst)) {
                continue;
            }
            // A `parent_of` cycle cannot come from edges the file does not own (a filed parent
            // takes no child from outside its file, `task::add_subtask`), so only a need parks.
            if kind == EdgeType::DependsOn && edge::closes_cycle(conn, src, dst, kind)? {
                parked.push((local[&src].to_owned(), local[&dst].to_owned()));
                continue;
            }
            edge::link(conn, meta, src, dst, kind, None)?;
        }
    }
    reconcile_containment(conn, meta, doc, resolved, &ids, &file, file_ns_path)?;
    Ok(parked)
}

/// Which edges, and containment rows, an import owns: see [`reconcile_edges`].
struct FileEdges {
    /// The tasks `doc` holds.
    in_doc: HashSet<ItemId>,
    /// The tasks bound to the file until this import, whose lines are gone.
    removed: HashSet<ItemId>,
}

impl FileEdges {
    /// Whether the `kind` edge `src -> dst` is the file's. Both ends must be its tasks; then
    /// a `depends_on` is owned only from a task still in the file, and a `parent_of` (and the
    /// containment row of `dst` in `src`, which stands beside it) whenever either end still is.
    /// No other type is reconciled by a file.
    fn owns(&self, kind: EdgeType, src: ItemId, dst: ItemId) -> bool {
        let mine = |id: ItemId| self.in_doc.contains(&id) || self.removed.contains(&id);
        if !(mine(src) && mine(dst)) {
            return false;
        }
        match kind {
            EdgeType::DependsOn => self.in_doc.contains(&src),
            EdgeType::ParentOf => self.in_doc.contains(&src) || self.in_doc.contains(&dst),
            _ => false,
        }
    }
}

/// Set each of the file's tasks' container to the parent its indentation declares, at its position
/// among that parent's children in the file.
///
/// The frontier holds a parent back by its CONTAINMENT row (`SUBTASK_CLAUSE`), not by its
/// `parent_of` edge, so writing only the edge left every parent in a tasks file pickable beside
/// its own open subtasks, and a re-indent left the old container in place. The rows are derived
/// from the same declared edges [`reconcile_edges`] just wrote, in the same transaction, and
/// journalled, so `jkb undo` takes both back together.
///
/// Owned exactly as the `parent_of` edge it stands beside ([`FileEdges::owns`]), so a row the
/// file no longer declares goes with its edge — including one whose container's line was just
/// removed, which otherwise left an open subtask listed only under a cancelled parent that every
/// listing hides. A container outside the file is left alone unless the file now declares a parent
/// for that task, since a task has one container; then [`task::set_container`] replaces it and
/// unlinks its `parent_of` edge too, the one outside edge an import removes (the file declared a
/// different parent, so the edge contradicts it), which [`FileEdges::owns`] does not otherwise own.
///
/// **Every parent is planned before its child is contained**, because a task's container must be a
/// plan step or a task under one ([`task::set_container`]): (a) the rows the file no longer declares
/// go; (b) each file task with no declared file parent, whose container is none, unplanned, or a
/// repo's Open work › Inbox, goes to its default step ([`plan::step_for_home`]) — a planned container
/// outside the file stays, since that is a task someone moved by hand ([`plan::homes_tasks`]); (c)
/// declared children go under their file parents in file order, a parent's line before its
/// children's.
fn reconcile_containment(
    conn: &Connection,
    meta: &WriteMeta,
    doc: &SyncDoc,
    resolved: &HashMap<String, ItemId>,
    ids: &[ItemId],
    file: &FileEdges,
    file_ns_path: &str,
) -> Result<()> {
    let order: HashMap<ItemId, usize> = ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let mut declared: HashMap<ItemId, ItemId> = HashMap::new();
    for e in doc
        .edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::ParentOf)
    {
        if let (Some(&p), Some(&c)) = (resolved.get(&e.src), resolved.get(&e.dst)) {
            if p != c {
                declared.entry(c).or_insert(p);
            }
        }
    }
    // Every row that is about to change goes first, so `containment::contain`'s cycle guard never
    // meets a row this pass is replacing (a parent and child swapped by a re-indent).
    let mut children: Vec<ItemId> = file.in_doc.union(&file.removed).copied().collect();
    children.sort_unstable();
    for child in children {
        if let Some(cur) = containment::parent(conn, child)? {
            if file.owns(EdgeType::ParentOf, cur, child) && declared.get(&child) != Some(&cur) {
                containment::uncontain(conn, meta, child)?;
            }
        }
    }
    // (b) Top-level tasks to their default step, in file order. The step is looked up once per
    // home in a pass: a file's lines share a handful of sections, and every save of a settled file
    // would otherwise repeat the whole lookup for each line only to find it where it already is.
    let mut defaults: HashMap<String, Option<ItemId>> = HashMap::new();
    for &child in ids {
        if declared.contains_key(&child) || item_kind(conn, child)?.as_deref() != Some("task") {
            continue;
        }
        let cur = containment::parent(conn, child)?;
        let planned = match cur {
            Some(cur) => plan::homes_tasks(conn, cur)?,
            None => false,
        };
        let in_triage = match cur {
            Some(cur) => item::get(conn, cur)?.is_some_and(|m| plan::is_triage_step_uid(&m.uid)),
            None => false,
        };
        if planned && !in_triage {
            continue; // moved by hand to a real step
        }
        let home = item::primary_namespace(conn, child)?.unwrap_or_else(|| file_ns_path.to_owned());
        let step = if let Some(step) = defaults.get(&home) {
            *step
        } else {
            let step = default_step(conn, meta, &home)?;
            defaults.insert(home.clone(), step);
            step
        };
        let Some(step) = step else {
            if planned {
                continue; // in an Inbox, and its home names no step to move it to
            }
            check_has_step(conn, &home, file_ns_path)?;
            continue;
        };
        if cur != Some(step) {
            task::add_subtask(conn, meta, step, child)?;
        }
    }
    // (c) Declared children under their file parents.
    let mut children: Vec<(ItemId, ItemId)> = declared.into_iter().collect();
    children.sort_unstable_by_key(|&(c, _)| order.get(&c).copied());
    let mut next_position: HashMap<ItemId, i64> = HashMap::new();
    for (child, parent) in children {
        let position = next_position.entry(parent).or_insert(0);
        // A container outside the file is replaced here, with the `parent_of` edge beside it.
        task::set_container(conn, meta, child, parent, *position)?;
        *position += 1;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// KB read side — assemble a SyncDoc from the items bound to a file
// ---------------------------------------------------------------------------

/// Build a [`SyncDoc`] from the current KB state of a file: its section namespaces and
/// the items bound under it. The inverse of [`apply_doc`], so `render(assemble_kb_doc)`
/// reproduces the last-synced base when the KB is unchanged.
fn assemble_kb_doc(
    conn: &Connection,
    ctx: &Ctx,
    path: &Path,
    bare_uri: &str,
    journal: Option<&sync_state::SyncState>,
) -> Result<SyncDoc> {
    Ok(assemble_kb_doc_parts(conn, ctx, path, bare_uri, journal)?.0)
}

/// What [`resolve_parked_needs`] concluded about a doc's parked needs.
#[derive(Default)]
struct Resolution {
    /// What the store must record to agree with the doc.
    heals: Vec<ResolvedNeeds>,
    /// One per need left parked because its dependency would close a cycle.
    warnings: Vec<String>,
}

/// A task in the assembled doc whose parked `needs:^id`s ([`item::UNRESOLVED_NEEDS`]) name tasks
/// its file now defines: the dependencies to record and the parked ids that stay parked.
struct ResolvedNeeds {
    /// The task holding the parked needs.
    item: ItemId,
    /// The tasks it depends on that the store has no `depends_on` edge to yet.
    link: Vec<ItemId>,
    /// Its parked needs that still name no task in the file, in order.
    still_parked: Vec<String>,
}

/// [`assemble_kb_doc`], plus the parked needs it resolved, for [`record_resolved_needs`].
///
/// A parked `needs:^id` waits for its file to define the id, and a file can come to define it
/// without the line ever being read again: the task is moved into another tasks.md that has the id
/// (`jkb task place … --home`, `jkb task bind … --sync`), or the id's task is bound into this file.
/// The disk parse resolves it only on a disk edit, so until then the file read `needs:^ghost`
/// beside `- [ ] Ghost ^ghost` while the store had no edge, `jkb task next` offered the task as
/// ready, and the sync reported the file up to date. So the rule lives HERE, in the one place a
/// tasks file's KB side is put together: every read of it (the reconcile, the watcher's judgement,
/// the line check after a task write) sees the dependency, and the reconcile's write transaction
/// records it.
fn assemble_kb_doc_parts(
    conn: &Connection,
    ctx: &Ctx,
    path: &Path,
    bare_uri: &str,
    journal: Option<&sync_state::SyncState>,
) -> Result<(SyncDoc, Resolution)> {
    let file_ns_path = namespace_for(ctx, path);
    let mut doc = SyncDoc::default();

    // **Structure comes from the file's own journal row** (design D45.2), not from the namespace
    // tree. The tree is shared, globally addressable and user-mutable — `jkb ns mv`, the VS Code
    // Rename button and `jkb ns rm` all reach it — while a file's structure is private to that
    // file and has to round-trip exactly. Reading it from a row keyed `uri PRIMARY KEY` is what
    // makes "two files share one layout" unrepresentable rather than merely guarded against.
    let (layout, sections) = read_document(journal.and_then(|j| j.document.as_deref()));
    doc.layout = layout;
    doc.sections = sections;

    // Items: everything bound to this file. Resolve every binding in one query, then
    // build both directions of the id map (uris stay ordered for a stable round-trip).
    let uris = binding::synced_uris_for_file(conn, bare_uri)?;
    let uri_ids = binding::items_for_uris(conn, &uris)?;
    let mut id_to_local: HashMap<i64, String> = HashMap::new();
    let mut resolved: Vec<(String, ItemId)> = Vec::new();
    for uri in &uris {
        let local_id = local_of(bare_uri, uri);
        if let Some(&id) = uri_ids.get(uri) {
            id_to_local.insert(id.get(), local_id.clone());
            resolved.push((local_id, id));
        }
    }

    // Batch every per-item lookup into one query each, keyed by item id, so this is a
    // constant number of round-trips instead of O(N) point queries for N items.
    let ids: Vec<ItemId> = resolved.iter().map(|(_, id)| *id).collect();
    let mut tags = tag::applications_for(conn, &ids)?;
    let mut mirrors = mirror_paths_for(conn, &ids, &file_ns_path)?;
    let parents = edge::edges_from_many(conn, &ids, EdgeType::ParentOf)?;
    let deps = edge::edges_from_many(conn, &ids, EdgeType::DependsOn)?;
    let mut item_rows = item_rows_for(conn, &ids)?;
    let placements = primary_placements_for(conn, &ids)?;
    // The local ids of the items this doc holds, which are the ids its parked needs can name.
    let mut in_doc: HashMap<String, ItemId> = HashMap::new();

    for (local_id, id) in &resolved {
        // Skip items with no row or no primary placement (mirrors the old `load_item`).
        let (Some(row), Some(placement)) = (item_rows.remove(id), placements.get(id)) else {
            continue;
        };
        let mut item = build_sync_item(local_id, &file_ns_path, row, placement);
        if item.kind == "task" {
            item.unresolved_needs = item::unresolved_needs(conn, *id)?;
        }
        in_doc.insert(local_id.clone(), *id);
        item.tags = tags.remove(id).unwrap_or_default();
        item.mirrors = mirrors.remove(id).unwrap_or_default();
        doc.items.push(item);

        for (edge_type, targets) in [
            (EdgeType::ParentOf, parents.get(id)),
            (EdgeType::DependsOn, deps.get(id)),
        ] {
            for dst_id in targets.into_iter().flatten() {
                if let Some(dst) = id_to_local.get(&dst_id.get()) {
                    doc.edges.push(crate::serializers::SyncEdge {
                        src: local_id.clone(),
                        dst: dst.clone(),
                        edge_type,
                    });
                }
            }
        }
    }

    // An item's SECTION comes from the layout — the section header it sits under in the file
    // — not from the namespace it happens to be placed in. The layout is authoritative for
    // document structure, so the two must not be allowed to disagree: when they did, a
    // KB-side re-home left the assembled doc permanently different from the base, and every
    // subsequent disk edit came back as a conflict. Re-homing a file-backed item therefore
    // does not move it between sections in its file; editing the file does.
    apply_layout_sections(&mut doc);
    let resolution = resolve_parked_needs(conn, &mut doc, &in_doc)?;
    Ok((doc, resolution))
}

/// Turn each parked need in `doc` that names an item of the doc (`in_doc`) into a `depends_on` edge
/// of the doc, returning what the store must record to agree. Read-only: it decides, and
/// [`record_resolved_needs`] writes.
///
/// A need stays parked, and the line keeps it as it reads, when the dependency is not one the store
/// can hold: one naming its own task, and one that would close a `depends_on` cycle with the edges
/// the store has PLUS the ones this pass has already resolved (a task moved beside the task its
/// parked need names can find that task's own parked need naming it back). That one is warned
/// about, by `^id`. Resolving it anyway made `edge::link` refuse inside the reconcile, so the file
/// failed on every pass with nothing to edit away, because the need lives in the store, not in a
/// line the file still had to read. Needs resolve in the doc's item order (by binding uri, so by
/// local id), so the same need is chosen each pass.
fn resolve_parked_needs(
    conn: &Connection,
    doc: &mut SyncDoc,
    in_doc: &HashMap<String, ItemId>,
) -> Result<Resolution> {
    let mut out = Resolution::default();
    let mut new_edges: Vec<SyncEdge> = Vec::new();
    // The edges this pass has resolved, by item, for the cycle check.
    let mut pending: HashMap<ItemId, Vec<ItemId>> = HashMap::new();
    for item in &mut doc.items {
        if item.unresolved_needs.is_empty() {
            continue;
        }
        let Some(&src) = in_doc.get(&item.local_id) else {
            continue;
        };
        let mut link = Vec::new();
        let mut still = Vec::new();
        let mut resolved_any = false;
        for dep in std::mem::take(&mut item.unresolved_needs) {
            let Some(&dst) = in_doc.get(&dep).filter(|_| dep != item.local_id) else {
                still.push(dep);
                continue;
            };
            let has = |e: &SyncEdge| {
                e.edge_type == EdgeType::DependsOn && e.src == item.local_id && e.dst == dep
            };
            if doc.edges.iter().any(has) || new_edges.iter().any(has) {
                resolved_any = true;
                continue;
            }
            if reaches(conn, &pending, dst, src)? {
                out.warnings.push(format!(
                    "task `^{}`: `needs:^{dep}` would close a dependency cycle, so no dependency \
                     was recorded; the line keeps it until the cycle is broken",
                    item.local_id
                ));
                still.push(dep);
                continue;
            }
            resolved_any = true;
            pending.entry(src).or_default().push(dst);
            link.push(dst);
            new_edges.push(SyncEdge {
                src: item.local_id.clone(),
                dst: dep,
                edge_type: EdgeType::DependsOn,
            });
        }
        item.unresolved_needs.clone_from(&still);
        if resolved_any {
            out.heals.push(ResolvedNeeds {
                item: src,
                link,
                still_parked: still,
            });
        }
    }
    doc.edges.extend(new_edges);
    Ok(out)
}

/// Whether `to` can be reached from `from` along `depends_on` edges: the store's, plus `pending`.
fn reaches(
    conn: &Connection,
    pending: &HashMap<ItemId, Vec<ItemId>>,
    from: ItemId,
    to: ItemId,
) -> Result<bool> {
    let mut seen = HashSet::from([from]);
    let mut stack = vec![from];
    while let Some(at) = stack.pop() {
        if at == to {
            return Ok(true);
        }
        let mut next = edge::edges_from(conn, at, EdgeType::DependsOn)?;
        next.extend(pending.get(&at).into_iter().flatten().copied());
        stack.extend(next.into_iter().filter(|n| seen.insert(*n)));
    }
    Ok(false)
}

/// Record what [`assemble_kb_doc_parts`] resolved: each new `depends_on` edge, and the parked needs
/// that are left. Inside the file's reconcile transaction, so it commits with the pass that renders
/// the dependency, and both writes are changelogged (and undone) like any other. Cannot close a
/// cycle: [`resolve_parked_needs`] left any such need parked. Recorded before the direction is
/// chosen, and harmless to an import, which then sets the task's edges and parked needs to exactly
/// what the disk line says, so a need the disk has since dropped is not brought back.
fn record_resolved_needs(
    conn: &Connection,
    meta: &WriteMeta,
    heals: &[ResolvedNeeds],
) -> Result<()> {
    for heal in heals {
        for &dst in &heal.link {
            edge::link(conn, meta, heal.item, dst, EdgeType::DependsOn, None)?;
        }
        item::set_unresolved_needs(conn, meta, heal.item, &heal.still_parked)?;
    }
    Ok(())
}

/// Set each item's `section` from its position in the layout (the nearest preceding section
/// block). Items absent from the layout keep the section derived from their placement.
fn apply_layout_sections(doc: &mut SyncDoc) {
    let mut current: Option<String> = None;
    let mut by_id: HashMap<&str, Option<String>> = HashMap::new();
    for block in &doc.layout {
        match block {
            SyncBlock::Section(path) => current = Some(path.clone()),
            SyncBlock::Item(id) => {
                by_id.insert(id.as_str(), current.clone());
            }
            SyncBlock::Prose(_) => {}
        }
    }
    for item in &mut doc.items {
        if let Some(section) = by_id.get(item.local_id.as_str()) {
            item.section.clone_from(section);
        }
    }
}

/// An item's `(kind, content, status, priority, due)` columns.
type ItemRow = (
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
);

/// The `(kind, content, status, priority, due)` column rows of the given items, keyed
/// by id, in one query. Items with no row are absent from the map. The batched form of
/// the per-item `items` select the old `load_item` ran.
fn item_rows_for(conn: &Connection, ids: &[ItemId]) -> Result<HashMap<ItemId, ItemRow>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let placeholders = vec!["?"; ids.len()].join(", ");
    let sql = format!(
        "SELECT id, kind, content, status, priority, due FROM items WHERE id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(ids.iter().map(|id| id.get())),
        |r| {
            Ok((
                ItemId::new(r.get(0)?),
                (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?),
            ))
        },
    )?;
    for row in rows {
        let (id, item_row) = row?;
        out.insert(id, item_row);
    }
    Ok(out)
}

/// The primary-placement `(namespace path, position)` of the given items, keyed by id,
/// in one query. Items with no primary placement are absent from the map. The batched
/// form of the per-item primary-placement select the old `load_item` ran (an item has
/// one primary placement by construction, so first-wins is deterministic).
fn primary_placements_for(
    conn: &Connection,
    ids: &[ItemId],
) -> Result<HashMap<ItemId, (String, i64)>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let placeholders = vec!["?"; ids.len()].join(", ");
    let sql = format!(
        "SELECT p.item_id, n.path, p.position FROM placements p
         JOIN namespaces n ON n.id = p.namespace_id
         WHERE p.role = 'primary' AND p.item_id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(ids.iter().map(|id| id.get())),
        |r| {
            Ok((
                ItemId::new(r.get(0)?),
                (r.get::<_, String>(1)?, r.get::<_, i64>(2)?),
            ))
        },
    )?;
    for row in rows {
        let (id, placement) = row?;
        out.entry(id).or_insert(placement);
    }
    Ok(out)
}

/// Shape a [`SyncItem`] from an item's already-batched row + primary placement
/// (tags/mirrors/edges are filled by the caller). The pure inverse of the per-item
/// mapping the old `load_item` did once the two rows were in hand.
fn build_sync_item(
    local_id: &str,
    file_ns_path: &str,
    row: ItemRow,
    placement: &(String, i64),
) -> SyncItem {
    let (kind, content, status, priority, due) = row;
    let (ns_path, position) = placement;
    let section = if ns_path == file_ns_path {
        None
    } else {
        Some(relative(file_ns_path, ns_path))
    };

    let mut item = SyncItem::new(local_id.to_owned(), &kind, content.unwrap_or_default());
    item.section = section;
    item.position = *position;
    item.status = status;
    item.priority = priority;
    item.due = due;
    item
}

/// The reference-placement namespace paths of the given items outside their file
/// namespace subtree, as `+ns` mirrors, keyed by item id in one query. Each item's
/// paths stay ordered (`ORDER BY item_id, n.path`) for a stable round-trip. Items
/// with no mirrors are absent from the map.
fn mirror_paths_for(
    conn: &Connection,
    ids: &[ItemId],
    file_ns_path: &str,
) -> Result<HashMap<ItemId, Vec<String>>> {
    let mut out: HashMap<ItemId, Vec<String>> = HashMap::new();
    for (id, _, path) in mirror_rows_for(conn, ids, file_ns_path)? {
        out.entry(id).or_default().push(path);
    }
    Ok(out)
}

/// The mirror placements a file renders for the given items: `(item, namespace, path)` for
/// each reference placement outside the file's own namespace subtree and outside `tasks/**`,
/// ordered by item then path. The **one** definition of "the mirrors this file shows", read
/// by the render ([`mirror_paths_for`]) and by the import that removes the ones a file stopped
/// declaring ([`apply_doc`]) — two copies of the filter would let the import remove a
/// placement the file never showed.
fn mirror_rows_for(
    conn: &Connection,
    ids: &[ItemId],
    file_ns_path: &str,
) -> Result<Vec<(ItemId, NamespaceId, String)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; ids.len()].join(", ");
    // `tasks/**` reference placements are the internal task index (auto-mirrored by
    // `task::ensure_task_mirror`), not user-authored `+ns` mirrors — never serialize
    // them back into the file, or they'd leak in as `+tasks/…` and break byte-stability.
    let sql = format!(
        "SELECT p.item_id, n.id, n.path FROM placements p JOIN namespaces n ON n.id = p.namespace_id
         WHERE p.role = 'reference' AND n.path != ? AND n.path NOT GLOB ?
           AND n.path != 'tasks' AND n.path NOT GLOB 'tasks/*'
           AND p.item_id IN ({placeholders})
         ORDER BY p.item_id, n.path",
    );
    let mut params: Vec<rusqlite::types::Value> = Vec::with_capacity(ids.len() + 2);
    params.push(rusqlite::types::Value::Text(file_ns_path.to_owned()));
    params.push(rusqlite::types::Value::Text(jkb_core::sql::subtree_glob(
        file_ns_path,
    )));
    params.extend(
        ids.iter()
            .map(|id| rusqlite::types::Value::Integer(id.get())),
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |r| {
        Ok((
            ItemId::new(r.get::<_, i64>(0)?),
            NamespaceId::new(r.get::<_, i64>(1)?),
            r.get::<_, String>(2)?,
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

// ---------------------------------------------------------------------------
// Three-way merge
// ---------------------------------------------------------------------------

/// The outcome of a per-item three-way comparison.
enum ThreeWay {
    /// Disjoint edits — a merged document combining both sides.
    Merged(SyncDoc),
    /// The same item changed incompatibly on both sides.
    Conflict,
}

/// A semantic signature of an item, used to detect per-item changes (ignores position,
/// which is presentation, not meaning).
#[derive(PartialEq, Eq)]
struct Sig {
    content: String,
    status: Option<String>,
    priority: Option<i64>,
    due: Option<String>,
    section: Option<String>,
    tags: Vec<(String, String)>,
    mirrors: Vec<String>,
    /// Every edge this item OWNS ([`edge_owner`]), as `(type, the other end)`, sorted — its
    /// `depends_on` targets and its parent (its incoming `parent_of`) among them. Part of the
    /// signature so an edge edit on either side is detected: without its parent here a nesting
    /// edit had an identical `Sig` and was silently reverted.
    edges: Vec<(&'static str, String)>,
    /// Its parked `needs:^id`s ([`SyncItem::unresolved_needs`]), in order: a dependency the line
    /// declares as much as an edge is, so a disk or KB edit to one is a change to this item.
    unresolved_needs: Vec<String>,
}

/// The item that OWNS an edge in a three-way merge, and the edge's other end.
///
/// The owner is the item whose line expresses the edge, so the edge is taken from whichever side
/// changed that item and is part of that item's [`Sig`]. Exhaustive on purpose: the previous
/// spelling special-cased `parent_of` and sent every other type to `src` through a wildcard, and
/// its signature listed only `depends_on` and `parent_of` — so a new edge type would have been
/// owned by a guess and invisible to change detection, the merge loss `parent_of` once had. A
/// new variant does not compile until its owner is decided here.
fn edge_owner(e: &SyncEdge) -> (&str, &str) {
    match e.edge_type {
        // The child's indentation declares its parent.
        EdgeType::ParentOf => (&e.dst, &e.src),
        // A dependent's `needs:` declares what it depends on, and every other type reads as a
        // statement its source makes about the destination ("derived from", "supports",
        // "fixes", …), so it is the source's line that would carry it.
        EdgeType::DependsOn
        | EdgeType::DerivedFrom
        | EdgeType::References
        | EdgeType::Supports
        | EdgeType::Contradicts
        | EdgeType::Refutes
        | EdgeType::Supersedes
        | EdgeType::RulesOut
        | EdgeType::Narrows
        | EdgeType::Constrains
        | EdgeType::Confirms
        | EdgeType::Answers
        | EdgeType::Spawns
        | EdgeType::DiscoveredFrom
        | EdgeType::FoundIn
        | EdgeType::MemberOf
        | EdgeType::Tests
        | EdgeType::Verifies
        | EdgeType::Fixes
        | EdgeType::ReducesTo
        | EdgeType::EquivalentInStrengthTo
        | EdgeType::ExplainsFailure
        | EdgeType::Informs
        | EdgeType::Stages => (&e.src, &e.dst),
    }
}

/// Signatures of every item in `doc`, keyed by `local_id`.
fn sigs(doc: &SyncDoc) -> HashMap<String, Sig> {
    let mut by_owner: HashMap<&str, Vec<(&'static str, String)>> = HashMap::new();
    for e in &doc.edges {
        let (owner, other) = edge_owner(e);
        by_owner
            .entry(owner)
            .or_default()
            .push((e.edge_type.as_str(), other.to_owned()));
    }
    doc.items
        .iter()
        .map(|i| {
            let mut tags = i.tags.clone();
            tags.sort();
            let mut mirrors = i.mirrors.clone();
            mirrors.sort();
            let mut edges = by_owner.remove(i.local_id.as_str()).unwrap_or_default();
            edges.sort();
            (
                i.local_id.clone(),
                Sig {
                    content: i.content.clone(),
                    status: i.status.clone(),
                    priority: i.priority,
                    due: i.due.clone(),
                    section: i.section.clone(),
                    tags,
                    mirrors,
                    edges,
                    unresolved_needs: i.unresolved_needs.clone(),
                },
            )
        })
        .collect()
}

/// Merge disjoint disk and KB edits against a common base. Returns [`ThreeWay::Conflict`]
/// if any single item changed incompatibly on both sides.
fn three_way(base: &SyncDoc, disk: &SyncDoc, kb: &SyncDoc) -> ThreeWay {
    let (bs, ds, ks) = (sigs(base), sigs(disk), sigs(kb));
    let changed = |a: &HashMap<String, Sig>, b: &HashMap<String, Sig>| -> HashSet<String> {
        let mut out = HashSet::new();
        for id in a.keys().chain(b.keys()) {
            if a.get(id) != b.get(id) {
                out.insert(id.clone());
            }
        }
        out
    };
    let changed_disk = changed(&bs, &ds);
    let changed_kb = changed(&bs, &ks);

    for id in changed_disk.intersection(&changed_kb) {
        if ds.get(id) != ks.get(id) {
            return ThreeWay::Conflict;
        }
    }

    // Disjoint: for each id take the side that changed it (else base). `disk` is the
    // structural skeleton; kb-only changes are overlaid.
    let mut merged = SyncDoc::default();
    let mut seen: HashSet<String> = HashSet::new();
    for s in disk.sections.iter().chain(kb.sections.iter()) {
        if seen.insert(s.path.clone()) {
            merged.sections.push(s.clone());
        }
    }

    let mut ids: Vec<String> = bs
        .keys()
        .chain(ds.keys())
        .chain(ks.keys())
        .cloned()
        .collect();
    ids.sort();
    ids.dedup();

    let chosen_side = |id: &str| -> &SyncDoc {
        if changed_disk.contains(id) {
            disk
        } else if changed_kb.contains(id) {
            kb
        } else {
            base
        }
    };

    let mut present: HashSet<String> = HashSet::new();
    for id in &ids {
        let side = chosen_side(id);
        if let Some(item) = side.items.iter().find(|i| &i.local_id == id) {
            merged.items.push(item.clone());
            present.insert(id.clone());
        }
    }

    // Emit each edge from its *owner's* chosen side ([`edge_owner`]), so a per-item edit picks
    // up its own edges. Taking every edge by `src` alone drops a re-parented child's incoming
    // edge when only the child changed (its parent item stays on `base`).
    for id in &ids {
        let side = chosen_side(id);
        for e in &side.edges {
            if edge_owner(e).0 == id {
                merged.edges.push(e.clone());
            }
        }
    }
    merged
        .edges
        .retain(|e| present.contains(&e.src) && present.contains(&e.dst));

    // Take the LAYOUT (block order + prose) wholesale from the disk side, which is the
    // structural skeleton this merge is built on and which *is* the file's own text. Merging
    // ordinals from three different parses is exactly what used to put a `##` header in the
    // middle of an item; one side's layout is coherent by construction. Blocks naming items
    // that did not survive the merge are dropped, and `render` appends anything the layout
    // does not mention, so a KB-only item is never lost.
    let source = if disk.layout.is_empty() { kb } else { disk };
    merged.layout = source
        .layout
        .iter()
        .filter(|b| match b {
            SyncBlock::Item(id) => present.contains(id),
            _ => true,
        })
        .cloned()
        .collect();
    ThreeWay::Merged(merged)
}

/// Parse the last-synced base bytes back into a document for three-way merge; an empty
/// document if the base blob is missing.
fn load_base_doc(
    conn: &Connection,
    journal: Option<&sync_state::SyncState>,
    serializer: &dyn SyncSerializer,
) -> Result<Option<SyncDoc>> {
    match load_base_bytes(conn, journal)? {
        Some(bytes) => Ok(Some(serializer.parse(&bytes)?)),
        None => Ok(None),
    }
}

/// The bytes of the file's last-synced base, if its blob is stored.
fn load_base_bytes(
    conn: &Connection,
    journal: Option<&sync_state::SyncState>,
) -> Result<Option<Vec<u8>>> {
    let Some(hash) = journal.and_then(|j| j.base_blob_hash.as_deref()) else {
        return Ok(None);
    };
    Ok(blob::load(conn, hash)?)
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// The current `local_id -> ItemId` map for a file. Resolves every binding in one query.
fn existing_by_local(conn: &Connection, bare_uri: &str) -> Result<HashMap<String, ItemId>> {
    let uris = binding::synced_uris_for_file(conn, bare_uri)?;
    let uri_ids = binding::items_for_uris(conn, &uris)?;
    let mut out = HashMap::new();
    for uri in &uris {
        if let Some(&id) = uri_ids.get(uri) {
            out.insert(local_of(bare_uri, uri), id);
        }
    }
    Ok(out)
}

/// The item ids currently bound to a file (for stamping on export). Resolves every
/// binding in one query; ids stay in the `synced_uris_for_file` order.
fn current_bindings(conn: &Connection, bare_uri: &str) -> Result<Vec<ItemId>> {
    let uris = binding::synced_uris_for_file(conn, bare_uri)?;
    let uri_ids = binding::items_for_uris(conn, &uris)?;
    let mut out = Vec::new();
    for uri in &uris {
        if let Some(&id) = uri_ids.get(uri) {
            out.push(id);
        }
    }
    Ok(out)
}

/// The `kind` of an item, if it exists.
fn item_kind(conn: &Connection, id: ItemId) -> Result<Option<String>> {
    let kind: Option<String> = conn
        .prepare_cached("SELECT kind FROM items WHERE id = ?1")?
        .query_row([id.get()], |r| r.get(0))
        .optional()?;
    Ok(kind)
}

/// The binding uri for an item: `file://<path>` for the document single item (empty
/// `local_id`), else `file://<path>#<local_id>`.
fn item_uri(bare_uri: &str, local_id: &str) -> String {
    if local_id.is_empty() {
        bare_uri.to_owned()
    } else {
        format!("{bare_uri}#{local_id}")
    }
}

/// The `local_id` encoded in a binding `uri` relative to its file's `bare_uri`.
fn local_of(bare_uri: &str, uri: &str) -> String {
    uri.strip_prefix(bare_uri)
        .and_then(|rest| rest.strip_prefix('#'))
        .unwrap_or("")
        .to_owned()
}

/// The mirror namespace for a file: the mount namespace, the file's parent directories, and
/// **the filename itself** as the final segment (design D39.1).
///
/// One namespace, one file. Since D45 a file's structure lives on its **journal row**, not here,
/// so this no longer decides what a document looks like — but it still bounds
/// `retire_undeclared_sections`, which walks a namespace subtree: without the filename segment
/// that subtree is the whole directory, so importing one file retires a neighbouring file's
/// sections (and at the mount root, the whole mount's).
///
/// It was introduced for a stronger reason that no longer applies: every file in a directory
/// shared one namespace and therefore one `layout`, so whichever synced last owned it and the
/// next export of any sibling rendered from the wrong one. That is the `openspec` collapse —
/// 62 of 63 files left byte-identical to a neighbour — and D45 removed its cause rather than
/// its symptom.
///
/// It cost seven guards across eight review passes to keep answering *whose layout is this?*,
/// and each answer was a proxy — did it sync cleanly, is a sibling bound, is there a journal
/// row — that was true in some case where the real answer was the other file. The question has
/// no instances now.
///
/// **The filename keeps its extension.** `tasks` reads better than `tasks.md`, but then
/// `tasks.md` and `tasks.txt` in one directory would collide again — the same defect in a
/// rarer form, which is worse. The segment is the filename because the filename is what is
/// unique within a directory.
fn namespace_for(ctx: &Ctx, path: &Path) -> String {
    let rel = path.strip_prefix(&ctx.dir).unwrap_or(path);
    let mut parts = vec![ctx.mount_ns.clone()];
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}

/// `ns_path` relative to `base` (drops the `base/` prefix).
fn relative(base: &str, ns_path: &str) -> String {
    ns_path
        .strip_prefix(base)
        .and_then(|r| r.strip_prefix('/'))
        .unwrap_or(ns_path)
        .to_owned()
}

/// `path` relative to `dir` as a forward-slash string, for glob matching.
fn rel_str(dir: &Path, path: &Path) -> String {
    path.strip_prefix(dir)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// A `file://<absolute path>` uri.
/// The journal/binding key for a file: `file://<absolute path>`.
///
/// Public because the CLI needs to match journal rows against reconciled paths, and a
/// hand-rebuilt copy over there made the sync exit code depend on a string convention with no
/// owner. One spelling, exported.
#[must_use]
pub fn file_uri(path: &Path) -> String {
    format!("file://{}", path.to_string_lossy())
}

/// blake3 of `bytes` as lowercase hex (the sync hash; same scheme as the blob store).
fn hash(bytes: &[u8]) -> String {
    blob::hash_bytes(bytes)
}

/// Write `bytes` to `path`, creating parent directories as needed, never through a symlink.
fn write_file(path: &Path, bytes: &[u8], snapshot: Option<&[u8]>) -> Result<()> {
    // REFUSE to write if the file is no longer what this pass reconciled.
    //
    // `reconcile` decides direction from bytes read by `archive_current_bytes`, which commits
    // its own transaction and then queues behind the writer thread — seconds under load. A save
    // landing in that window used to be caught because the old code re-read the file inside the
    // reconcile transaction; passing one snapshot down closed a double-read race and opened a
    // wider one. So the snapshot is re-validated here, at the single seam every write goes
    // through, immediately before the bytes hit the disk.
    //
    // The two cases are deliberately asymmetric. `Some(bytes)` means those bytes are in the
    // blob archive, so a mismatch costs a retry. `None` means the file was ABSENT when this pass
    // started and nothing was preserved — so a file that has appeared since (a `git restore`,
    // an editor writing late) is the one overwrite that would be recoverable from nothing.
    // Both the read and the write go through `jkb_core::nofollow`: the host's sync writes whatever the
    // knowledge base says, a dev container can change that through `jkb serve`, and it can also plant
    // a symlink inside the directories it binds — so no link on the path is ever followed.
    let current = jkb_core::nofollow::read(path)?;
    if current.as_deref() != snapshot {
        return Err(Error::Types(TypeError::Validation(format!(
            "{} changed on disk while it was being synced; nothing was written. It will be \
             reconciled on the next pass.",
            path.display()
        ))));
    }

    jkb_core::nofollow::write(path, bytes)?;
    Ok(())
}

/// Map a mount `sync_mode` string to a [`SyncMode`] (unknown → bidirectional).
fn sync_mode_of(s: &str) -> SyncMode {
    match s {
        "import" => SyncMode::Import,
        "export" => SyncMode::Export,
        _ => SyncMode::Bidirectional,
    }
}

#[cfg(test)]
mod edge_ownership {
    use super::{three_way, SyncDoc, SyncEdge, SyncItem, ThreeWay};
    use jkb_types::EdgeType;

    fn doc(items: &[(&str, &str)], edges: &[(&str, &str, EdgeType)]) -> SyncDoc {
        SyncDoc {
            items: items
                .iter()
                .map(|(id, text)| SyncItem::new(*id, "task", *text))
                .collect(),
            edges: edges
                .iter()
                .map(|(src, dst, edge_type)| SyncEdge {
                    src: (*src).to_owned(),
                    dst: (*dst).to_owned(),
                    edge_type: *edge_type,
                })
                .collect(),
            ..SyncDoc::default()
        }
    }

    /// An edge of a type beyond `depends_on`/`parent_of`, added on one side, survives a merge
    /// with a disjoint edit on the other.
    ///
    /// The owner match sent every other type to `src` by a wildcard and the signature listed only
    /// `depends_on` and `parent_of`, so the edge's owner looked unchanged on both sides, was taken
    /// from `base`, and the new edge was dropped without a conflict.
    #[test]
    fn an_edge_of_any_type_added_on_one_side_survives_a_disjoint_merge() {
        let items = [("a", "alpha"), ("b", "beta")];
        let base = doc(&items, &[]);
        let disk = doc(&items, &[("a", "b", EdgeType::References)]);
        let kb = doc(&[("a", "alpha"), ("b", "beta, edited")], &[]);

        let ThreeWay::Merged(merged) = three_way(&base, &disk, &kb) else {
            panic!("disjoint edits must merge");
        };
        assert!(
            merged
                .edges
                .iter()
                .any(|e| e.src == "a" && e.dst == "b" && e.edge_type == EdgeType::References),
            "the disk side's new edge must survive: {:?}",
            merged.edges
        );
        assert!(
            merged.items.iter().any(|i| i.content == "beta, edited"),
            "and the KB side's edit too"
        );
    }

    /// The same edge type edited differently on both sides is a conflict, not a silent pick.
    #[test]
    fn an_edge_edited_on_both_sides_conflicts() {
        let items = [("a", "alpha"), ("b", "beta"), ("c", "gamma")];
        let base = doc(&items, &[]);
        let disk = doc(&items, &[("a", "b", EdgeType::Supports)]);
        let kb = doc(&items, &[("a", "c", EdgeType::Supports)]);
        assert!(matches!(three_way(&base, &disk, &kb), ThreeWay::Conflict));
    }
}

#[cfg(test)]
mod archive_skip {
    use super::archive_probe::ARCHIVE_WRITES;
    use super::{plan, sync};
    use jkb_core::{blob, ns, Db};
    use jkb_types::{ConflictPolicy, SyncMode};

    fn archive_writes() -> usize {
        ARCHIVE_WRITES.with(std::cell::Cell::get)
    }

    fn archived(db: &Db, bytes: &[u8]) -> bool {
        let hash = blob::hash_bytes(bytes);
        db.read(move |conn| blob::load(conn, &hash))
            .unwrap()
            .is_some()
    }

    /// A pass over a settled file opens no archive write, and every byte a pass overwrites is
    /// still archived first — whether the skip applied (only the KB changed) or not (disk did).
    #[test]
    fn a_settled_file_costs_no_archive_write_and_overwrites_stay_archived() {
        let dir =
            tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let path = dir.path().join("tasks.md");
        std::fs::write(&path, "## Plan\n\n- [ ] ship it !p1\n").unwrap();
        let db = Db::open_in_memory().unwrap();
        let backing = format!("file://{}", dir.path().to_string_lossy());
        db.write_txn("t", move |conn, meta| {
            let ns_id = ns::ensure(conn, meta, "docs/plan")?;
            jkb_core::mount::create(
                conn,
                meta,
                ns_id,
                &backing,
                SyncMode::Bidirectional,
                "tasks",
                Some("**/*.md"),
                None,
                ConflictPolicy::KbWins,
            )?;
            // In no repo: its tasks are filed under a step it is mapped to.
            plan::triage_step(conn, meta, "t")?;
            plan::map_namespace(conn, meta, "docs/plan", Some(&plan::triage_step_uid("t")))?;
            Ok(())
        })
        .unwrap();
        sync(&db, "docs/plan").unwrap();
        // The first pass may normalize the file; settle whatever it wrote.
        sync(&db, "docs/plan").unwrap();

        // Unchanged on both sides: no archive write at all.
        let before = archive_writes();
        sync(&db, "docs/plan").unwrap();
        assert_eq!(
            archive_writes(),
            before,
            "a settled pass must not open an archive write"
        );

        // Only the KB changed: the export overwrites bytes the skip found already archived.
        let settled = std::fs::read(&path).unwrap();
        db.write_txn("t", |conn, _m| {
            conn.execute("UPDATE items SET status = 'done' WHERE kind = 'task'", [])?;
            Ok(())
        })
        .unwrap();
        let before = archive_writes();
        sync(&db, "docs/plan").unwrap();
        assert_eq!(
            archive_writes(),
            before,
            "the disk bytes were the archived base"
        );
        assert_ne!(
            std::fs::read(&path).unwrap(),
            settled,
            "the export overwrote the file"
        );
        assert!(
            archived(&db, &settled),
            "the overwritten bytes are in the archive"
        );

        // Disk changed: bytes the archive has never seen are stored before anything else.
        let edited =
            String::from_utf8(std::fs::read(&path).unwrap()).unwrap() + "- [ ] and another !p2\n";
        std::fs::write(&path, &edited).unwrap();
        let before = archive_writes();
        sync(&db, "docs/plan").unwrap();
        assert_eq!(archive_writes(), before + 1, "new bytes must be archived");
        assert!(archived(&db, edited.as_bytes()));
    }
}

#[cfg(test)]
mod default_step_memo {
    use super::step_probe::LOOKUPS;
    use super::sync;
    use jkb_core::{ns, Db};
    use jkb_types::{ConflictPolicy, SyncMode};

    /// A pass looks up each home's default step once, not once per line: a settled file of many
    /// top-level lines in one section costs one lookup per save.
    #[test]
    fn a_pass_looks_up_each_homes_step_once() {
        let dir =
            tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let path = dir.path().join("tasks.md");
        let lines: String = (0..20).fold(String::new(), |mut s, i| {
            use std::fmt::Write as _;
            let _ = writeln!(s, "- [ ] line {i} ^l{i}");
            s
        });
        std::fs::write(&path, format!("## Work\n{lines}")).unwrap();
        let db = Db::open_in_memory().unwrap();
        let backing = format!("file://{}", dir.path().to_string_lossy());
        db.write_txn("t", move |conn, meta| {
            let ns_id = ns::ensure(conn, meta, "repos/app")?;
            jkb_core::mount::create(
                conn,
                meta,
                ns_id,
                &backing,
                SyncMode::Bidirectional,
                "tasks",
                Some("**/*.md"),
                None,
                ConflictPolicy::Manual,
            )
        })
        .unwrap();
        // The writer thread holds the probe; read it there.
        let lookups = |db: &Db| db.read(|_| Ok(LOOKUPS.with(std::cell::Cell::get))).unwrap();
        sync(&db, "repos/app").unwrap();
        let before = lookups(&db);
        std::fs::write(&path, format!("## Work\n{lines}- [ ] one more ^more\n")).unwrap();
        sync(&db, "repos/app").unwrap();
        assert_eq!(lookups(&db) - before, 1, "one home, one lookup");
    }
}
