//! Approved without you: the designs approved by someone other than the operator, because the task's
//! strategy let them, read after the fact and never a gate — and Revisit, the operator's one action on
//! one.
//!
//! **Derived, with no bookkeeping of its own.** An approval without the operator is a workflow-log row
//! ([`super::store`]) with event `approve_design` whose role is not the operator's
//! ([`decisions::is_operator_role`], the one predicate every reader uses). The design it approved is
//! read from the task's body as it was then: the changelog keeps each earlier body, so text added
//! after the approval never shows as approved.
//!
//! Revisit ([`revisit`]) decides in one write transaction, through [`decide`], the function the feed
//! previews with: before anything is built on the design it sends the task back to `design_review`
//! for the operator (`revisit_design`, guarded by the `building` fact inside the transaction);
//! after, it files a change task against it and leaves the original — and any implementer on it —
//! untouched.

use jkb_types::{EdgeType, Error as TypeError, ItemId, TaskStatus};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use super::decisions::{self, Reason};
use super::store::{self, Actor, Moved};
use super::{Phase, WorkflowEvent};
use crate::changelog::{Entity, Op};
use crate::roles::Role;
use crate::store::WriteMeta;
use crate::task::{self, NewTask, Under};
use crate::{edge, item, tag, Error, Result};

/// The most approvals one read returns.
pub const MAX_LIMIT: usize = 500;

/// How many approvals a read returns when it names no limit.
pub const DEFAULT_LIMIT: usize = 50;

/// Above this many lines on either side, [`diff`] gives up on alignment: everything earlier is
/// removed and everything approved added.
pub const MAX_DIFF_LINES: usize = 2000;

/// Which approvals to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Only those this Claude Code session made (an actor of `session:<id>`).
    pub session: Option<String>,
    /// Only those on this task.
    pub task: Option<ItemId>,
    /// Only rows after this one.
    pub after_row: Option<i64>,
    /// At most this many, newest first ([`DEFAULT_LIMIT`] when 0; never more than [`MAX_LIMIT`]).
    pub limit: usize,
}

impl Filter {
    fn limit(&self) -> usize {
        match self.limit {
            0 => DEFAULT_LIMIT,
            n => n.min(MAX_LIMIT),
        }
    }
}

/// A task, as an approval names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRef {
    /// Its uid.
    pub uid: String,
    /// Its title.
    pub title: String,
}

/// One approval without the operator, as the log holds it: what a session's card counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRef {
    /// The `approve_design` row's id, ascending with time.
    pub row: i64,
    /// When (RFC 3339, UTC).
    pub at: String,
    /// The task.
    pub task: TaskRef,
    /// The session grant that admitted it, when one did ([`store::Via`]); absent when the task's own
    /// strategy let the approver, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<store::Via>,
}

/// The strategy a task runs, by name and version: why the approval needed no operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyRef {
    /// The strategy's name: a preset's, or an operator definition's.
    pub name: String,
    /// A definition's version; `None` for a preset.
    pub version: Option<i64>,
}

impl StrategyRef {
    /// Read from [`store::Current::source`] (`coordinated`, `mine@3`, `default:design-reviewed`).
    #[must_use]
    pub fn of_source(source: &str) -> Self {
        let name = source.strip_prefix("default:").unwrap_or(source);
        match name
            .rsplit_once('@')
            .and_then(|(n, v)| v.parse::<i64>().ok().map(|v| (n, v)))
        {
            Some((n, v)) => Self {
                name: n.to_owned(),
                version: Some(v),
            },
            None => Self {
                name: name.to_owned(),
                version: None,
            },
        }
    }
}

/// One line of [`diff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    /// `same`, `added` or `removed`.
    pub kind: DiffKind,
    /// The line.
    pub text: String,
}

/// What [`diff`] says of a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    /// In both.
    Same,
    /// Only in the approved design.
    Added,
    /// Only in the earlier one.
    Removed,
}

/// What Revisit would do, or did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Nothing is built yet: the task went back to `design_review`, for the operator.
    Returned,
    /// Building had begun: a change task was filed against it, and the original carries on.
    ChangeTask,
}

