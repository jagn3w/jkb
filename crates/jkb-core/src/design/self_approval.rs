//! A design change approved by its own author (the strategy-held design edits design,
//! "Self-approval").
//!
//! **One function decides it**: [`admit_approval`], the reviewer rule and then the self-approval
//! rule. A [`Settlement`] can only be had from it, and every writer of an approval — a span's
//! `metadata.approval` ([`set_approval`]), the span an approved removal leaves gone
//! ([`remove_approved`]), a span made over moved text — takes one, so no approval path can skip the
//! check: the type, not a convention, enforces it.
//!
//! **The verdict.** For an approver other than the operator: the authors are the principals whose
//! updates inserted the words approved or deleted the words removed
//! ([`super::authorship::change_authors`]);
//! the approval is *self* when the approver's label is among them; the policy is the strictest
//! [`SelfApproval`] across the strategies of the tasks those words were written for — words written
//! for no task taking the default strategy's. `refuse` refuses a self-approval naming the strategy;
//! `mark` allows it and records a mark ([`Settlement::record`]) until someone outside the authors
//! approves the same change ([`confirm`]); `allow` allows it. The operator is exempt: their approval is
//! the ground truth every other rule defers to.
//!
//! **A mark changes no state**: a marked change is APPROVED and stages like any other. It is stored,
//! not derived — an approved removal leaves no span to carry a flag — and changelogged, so `jkb undo`
//! of the approval takes the mark away in the same transaction.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use yrs::IdSet;

use super::{authorship, refuse_reviewer, set_metadata, Approver, SpanItem};
use crate::changelog;
use crate::item;
use crate::store::WriteMeta;
use crate::{Error, Result};
use jkb_types::ItemId;
use jkb_types::SelfApproval;

/// What [`admit_approval`] decided: the approval may be written, and — under a `mark` policy, for a
/// self-approval — the authors its mark records. Only [`admit_approval`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlement {
    mark: Option<Mark>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mark {
    approved_by: String,
    authors: Vec<String>,
}

impl Settlement {
    /// Whether the approval is marked as its own author's.
    #[must_use]
    pub const fn marked(&self) -> bool {
        self.mark.is_some()
    }

