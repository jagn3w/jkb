//! The check-run ops: `check.record`, `check.show`, `check.reuse` and `check.waive`, over
//! [`jkb_core::check_run`].
//!
//! **Who may write which rows is decided here and in [`crate::rbac`], together.** `rbac.rs` admits
//! `check.record` to the roles holding [`crate::rbac::OpPermission::CheckRecord`] — the operator, a
//! coordinator, an implementer, a reviewer — and holds a scoped caller to the task it names;
//! [`record`] then derives the recorder and its role from the principal (never from the request),
//! keeps CI rows the operator's, and holds an implementer or reviewer to naming exactly its own task.
//! `check.waive` is [`crate::rbac::OpPermission::Admin`]. The reads are open to everyone.
//!
//! **A run outlives the ticket it began under.** `jkb check run` makes two calls far apart, and a
//! harness ticket is released when its tool call ends — which the harness says it has when it moves a
//! long call to the background. So [`begin`] (`check.begin`), sent at the start while the ticket is
//! live, does all of the authorization above and allocates the run's row `running`, recorder and all,
//! answering a single-use finish key whose hash the row keeps; [`finish`] (`check.finish`), sent at
//! the end with that key as the bearer, fills the row. The key can do nothing else
//! ([`crate::rbac::hold_record_credential`]), lives a day, and survives a `jkb serve` restart and
//! the agent that began the run; the run's identity — repo, command, directory, commit, tree, base,
//! task, start — is the row's, frozen at begin: a tail has no field for any of it.
//!
//! **A local row decides one thing: a `recorded` landing.** An attested agent can record any local
//! row it likes. Since the operator's ruling of 2027-01-01, the newest finished, passing, clean
//! fast-tier row of exactly a head, recorded by an implementer, a reviewer, the land runner or the
//! operator with its base and scope, lets a `ci` session's landing of that head run no gate
//! ([`jkb_core::check_run::landing_pass`]). It is the only landing-path read of the record
//! (`jkb_core`'s `no_landing_crate_reads_a_check_run`, and `no_landing_script_reads_a_check_run`);
//! every other reader is advisory.

use jkb_core::check_run;
use jkb_core::roles::Role;
use jkb_core::WriteMeta;
use jkb_types::check::{
    CheckRunHead, CheckRunReport, CheckRunTail, CheckSource, FinishedVia, RecorderRole,
};
use rusqlite::Connection;

use crate::rbac::Principal;
use crate::{ApiError, ErrorCode};

fn forbidden(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Forbidden, why)
}

/// The recorder role a principal records as: the first it holds of operator, coordinator,
/// implementer and reviewer. The land runner's role is the daemon's own, written inside a landing's
/// finish, and no principal records as it.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a principal holding none of them.
pub fn recorder_role(principal: &Principal) -> Result<RecorderRole, ApiError> {
    [
        (Role::Operator, RecorderRole::Operator),
        (Role::Coordinator, RecorderRole::Coordinator),
        (Role::Implementer, RecorderRole::Implementer),
        (Role::Reviewer, RecorderRole::Reviewer),
    ]
    .into_iter()
    .find(|(role, _)| principal.roles.contains(role))
    .map(|(_, r)| r)
    .ok_or_else(|| {
        forbidden(format!(
            "`check.record` refused: {} records no check run — the operator, a coordinator, an \
             implementer or a reviewer does",
            principal.label
        ))
    })
}

/// Who `principal` records a run of `source` for `task` as — the one copy of the rules, which
/// `check.record`, `check.begin` and `check.finish` all ask (`op` names the one asking).
fn admit(
    conn: &Connection,
    op: &str,
    principal: &Principal,
    source: CheckSource,
    task: Option<&str>,
) -> Result<RecorderRole, ApiError> {
    let role = recorder_role(principal)?;
    if source == CheckSource::Ci && role != RecorderRole::Operator {
        return Err(forbidden(format!(
            "`{op}` refused: {} may not record a CI job — CI rows decide a staging branch's \
             state, so only the operator's host records them",
            principal.label
        )));
    }
    if matches!(role, RecorderRole::Implementer | RecorderRole::Reviewer) {
        let Some(uid) = task else {
            return Err(forbidden(format!(
                "`{op}` refused: {} records a run for the task it works on — pass \
                 `--task <uid>`",
                principal.label
            )));
        };
        let target = jkb_core::task::resolve_ref(conn, uid)?
            .ok_or_else(|| ApiError::with_code(ErrorCode::NotFound, format!("no task `{uid}`")))?;
        if principal.scope != Some(target) {
            return Err(forbidden(format!(
                "`{op}` refused: {} is held to another task, and records a run only for \
                 that task itself, not `{uid}`",
                principal.label
            )));
        }
    }
    Ok(role)
}

/// `check.record`: record `report` as `principal`, answering the run's id.
///
/// # Errors
/// [`ErrorCode::Forbidden`] for a CI row from anyone but the operator, or an implementer's or
/// reviewer's row that does not name exactly the task it is held to; the core's refusals of a report
/// that contradicts itself; a database error.
pub fn record(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    report: &CheckRunReport,
) -> Result<i64, ApiError> {
    let role = admit(
        conn,
        "check.record",
        principal,
        report.source,
        report.task.as_deref(),
    )?;
    Ok(check_run::record(
        conn,
        meta,
        report,
        &principal.label,
        role,
    )?)
}

/// `check.begin`: admit a local run of `head` exactly as `check.record` would admit its row, then
/// allocate that row `running` ([`check_run::allocate`]), with the recorder and its role taken from
/// the principal, and answer the single-use finish key that fills it.
///
/// # Errors
/// [`record`]'s refusals; [`ErrorCode::Busy`] when the principal already holds
/// [`check_run::MAX_RUNNING_PER_RECORDER`] running rows; a database error.
pub fn begin(
    conn: &Connection,
    meta: &WriteMeta,
    principal: &Principal,
    head: &CheckRunHead,
) -> Result<String, ApiError> {
    let role = admit(
        conn,
        "check.begin",
        principal,
        CheckSource::Local,
        head.task.as_deref(),
    )?;
    match check_run::allocate(conn, meta, head, &principal.label, role)? {
        check_run::Allocation::Allocated { key, .. } => Ok(key),
        check_run::Allocation::AtCap { running } => Err(ApiError::with_code(
            ErrorCode::Busy,
            format!(
                "`check.begin` refused: {} has {running} check runs begun and unfinished (at most \
                 {}) — something begins them without finishing them",
                principal.label,
                check_run::MAX_RUNNING_PER_RECORDER
            ),
        )),
    }
}

/// `check.finish`: fill row `run_id`, the one the presented finish key names, with what its run
/// produced ([`check_run::finish_by_key`]) — once: the key is spent by the fill.
///
/// # Errors
/// [`ErrorCode::NotFound`] for a key that no longer fills the row; a tail that makes an invalid
/// run; a database error.
pub fn finish(
    conn: &Connection,
    meta: &WriteMeta,
    run_id: i64,
    key: &str,
    tail: CheckRunTail,
    via: FinishedVia,
) -> Result<i64, ApiError> {
    Ok(check_run::finish_by_key(
        conn,
        meta,
        run_id,
        &jkb_core::roles::token_hash(key),
        tail,
        via,
    )?)
}

#[cfg(test)]
mod tests;