/// Revisit's verdict on one approval, for one caller: what it would do, and whether the caller may.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    /// Whether the caller may revisit it now.
    pub allowed: bool,
    /// What a revisit would do; `None` when there is nothing it could do (cancelled, superseded, or
    /// already waiting on a design).
    pub outcome: Option<Outcome>,
    /// Why not, when not allowed.
    pub refusal: Option<String>,
}

/// One approval without the operator, read in full: what the feed shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// The `approve_design` row's id.
    pub row: i64,
    /// When (RFC 3339, UTC).
    pub at: String,
    /// The task.
    pub task: TaskRef,
    /// Who approved: the recorded principal (`session:<id>`, `grant:<id>`, `<agent_type>@<id>`).
    pub actor: String,
    /// The Claude Code session that approved, when the actor is one; `None` for any other principal.
    pub session: Option<String>,
    /// What that session is called, when its records say: the operator's name for it, else Claude
    /// Code's title.
    pub session_name: Option<String>,
    /// The role it acted with.
    pub role: String,
    /// The strategy the task runs now: its own, unwidened.
    pub strategy: StrategyRef,
    /// The session grant that admitted the approval, when one did: the session, the strategy it ran
    /// and its scope, as recorded on the row ([`store::Via`]). Absent when the task's own strategy
    /// let the approver: why nothing waited on the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<store::Via>,
    /// The design approved: the last Design section of the body as it was then ([`design_at`]).
    pub design: String,
    /// The Design section before it in that body, if any.
    pub earlier: Option<String>,
    /// `earlier` to `design`, line by line ([`diff`]); empty when there is no earlier design.
    pub diff: Vec<DiffLine>,
    /// The approved design's "Operator decisions:" paragraph, or `None` for a design written before
    /// designs carried one.
    pub operator_decisions: Option<String>,
    /// The task's workflow phase now.
    pub phase: Phase,
    /// Whether building has begun since the approval ([`store::building_since`]).
    pub building: bool,
    /// When building began, if it has: the first implementer binding or lifecycle move since.
    pub building_since: Option<String>,
    /// What Revisit would do, for the caller ([`decide`]).
    pub revisit: Verdict,
}

/// The approvals without the operator `filter` selects, newest first, as the log holds them. The one
/// predicate: an `approve_design` row whose role is not the operator's.
///
/// # Errors
/// A database error.
pub fn rows(conn: &Connection, filter: &Filter) -> Result<Vec<ApprovalRef>> {
    Ok(full_rows(conn, filter)?
        .into_iter()
        .map(|r| r.reference)
        .collect())
}

struct Row {
    reference: ApprovalRef,
    item: ItemId,
    txn: i64,
    actor: String,
    role: String,
}

fn full_rows(conn: &Connection, filter: &Filter) -> Result<Vec<Row>> {
    let actor = filter.session.as_ref().map(|s| format!("session:{s}"));
    let mut stmt = conn.prepare_cached(
        "SELECT w.id, w.at, w.item_id, CAST(w.txn_id AS INTEGER), w.actor, w.role, i.uid, i.content,
                w.via
         FROM workflow_transitions w JOIN items i ON i.id = w.item_id
         -- The literal, not a parameter: it is what lets the partial index (V043) serve the walk.
         WHERE w.event = 'approve_design'
           AND (?1 IS NULL OR w.actor = ?1)
           AND (?2 IS NULL OR w.item_id = ?2)
           AND (?3 IS NULL OR w.id > ?3)
         ORDER BY w.id DESC",
    )?;
    let mut found = stmt.query(params![
        actor,
        filter.task.map(ItemId::get),
        filter.after_row
    ])?;
    let mut out = Vec::new();
    while let Some(r) = found.next()? {
        let role: String = r.get(5)?;
        if decisions::is_operator_role(&role) {
            continue;
        }
        let uid: String = r.get(6)?;
        let content: Option<String> = r.get(7)?;
        out.push(Row {
            reference: ApprovalRef {
                row: r.get(0)?,
                at: r.get(1)?,
                task: TaskRef {
                    title: item::title_from(&uid, content.as_deref()),
                    uid,
                },
                via: r
                    .get::<_, Option<String>>(8)?
                    .map(|j| store::via_from_stored(&j)),
            },
            item: ItemId::new(r.get(2)?),
            txn: r.get(3)?,
            actor: r.get(4)?,
            role,
        });
        if out.len() >= filter.limit() {
            break;
        }
    }
    Ok(out)
}

