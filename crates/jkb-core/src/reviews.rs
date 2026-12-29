//! A task's review record: which review rounds were recorded against it, at which HEAD, and whether a
//! landing waived the gate (design D52.7, supersedes D38.4's facets).
//!
//! **Not tags.** These three facts decide the land gate, and a tag is content any writer may set —
//! including the sync engine applying a line of a `tasks.md` that an agent in the dev container
//! edited (`#review-waived=x` waived the gate; hole H3). `tag.rs` records why the answer is not a
//! reserved facet: that apparatus was tried once, for `base`, and six choke points did not close it.
//! The fact moves out of the facet namespace instead, and the gate reads only this table, so a
//! `reviewed=` tag is ordinary content that nothing trusts.
//!
//! **Append-only, and not changelogged**, like `task_transitions`: a review happened, and an undo of
//! the transaction that recorded it does not un-happen it. The writers are `task.review_record`
//! ([`record`]), `task.review_file` ([`record_filing`]) and a landing ([`waive`], [`gate_on_host`]).
//!
//! **A round is snapshotted when it is first recorded** ([`Round`]): which findings it holds, which of
//! them were must-fix, and the file each names. Everything that asks "was the last round clean", "did
//! the same area repeat", or "is this finding one of the task's" reads the snapshot, never the
//! findings' live priority, placement or tags — those are ordinary task content the implementer under
//! review can edit.

use std::collections::{BTreeSet, HashMap};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use jkb_types::{EdgeType, Error as TypeError, ItemId};

use crate::query::{Query, Scope};
use crate::store::WriteMeta;
use crate::{item, tag, Error, Result};

/// The facet a finding's area (the file it is in) is recorded under.
pub const FACET_AREA: &str = "area";

/// The tag every item `task.review_file` files carries, as `facet=value`, so a query can leave
/// review findings out (`-tag:finding=review`) wherever their namespaces are placed or mirrored.
/// A finding is an ordinary open task, mirrored into `tasks/`, and nothing else on it says what it
/// is: a work frontier that offered it would build a must-fix another implementer is fixing, or
/// start a designer on a concern. Content, like [`FACET_AREA`], not a fact anything is gated on.
pub const FINDING_TAG: (&str, &str) = ("finding", "review");

/// What the land gate reads about a task's reviews.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewState {
    /// The HEAD the newest recorded review ran against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed: Option<String>,
    /// Every recorded round's findings namespace, in recording order. The gate unions them: a newer
    /// round never retires an older round's open must-fix.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub namespaces: Vec<String>,
    /// The HEAD a `--no-review` landing waived the gate for, newest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waived: Option<String>,
    /// The HEAD a landing ran its gate on the host for, rather than in the dev container
    /// (`--gate-on-host`, D52.12), newest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_on_host: Option<String>,
}

impl ReviewState {
    /// Nothing recorded at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.reviewed.is_none()
            && self.namespaces.is_empty()
            && self.waived.is_none()
            && self.gate_on_host.is_none()
    }
}

const MAX_TEXT: usize = 1024;

fn check(what: &str, v: &str) -> Result<()> {
    if v.is_empty() || v.len() > MAX_TEXT {
        return Err(Error::Types(TypeError::Validation(format!(
            "a {what} of 1 to {MAX_TEXT} bytes"
        ))));
    }
    Ok(())
}

/// Which namespaces a caller may record as a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundSource<'a> {
    /// Only one this principal's own `task.review_file` filed ([`record_filing`]); the round is exactly
    /// what it filed. Anyone but the operator.
    Filed(&'a str),
    /// Any namespace, its round being the tasks under it — the operator's `/review-log`, whose
    /// findings reach the KB through a mount rather than a filing.
    AnyNamespace,
}

/// Record that a review of `task` ran at `sha`, filing its findings under `ns`. Recording the same
/// round twice is a no-op. The round is snapshotted the first time any task records it, and every
/// finding of the snapshot is linked `found_in` to `task` ([`link_findings`]), so a staging round
/// recorded against each task it credits shows its findings under each of them.
///
/// # Errors
/// [`Error::Types`] for an empty or oversized value, a namespace `source` does not allow, or a
/// database error.
pub fn record(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    ns: &str,
    sha: &str,
    actor: &str,
    source: RoundSource<'_>,
) -> Result<()> {
    check("findings namespace", ns)?;
    check("sha", sha)?;
    let round = snapshot_round(conn, ns, actor, source)?;
    let findings: Vec<ItemId> = conn
        .prepare_cached("SELECT item_id FROM review_round_findings WHERE round_id = ?1")?
        .query_map([round], |r| Ok(ItemId::new(r.get::<_, i64>(0)?)))?
        .collect::<rusqlite::Result<_>>()?;
    link_findings(conn, meta, task, &findings)?;
    let exists: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM reviews
                            WHERE item_id = ?1 AND kind = 'recorded' AND ns = ?2 AND sha = ?3)",
        )?
        .query_row(params![task.get(), ns, sha], |r| r.get(0))?;
    if !exists {
        insert(conn, meta, task, "recorded", Some(ns), sha, actor)?;
    }
    Ok(())
}