    /// Record the mark, if this settlement carries one, for the change `handle` of `design`: a
    /// snapshot of its added and removed words and the passage around them, for Review changes —
    /// an approved removal leaves no piece to show them by. Answers whether a mark was written.
    ///
    /// # Errors
    /// A database error.
    pub(super) fn record(
        &self,
        conn: &Connection,
        meta: &WriteMeta,
        design: ItemId,
        handle: &str,
        (added, removed, context): (&str, &str, &str),
    ) -> Result<bool> {
        let Some(mark) = &self.mark else {
            return Ok(false);
        };
        let authors = serde_json::to_string(&mark.authors)
            .map_err(|e| super::invalid(format!("cannot record a mark's authors: {e}")))?;
        let id: i64 = conn
            .prepare_cached(
                "INSERT INTO design_self_approvals
                    (design_id, handle, approved_by, authors, added, removed, context, txn_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
            )?
            .query_row(
                params![
                    design.get(),
                    handle,
                    mark.approved_by,
                    authors,
                    added,
                    removed,
                    context,
                    meta.txn_id
                ],
                |r| r.get(0),
            )?;
        changelog::upsert(
            conn,
            meta,
            super::DESIGN_SELF_APPROVALS,
            &id.to_string(),
            None,
            Some(&json!({ "design_id": design.get(), "handle": handle,
                          "approved_by": mark.approved_by })),
        )?;
        Ok(true)
    }
}

/// What a self-approval gets with no workflow registered to say: refused, the strictest policy.
pub(crate) const NO_WORKFLOW: &str = "no workflow registered";

/// The self-approval policy of the task `task`'s strategy, or of the default strategy for `None`,
/// read through work's slot ([`authorship::TASK_PASSAGE`]); refused, under [`NO_WORKFLOW`], without
/// it.
fn policy_of(conn: &crate::Conn<'_>, task: Option<ItemId>) -> Result<(SelfApproval, String)> {
    match conn.registry().get(&authorship::TASK_PASSAGE) {
        Some(passage) => passage.self_approval(conn, task),
        None => Ok((SelfApproval::Refuse, NO_WORKFLOW.to_owned())),
    }
}

/// **The one decision** behind every approval: the reviewer rule (a span naming the operator is the
/// operator's to approve; `span` is `None` for an approval no existing span governs), then — for an
/// approver other than the operator — the self-approval rule over the words approved: `added`, the
/// words the approval takes in, and `removed`, the words it lets go.
///
/// # Errors
/// An approver the span does not name; a self-approval under a `refuse` policy, naming the
/// strategy; or a database error.
pub(super) fn admit_approval(
    conn: &crate::Conn<'_>,
    design: ItemId,
    span: Option<&SpanItem>,
    approver: &Approver,
    added: &IdSet,
    removed: &IdSet,
) -> Result<Settlement> {
    if let Some(span) = span {
        refuse_reviewer(span, approver)?;
    }
    let Approver::Claude(label) = approver else {
        return Ok(Settlement { mark: None });
    };
    let written = authorship::change_authors(conn, design, added, removed)?;
    if !written.iter().any(|(p, _)| p == label) {
        return Ok(Settlement { mark: None });
    }
    // The strictest policy across the tasks the words were written for; words written for no task
    // take the default strategy's.
    let mut tasks: Vec<Option<ItemId>> = Vec::new();
    for (_, t) in &written {
        if !tasks.contains(t) {
            tasks.push(*t);
        }
    }
    let mut policy = SelfApproval::Allow;
    let mut named = String::new();
    for t in tasks {
        let (p, source) = policy_of(conn, t)?;
        if p > policy || named.is_empty() {
            named = source;
        }
        policy = policy.strictest(p);
    }
    let authors: Vec<String> = {
        let mut out: Vec<String> = Vec::new();
        for (p, _) in written {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        out
    };
    match policy {
        SelfApproval::Allow => Ok(Settlement { mark: None }),
        SelfApproval::Mark => Ok(Settlement {
            mark: Some(Mark {
                approved_by: label.clone(),
                authors,
            }),
        }),
        SelfApproval::Refuse => Err(super::invalid(format!(
            "{label} wrote this change, and strategy `{named}` refuses a change approved by its \
             own author — another reviewer, or the operator, approves it"
        ))),
    }
}

/// Write a span's metadata carrying an approval the settlement admitted.
///
/// # Errors
/// A database error.
pub(super) fn set_approval(
    conn: &Connection,
    meta: &WriteMeta,
    span: ItemId,
    metadata: &Value,
    _admitted: &Settlement,
) -> Result<()> {
    set_metadata(conn, meta, span, metadata)
}

/// Remove the span an approved removal of its last words leaves gone, as the settlement admitted.
///
/// # Errors
/// A database error.
pub(super) fn remove_approved(
    conn: &Connection,
    meta: &WriteMeta,
    span: ItemId,
    _admitted: &Settlement,
) -> Result<()> {
    item::remove(conn, meta, span, true).map(|_| ())
}

/// An unconfirmed mark: a change approved by its own author, waiting for someone else's approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfApproved {
    /// The change's handle (`<span>.<client>.<clock>`), or the span's uid for a passage approved
    /// whole.
    pub handle: String,
    /// Who approved it.
    pub approved_by: String,
    /// Who wrote it.
    pub authors: Vec<String>,
    /// The words it added, as approved.
    pub added: String,
    /// The words it removed, as approved.
    pub removed: String,
    /// The passage around it, as approved.
    pub context: String,
    /// When.
    pub at: String,
}

/// The design's unconfirmed marks, oldest first.
///
/// # Errors
/// A database error.
pub fn marks(conn: &Connection, design: ItemId) -> Result<Vec<SelfApproved>> {
    let mut stmt = conn.prepare_cached(
        "SELECT handle, approved_by, authors, added, removed, context, created_at
           FROM design_self_approvals
          WHERE design_id = ?1 AND confirmed_by IS NULL ORDER BY id",
    )?;
    let rows = stmt
        .query_map([design.get()], |r| {
            Ok(SelfApproved {
                handle: r.get(0)?,
                approved_by: r.get(1)?,
                authors: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                added: r.get(3)?,
                removed: r.get(4)?,
                context: r.get(5)?,
                at: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// How many unconfirmed marks the design has.
///
/// # Errors
/// A database error.
pub fn mark_count(conn: &Connection, design: ItemId) -> Result<usize> {
    let n: i64 = conn
        .prepare_cached(
            "SELECT count(*) FROM design_self_approvals
              WHERE design_id = ?1 AND confirmed_by IS NULL",
        )?
        .query_row([design.get()], |r| r.get(0))?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// Confirm the design's unconfirmed marks — the one for `handle`, or every one — as `approver`: the
/// operator confirms any; anyone else only a mark it is not an author of, and only of a change whose
/// span still names a reviewer it may be (the reviewer rule, [`refuse_reviewer`]). A mark an author
/// approves again stays. Answers how many were confirmed.
///
/// # Errors
/// A database error.
pub fn confirm(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    approver: &Approver,
    handle: Option<&str>,
) -> Result<usize> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, handle, authors FROM design_self_approvals
          WHERE design_id = ?1 AND confirmed_by IS NULL ORDER BY id",
    )?;
    let open = stmt
        .query_map([design.get()], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let label = approver.label().to_owned();
    let mut done = 0;
    for (id, h, authors) in open {
        if handle.is_some_and(|want| want != h) {
            continue;
        }
        if let Approver::Claude(me) = approver {
            let authors: Vec<String> = serde_json::from_str(&authors).unwrap_or_default();
            if authors.iter().any(|a| a == me) {
                continue;
            }
            let span_uid = format!("span:{}", h.split('.').next().unwrap_or(&h));
            match super::span_item(conn, &span_uid) {
                Ok((span, _, _)) => {
                    if refuse_reviewer(&span, approver).is_err() {
                        continue;
                    }
                }
                Err(Error::Types(jkb_types::Error::NotFound(_))) => {}
                Err(e) => return Err(e),
            }
        }
        let at: String =
            conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
                r.get(0)
            })?;
        let before: Option<(Option<String>, Option<String>)> = conn
            .prepare_cached(
                "SELECT confirmed_by, confirmed_at FROM design_self_approvals WHERE id = ?1",
            )?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (was_by, was_at) = before.unwrap_or_default();
        conn.prepare_cached(
            "UPDATE design_self_approvals SET confirmed_by = ?2, confirmed_at = ?3 WHERE id = ?1",
        )?
        .execute(params![id, label, at])?;
        changelog::upsert(
            conn,
            meta,
            super::DESIGN_SELF_APPROVALS,
            &id.to_string(),
            Some(&json!({ "confirmed_by": was_by, "confirmed_at": was_at })),
            Some(&json!({ "confirmed_by": label, "confirmed_at": at })),
        )?;
        done += 1;
    }
    Ok(done)
}