/// The approvals `filter` selects, each read in full, newest first, with Revisit's verdict for a
/// caller holding `roles`.
///
/// # Errors
/// [`Error::Types`] for a task whose strategy cannot be read, or a database error.
pub fn list(conn: &crate::Conn<'_>, filter: &Filter, roles: &[Role]) -> Result<Vec<Approval>> {
    let mut out = Vec::new();
    for r in full_rows(conn, filter)? {
        let body = design_at(conn, r.item, r.txn, &r.reference.at)?;
        let found = sections(&body);
        let design = found
            .last()
            .map_or_else(|| body.clone(), |s| (*s).to_owned());
        let earlier = (found.len() >= 2).then(|| found[found.len() - 2].to_owned());
        let current = store::current(conn, r.item)?;
        let since = store::building_since(conn, r.item, Some(&r.reference.at))?;
        let session = r.actor.strip_prefix("session:").map(str::to_owned);
        let session_name = match (&session, conn.registry().get(&store::SESSION_FACTS)) {
            (Some(s), Some(facts)) => facts.display_name(conn, s)?,
            _ => None,
        };
        out.push(Approval {
            row: r.reference.row,
            at: r.reference.at.clone(),
            actor: r.actor.clone(),
            session,
            session_name,
            role: r.role,
            strategy: StrategyRef::of_source(&current.source),
            via: r.reference.via.clone(),
            diff: earlier
                .as_deref()
                .map(|e| diff(e, &design))
                .unwrap_or_default(),
            operator_decisions: operator_decisions(&design),
            design,
            earlier,
            phase: current.phase,
            building: since.is_some(),
            building_since: since,
            revisit: decide(conn, r.item, r.reference.row, roles)?,
            task: r.reference.task,
        });
    }
    Ok(out)
}

/// The most designs [`waiting`] returns.
pub const MAX_WAITING: usize = 200;

/// One design waiting on the operator, in any session or none: what [`waiting`] lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingDesign {
    /// The task.
    pub task: TaskRef,
    /// Its repository, from its plan ([`crate::plan::repos_of_tasks`]); `None` when it has none.
    pub repo: Option<String>,
    /// When it was submitted: the workflow row that last entered `design_review` (RFC 3339, UTC).
    pub submitted_at: String,
    /// Who submitted it: that row's principal.
    pub submitted_by: String,
    /// The session that principal speaks for, when it is exactly one (a session, or an
    /// attested subagent bound in one; [`store::SessionFacts::principal_sessions`]); `None`
    /// otherwise, and when no sessions module answers.
    pub session: Option<String>,
    /// Why only the operator may decide it ([`store::Current::operator_only`]), as kind names; empty
    /// when it waits on the operator only because its strategy's `approves_design` names nobody else.
    pub operator_only: Vec<String>,
}

