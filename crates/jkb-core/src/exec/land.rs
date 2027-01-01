//! Landings: a run-request row of kind `land` (the "landing on a staging branch" design).
//!
//! A principal asks jkb to land one reviewed branch on one staging branch (`staging.land`, admitted by
//! `jkb-api` — strategy, review, staging-only target). [`request`] writes the row: no operator
//! decision, because the strategy is the decision, and so no notification. The dev container's land
//! runner (`jkb exec land-runner`) claims it ([`claim`]), runs jkb's own copy of the merge queue
//! ([`MERGE_QUEUE_SCRIPT`], embedded in the binary) in a jail, and reports through the ordinary
//! [`super::output`] and [`super::finish`] — so the result reaches the requesting session exactly as a
//! run request's does. `jkb-api` records the landing in the finish's own transaction ([`set_result`]).
//!
//! | from → to | function |
//! |---|---|
//! | (new) → `pending` | [`request`]; refused while another landing in the repository is pending or running, and while no land runner is alive ([`runner_alive`]) |
//! | `pending` → `running` | [`claim`], by a land runner ([`runner`]) |
//! | `pending` → `declined` | [`super::decline`]: the operator's kill switch |
//! | `pending` → `expired` | as any request, a day unclaimed |
//! | `running` → `finished` | [`super::finish`], by the runner that claimed it |
//! | `running` → `finished` (`interrupted`) | [`recover`], when a runner starts in the container whose runner left it running |
//!
//! **One landing per repository** is the schema's: the partial unique index `exec_land_one_per_repo`
//! (V044). [`request`] reads the holder first only to name it.
//!
//! **A landing needs a runner to take it.** Each poll ([`due`]) records its host's boot and time in
//! `land_runner_polls` (V052), and [`request`] refuses a landing while no runner has polled within
//! [`RUNNER_LIVE_MS`] and no landing is running: a stopped container, a crash-looping runner or an
//! image older than the runner would otherwise queue a landing that waits a day unclaimed.

use rusqlite::{params, Connection, OptionalExtension};

use serde_json::Value;

use super::{
    check_hex, check_text, close_warnings, end_payload, moved, must_get, publish, row_json, settle,
    stale, validation, ExecKind, ExecRow, ExecState, Requester, MAX_NAME_BYTES, MAX_PATH_BYTES,
    TOPIC_MAX_BYTES, TOPIC_TTL_MS,
};
use crate::changelog;
use crate::mq::{self, TopicSpec};
use crate::{Result, WriteMeta};
use jkb_types::ItemId;

pub use jkb_types::exec::land::{
    clip, is_runner, name_problem, runner, script_blake3, LandResult, LandTask, Landing,
    Unrecorded, Verdict, MAX_DETAIL_BYTES, MERGE_QUEUE_SCRIPT, PROGRAM, RUNNER_PREFIX,
};

/// A landing's timeout when the request names none: 45 minutes.
pub const DEFAULT_TIMEOUT_MS: i64 = 45 * 60 * 1000;

/// The longest timeout a landing may ask for: two hours, every run request's cap.
pub const MAX_TIMEOUT_MS: i64 = super::MAX_TIMEOUT_MS;

/// The shortest: one minute — the gate alone takes longer.
pub const MIN_TIMEOUT_MS: i64 = 60 * 1000;

/// The most tasks one landing records.
pub const MAX_TASKS: usize = 64;

/// How recently a land runner must have polled ([`due`]) for [`request`] to queue a landing: 90 s, nine
/// of the runner's 10 s poll periods and three of its longest (30 s) backoff after an error, so one
/// slow poll or a daemon restart does not refuse.
pub const RUNNER_LIVE_MS: i64 = 90_000;

/// The note [`recover`] writes on a landing a dead runner left running.
pub const RECOVERED: &str = "interrupted: the land runner stopped before this landing ended. Read \
     the staging branch before anything else (its tip, and the status of any worktree holding it): \
     the runner moves it only by a compare-and-swap after the gate passed, so it is either where it \
     was or at the gated commit, and a worktree holding it may need a fast-forward by hand";

