//! The reconciliation engine: one-shot `sync` over a `file://` mount.
//!
//! Each bound file is reconciled independently inside one `write_txn` (atomic +
//! audited). Direction is decided from the **journal** (`sync_state`, one row per
//! file uri) using a **three-way** comparison against the last-synced **base** bytes:
//! `disk` vs `base` and `kb` (the current KB rendered through the serializer) vs
//! `base`, never `disk` vs `kb` (design D25).
//!
//! A file's item is gathered by its binding `file://<path>` (design D24); the serializer maps
//! those bytes to a [`SyncDoc`] and back.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use globset::{Glob, GlobMatcher};
use walkdir::WalkDir;

use jkb_core::item::NewItem;
use jkb_core::{binding, blob, item, mount, ns, placement, sync_state, task, Db, WriteMeta};
use jkb_types::{ConflictPolicy, Error as TypeError, ItemId, NamespaceId, PlacementRole, SyncMode};
use rusqlite::{Connection, OptionalExtension};

use crate::lifecycle::{FileEvent, FileState};
use crate::serializers::{resolve, SyncDoc, SyncItem, SyncSerializer};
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
    /// Both sides changed, to the same document: the two converged, and nothing was overwritten.
    Merged,
    /// Both sides changed the same unit and the policy is `manual`: nothing modified.
    Conflict,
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
/// fails, or [`Error::Retired`] if its serializer is retired. Conflicts and refusals are reported in
/// the [`SyncReport`], not as errors.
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

    let filter = Filter::build(&read_globs(db, mount_ns)?)?;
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
            // parse failure is flagged before `apply_doc` runs, so it has no bindings at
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
            // A row a retired serializer still holds is the migration's to delete, not this
            // sweep's to settle ([`retired_hold`]).
            if retired_hold(conn, uri)?.is_some() {
                continue;
            }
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

    let filter = Filter::build(&read_globs(db, mount_ns)?)?;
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
/// restarted, while the file went on showing the old text. [`crate::watch`] runs this when the
/// changelog shows a write by anyone but sync.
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
/// - `Conflicted`: left to a disk change or a full sync, whose remedy is on disk.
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
    let filter = Filter::build(&read_globs(db, mount_ns)?)?;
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
            Outcome::Failed | Outcome::Refused | Outcome::Conflict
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
    let render = || -> Result<String> {
        let (_, serializer) = resolve_serializer(conn, ctx, &bare_uri)?;
        let kb_doc = assemble_kb_doc(conn, &bare_uri)?;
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
            let mut judged = Vec::new();
            for uri in &uris {
                let homed = match ids.get(uri) {
                    Some(id) => kb_item(conn, *id)?.is_some(),
                    None => false,
                };
                judged.push(format!("{uri}={homed}"));
            }
            Ok(judged.join(" "))
        })()
        .unwrap_or_else(|e| format!("error {e}"));
        format!("{judged} | {bindings} | {}", ctx.sync_mode)
    };
    let journal = match sync_state::get(conn, &bare_uri) {
        Ok(journal) => journal,
        Err(e) => return KbSide::Flagged(key(Err(e.into()))),
    };
    let state = FileState::from_journal(journal.as_ref().map(|j| j.status.as_str()));
    match state {
        FileState::Untracked => KbSide::Changed(key(render())),
        FileState::Conflicted => KbSide::Unchanged,
        FileState::Blocked => KbSide::Flagged(key(render())),
        FileState::Settled => match render() {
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
/// `Err`.
fn reconcile_all(db: &Db, ctx: &Ctx, paths: Vec<PathBuf>) -> Result<SyncReport> {
    let mut results = Vec::with_capacity(paths.len());
    for path in paths {
        // A file a retired serializer still holds is left exactly as it is — not archived, parsed,
        // flagged or written — whichever mount is syncing; see [`retired_hold`].
        let uri = file_uri(&path);
        if let Some(reason) = db.read_with::<_, Error, _>(move |conn| retired_hold(conn, &uri))? {
            results.push(FileResult {
                path,
                outcome: Outcome::Skipped,
                reason: Some(reason),
            });
            continue;
        }
        // ARCHIVE FIRST, in its own committed transaction, before the reconcile that may
        // overwrite the file (design D25's recovery story: "blobs are content-addressed and
        // never garbage-collected… the store is a complete history of every synced file").
        //
        // Placed here rather than at a `write_file` call site for two reasons the previous
        // hand-placed version got wrong. There were FOUR sites that overwrote a synced file
        // (`Normalized`, `finish_import`, `finish_export`, the merge arm) and only one carried
        // the rule, so three could destroy bytes no blob held. Three remain: the merge arm
        // (`three_way_resolve`'s `Merged`) now settles a converged file without writing it, and
        // a conflict it hands on is written by `finish_import` or `finish_export`. A site added
        // later is covered here without remembering the rule. And the one that did carry it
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
        let outcome =
            db.write_txn_with::<Outcome, Error, _>(sync_state::SYNC_ACTOR, move |conn, meta| {
                let outcome = reconcile_sides(conn, meta, &txn_ctx, &p, archived)?;
                // A task bound to a whole file that this pass brought in gets its `tasks/…`
                // mirror IN THE SAME TRANSACTION, so `tasks/**` stays the complete task index.
                // Only when items came in: a no-op reconcile must not write, or the watcher
                // would re-fire on its own commit and spin (the file-watch feedback loop).
                if brought_items_in(outcome) {
                    let uris = binding::synced_uris_for_file(conn, &file_uri(&p))?;
                    let items: Vec<ItemId> = binding::items_for_uris(conn, &uris)?
                        .into_values()
                        .collect();
                    task::ensure_mirrors_for(conn, meta, &items)?;
                }
                Ok(outcome)
            });
        match outcome {
            Ok(outcome) => results.push(FileResult {
                reason: outcome_reason(db, &path)?,
                path,
                outcome,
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
/// `ResolvedFromDisk` dropped it from here, so a conflict-resolved task had no `tasks/<repo>`
/// mirror and `jkb task next`, which scopes to `tasks/<repo>/**`, never saw it.
fn brought_items_in(outcome: Outcome) -> bool {
    match outcome {
        // Nothing was read from disk, or nothing changed at all.
        Outcome::UpToDate
        | Outcome::Skipped
        | Outcome::Conflict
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

/// The mounts a sync of every mount covers, split by whether their serializer is retired.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncTargets {
    /// Mounts to sync and watch, by namespace path.
    pub live: Vec<String>,
    /// Mounts naming a retired serializer, which read and write nothing until `jkb doctor --fix`
    /// unbinds them.
    pub retired: Vec<String>,
}

/// Every mount, split into the ones a sync covers and the ones whose serializer is retired
/// ([`jkb_core::mount::RETIRED_SERIALIZERS`]), each ordered by path.
///
/// # Errors
/// Returns an error if the mount list cannot be read.
pub fn sync_targets(db: &Db) -> Result<SyncTargets> {
    let mut out = SyncTargets::default();
    for (path, m) in db.read(|c| mount::all(c))? {
        if mount::retired(&m.serializer).is_some() {
            out.retired.push(path);
        } else {
            out.live.push(path);
        }
    }
    Ok(out)
}

/// Load the mount configuration into an owned [`Ctx`], refusing a mount whose serializer is retired
/// before anything is read: the one entry every sync path goes through.
fn load_ctx(db: &Db, mount_ns: &str) -> Result<Ctx> {
    let path = mount_ns.to_owned();
    db.read_with::<Ctx, Error, _>(move |conn| {
        let ns_id = ns::get(conn, &path)?
            .ok_or_else(|| Error::Types(TypeError::NotFound(format!("namespace `{path}`"))))?;
        let m = mount::get(conn, ns_id)?
            .ok_or_else(|| Error::Types(TypeError::NotFound(format!("mount at `{path}`"))))?;
        if mount::retired(&m.serializer).is_some() {
            return Err(Error::Retired {
                mount: path.clone(),
                serializer: m.serializer,
            });
        }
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

/// The mount's compiled include/exclude globs.
#[derive(Clone)]
struct Filter {
    include: Option<GlobMatcher>,
    exclude: Option<GlobMatcher>,
}

impl Filter {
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
        })
    }

    /// Whether an absolute `path` under `dir` is in scope.
    fn accepts(&self, dir: &Path, path: &Path) -> bool {
        if !path.starts_with(dir) {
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
/// Deduplicated per file, not per binding: a file once synced by a multi-item serializer may still
/// have one binding per line until `jkb doctor --fix` unbinds them.
fn bound_paths(db: &Db, ctx: &Ctx) -> Result<BTreeSet<PathBuf>> {
    let mount_ns = ctx.mount_ns.clone();
    Ok(db.read(move |conn| {
        let mut out = BTreeSet::new();
        for uri in binding::synced_uris_under(conn, &mount_ns)? {
            if let Some(path) = binding::file_of(conn, &uri)? {
                out.insert(PathBuf::from(path));
            }
        }
        Ok(out)
    })?)
}

/// Why a retired serializer still holds the file at `bare_uri`, or `None` if nothing does.
///
/// A file is held while `jkb doctor --fix` has yet to unbind it: its journal row names a retired
/// serializer, an item is bound to it by a `#<local id>` fragment (only the retired multi-item
/// serializer ever made one), or its whole-file binding overrides the serializer with a retired
/// one. Such a file is reported [`Outcome::Skipped`] and nothing else happens to it.
///
/// Asked of the **file**, not of the mount syncing it, because the mounts overlap: a `document`
/// mount over a repository covers every `tasks.md` a nested `tasks` mount synced, and its bound
/// files are yielded whatever its include glob says. Syncing one there would find no whole-file
/// item, so the KB side renders empty and the file is imported as a new document — rewriting the
/// journal row the migration reads, and converting the file instead of unbinding it.
fn retired_hold(conn: &Connection, bare_uri: &str) -> Result<Option<String>> {
    let path = bare_uri.strip_prefix("file://").unwrap_or(bare_uri);
    let held = |what: String| {
        Some(format!(
            "{path} is still held by a retired serializer: {what}. Nothing was read or written. \
             jkb doctor lists it and jkb doctor --fix unbinds it."
        ))
    };
    let named =
        |r: &mount::RetiredSerializer| format!("{}, retired {} ({})", r.name, r.since, r.why);
    if let Some(journal) = sync_state::get(conn, bare_uri)? {
        if let Some(r) = mount::retired(&journal.serializer) {
            return Ok(held(format!("its sync journal names {}", named(r))));
        }
    }
    let uris = binding::synced_uris_for_file(conn, bare_uri)?;
    let ids = binding::items_for_uris(conn, &uris)?;
    // In uri order, so the reason named is the same on every pass.
    for uri in &uris {
        let Some(&id) = ids.get(uri) else { continue };
        let own = binding::get(conn, id)?.and_then(|b| b.serializer);
        if let Some(r) = own.as_deref().and_then(mount::retired) {
            return Ok(held(format!("{uri} is bound with {}", named(r))));
        }
        if uri.as_str() != bare_uri {
            return Ok(held(format!(
                "{uri} binds one line of it, which only a retired multi-item serializer did"
            )));
        }
    }
    Ok(None)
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
) -> Result<Outcome> {
    let bare_uri = file_uri(path);
    let (ser_name, serializer) = resolve_serializer(conn, ctx, &bare_uri)?;
    let journal = sync_state::get(conn, &bare_uri)?;
    let base_hash = journal.as_ref().and_then(|j| j.last_synced_hash.clone());

    // Parse the disk side (if the file exists). A parse failure is a hard error: the transaction
    // rolls back and the file is reported failed, its last-good item untouched.
    let disk = match disk_bytes {
        Some(bytes) => {
            let doc = serializer.parse(&bytes)?;
            Some((bytes, doc))
        }
        None => None,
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
    let kb_doc = assemble_kb_doc(conn, &bare_uri)?;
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

    let (disk_changed, kb_changed) = decide_direction(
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
                mark_ok(conn, meta, &bare_uri, &ser_name, &kb_hash, &kb_bytes)?;
                return Ok(Outcome::Normalized);
            }
            if was_flagged {
                // A previously flagged file is now clean again.
                mark_ok(conn, meta, &bare_uri, &ser_name, &kb_hash, &kb_bytes)?;
            }
            Ok(Outcome::UpToDate)
        }
        (true, false) => finish_import(conn, meta, &f, disk_doc, Outcome::Imported),
        (false, true) => finish_export(conn, meta, &f, &kb_doc, Some(disk_doc)),
        (true, true) => three_way_resolve(conn, meta, &f, disk_doc, &kb_doc),
    }
}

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

/// Decide which side(s) changed against the base.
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
) -> Result<(bool, bool)> {
    let (disk_doc, disk_hash) = sides.disk;
    let (kb_bytes, kb_hash) = sides.kb;
    let disk_bytes_differ = base_hash != Some(disk_hash);
    let kb_bytes_differ = base_hash != Some(kb_hash);
    if !disk_bytes_differ && !kb_bytes_differ {
        return Ok((false, false));
    }

    // A base that no longer parses compares as bytes, like a missing one, rather than failing the
    // file: the disk edit that replaces it is the remedy, which a failed reconcile would never
    // import.
    let base_doc = load_base_bytes(conn, journal)?.and_then(|bytes| serializer.parse(&bytes).ok());
    match &base_doc {
        Some(doc) => {
            let canonical = serializer.render(doc)?;
            Ok((
                serializer.render(disk_doc)? != canonical,
                kb_bytes != canonical,
            ))
        }
        // No base document to compare against: the blob is gone (a journal predating the
        // blob store, or one whose blob was pruned). The byte comparison is then all the
        // information there is.
        None => Ok((disk_bytes_differ, kb_bytes_differ)),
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
/// from what is on disk, and record the base + journal.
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
    let items = apply_doc(conn, meta, f, doc)?;
    let rendered = serializer.render(doc)?;
    // Persist normalization back to disk (the rendered form is authoritative).
    if rendered != disk_bytes {
        // `snapshot`, not `Some(disk_bytes)`: they differ exactly when the file was absent,
        // where the first says "expect nothing there" and the second "expect an empty file".
        // Constructing a snapshot at the call site is what this refactor exists to stop.
        write_file(path, &rendered, snapshot)?;
    }
    settle(conn, meta, bare_uri, ser_name, &rendered, &items)?;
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
    settle(conn, meta, bare_uri, ser_name, kb_bytes, &resolved)?;
    Ok(Outcome::Exported)
}

/// Why this file must not be written from the KB side, or `None` if it may be.
///
/// Two conditions, both of which pass-10 review found the first version missing:
///
/// 1. **Items would vanish.** See [`dropped_items`].
/// 2. **The file has never been synced while it has content.** [`dropped_items`] alone returns
///    "nothing dropped" when there is no base document, which made the guard *vacuous* for a file
///    that exists on disk but that jkb has never read: the export wrote the KB's text over bytes no
///    journal records. "No journal" means unconstrained only when there is also nothing on disk to
///    lose.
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
    //
    // The test is the journal row, which every sync of the file writes. It used to be the
    // structure the retired `tasks` serializer kept on that row; for a document, the engine filled
    // that structure from the file on disk whenever the row existed, so the two agree. A file
    // seen for the first time is imported before any export path on a mount that imports, so
    // this is a backstop rather than a route.
    let settled_once = journal.is_some();
    let disk_has_content = jkb_core::nofollow::read(path)
        .ok()
        .flatten()
        .is_some_and(|b| !b.trim_ascii().is_empty());
    if ctx.imports() && !settled_once && disk_has_content {
        return Ok(Some(
            "this file has content on disk that jkb has never read, so exporting would write the \
             KB's text over it. Nothing was written. Sync it once from disk (an import) before \
             exporting."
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
        out.push(uid.unwrap_or_else(|| bare_uri.to_owned()));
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
    let mut dropped = Vec::new();
    for (local, id) in declared {
        if kb_item(conn, id)?.is_none() {
            dropped.push(local);
        }
    }
    Ok(dropped)
}

/// Why [`flag`] marks a file, and so what it writes to the journal's two flag columns.
#[derive(Clone, Copy)]
enum Flag<'a> {
    /// A refusal or a failure: nothing was written, and `jkb doctor` must be able to say why.
    /// `needs_attention` with the reason.
    Blocked(&'a str),
    /// A `manual` conflict: neither side overwritten. No reason.
    Conflicted,
}

/// Flag a file's journal, carrying the last-good fields forward.
///
/// The ONE spelling of this write. A flag learns nothing about the file — not its synced hash,
/// nor its base — so those come forward from `journal` unchanged, and only the status and the
/// reason depend on [`Flag`]. The full [`sync_state::SyncStateWrite`] field list has already been
/// got wrong once — an earlier version of the undo snapshot dropped `parse_error` — and refusal
/// and conflict each used to hand-write it.
fn flag(
    conn: &Connection,
    meta: &WriteMeta,
    bare_uri: &str,
    ser_name: &str,
    journal: Option<&sync_state::SyncState>,
    why: Flag<'_>,
) -> Result<()> {
    let (event, parse_error) = match why {
        Flag::Blocked(reason) => (FileEvent::WriteBlocked, Some(reason)),
        Flag::Conflicted => (FileEvent::Conflicted, None),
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
            // Both were the retired `tasks` serializer's alone; nothing writes them.
            quarantine_blob_hash: None,
            document: None,
        },
    )?;
    Ok(())
}

/// Both sides changed since the base. When they changed to the same document they have converged:
/// the file already says what the KB says, so it is settled with nothing written. Otherwise the
/// mount's `conflict_policy` decides.
fn three_way_resolve(
    conn: &Connection,
    meta: &WriteMeta,
    f: &FileCtx<'_>,
    disk_doc: &SyncDoc,
    kb_doc: &SyncDoc,
) -> Result<Outcome> {
    let FileCtx {
        ctx,
        bare_uri,
        ser_name,
        serializer,
        journal,
        ..
    } = *f;
    let kb_bytes = serializer.render(kb_doc)?;
    if serializer.render(disk_doc)? == kb_bytes {
        let items = current_bindings(conn, bare_uri)?;
        settle(conn, meta, bare_uri, ser_name, &kb_bytes, &items)?;
        return Ok(Outcome::Merged);
    }
    match ctx.conflict_policy.as_str() {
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
    }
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
            document: None,
        },
    )?;
    Ok(())
}

/// Re-affirm an `ok` journal for a file whose flag has cleared with no remaining drift.
fn mark_ok(
    conn: &Connection,
    meta: &WriteMeta,
    bare_uri: &str,
    ser_name: &str,
    hash: &str,
    bytes: &[u8],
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
            document: None,
        },
    )?;
    Ok(())
}

/// The journal status this conclusion settles on, asked of `crate::lifecycle`.
///
/// The **one** place `sync_state.status` gets a value. It had four hand-written spellings, and
/// two of them were the same string for two different states — a quarantine and a blocked write
/// were both `needs_attention`, and `Outcome::Refused`'s own doc warns that the reason "must be
/// read rather than assumed". The state set says which; this maps it back to the column.
///
/// # Errors
/// Errors if the journal cannot be read, or if the conclusion is one the machine does not
/// declare from this file's current state.
fn journal_status(conn: &Connection, bare_uri: &str, event: FileEvent) -> Result<&'static str> {
    let row = sync_state::get(conn, bare_uri)?;
    let from = FileState::from_journal(row.as_ref().map(|r| r.status.as_str()));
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
// Apply (KB write side)
// ---------------------------------------------------------------------------

/// Apply `doc` to the KB: create or update its item, placed under the file's namespace, and
/// detach any item bound to the file that the document no longer holds. Returns the item ids
/// the doc now maps to.
///
/// **This is the only path by which the disk side reaches the KB**, so the "does this mount
/// import?" rule lives here rather than at each caller. A caller that reaches here without
/// checking is a loud failure rather than a quiet deletion: an earlier caller that skipped the
/// check let a hand edit to a file on an export-only mount detach the KB items behind it.
fn apply_doc(
    conn: &Connection,
    meta: &WriteMeta,
    f: &FileCtx<'_>,
    doc: &SyncDoc,
) -> Result<Vec<ItemId>> {
    let FileCtx {
        ctx,
        path,
        bare_uri,
        ..
    } = *f;
    if !ctx.imports() {
        return Err(Error::Types(TypeError::Validation(format!(
            "refusing to write the disk side of {} into the KB: this mount does not import. \
             This is a bug in the caller — it should have resolved the file without importing.",
            path.display()
        ))));
    }
    let home = ns::ensure(conn, meta, &namespace_for(ctx, path))?;

    // The item already bound to this file, if there is one.
    let existing = binding::item_for_uri(conn, bare_uri)?;

    let mut items = Vec::new();
    for it in &doc.items {
        let id = match existing {
            Some(id) => {
                update_item(conn, meta, id, it, home)?;
                id
            }
            None => create_item(conn, meta, ctx, it, bare_uri, home)?,
        };
        items.push(id);
    }

    // An item that vanished from the file is detached (rebound to `managed:`) so it is not
    // re-exported — non-destructive: the item and its history survive (design D25).
    if let Some(id) = existing.filter(|id| !items.contains(id)) {
        binding::set(conn, meta, id, "managed:", None, None)?;
    }
    Ok(items)
}

/// Create a new item for a [`SyncItem`], placing it under its home namespace and binding it to
/// `uri`. `content_hash` is left `None` so two identical files do not dedup-collapse into one item
/// (the uri is the real identity).
fn create_item(
    conn: &Connection,
    meta: &WriteMeta,
    ctx: &Ctx,
    it: &SyncItem,
    uri: &str,
    home: NamespaceId,
) -> Result<ItemId> {
    // A file whose item was detached keeps its file-derived uid. Bringing the file back mints the
    // same uid, so a plain insert hits the UNIQUE constraint and the whole sync fails. Re-attaching
    // instead is both the fix and the better semantics: the same item, with its history intact,
    // rather than a stranger wearing its name.
    let existing = item::id_for_uid(conn, uri)?;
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
        placement::place(conn, meta, id, home, PlacementRole::Primary, it.position)?;
    }
    Ok(id)
}

/// Update an existing item to match a [`SyncItem`]: content and primary placement — each only
/// when it actually differs, to keep the changelog quiet. A file carries no tags, so an import
/// leaves the item's tags as they are.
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
    task::set_primary_home(conn, meta, id, home, it.position)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// KB read side — assemble a SyncDoc from the items bound to a file
// ---------------------------------------------------------------------------

/// Build a [`SyncDoc`] from the current KB state of a file: the item bound to it. The inverse of
/// [`apply_doc`], so `render(assemble_kb_doc)` reproduces the last-synced base when the KB is
/// unchanged.
fn assemble_kb_doc(conn: &Connection, bare_uri: &str) -> Result<SyncDoc> {
    let mut doc = SyncDoc::default();
    // The item bound to this file, skipped when its row or its primary placement is gone (the
    // export guard, `dropped_items`, refuses to write that absence over the file).
    if let Some(id) = binding::item_for_uri(conn, bare_uri)? {
        if let Some(item) = kb_item(conn, id)? {
            doc.items.push(item);
        }
    }
    Ok(doc)
}

/// The [`SyncItem`] for an item bound to a file: its kind and content, at the position of its
/// primary placement. `None` when the item has no row or no primary placement.
fn kb_item(conn: &Connection, id: ItemId) -> Result<Option<SyncItem>> {
    let row: Option<(String, Option<String>, i64)> = conn
        .prepare_cached(
            "SELECT i.kind, i.content, p.position FROM items i
             JOIN placements p ON p.item_id = i.id AND p.role = 'primary'
             WHERE i.id = ?1
             LIMIT 1",
        )?
        .query_row([id.get()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    Ok(row.map(|(kind, content, position)| {
        let mut item = SyncItem::new("", &kind, content.unwrap_or_default());
        item.position = position;
        item
    }))
}

/// Parse the last-synced base bytes back into a document; `None` if the base blob is missing.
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

/// The current `local_id -> ItemId` map for a file: its one item, under the empty local id.
fn existing_by_local(conn: &Connection, bare_uri: &str) -> Result<HashMap<String, ItemId>> {
    Ok(binding::item_for_uri(conn, bare_uri)?
        .map(|id| (String::new(), id))
        .into_iter()
        .collect())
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

/// The mirror namespace for a file: the mount namespace, the file's parent directories, and
/// **the filename itself** as the final segment (design D39.1).
///
/// One namespace, one file. It was introduced for a stronger reason that no longer applies: every file in a directory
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
mod archive_skip {
    use super::archive_probe::ARCHIVE_WRITES;
    use super::sync;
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
        let path = dir.path().join("notes.md");
        std::fs::write(&path, "ship it\n").unwrap();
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
                "document",
                Some("**/*.md"),
                None,
                ConflictPolicy::KbWins,
            )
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
            conn.execute(
                "UPDATE items SET content = 'shipped' WHERE kind = 'document'",
                [],
            )?;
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
        let edited = String::from_utf8(std::fs::read(&path).unwrap()).unwrap() + " and another\n";
        std::fs::write(&path, &edited).unwrap();
        let before = archive_writes();
        sync(&db, "docs/plan").unwrap();
        assert_eq!(archive_writes(), before + 1, "new bytes must be archived");
        assert!(archived(&db, edited.as_bytes()));
    }
}