/// Every design whose next actor is the operator ([`store::Current::next_actor`], the rule `jkb
/// workflow show` prints as `next:`): the tasks at `design_review` that only the operator may
/// approve, whether by an operator-only toggle or by the operator decisions they touch. Newest
/// submission first, at most [`MAX_WAITING`]. The opposite of [`rows`]: what still waits, not what
/// was decided without the operator.
///
/// # Errors
/// A database error. A task whose strategy cannot be read is left out, never guessed.
pub fn waiting(conn: &crate::Conn<'_>) -> Result<Vec<WaitingDesign>> {
    let sql = format!(
        "SELECT i.id, i.uid, i.content, i.status FROM items i
          WHERE i.id IN (SELECT item_id FROM workflow_transitions WHERE to_phase = ?1)
            AND {} = ?1",
        store::CURRENT_PHASE_SQL
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let found = stmt.query_map([Phase::DesignReview.as_str()], |r| {
        let uid: String = r.get(1)?;
        let content: Option<String> = r.get(2)?;
        Ok((
            ItemId::new(r.get(0)?),
            TaskRef {
                title: item::title_from(&uid, content.as_deref()),
                uid,
            },
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let tasks = found.collect::<rusqlite::Result<Vec<_>>>()?;
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<ItemId> = tasks.iter().map(|(id, _, _)| *id).collect();
    let mut current = store::current_many(conn, &ids)?;
    let repos = crate::plan::repos_of_tasks(conn, &ids)?;
    let facts = conn.registry().get(&store::SESSION_FACTS);
    let mut out: Vec<(i64, WaitingDesign)> = Vec::new();
    for (id, task, status) in tasks {
        let Some(Ok(cur)) = current.remove(&id) else {
            continue;
        };
        if cur.next_actor(status.as_deref()).0 != Role::Operator {
            continue;
        }
        let entered = cur.history.iter().rev().find(|r| {
            r.to_phase == Phase::DesignReview.as_str()
                && r.from_phase.as_deref() != Some(Phase::DesignReview.as_str())
        });
        let Some(entered) = entered else { continue };
        let sessions = match facts {
            Some(f) => f.principal_sessions(conn, &entered.actor)?,
            None => Vec::new(),
        };
        let session = match sessions.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        };
        out.push((
            entered.id,
            WaitingDesign {
                repo: repos.get(&id).cloned().flatten(),
                submitted_at: entered.at.clone(),
                submitted_by: entered.actor.clone(),
                session,
                operator_only: cur
                    .operator_only()
                    .iter()
                    .map(|r| r.as_str().to_owned())
                    .collect(),
                task,
            },
        ));
    }
    out.sort_by_key(|w| std::cmp::Reverse(w.0));
    out.truncate(MAX_WAITING);
    Ok(out.into_iter().map(|(_, w)| w).collect())
}

/// `task`'s body as it was at the approval written in transaction `txn` at `at`: the before-state of
/// the first later change to its content (the changelog keeps it, for undo), or its body now when none
/// came after.
///
/// "Later" is the approval's transaction or after, and not before its instant. A transaction's id is
/// one past the newest changelog entry's ([`crate::Db::write_txn`]), and the workflow log is not
/// changelogged, so an approval's transaction usually writes no entry of its own and the next one
/// that does shares its id: `>` alone would read past the first edit after the approval.
///
/// # Errors
/// A database error.
pub fn design_at(conn: &Connection, task: ItemId, txn: i64, at: &str) -> Result<String> {
    let later: Option<String> = conn
        .prepare_cached(
            "SELECT json_extract(before, '$.content') FROM changelog
             WHERE entity_type = ?1 AND entity_id = ?2 AND op = ?3 AND txn_id >= ?4 AND ts >= ?5
               AND json_type(before, '$.content') = 'text'
             ORDER BY txn_id, id LIMIT 1",
        )?
        .query_row(
            params![
                Entity::ITEMS.as_str(),
                task.get().to_string(),
                Op::Update.as_str(),
                txn,
                at
            ],
            |r| r.get(0),
        )
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    match later {
        Some(body) => Ok(body),
        None => Ok(item::get_content(conn, task)?.unwrap_or_default()),
    }
}

/// Whether `line` starts a Design section: `Design:`, or `Design (` (the swarm's revised heading,
/// `Design (revised; …):`).
#[must_use]
pub fn starts_design(line: &str) -> bool {
    line.starts_with("Design:") || line.starts_with("Design (")
}

/// The Design sections of `body`, in order: each from its heading line to the next one, or the end.
#[must_use]
pub fn sections(body: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        if starts_design(line) {
            starts.push(offset);
        }
        offset += line.len();
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let end = starts.get(i + 1).copied().unwrap_or(body.len());
            body[s..end].trim_end()
        })
        .collect()
}

/// The most characters [`Governing::summary`] holds, its "…" included.
pub const SUMMARY_CHARS: usize = 160;

/// The design that governs a task: its last Design section ([`sections`]), as the operator reads it
/// before approving, with what is said of it in one place — its summary line, its "Operator
/// decisions:" paragraph, and the digest an approval names to say it read exactly this text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Governing {
    /// The section, from its heading line to the next one or the end, trimmed at its end.
    pub text: String,
    /// One line of it ([`summary_of`]); empty when the section holds nothing but its heading.
    pub summary: String,
    /// Its "Operator decisions:" paragraph ([`operator_decisions`]): shown, never enforced.
    pub decisions_text: Option<String>,
    /// blake3 of `text`, in hex ([`digest_of`]).
    pub digest: String,
    /// The Design sections before it, oldest first: replaced by it, kept to be read.
    pub earlier: Vec<String>,
}

/// The design governing a task whose body is `body`: its last Design section, or `None` when it has
/// none.
#[must_use]
pub fn governing(body: &str) -> Option<Governing> {
    let found = sections(body);
    let (last, earlier) = found.split_last()?;
    Some(Governing {
        text: (*last).to_owned(),
        summary: summary_of(last),
        decisions_text: operator_decisions(last),
        digest: digest_of(last),
        earlier: earlier.iter().map(|s| (*s).to_owned()).collect(),
    })
}

/// The digest an approval names of the design it read: blake3 of the section's text, in hex. The
/// one rule: [`governing`] says it, and `workflow.fire` compares against it.
#[must_use]
pub fn digest_of(section: &str) -> String {
    blake3::hash(section.as_bytes()).to_hex().to_string()
}

/// A Design section's one-line summary: its first `Summary:` line (without the word) when the text
/// after the heading opens with one, else the text on the heading line itself (`Design: …`), else
/// the first non-blank line after the heading. Cut to [`SUMMARY_CHARS`] at a word boundary, ending
/// "…".
#[must_use]
pub fn summary_of(section: &str) -> String {
    let mut lines = section.lines();
    let heading = lines.next().unwrap_or_default();
    let first = lines.map(str::trim).find(|l| !l.is_empty());
    let line = match first.and_then(|l| l.strip_prefix("Summary:")) {
        Some(s) => s.trim(),
        None => Some(heading_text(heading))
            .filter(|h| !h.is_empty())
            .or(first)
            .unwrap_or_default(),
    };
    cut_words(line, SUMMARY_CHARS)
}

/// The parts of a decision brief after its ask, each a label at the start of its own line, in this
/// order. The designer's template names the same list, so the template and [`brief_gaps`] cannot
/// drift apart.
pub const BRIEF: &[&str] = &[
    "Background:",
    "Goals and non-goals:",
    "What changes for you:",
    "Options considered:",
    "Risks, security and cost:",
    "Open questions:",
];

/// The label that opens a design's build detail, for the implementer and reviewer: every [`BRIEF`]
/// part comes before it.
pub const BUILD: &str = "How it is built:";

/// What the decision brief of `section` (a Design section, [`sections`]) lacks, in order: empty when
/// it has one. The brief is the ask — the text on the `Design:` line, at most [`SUMMARY_CHARS`]
/// characters so [`summary_of`] shows it whole — then each [`BRIEF`] label on a line of its own
/// that starts with it, after the previous one and before the [`BUILD`] line when there is one. A
/// label indented, in a list item or inside a fence (a line opening with three backticks) is not
/// a part.
#[must_use]
pub fn brief_gaps(section: &str) -> Vec<String> {
    let mut gaps = Vec::new();
    let ask = heading_text(section.lines().next().unwrap_or_default());
    let chars = ask.chars().count();
    if ask.is_empty() {
        gaps.push(
            "the ask on the `Design:` line: the decision and your recommendation (`Approve: …`, \
             `Reject: …` or `Pick A: …`)"
                .to_owned(),
        );
    } else if chars > SUMMARY_CHARS {
        gaps.push(format!(
            "the ask on the `Design:` line, at most {SUMMARY_CHARS} characters (it has {chars})"
        ));
    }
    // The lines that can be parts: those at column 0, outside a fence, numbered from the heading.
    let mut fenced = false;
    let mut parts: Vec<(usize, &str)> = Vec::new();
    for (at, line) in section.lines().enumerate().skip(1) {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced {
            parts.push((at, line));
        }
    }
    let first = |label: &str, from: usize, to: usize| {
        parts
            .iter()
            .find(|(at, l)| *at > from && *at < to && l.starts_with(label))
            .map(|(at, _)| *at)
    };
    let build = first(BUILD, 0, usize::MAX).unwrap_or(usize::MAX);
    let mut prev: Option<(usize, &str)> = None;
    for label in BRIEF {
        let from = prev.map_or(0, |(at, _)| at);
        if let Some(at) = first(label, from, build) {
            prev = Some((at, label));
        } else if let (Some((_, before)), Some(_)) = (prev, first(label, 0, from + 1)) {
            gaps.push(format!("`{label}` after `{before}`"));
        } else if first(label, 0, usize::MAX).is_some() {
            gaps.push(format!("`{label}` before `{BUILD}`"));
        } else {
            gaps.push(format!("`{label}` at the start of a line"));
        }
    }
    gaps
}

/// A Design section headed `heading` that carries the decision brief: each [`BRIEF`] label in order
/// with a line under it, then the [`BUILD`] detail. The fixture every test submitting a design that
/// declares an operator decision writes.
#[cfg(test)]
pub(crate) fn briefed(heading: &str) -> String {
    let mut text = format!("{heading}\n");
    for label in BRIEF {
        text.push_str(label);
        text.push_str("\nWhat the part says.\n");
    }
    text.push_str(BUILD);
    text.push_str("\nThe files.\n");
    text
}

/// The text a Design heading line carries after its heading: `Design: <text>`, or
/// `Design (revised; …): <text>`.
fn heading_text(line: &str) -> &str {
    let rest = if let Some(r) = line.strip_prefix("Design:") {
        r
    } else {
        line.find("):").map_or("", |at| &line[at + 2..])
    };
    rest.trim()
}

/// `text` held to `max` characters: whole when it fits, else cut at the last word boundary before
/// the limit (mid-word only for a word longer than it) and ended with "…", the "…" counted.
fn cut_words(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max - 1).collect();
    let cut = match head.rfind(char::is_whitespace) {
        Some(at) if !head[..at].trim_end().is_empty() => head[..at].trim_end(),
        _ => head.trim_end(),
    };
    format!("{cut}…")
}