/// Refuse a malformed result: commit ids that are not hex, a `landed` with no tips, a move
/// reported for anything but a landing, or a detail longer than [`MAX_DETAIL_BYTES`].
///
/// # Errors
/// A validation error naming the field.
pub fn check_result(r: &LandResult) -> Result<()> {
    for (what, id) in [("pre", &r.pre), ("graft", &r.graft), ("post", &r.post)] {
        if let Some(id) = id {
            check_hex(what, id, &[40, 64])?;
        }
    }
    if r.verdict == Verdict::Landed && (r.post.is_none() || r.pre.is_none()) {
        return Err(validation(
            "a landed result names the staging branch's tips before and after (`pre`, `post`)",
        ));
    }
    if r.moved && r.verdict != Verdict::Landed {
        return Err(validation(format!(
            "a {} result cannot have moved the staging branch",
            r.verdict.as_str()
        )));
    }
    check_text("detail", &r.detail, MAX_DETAIL_BYTES, true)?;
    Ok(())
}

fn check_landing(l: &Landing) -> Result<()> {
    check_text("repo", &l.repo, MAX_NAME_BYTES, false)?;
    for (what, name) in [("branch", &l.branch), ("land target", &l.onto)] {
        check_text(what, name, MAX_NAME_BYTES, false)?;
        crate::location::valid_ref(name)?;
    }
    check_text("repository directory", &l.repo_dir, MAX_PATH_BYTES, false)?;
    if !l.repo_dir.starts_with('/') {
        return Err(validation(format!(
            "repository directory {:?} is not absolute",
            l.repo_dir
        )));
    }
    check_hex("head", &l.head, &[40, 64])?;
    check_hex("script hash", &l.script_blake3, &[64])?;
    l.validate().map_err(validation)?;
    if l.tasks.is_empty() || l.tasks.len() > MAX_TASKS {
        return Err(validation(format!(
            "a landing records 1 to {MAX_TASKS} tasks; this one names {}",
            l.tasks.len()
        )));
    }
    for t in &l.tasks {
        check_text("task", &t.uid, MAX_PATH_BYTES, false)?;
        check_text("strategy", &t.strategy, MAX_NAME_BYTES, false)?;
    }
    Ok(())
}

/// The landing pending or running in `repo`, if any.
///
/// # Errors
/// A database error.
pub fn holder(conn: &Connection, repo: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT id FROM exec_requests WHERE kind = 'land' AND state IN ('pending', 'running') \
               AND json_extract(land, '$.repo') = ?1",
        )?
        .query_row([repo], |r| r.get(0))
        .optional()?)
}

/// What [`runner_alive`] found: whether a land runner will take a landing queued now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerSeen {
    /// A runner of boot `boot` polled at `at`, within [`RUNNER_LIVE_MS`]: alive.
    Polled { boot: String, at: i64 },
    /// Landing `0` is running, which also counts as alive: its runner checks in while it runs one,
    /// but an older runner binary does not, nor does one whose check-ins are failing.
    Running(i64),
    /// No land runner has ever polled, and none is running a landing.
    Never,
    /// The latest poll, by boot `boot` at `at`, is older than [`RUNNER_LIVE_MS`], and no landing is
    /// running.
    Stale { boot: String, at: i64 },
}

impl RunnerSeen {
    /// Whether a landing queued now has a runner to take it.
    #[must_use]
    pub fn alive(&self) -> bool {
        matches!(self, Self::Polled { .. } | Self::Running(_))
    }
}

/// The oldest landing running, if any ([`runner_alive`]). It searches `idx_exec_requests_land_state`
/// (exec migration V4), whose predicate `kind = 'land'` it repeats, in id order.
pub(crate) const RUNNING_SQL: &str =
    "SELECT id FROM exec_requests WHERE kind = 'land' AND state = 'running' ORDER BY id LIMIT 1";