/// Record that `task` landed at `sha` with the review gate waived (`--no-review`).
///
/// # Errors
/// [`Error::Types`] for an empty or oversized value, or a database error.
pub fn waive(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    sha: &str,
    actor: &str,
) -> Result<()> {
    check("sha", sha)?;
    insert(conn, meta, task, "waived", None, sha, actor)
}

/// Record that a landing of `task` at `sha` ran its gate on the host (`--gate-on-host`, D52.12): the
/// candidate's own, container-written code, run as the operator — by the operator's choice, visibly.
///
/// # Errors
/// [`Error::Types`] for an empty or oversized value, or a database error.
pub fn gate_on_host(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    sha: &str,
    actor: &str,
) -> Result<()> {
    check("sha", sha)?;
    insert(conn, meta, task, "gate_on_host", None, sha, actor)
}

fn insert(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    kind: &str,
    ns: Option<&str>,
    sha: &str,
    actor: &str,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO reviews (item_id, kind, ns, sha, actor, txn_id, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
    )?
    .execute(params![task.get(), kind, ns, sha, actor, meta.txn_id])?;
    Ok(())
}

/// Link each of `findings` to the task it was found in, `task`, with a
/// [`jkb_types::EdgeType::FoundIn`] edge (finding → task): the one seam that writes one, called by
/// a filing (`task.review_file`) and by a recording ([`record`]), so neither caller has to remember
/// it. A finding that is `task` itself is skipped (no self-loop), and an edge already present is
/// left alone, so linking again writes nothing and journals nothing. Each new edge is changelogged
/// as an `insert` by [`crate::edge::link`], so an undo of the transaction removes it.
///
/// **No gate reads the edge**: the frontier and `is_blocked` follow `depends_on`, subtasks and step
/// counts follow containment, and the land gate and shelving read the round snapshot. A finding
/// linked here never holds its task. Besides display, one reader picks by it:
/// [`newest_unrecorded_filing_below`] reads back only a filing linked to a task of the branch being
/// recorded.
///
/// # Errors
/// A database error.
pub fn link_findings(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    findings: &[ItemId],
) -> Result<()> {
    let mut present = conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM edges
                        WHERE src_item_id = ?1 AND dst_item_id = ?2 AND type = ?3)",
    )?;
    for &finding in findings {
        if finding == task {
            continue;
        }
        let exists: bool = present.query_row(
            params![finding.get(), task.get(), EdgeType::FoundIn.as_str()],
            |r| r.get(0),
        )?;
        if !exists {
            crate::edge::link(conn, meta, finding, task, EdgeType::FoundIn, None)?;
        }
    }
    Ok(())
}

/// One finding a review of a task filed, as [`findings_of`] answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFinding {
    /// The finding.
    pub id: ItemId,
    /// The round it belongs to: the namespace it was filed into, else the recorded round whose
    /// snapshot holds it.
    pub round: Option<String>,
    /// Whether that round's snapshot held it as must-fix; `None` when no recorded round holds it.
    pub must_fix: Option<bool>,
    /// The recording order of its round, when recorded (`review_rounds.id`): rounds sort by it.
    pub recorded: Option<i64>,
}