/// A design's "Operator decisions:" paragraph, to the end of the section, or `None` when it has none.
#[must_use]
pub fn operator_decisions(design: &str) -> Option<String> {
    let mut offset = 0;
    for line in design.split_inclusive('\n') {
        if line.trim_start().starts_with("Operator decisions:") {
            return Some(design[offset..].trim_end().to_owned());
        }
        offset += line.len();
    }
    None
}

/// `earlier` to `approved`, line by line: the longest common subsequence kept as `same`, the rest
/// `removed` then `added`. Above [`MAX_DIFF_LINES`] on either side, everything earlier is removed and
/// everything approved added. Applying the diff to `earlier` (keep `same` and `removed`, drop
/// `added`) gives `earlier`; keeping `same` and `added` gives `approved`.
#[must_use]
pub fn diff(earlier: &str, approved: &str) -> Vec<DiffLine> {
    let old: Vec<&str> = earlier.lines().collect();
    let new: Vec<&str> = approved.lines().collect();
    let line = |kind, text: &str| DiffLine {
        kind,
        text: text.to_owned(),
    };
    if old.len() > MAX_DIFF_LINES || new.len() > MAX_DIFF_LINES {
        return old
            .iter()
            .map(|t| line(DiffKind::Removed, t))
            .chain(new.iter().map(|t| line(DiffKind::Added, t)))
            .collect();
    }
    // lcs[x][y]: the longest common subsequence of old[x..] and new[y..].
    let (rows, cols) = (old.len(), new.len());
    let mut lcs = vec![vec![0u32; cols + 1]; rows + 1];
    for x in (0..rows).rev() {
        for y in (0..cols).rev() {
            lcs[x][y] = if old[x] == new[y] {
                lcs[x + 1][y + 1] + 1
            } else {
                lcs[x + 1][y].max(lcs[x][y + 1])
            };
        }
    }
    let (mut x, mut y) = (0, 0);
    let mut out = Vec::with_capacity(rows.max(cols));
    while x < rows && y < cols {
        if old[x] == new[y] {
            out.push(line(DiffKind::Same, old[x]));
            x += 1;
            y += 1;
        } else if lcs[x + 1][y] >= lcs[x][y + 1] {
            out.push(line(DiffKind::Removed, old[x]));
            x += 1;
        } else {
            out.push(line(DiffKind::Added, new[y]));
            y += 1;
        }
    }
    out.extend(old[x..].iter().map(|t| line(DiffKind::Removed, t)));
    out.extend(new[y..].iter().map(|t| line(DiffKind::Added, t)));
    out
}