/// The pending landings, oldest first, at most `?1` ([`due`], every land runner poll). It searches
/// `idx_exec_requests_land_state`, as [`RUNNING_SQL`] does: with none pending, it reads nothing.
pub(crate) const PENDING_SQL: &str =
    "SELECT id FROM exec_requests WHERE kind = 'land' AND state = 'pending' ORDER BY id LIMIT ?1";

/// The landings running on a runner named with the prefix `?1` ([`recover`]): a search of
/// `idx_exec_requests_land_state`'s running landings, each runner checked on its row.
pub(crate) const RECOVER_SQL: &str =
    "SELECT id FROM exec_requests WHERE kind = 'land' AND state = 'running' \
       AND substr(runner, 1, length(?1)) = ?1 ORDER BY id";

/// Whether a land runner is alive at `now`: one polled within [`RUNNER_LIVE_MS`] (the latest poll of
/// any host), or a landing is running. A runner checks in while it runs a landing, whose gate can take
/// up to [`MAX_TIMEOUT_MS`]; a running landing counts too, for an older runner binary that does not and
/// for one whose check-ins are failing while the landing proceeds.
///
/// # Errors
/// A database error.
pub fn runner_alive(conn: &Connection, now: i64) -> Result<RunnerSeen> {
    let latest: Option<(String, i64)> = conn
        .prepare_cached(
            "SELECT boot, seen_at FROM land_runner_polls ORDER BY seen_at DESC, host LIMIT 1",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((boot, at)) = &latest {
        if *at >= now.saturating_sub(RUNNER_LIVE_MS) {
            return Ok(RunnerSeen::Polled {
                boot: boot.clone(),
                at: *at,
            });
        }
    }
    let running: Option<i64> = conn
        .prepare_cached(RUNNING_SQL)?
        .query_row([], |r| r.get(0))
        .optional()?;
    Ok(match (running, latest) {
        (Some(id), _) => RunnerSeen::Running(id),
        (None, Some((boot, at))) => RunnerSeen::Stale { boot, at },
        (None, None) => RunnerSeen::Never,
    })
}

/// `ms` as a short age: `45 s`, `12 min`, `3 h`, `2 d`.
fn age(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..=119 => format!("{s} s"),
        120..=7199 => format!("{} min", s / 60),
        7200..=172_799 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86_400),
    }
}

fn no_runner(seen: &RunnerSeen, now: i64) -> crate::Error {
    let when = match seen {
        RunnerSeen::Stale { boot, at } => {
            format!("since {} ago (boot {boot})", age(now.saturating_sub(*at)))
        }
        _ => "ever".to_owned(),
    };
    stale(format!(
        "no land runner has checked in {when}: the dev container's land runner is not running (the \
         container is stopped, or its image predates the runner), so this landing would wait a day \
         unclaimed. Start the container from the kit, or land through the merge queue as a \
         container run request (scripts/merge-queue.sh)"
    ))
}

fn busy(repo: &str, holder: i64) -> crate::Error {
    stale(format!(
        "another landing holds {repo}'s queue: {} is pending or running. One landing per repository \
         at a time — file this one again after that one's result arrives",
        super::wire_id(holder)
    ))
}