/// The findings linked `found_in` to `task` ([`link_findings`]), at any status: ordered by their
/// round's recording order (unrecorded rounds last), then by round name and id. For display only.
///
/// # Errors
/// A database error.
pub fn findings_of(conn: &Connection, task: ItemId) -> Result<Vec<FoundFinding>> {
    let mut rows: Vec<FoundFinding> = conn
        .prepare_cached(
            "SELECT e.src_item_id,
                    (SELECT ns FROM review_filings WHERE item_id = e.src_item_id
                      ORDER BY ns LIMIT 1),
                    (SELECT r.ns FROM review_round_findings f
                       JOIN review_rounds r ON r.id = f.round_id
                      WHERE f.item_id = e.src_item_id ORDER BY r.id LIMIT 1)
               FROM edges e
              WHERE e.dst_item_id = ?1 AND e.type = ?2",
        )?
        .query_map(params![task.get(), EdgeType::FoundIn.as_str()], |r| {
            let filed: Option<String> = r.get(1)?;
            let snapshot: Option<String> = r.get(2)?;
            Ok(FoundFinding {
                id: ItemId::new(r.get(0)?),
                round: filed.or(snapshot),
                must_fix: None,
                recorded: None,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut snap = conn.prepare_cached(
        "SELECT f.must_fix, r.id FROM review_round_findings f
           JOIN review_rounds r ON r.id = f.round_id
          WHERE f.item_id = ?1 AND r.ns = ?2",
    )?;
    for row in &mut rows {
        let Some(ns) = &row.round else { continue };
        if let Some((must_fix, round)) = snap
            .query_row(params![row.id.get(), ns], |r| {
                Ok((r.get::<_, bool>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()?
        {
            row.must_fix = Some(must_fix);
            row.recorded = Some(round);
        }
    }
    rows.sort_by(|a, b| {
        (a.recorded.is_none(), a.recorded, &a.round, a.id).cmp(&(
            b.recorded.is_none(),
            b.recorded,
            &b.round,
            b.id,
        ))
    });
    Ok(rows)
}

/// Record that `filed_by` filed `items` into the new namespace `ns` (`task.review_file`).
///
/// # Errors
/// [`Error::Types`] for an empty or oversized namespace, or a database error.
pub fn record_filing(conn: &Connection, ns: &str, items: &[ItemId], filed_by: &str) -> Result<()> {
    check("findings namespace", ns)?;
    let mut stmt = conn.prepare_cached(
        "INSERT OR IGNORE INTO review_filings (ns, item_id, filed_by) VALUES (?1, ?2, ?3)",
    )?;
    for id in items {
        stmt.execute(params![ns, id.get(), filed_by])?;
    }
    Ok(())
}

/// The review namespace that `ns` is or lies inside, if any: one filed or recorded, or any
/// `repos/<repo>/codereviews/<folder>` — where `/review-log` mounts a round, which is neither until
/// the operator records it, and which a recording then snapshots whole (review round 4: a line a
/// worker put there first became another task's finding) — and each of these through its
/// `tasks/…` mirror (D26/D32, [`crate::task::mirror_forms`]), which a recording may name as well
/// (rounds 5–6).
/// A caller held to one task places nothing there, whatever its task's own placements: a worker bound
/// to a finding lives in the round, and "beside its task" would otherwise be inside it.
///
/// # Errors
/// A database error.
pub fn review_namespace_containing(conn: &Connection, ns: &str) -> Result<Option<String>> {
    for candidate in &crate::task::mirror_forms(ns) {
        let known = conn
            .prepare_cached(
                "SELECT ns FROM (SELECT ns FROM review_rounds UNION SELECT ns FROM review_filings)
                 WHERE ns = ?1 OR substr(?1, 1, length(ns) + 1) = ns || '/'
                 LIMIT 1",
            )?
            .query_row([candidate], |r| r.get(0))
            .optional()?;
        if known.is_some() {
            return Ok(known);
        }
    }
    // By name, under any of its names, the same answer from each (round 7).
    Ok(crate::task::mirror_forms(ns).iter().find_map(|form| {
        let parts: Vec<&str> = form.split('/').take(4).collect();
        match parts.as_slice() {
            ["repos" | "tasks", repo, "codereviews", folder]
                if !repo.is_empty() && !folder.is_empty() =>
            {
                Some(parts.join("/"))
            }
            _ => None,
        }
    }))
}

/// The recorded round `ns` is, lies inside, or contains, if any. Filing there would put findings under
/// a round another recording already fixed.
///
/// # Errors
/// A database error.
pub fn round_overlapping(conn: &Connection, ns: &str) -> Result<Option<String>> {
    // Under any of its names: a round recorded through its `tasks/` mirror still holds its home
    // (review round 6).
    for candidate in &crate::task::mirror_forms(ns) {
        let found = conn
            .prepare_cached(
                "SELECT ns FROM review_rounds
                 WHERE ns = ?1 OR substr(?1, 1, length(ns) + 1) = ns || '/'
                    OR substr(ns, 1, length(?1) + 1) = ?1 || '/'
                 LIMIT 1",
            )?
            .query_row([candidate], |r| r.get(0))
            .optional()?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// Whether `ns` is a **parent of review rounds** rather than a round: a repository's
/// `repos/<repo>/codereviews` itself, or a namespace inside it that a recorded round or a filing lies
/// strictly below — and never one that is, or lies inside, a recorded round or a filing. Under any of
/// its names ([`crate::task::mirror_forms`]).
///
/// `task.review_file` files a parent's review into a fresh round below it ([`fresh_round`]), and
/// `task.review_record` records the caller's newest unrecorded filing below it
/// ([`newest_unrecorded_filing_below`]), so a reviewer handed a parent never has to invent a round's
/// name. An explicit leaf is not a parent, so the overlap refusals still hold against it.
///
/// # Errors
/// A database error.
pub fn is_rounds_parent(conn: &Connection, ns: &str) -> Result<bool> {
    let forms = crate::task::mirror_forms(ns);
    let mut under_codereviews = false;
    let mut root = false;
    for form in &forms {
        let parts: Vec<&str> = form.split('/').collect();
        if let ["repos" | "tasks", repo, "codereviews", rest @ ..] = parts.as_slice() {
            if !repo.is_empty() {
                under_codereviews = true;
                root |= rest.is_empty();
            }
        }
    }
    if !under_codereviews {
        return Ok(false);
    }
    let mut below = false;
    for form in &forms {
        // At or inside a round or a filing: this is (part of) a round, never a parent of one.
        let at_or_inside: bool = conn
            .prepare_cached(
                "SELECT EXISTS (
                   SELECT 1 FROM (SELECT ns FROM review_rounds UNION SELECT ns FROM review_filings)
                   WHERE ns = ?1 OR substr(?1, 1, length(ns) + 1) = ns || '/')",
            )?
            .query_row([form], |r| r.get(0))?;
        if at_or_inside {
            return Ok(false);
        }
        below |= conn
            .prepare_cached(
                "SELECT EXISTS (
                   SELECT 1 FROM (SELECT ns FROM review_rounds UNION SELECT ns FROM review_filings)
                   WHERE substr(ns, 1, length(?1) + 1) = ?1 || '/')",
            )?
            .query_row([form], |r| r.get::<_, bool>(0))?;
    }
    Ok(root || below)
}

/// The longest branch slug a derived round name carries, in characters.
const MAX_ROUND_SLUG: usize = 48;

/// `label` as one namespace segment: lowercase ASCII letters and digits, anything else one `-`.
fn round_slug(label: &str) -> String {
    let mut out = String::new();
    for c in label.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(MAX_ROUND_SLUG).collect();
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "review".to_owned()
    } else {
        out.to_owned()
    }
}

/// The most rounds one day and branch may derive below one parent.
const MAX_ROUNDS_PER_DAY: u32 = 10_000;

/// A fresh round below the parent `parent` ([`is_rounds_parent`]):
/// `<parent>/<YYYYMMDD>-<branch slug>-<n>`, today's date in UTC, `branch` slugged to one segment
/// (`review` when there is none), and `n` the smallest from 1 whose namespace overlaps no recorded
/// round, holds no filing, lies in or around none, and holds no item. Two reviews of different
/// branches the same day differ by the slug, and two of one branch by `n`.
///
/// # Errors
/// [`Error::Types`] when every `n` is taken, or a database error.
pub fn fresh_round(conn: &Connection, parent: &str, branch: Option<&str>) -> Result<String> {
    let date: String = conn
        .prepare_cached("SELECT strftime('%Y%m%d', 'now')")?
        .query_row([], |r| r.get(0))?;
    let slug = round_slug(branch.unwrap_or(""));
    for n in 1..=MAX_ROUNDS_PER_DAY {
        let candidate = format!("{parent}/{date}-{slug}-{n}");
        if round_overlapping(conn, &candidate)?.is_some() || filing_overlapping(conn, &candidate)? {
            continue;
        }
        let held = Query {
            scope: Scope::Subtree(candidate.clone()),
            ..Query::default()
        }
        .evaluate(conn)?;
        if held.is_empty() {
            return Ok(candidate);
        }
    }
    Err(Error::Types(TypeError::Validation(format!(
        "no fresh review round is left under `{parent}` for {date}-{slug}: file the review into a \
         namespace of its own"
    ))))
}

/// Whether a filing is at, inside or around `ns`, under any of its names.
fn filing_overlapping(conn: &Connection, ns: &str) -> Result<bool> {
    for form in &crate::task::mirror_forms(ns) {
        let found: bool = conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM review_filings
                   WHERE ns = ?1 OR substr(?1, 1, length(ns) + 1) = ns || '/'
                      OR substr(ns, 1, length(?1) + 1) = ?1 || '/')",
            )?
            .query_row([form], |r| r.get(0))?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The namespace of `filed_by`'s newest filing strictly below `parent` that no round records yet and
/// that reviewed `branch`, under any of `parent`'s names: the round a reviewer handed `parent` filed,
/// read back so it can be recorded under the same name. Newest by the filed items' ids, which are
/// never reused. An already recorded filing is never the answer: recording it again against another
/// branch would read an old round as a review of this one.
///
/// A filing reviewed `branch` when one of its items is linked `found_in` ([`link_findings`]) to a
/// task carrying `branch=<branch>`. Without that, one label filing rounds for two branches — the
/// operator, unscoped, filing for branch A and then for branch B from the same parent — would have
/// `record --branch A` read back B's newer round and record it as A's review. A filing linked to no
/// task (an unbound filing naming no `task`) reviewed no branch, so it is recorded by naming its
/// round.
///
/// # Errors
/// A database error.
pub fn newest_unrecorded_filing_below(
    conn: &Connection,
    parent: &str,
    filed_by: &str,
    branch: &str,
) -> Result<Option<String>> {
    let mut newest: Option<(i64, String)> = None;
    for form in &crate::task::mirror_forms(parent) {
        let found: Option<(i64, String)> = conn
            .prepare_cached(
                "SELECT f.item_id, f.ns FROM review_filings f
                 WHERE f.filed_by = ?2 AND substr(f.ns, 1, length(?1) + 1) = ?1 || '/'
                   AND NOT EXISTS (SELECT 1 FROM review_rounds r WHERE r.ns = f.ns)
                   AND EXISTS (
                     SELECT 1 FROM review_filings g
                       JOIN edges e ON e.src_item_id = g.item_id AND e.type = ?4
                       JOIN tag_applications t ON t.item_id = e.dst_item_id
                      WHERE g.ns = f.ns AND t.facet = ?5 AND t.value = ?3)
                 ORDER BY f.item_id DESC LIMIT 1",
            )?
            .query_row(
                params![
                    form,
                    filed_by,
                    branch,
                    EdgeType::FoundIn.as_str(),
                    crate::location::FACET_BRANCH
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some(f) = found {
            if newest.as_ref().is_none_or(|(id, _)| f.0 > *id) {
                newest = Some(f);
            }
        }
    }
    Ok(newest.map(|(_, ns)| ns))
}

/// The area a finding names: its `area=` facet, or — for a finding filed before that facet existed —
/// the file in its title, which `review file` wrote as `summary — file[:line]`.
fn area_of(meta: &item::ItemMeta, tags: &[(String, String)]) -> Option<String> {
    if let Some((_, v)) = tags.iter().find(|(f, _)| f == FACET_AREA) {
        return Some(v.clone());
    }
    let title = item::title_of(meta);
    let (_, tail) = title.rsplit_once(" — ")?;
    let file = match tail.rsplit_once(':') {
        Some((f, line)) if line.chars().all(|c| c.is_ascii_digit()) && !line.is_empty() => f,
        _ => tail,
    };
    (!file.is_empty() && !file.contains(' ')).then(|| file.to_owned())
}

/// Whether a finding of this priority is a must-fix: the one threshold the round snapshot, and so
/// the land gate, and every display of a finding not yet recorded in a round share.
#[must_use]
pub fn is_must_fix(priority: Option<i64>) -> bool {
    priority.is_some_and(|p| p <= 1)
}

/// Snapshot the round `ns` if no recording has yet, returning its id (its recording order).
fn snapshot_round(
    conn: &Connection,
    ns: &str,
    actor: &str,
    source: RoundSource<'_>,
) -> Result<i64> {
    let existing: Option<i64> = conn
        .prepare_cached("SELECT id FROM review_rounds WHERE ns = ?1")?
        .query_row([ns], |r| r.get(0))
        .optional()?;
    let filings: Vec<(ItemId, String)> = conn
        .prepare_cached(
            "SELECT item_id, filed_by FROM review_filings WHERE ns = ?1 ORDER BY item_id",
        )?
        .query_map([ns], |r| Ok((ItemId::new(r.get::<_, i64>(0)?), r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if let RoundSource::Filed(by) = source {
        // Checked even for a round already recorded: a caller that may record only its own filings
        // must not ride on a namespace the operator, or another worker, chose.
        if filings.is_empty() || filings.iter().any(|(_, f)| f != by) {
            return Err(Error::Types(TypeError::Validation(format!(
                "`{ns}` is not a namespace this caller filed with `jkb task review file` — only the \
                 operator records a review someone else filed, or whose findings reached the KB \
                 another way (a mounted `/review-log` folder), because the round a task records \
                 decides which tasks its workers may write. Record it on the host: `jkb task review \
                 record --branch <branch> --findings {ns}`"
            ))));
        }
    }
    let filed: Vec<ItemId> = filings.into_iter().map(|(id, _)| id).collect();
    if let Some(id) = existing {
        return Ok(id);
    }
    // Another name for a recorded round — its `tasks/` mirror — or a namespace in or around one is
    // not a new round: snapshotting it again would read today's priorities into a round newer than
    // the one recorded, and turn the land gate's last-round verdict either way (review round 8).
    if let Some(round) = round_overlapping(conn, ns)? {
        return Err(Error::Types(TypeError::Validation(format!(
            "`{ns}` is, or lies in or around, the round already recorded as `{round}` — record \
             `{round}` itself; a finding that matters after a round is recorded is another round"
        ))));
    }
    let ids = if filed.is_empty() {
        Query {
            kind: Some("task".to_owned()),
            scope: Scope::Subtree(ns.to_owned()),
            ..Query::default()
        }
        .evaluate(conn)?
    } else {
        filed
    };
    let id: i64 = conn
        .prepare_cached(
            "INSERT INTO review_rounds (ns, actor, recorded_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) RETURNING id",
        )?
        .query_row(params![ns, actor], |r| r.get(0))?;
    let metas = item::get_many(conn, &ids)?;
    let tags = tag::applications_for(conn, &ids)?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO review_round_findings (round_id, item_id, must_fix, area)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for item_id in &ids {
        let Some(m) = metas.get(item_id) else {
            continue;
        };
        let must_fix = is_must_fix(m.priority);
        let area = area_of(m, tags.get(item_id).map_or(&[][..], Vec::as_slice));
        stmt.execute(params![id, item_id.get(), must_fix, area])?;
    }
    Ok(id)
}

/// One review round, as it stood when it was first recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round {
    /// Its findings namespace.
    pub ns: String,
    /// Its recording order: rounds are compared by when they were recorded, never by what their
    /// findings look like now.
    pub filed: i64,
    /// How many findings it held as must-fix (priority 1 or above) when recorded, **at any status**
    /// since: fixing a finding does not make the round that found it clean.
    pub must_fix: usize,
    /// The files its must-fix findings name.
    pub areas: Vec<String>,
}

/// The rounds recorded under `namespaces`, oldest recording first. A namespace no review recorded is
/// not a round.
///
/// # Errors
/// A database error.
pub fn rounds_in(conn: &Connection, namespaces: &[String]) -> Result<Vec<Round>> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT r.id, f.must_fix, f.area FROM review_rounds r
         LEFT JOIN review_round_findings f ON f.round_id = r.id
         WHERE r.ns = ?1",
    )?;
    for ns in namespaces {
        let rows = stmt.query_map([ns], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<bool>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        let mut round: Option<Round> = None;
        let mut areas = BTreeSet::new();
        for row in rows {
            let (id, must_fix, area) = row?;
            let r = round.get_or_insert_with(|| Round {
                ns: ns.clone(),
                filed: id,
                must_fix: 0,
                areas: Vec::new(),
            });
            if must_fix == Some(true) {
                r.must_fix += 1;
                areas.extend(area);
            }
        }
        if let Some(mut r) = round {
            r.areas = areas.into_iter().collect();
            out.push(r);
        }
    }
    out.sort_by_key(|r| r.filed);
    Ok(out)
}

/// The findings `task`'s recorded rounds held as must-fix when they were recorded — what the land
/// gate counts as open until each is finished, wherever it has since been moved and whatever its
/// priority now reads.
///
/// # Errors
/// A database error.
pub fn must_fix_findings(conn: &Connection, namespaces: &[String]) -> Result<Vec<ItemId>> {
    let mut stmt = conn.prepare_cached(
        "SELECT f.item_id FROM review_rounds r JOIN review_round_findings f ON f.round_id = r.id
         WHERE r.ns = ?1 AND f.must_fix",
    )?;
    let mut out = BTreeSet::new();
    for ns in namespaces {
        for id in stmt.query_map([ns], |r| r.get::<_, i64>(0))? {
            out.insert(id?);
        }
    }
    Ok(out.into_iter().map(ItemId::new).collect())
}

/// Whether `target` is a finding of one of `task`'s recorded rounds — the findings a principal scoped
/// to `task` may work on. Read from the snapshot, so naming a namespace never widens it.
///
/// # Errors
/// A database error.
pub fn is_finding_of(conn: &Connection, task: ItemId, target: ItemId) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (
                 SELECT 1 FROM reviews v
                 JOIN review_rounds r ON r.ns = v.ns
                 JOIN review_round_findings f ON f.round_id = r.id
                 WHERE v.item_id = ?1 AND v.kind = 'recorded' AND f.item_id = ?2)",
        )?
        .query_row(params![task.get(), target.get()], |r| r.get(0))?)
}

/// Move the still-open findings of `task`'s recorded rounds that sit directly under a plan step to
/// their repo's Open work › Inbox: what a task reaching a terminal status does
/// ([`crate::transition::perform`] calls this), so a nit left open on purpose — or a finding about
/// work that was abandoned — does not keep the reviewed task's plan from archiving, and stays
/// visible for triage. In the callee because the operator's own `task set --status done`, a pull
/// request observed merged, and a cancel all finish a task, and a rule each had to remember would be
/// forgotten by one.
///
/// Which findings: those of `task`'s *recorded* rounds, read from the round snapshot like
/// [`is_finding_of`], that are open tasks contained directly by a plan step other than a triage step
/// — and only of a round **every** task recorded against is terminal. A round of a staging branch is
/// recorded against each task it credits, and its findings are still the open work of the ones not
/// yet finished; the last of them to finish shelves them. A round recorded after all of them
/// finished is not shelved by being recorded, nor by a terminal-to-terminal transition of one of its
/// tasks (shelving runs only on a transition *into* a terminal status): its findings are new work
/// about that step and keep its plan open until someone triages them (the design's Q4). Only a
/// later finish does shelve it — one of its tasks reopened and then finished again, with every
/// task of the round terminal once more — because that task finished with the findings still open.
/// A finding someone moved by hand (under a task, or already into an Inbox) is left where it is, and
/// so is one whose round namespace names no repo this knowledge base knows — a namespace mapped to a
/// step filed it there, which is the operator's choice. Each move is [`crate::task::move_under`],
/// changelogged, so an undo of the transaction that finished the task puts them back. Answers the
/// findings it moved.
///
/// **Never fails a transition over where a finding goes**: when a repo's Open work tree is not
/// where it should be ([`crate::plan::triage_step`] refuses it), or a move is refused, that
/// finding is left where it is and the writes made trying are rolled back to a savepoint. Every way
/// a task finishes runs through here, and a misplaced Inbox must not stop a landing.
///
/// # Errors
/// A database error.
pub fn shelve_open_findings(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
) -> Result<Vec<ItemId>> {
    let open: Vec<(i64, String, String)> = conn
        .prepare_cached(concat!(
            "SELECT f.item_id, r.ns, p.uid FROM reviews v
               JOIN review_rounds r ON r.ns = v.ns
               JOIN review_round_findings f ON f.round_id = r.id
               JOIN items i ON i.id = f.item_id
               JOIN containment c ON c.child_item_id = i.id
               JOIN items p ON p.id = c.parent_item_id
              WHERE v.item_id = ?1 AND v.kind = 'recorded'
                AND i.kind = 'task' AND p.kind = ?2 AND ",
            jkb_types::sql_not_terminal!("i.status"),
            " AND NOT EXISTS (
                 SELECT 1 FROM reviews o JOIN items t ON t.id = o.item_id
                  WHERE o.ns = r.ns AND o.kind = 'recorded' AND ",
            jkb_types::sql_not_terminal!("t.status"),
            ") ORDER BY r.id, f.item_id"
        ))?
        .query_map(params![task.get(), crate::design::STEP_KIND], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut moved = Vec::new();
    let mut seen = BTreeSet::new();
    for (finding, ns, step) in open {
        if !seen.insert(finding) || crate::plan::is_triage_step_uid(&step) {
            continue;
        }
        let Some(repo) = crate::mount::repo_of_namespace(&ns) else {
            continue;
        };
        if !crate::plan::knows_repo(conn, &repo)? {
            continue;
        }
        let finding = ItemId::new(finding);
        conn.execute_batch("SAVEPOINT shelve_finding")?;
        let shelved = crate::plan::triage_step(conn, meta, &repo).and_then(|inbox| {
            // The triage step is never capped; `Exempt` says so where the step is derived.
            crate::task::move_under(conn, meta, finding, inbox, &crate::task::OverCap::Exempt)
        });
        match shelved {
            Ok(m) => {
                conn.execute_batch("RELEASE shelve_finding")?;
                if let crate::task::Moved::Moved { .. } = m {
                    moved.push(finding);
                }
            }
            Err(e) => {
                conn.execute_batch("ROLLBACK TO shelve_finding; RELEASE shelve_finding")?;
                if !matches!(e, Error::Types(TypeError::Validation(_))) {
                    return Err(e);
                }
            }
        }
    }
    Ok(moved)
}

/// `task`'s review state.
///
/// # Errors
/// A database error.
pub fn state(conn: &Connection, task: ItemId) -> Result<ReviewState> {
    Ok(state_for(conn, &[task])?.remove(&task).unwrap_or_default())
}

/// The review state of every task in `tasks`, in one query. A task with no record is absent.
///
/// # Errors
/// A database error.
pub fn state_for(conn: &Connection, tasks: &[ItemId]) -> Result<HashMap<ItemId, ReviewState>> {
    let mut out: HashMap<ItemId, ReviewState> = HashMap::new();
    if tasks.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT item_id, kind, ns, sha FROM reviews
         WHERE item_id IN (SELECT value FROM json_each(?1)) ORDER BY id",
    )?;
    let rows = stmt.query_map(
        [crate::sql::json_ids(tasks.iter().map(|id| id.get()))],
        |r| {
            Ok((
                ItemId::new(r.get::<_, i64>(0)?),
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    )?;
    for row in rows {
        let (id, kind, ns, sha) = row?;
        let s = out.entry(id).or_default();
        match kind.as_str() {
            "waived" => {
                s.waived = Some(sha);
                continue;
            }
            "gate_on_host" => {
                s.gate_on_host = Some(sha);
                continue;
            }
            _ => {}
        }
        s.reviewed = Some(sha);
        if let Some(ns) = ns {
            if !s.namespaces.contains(&ns) {
                s.namespaces.push(ns);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{record, state, waive};
    use crate::task::{create, NewTask};
    use crate::Db;

    /// A branch is one lowercase segment of letters, digits and single dashes, at most
    /// `MAX_ROUND_SLUG` long, and `review` when nothing is left of it.
    #[test]
    fn a_round_slug_is_one_tidy_segment() {
        assert_eq!(
            super::round_slug("swarm-task/Review_NS"),
            "swarm-task-review-ns"
        );
        assert_eq!(super::round_slug("--a//b--"), "a-b");
        assert_eq!(super::round_slug(""), "review");
        assert_eq!(super::round_slug("/é/"), "review");
        let long = super::round_slug(&"ab/".repeat(40));
        assert!(
            long.len() <= super::MAX_ROUND_SLUG && !long.ends_with('-'),
            "{long}"
        );
    }

    /// Only a repository's codereviews, or a namespace in it holding rounds, is a parent; nothing
    /// outside codereviews is, however many rounds it holds.
    #[test]
    fn only_codereviews_and_what_holds_rounds_in_it_are_parents() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, _| {
            super::record_filing(
                c,
                "repos/p/codereviews/batch/r1",
                &[jkb_types::ItemId::new(1)],
                "x",
            )?;
            for (ns, parent) in [
                ("repos/p/codereviews", true),
                ("tasks/p/codereviews", true),
                ("repos/p/codereviews/batch", true),
                ("repos/p/codereviews/batch/r1", false),
                ("repos/p/codereviews/batch/r1/must-fix", false),
                ("repos/p/codereviews/new", false),
                ("repos/p", false),
                ("tasks", false),
            ] {
                assert_eq!(super::is_rounds_parent(c, ns)?, parent, "{ns}");
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn rounds_accumulate_in_order_and_the_newest_head_is_the_reviewed_one() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .write_txn("t", |c, m| {
                create(
                    c,
                    m,
                    &NewTask::new("task:r", "R", crate::task::Under::inbox_of("t")),
                )
            })
            .unwrap();
        db.write_txn("t", move |c, m| {
            record(
                c,
                m,
                id,
                "reviews/2",
                "bbb",
                "reviewer@a1",
                super::RoundSource::AnyNamespace,
            )?;
            record(
                c,
                m,
                id,
                "reviews/1",
                "aaa",
                "reviewer@a1",
                super::RoundSource::AnyNamespace,
            )?;
            record(
                c,
                m,
                id,
                "reviews/1",
                "aaa",
                "reviewer@a1",
                super::RoundSource::AnyNamespace,
            )?;
            waive(c, m, id, "ccc", "operator")?;
            super::gate_on_host(c, m, id, "ddd", "operator")
        })
        .unwrap();
        let s = db.read(move |c| state(c, id)).unwrap();
        assert_eq!(
            s.namespaces,
            vec!["reviews/2", "reviews/1"],
            "recording order, deduplicated"
        );
        assert_eq!(
            s.reviewed.as_deref(),
            Some("aaa"),
            "the newest record's head"
        );
        assert_eq!(s.waived.as_deref(), Some("ccc"));
        assert_eq!(s.gate_on_host.as_deref(), Some("ddd"));
        assert_eq!(s.reviewed.as_deref(), Some("aaa"), "neither is a review");
        assert!(db
            .write_txn("t", move |c, m| record(
                c,
                m,
                id,
                "",
                "x",
                "a",
                super::RoundSource::AnyNamespace
            ))
            .is_err());
    }
}