/// Why Revisit cannot act on an approval at all, whoever asks.
enum Blocked {
    /// A newer approval exists: the caller read an old one.
    Stale(String),
    /// Cancelled, or already waiting on a design.
    Invalid(String),
}

/// **The one rule** for Revisit, which the feed previews with and [`revisit`] acts on: what revisiting
/// the approval `row` of `task` would do, and whether a caller holding `roles` may.
///
/// Refused when the task is cancelled, when `row` is not the task's newest `approve_design`, or when
/// the task is already waiting on a design (`design`, `design_review`); otherwise it is
/// [`Outcome::Returned`] while the task is at `implement` with nothing built
/// ([`store::building_since`]), else [`Outcome::ChangeTask`]. Only the operator may.
///
/// # Errors
/// [`Error::Types`] for an unknown task or an unreadable strategy, or a database error.
pub fn decide(conn: &Connection, task: ItemId, row: i64, roles: &[Role]) -> Result<Verdict> {
    let (outcome, blocked) = match assess(conn, task, row)? {
        Ok(o) => (Some(o), None),
        Err(Blocked::Stale(why) | Blocked::Invalid(why)) => (None, Some(why)),
    };
    let refusal = blocked.or_else(|| {
        (!roles.contains(&Role::Operator)).then(|| {
            "only the operator revisits a design approved without them: it is a review after \
             the fact, never a gate on the session that approved it"
                .to_owned()
        })
    });
    Ok(Verdict {
        allowed: refusal.is_none(),
        outcome,
        refusal,
    })
}