/// Queue `landing` for the land runner, as `requester` asked. Its row is pending, posts no
/// notification (the strategy decided it; nothing waits on the operator), and its delivery row is made
/// with it, so its result reaches the requesting session as any request's does.
///
/// # Errors
/// A validation error for a malformed landing or timeout; [`crate::Error::Stale`] while no land
/// runner is alive ([`runner_alive`]: nothing would take it), or naming the holder while another
/// landing in the repository is pending or running; a database error.
pub fn request(
    conn: &Connection,
    meta: &WriteMeta,
    requester: &Requester,
    landing: &Landing,
    timeout_ms: Option<i64>,
    now: i64,
) -> Result<ExecRow> {
    requester.check()?;
    check_landing(landing)?;
    let timeout = timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&timeout) {
        return Err(validation(format!(
            "a landing's timeout of {timeout} ms is outside {MIN_TIMEOUT_MS}..={MAX_TIMEOUT_MS} ms"
        )));
    }
    settle(conn, meta, now)?;
    let seen = runner_alive(conn, now)?;
    if !seen.alive() {
        return Err(no_runner(&seen, now));
    }
    if let Some(h) = holder(conn, &landing.repo)? {
        return Err(busy(&landing.repo, h));
    }
    let argv = serde_json::to_string(&landing.argv())
        .map_err(|e| validation(format!("argv does not serialize: {e}")))?;
    let land = serde_json::to_string(landing)
        .map_err(|e| validation(format!("the landing does not serialize: {e}")))?;
    let reason = format!("Land {} on {}", landing.branch, landing.onto);
    let inserted = conn
        .prepare_cached(
            "INSERT INTO exec_requests (created_at, expires_at, session, agent_type, role, task_id, \
                 target, dir, dir_side, argv, reason, timeout_ms, state, kind, land) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'container', ?7, 'container', ?8, ?9, ?10, 'pending', \
                 'land', ?11) RETURNING id",
        )?
        .query_row(
            params![
                now,
                now.saturating_add(super::EXPIRES_AFTER_MS),
                requester.session,
                requester.agent_type,
                requester.role,
                requester.task.map(ItemId::get),
                landing.repo_dir,
                argv,
                reason,
                timeout,
                land,
            ],
            |r| r.get::<_, i64>(0),
        );
    let id = match inserted {
        Ok(id) => id,
        // The index is the guarantee; the read above only names the holder. Kept for a caller that
        // ever writes outside the single writer.
        Err(e @ rusqlite::Error::SqliteFailure(f, _))
            if f.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            return Err(match holder(conn, &landing.repo)? {
                Some(h) => busy(&landing.repo, h),
                None => e.into(),
            });
        }
        Err(e) => return Err(e.into()),
    };
    let after = row_json(conn, id)?;
    changelog::upsert(
        conn,
        meta,
        super::EXEC_REQUESTS,
        &id.to_string(),
        None,
        Some(&after),
    )?;
    let spec = TopicSpec {
        max_bytes: TOPIC_MAX_BYTES,
        default_ttl_ms: Some(TOPIC_TTL_MS),
        ..TopicSpec::default()
    };
    mq::topic_create_reserved(conn, meta, &super::topic(id), &spec, now)?;
    crate::exec_delivery::create(conn, id, requester.agent_id.as_deref())?;
    let row = must_get(conn, id)?;
    super::announce(conn, meta, &row, now)?;
    Ok(row)
}