fn assess(
    conn: &Connection,
    task: ItemId,
    row: i64,
) -> Result<std::result::Result<Outcome, Blocked>> {
    let meta = item::get(conn, task)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {task}"))))?;
    let current = store::current(conn, task)?;
    let cancelled = meta.status.as_deref() == Some(TaskStatus::Cancelled.as_str());
    if cancelled || current.phase == Phase::Cancelled {
        return Ok(Err(Blocked::Invalid(
            "the task is cancelled: there is nothing to revisit".to_owned(),
        )));
    }
    let newest = current
        .history
        .iter()
        .rev()
        .find(|r| r.event == WorkflowEvent::ApproveDesign.as_str())
        .map(|r| r.id);
    if newest != Some(row) {
        return Ok(Err(Blocked::Stale(
            "a newer approval of this design exists; read again".to_owned(),
        )));
    }
    if matches!(current.phase, Phase::Design | Phase::DesignReview) {
        return Ok(Err(Blocked::Invalid(format!(
            "the task is already waiting on a design (it is at `{}`)",
            current.phase.as_str()
        ))));
    }
    let facts = store::observe_facts(conn, task, &current)?;
    Ok(Ok(
        if current.phase == Phase::Implement && facts.building == jkb_fsm::Fact::No {
            Outcome::Returned
        } else {
            Outcome::ChangeTask
        },
    ))
}

/// What a revisit did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revisited {
    /// What it did.
    pub outcome: Outcome,
    /// The task it left waiting on the operator: the original when returned, the change task when
    /// one was filed.
    pub uid: String,
    /// That task's workflow phase now.
    pub phase: Phase,
}