/// The pending landings, oldest first, after settling expiries: what the land runner of container
/// boot `boot` (`host#boot`) may claim. The poll is its check-in: it records `boot` as its host's
/// latest in `land_runner_polls` at `now` first, which is what [`runner_alive`] reads.
///
/// # Errors
/// A validation error for a malformed boot; a database error.
pub fn due(
    conn: &Connection,
    meta: &WriteMeta,
    boot: &str,
    max: usize,
    now: i64,
) -> Result<Vec<i64>> {
    check_text("boot", boot, MAX_NAME_BYTES, false)?;
    let Some((host, _)) = boot
        .split_once('#')
        .filter(|(h, b)| !h.is_empty() && !b.is_empty())
    else {
        return Err(validation(format!(
            "{boot:?} is not a container boot: name it as `host#boot`"
        )));
    };
    conn.prepare_cached(
        "INSERT INTO land_runner_polls (host, boot, seen_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(host) DO UPDATE SET boot = excluded.boot, seen_at = excluded.seen_at",
    )?
    .execute(params![host, boot, now])?;
    settle(conn, meta, now)?;
    let max = i64::try_from(max).unwrap_or(i64::MAX);
    Ok(conn
        .prepare_cached(PENDING_SQL)?
        .query_map([max], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// End every landing a land runner of `host` (any boot of it) left running, as interrupted with
/// [`RECOVERED`]: called by a land runner as it starts, when — one runner per container, by its lock —
/// no landing of this container can still be running. Returns their ids.
///
/// # Errors
/// A validation error for a malformed host; a database error.
pub fn recover(conn: &Connection, meta: &WriteMeta, host: &str, now: i64) -> Result<Vec<i64>> {
    check_text("host", host, MAX_NAME_BYTES, false)?;
    if host.contains('#') {
        return Err(validation(format!(
            "{host:?} is a boot, not a host: name the host part of `host#boot`"
        )));
    }
    settle(conn, meta, now)?;
    let pattern = format!("{RUNNER_PREFIX}{host}#");
    let ids: Vec<i64> = conn
        .prepare_cached(RECOVER_SQL)?
        .query_map([&pattern], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(row) = moved(
            conn,
            meta,
            id,
            "UPDATE exec_requests SET state = 'finished', outcome = 'interrupted', \
                 ended_at = ?2, note = ?3 WHERE id = ?1 AND state = 'running'",
            &[&id, &now, &RECOVERED],
            now,
        )? {
            close_warnings(conn, id)?;
            publish(conn, meta, id, "exec.end", end_payload(&row), now, false)?;
            out.push(id);
        }
    }
    Ok(out)
}

/// Claim pending landing `id` for the land runner of container boot `boot`: it is running under
/// [`runner`]`(boot)` from here.
///
/// # Errors
/// [`crate::Error::Stale`] unless it is a pending landing (another runner claimed it, or it was
/// declined or expired); not found; a validation error for a malformed boot; a database error.
pub fn claim(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    boot: &str,
    now: i64,
) -> Result<ExecRow> {
    check_text("boot", boot, MAX_NAME_BYTES, false)?;
    let name = runner(boot);
    settle(conn, meta, now)?;
    let row = must_get(conn, id)?;
    if row.kind != ExecKind::Land {
        return Err(validation(format!(
            "{} is a run request, not a landing: the operator runs it",
            row.wire_id()
        )));
    }
    if row.state != ExecState::Pending {
        return Err(super::not_pending(&row, "claim"));
    }
    let running = moved(
        conn,
        meta,
        id,
        "UPDATE exec_requests SET state = 'running', runner = ?2, started_at = ?3 \
         WHERE id = ?1 AND state = 'pending' AND kind = 'land'",
        &[&id, &name, &now],
        now,
    )?
    .ok_or_else(|| super::not_pending(&row, "claim"))?;
    conn.prepare_cached("INSERT OR IGNORE INTO exec_output (request_id) VALUES (?1)")?
        .execute([id])?;
    Ok(running)
}

/// Rewrite landing `id`'s `land` with `update` applied — how its finish records the queue's tips,
/// outcome and the tasks recorded. Changelogged, as every write of the row is.
///
/// # Errors
/// A validation error for a row that is not a landing; not found; a database error.
pub fn set_result(
    conn: &Connection,
    meta: &WriteMeta,
    id: i64,
    update: impl FnOnce(&mut Landing),
) -> Result<Landing> {
    let row = must_get(conn, id)?;
    let Some(mut landing) = row.land else {
        return Err(validation(format!("{} is not a landing", row.wire_id())));
    };
    update(&mut landing);
    let text = serde_json::to_string(&landing)
        .map_err(|e| validation(format!("the landing does not serialize: {e}")))?;
    let before: Value = row_json(conn, id)?;
    conn.prepare_cached("UPDATE exec_requests SET land = ?2 WHERE id = ?1 AND kind = 'land'")?
        .execute(params![id, text])?;
    let after = row_json(conn, id)?;
    changelog::upsert(
        conn,
        meta,
        super::EXEC_REQUESTS,
        &id.to_string(),
        Some(&before),
        Some(&after),
    )?;
    Ok(landing)
}

#[cfg(test)]
mod tests;