/// Revisit the approval `row` of `task`, as `actor` (the operator), with an optional `note`: one
/// decision ([`decide`]) and its act, in the caller's transaction. Before anything is built, the task
/// goes back to `design_review` (`revisit_design`, the note as its reason); after, a change task is
/// filed under the original's plan step, in its home, with its `repo` tag and a `derived_from` edge
/// to it, and declared `revisit` so its design comes to the operator. The original is untouched.
///
/// # Errors
/// [`Error::Stale`] when a newer approval exists; [`Error::Types`] for a non-operator, a cancelled
/// task, one already waiting on a design, an over-long note, or a database error.
pub fn revisit(
    conn: &Connection,
    meta: &WriteMeta,
    task: ItemId,
    row: i64,
    note: Option<&str>,
    actor: &Actor,
) -> Result<Revisited> {
    let note = note.map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.len() > 4096) {
        return Err(invalid("a note of at most 4096 bytes"));
    }
    let outcome = match assess(conn, task, row)? {
        Ok(o) => o,
        Err(Blocked::Stale(why)) => return Err(Error::Stale(why)),
        Err(Blocked::Invalid(why)) => return Err(invalid(why)),
    };
    if !actor.roles.contains(&Role::Operator) {
        return Err(invalid(
            "only the operator revisits a design approved without them",
        ));
    }
    let original = item::get(conn, task)?
        .ok_or_else(|| Error::Types(TypeError::NotFound(format!("task {task}"))))?;
    match outcome {
        Outcome::Returned => match store::fire(
            conn,
            meta,
            task,
            WorkflowEvent::RevisitDesign,
            actor,
            note,
            None,
            None,
        )? {
            Moved::To { to, .. } => Ok(Revisited {
                outcome,
                uid: original.uid,
                phase: to,
            }),
            Moved::AlreadyThere(p) => Ok(Revisited {
                outcome,
                uid: original.uid,
                phase: p,
            }),
            Moved::Refused(why) => Err(invalid(why)),
        },
        Outcome::ChangeTask => {
            let uid = file_change_task(conn, meta, &original, row, note, actor)?;
            Ok(Revisited {
                outcome,
                uid,
                phase: Phase::Design,
            })
        }
    }
}

/// The title of the change task a revisit files for a task titled `title`, held to
/// [`task::MAX_TITLE_CHARS`].
#[must_use]
pub fn change_title(title: &str) -> String {
    let full = format!("Revisit the design of: {}", title.trim());
    if full.chars().count() <= task::MAX_TITLE_CHARS {
        return full;
    }
    let mut cut: String = full.chars().take(task::MAX_TITLE_CHARS - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

fn file_change_task(
    conn: &Connection,
    meta: &WriteMeta,
    original: &item::ItemMeta,
    row: i64,
    note: Option<&str>,
    actor: &Actor,
) -> Result<String> {
    let (at, approver): (String, String) = conn
        .prepare_cached("SELECT at, actor FROM workflow_transitions WHERE id = ?1")?
        .query_row([row], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let title = change_title(&item::title_of(original));
    let repo = tag::applications(conn, original.id)?
        .into_iter()
        .find(|(f, _)| f == crate::location::FACET_REPO)
        .map(|(_, v)| v);
    let under = match crate::plan::step_of(conn, original.id)? {
        Some(step) => Under::Parent(step),
        None => Under::Default {
            ambient_repo: repo.clone(),
        },
    };
    let mut body = format!(
        "The operator asked to revisit the design of {uid}, which {approver} approved at {at} \
         (workflow row {row}) under its strategy, without the operator. Building had begun, so \
         {uid} carries on and this task carries the revisit: write the change to its design here, \
         and it comes to the operator for approval.",
        uid = original.uid
    );
    if let Some(note) = note {
        body.push_str("\n\nThe operator's note: ");
        body.push_str(note);
    }
    let mut spec = NewTask::new(task::mint_uid(&title), title, under);
    spec.body = Some(body);
    // Its step is the original task's, not a choice made here: refusing it would lose the revisit.
    // It still counts toward the step's load.
    spec.over_cap = task::OverCap::Exempt;
    if let Some(home) = item::primary_namespace(conn, original.id)? {
        spec.home = home;
    }
    if let Some(repo) = repo {
        spec.tags
            .push((crate::location::FACET_REPO.to_owned(), repo));
    }
    let id = task::create(conn, meta, &spec)?;
    edge::link(conn, meta, id, original.id, EdgeType::DerivedFrom, None)?;
    store::declare(conn, meta, id, &[Reason::Revisit], actor)?;
    Ok(spec.uid)
}

fn invalid(msg: impl Into<String>) -> Error {
    Error::Types(TypeError::Validation(msg.into()))
}

#[cfg(test)]
mod tests;
