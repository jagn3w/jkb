//! `jkb doctor` and `jkb task reclaim` as clients of the ops (tasks S6.4 stage 5, design-s6-4.md H, I).
//!
//! The database's own health is `kb.health`, and claims are listed with `task.claims`, probed here —
//! where the owners' processes and checkouts are — and freed with `task.reclaim`. So both commands say
//! the same thing on the host and in the dev container. What only the host has — the embedder, the
//! database file, the old worktree-removal store — is printed only when this process holds the
//! database ([`Host`]), and `--fix`/`--backup` need it.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use jkb_api::claims::Claim;
use jkb_core::Db;
use jkb_fsm::Fact;

use crate::session_cli::Kb;

/// The held claims, sorted by what probing their owners here established.
#[derive(Default)]
pub(crate) struct Probed {
    /// How many claims are held.
    pub(crate) held: usize,
    /// Owner proven gone.
    pub(crate) gone: Vec<Claim>,
    /// Owner whose liveness nothing here can establish.
    pub(crate) unknown: Vec<Claim>,
}

impl Probed {
    /// The owners proven gone, once each.
    fn dead_owners(&self) -> Vec<String> {
        let mut owners: Vec<String> = self.gone.iter().map(|c| c.owner.clone()).collect();
        owners.sort_unstable();
        owners.dedup();
        owners
    }
}

/// Every held claim, its owner probed once ([`crate::owner::is_alive`]); `keep` owners are alive by
/// fiat and never probed, so a live coordinator passing its own id never reclaims its own work.
///
/// **Reported, never freed, when unestablished**: an owner whose liveness cannot be established from
/// here keeps its claim, because reclaiming on an unestablished answer frees a live agent's task
/// (design S3.2).
///
/// # Errors
/// The op's failure.
pub(crate) fn probe(kb: &Kb<'_>, keep: &[String]) -> Result<Probed> {
    probe_with(kb, keep, |owner| alive(kb, owner))
}

/// Whether `owner` is still there, asked where it can be answered: a Claude session's claim of the
/// registry, through the op (the database is where it lives); anything else by the local probe
/// ([`crate::owner::is_alive`]). A registry that could not be asked is unestablished, never gone.
///
/// A process owner of pid 1 or 2 is unverifiable, never probed ([`crate::owner::namespaced_pid`]):
/// inside the agent sandbox every command runs in its own PID namespace, so a claim taken there
/// records pid 2, and a probe of it here answers about this machine's init or kernel thread —
/// alive whatever became of the owner, or, on the host, the wrong process entirely.
fn alive(kb: &Kb<'_>, owner: &str) -> Fact {
    if crate::owner::namespaced_pid(owner) {
        return Fact::Unknown;
    }
    match jkb_types::AgentId::parse(owner).liveness() {
        jkb_types::Liveness::Registry { session } => match kb.session_state(&session) {
            Ok(jkb_api::SessionStateIs::Live) => Fact::Yes,
            Ok(jkb_api::SessionStateIs::Ended) => Fact::No,
            Ok(jkb_api::SessionStateIs::Unknown) | Err(_) => Fact::Unknown,
        },
        jkb_types::Liveness::Process { .. }
        | jkb_types::Liveness::Worktree(_)
        | jkb_types::Liveness::External => crate::owner::is_alive(owner),
    }
}

/// Why nothing here can check `owner`, as the reports say it.
fn unverifiable_why(owner: &str) -> &'static str {
    if crate::owner::namespaced_pid(owner) {
        "pid 1 or 2: probably a sandbox's own PID namespace, so it names no process this can check"
    } else {
        "liveness cannot be checked from here"
    }
}

fn probe_with(kb: &Kb<'_>, keep: &[String], alive: impl Fn(&str) -> Fact) -> Result<Probed> {
    let claims = kb.claims()?;
    let mut facts: BTreeMap<String, Fact> = BTreeMap::new();
    let mut out = Probed {
        held: claims.len(),
        ..Probed::default()
    };
    for c in claims {
        let fact = *facts.entry(c.owner.clone()).or_insert_with(|| {
            if keep.iter().any(|k| k == &c.owner) {
                Fact::Yes
            } else {
                alive(&c.owner)
            }
        });
        match fact {
            Fact::No => out.gone.push(c),
            Fact::Unknown => out.unknown.push(c),
            Fact::Yes => {}
        }
    }
    Ok(out)
}

/// What a reclaim did, as the commands report it.
struct Freed {
    probed: Probed,
    cleared: Vec<Claim>,
    /// Claims of a proven-gone owner the op left held, with why.
    held_back: Vec<(Claim, String)>,
}

fn free(kb: &Kb<'_>, probed: Probed) -> Result<Freed> {
    if probed.gone.is_empty() {
        return Ok(Freed {
            probed,
            cleared: Vec::new(),
            held_back: Vec::new(),
        });
    }
    // In batches the op takes. Each owner string is its own compare-and-set, so nothing is lost by
    // asking about them in pieces.
    let mut answer = jkb_api::claims::Reclaimed::default();
    for batch in probed
        .dead_owners()
        .chunks(jkb_api::claims::MAX_DEAD_OWNERS)
    {
        let part = kb.reclaim(batch.to_vec())?;
        answer.cleared.extend(part.cleared);
        answer.refused.extend(part.refused);
        answer.unwritable.extend(part.unwritable);
    }
    let mut held_back = Vec::new();
    for c in &probed.gone {
        if answer.cleared.contains(c) {
            continue;
        }
        let why = answer
            .refused
            .iter()
            .find(|r| r.owner == c.owner)
            .map(|r| r.reason.clone())
            .or_else(|| {
                answer.unwritable.contains(c).then(|| {
                    "filed outside the directories this client may write; run `jkb task reclaim` \
                     on the host"
                        .to_owned()
                })
            })
            .unwrap_or_else(|| "released or taken again meanwhile".to_owned());
        held_back.push((c.clone(), why));
    }
    Ok(Freed {
        probed,
        cleared: answer.cleared,
        held_back,
    })
}

/// `jkb task reclaim`: free every claim whose owner is proven gone.
///
/// # Errors
/// The ops' failures.
pub(crate) fn reclaim(kb: &Kb<'_>, keep: &[String], json: bool) -> Result<()> {
    let freed = free(kb, probe(kb, keep)?)?;
    if json {
        let uids = |cs: &[Claim]| cs.iter().map(|c| c.uid.clone()).collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::json!({
                "held": freed.probed.held,
                "reclaimed": uids(&freed.cleared),
                // Owners nothing here can prove gone.
                "unverifiable": uids(&freed.probed.unknown),
                // Owners proven gone whose claims the op did not free, and why.
                "held_back": freed.held_back.iter().map(|(c, why)| serde_json::json!({
                    "uid": c.uid, "owner": c.owner, "reason": why,
                })).collect::<Vec<_>>(),
            })
        );
        return Ok(());
    }
    println!(
        "reclaimed {} of {} claim(s)",
        freed.cleared.len(),
        freed.probed.held
    );
    for c in &freed.cleared {
        println!("  {} (dead owner {})", c.uid, c.owner);
    }
    for (c, why) in &freed.held_back {
        println!("  {} still held by {} — {why}", c.uid, c.owner);
    }
    // Reported, never freed: of the two ways to be wrong, this is the one that costs a command.
    for c in &freed.probed.unknown {
        println!(
            "  {} still held by {} — {}; \
             `jkb task release {} --owner {}` if you know it is gone",
            c.uid,
            c.owner,
            unverifiable_why(&c.owner),
            c.uid,
            c.owner
        );
    }
    Ok(())
}

/// The claims half of `jkb doctor` (design D27.1/D27.2, S3.2): a bare run reports, `fix` frees the
/// claims whose owner is proven gone.
fn report_claims(kb: &Kb<'_>, fix: bool) -> Result<()> {
    let probed = probe(kb, &[])?;
    if probed.held == 0 {
        println!("task claims: none held");
        return Ok(());
    }
    if probed.gone.is_empty() && probed.unknown.is_empty() {
        println!("task claims: {} held, all owners alive", probed.held);
        return Ok(());
    }
    let unknown = probed.unknown.clone();
    if !probed.gone.is_empty() {
        println!(
            "task claims: {} orphaned (owner gone) of {} held",
            probed.gone.len(),
            probed.held,
        );
        for c in &probed.gone {
            println!("  {} claimed by dead owner {}", c.uid, c.owner);
        }
        if fix {
            let freed = free(kb, probed)?;
            println!("  cleared {} orphaned claim(s)", freed.cleared.len());
            for (c, why) in &freed.held_back {
                println!("  {} not cleared — {why}", c.uid);
            }
        } else {
            println!("  run `jkb task reclaim` (or `jkb doctor --fix` on the host) to clear them");
        }
    }
    // Its own bucket, because it is its own answer: not "the owner is gone" but "nothing here can
    // tell". Neither `--fix` nor `task reclaim` touches these (design S3.2).
    if !unknown.is_empty() {
        println!(
            "task claims: {} held by an owner whose liveness cannot be checked here",
            unknown.len(),
        );
        for c in &unknown {
            if crate::owner::namespaced_pid(&c.owner) {
                println!(
                    "  {} claimed by {} ({})",
                    c.uid,
                    c.owner,
                    unverifiable_why(&c.owner)
                );
            } else {
                println!("  {} claimed by {}", c.uid, c.owner);
            }
        }
        println!(
            "  these are NOT auto-reclaimed — `jkb task release <uid> --owner <owner>` once you \
             know the owner is gone"
        );
    }
    Ok(())
}

/// The claims no Claude Code session can be found from — a process's (`host:pid`), a worktree opened
/// outside Claude Code, an unbound agent id — which the Sessions tab's history no longer lists (the
/// Sessions tab design: "the unattributed-holders list, which moves to Doctor"). Reported, never a
/// failure; a daemon too old to answer is said, not fatal.
fn report_unattributed(kb: &Kb<'_>) {
    match kb.unattributed_claims() {
        Ok(held) if held.is_empty() => println!("task claims held by no session: none"),
        Ok(held) => {
            println!("task claims held by no session: {}", held.len());
            for h in &held {
                println!("  {}  {}  by {}", h.uid, h.title, h.owner);
            }
        }
        Err(e) => println!("task claims held by no session: cannot tell ({e})"),
    }
}

/// What only the process holding the database has.
pub(crate) struct Host<'a> {
    pub(crate) db: &'a Db,
    pub(crate) path: &'a Path,
}

/// `jkb doctor`. `backup` and `fix` need `host`: remote mode refuses them before this runs.
///
/// Every section prints, `--backup` and `--fix` included, and only then does a finding fail the run
/// ([`failures`]: FTS integrity failed, sync files flagged, stale vector rows `--fix` did not sweep,
/// or a task unplanned), so the exit status is a gate and the report is still the remedy. Orphaned
/// claims, sessions and a missing GC trigger are reported and do not fail it.
///
/// # Errors
/// A failed op or host step, or any finding [`failures`] names.
pub(crate) fn run(
    kb: &Kb<'_>,
    host: Option<&Host<'_>>,
    backup: Option<&Path>,
    fix: bool,
    json: bool,
) -> Result<()> {
    anyhow::ensure!(
        host.is_some() || (backup.is_none() && !fix),
        "`jkb doctor --fix` and `--backup` change the host's database, so they run on the host \
         (as does unbinding the mounts of a retired serializer)"
    );
    if json {
        anyhow::ensure!(
            backup.is_none() && !fix,
            "`jkb --json doctor` is the report alone; run `--fix` and `--backup` without `--json`"
        );
        return report_json(kb);
    }
    // FIRST, before any diagnostic and before `--fix` mutates anything: `--backup` is the safety copy
    // taken *before* a repair.
    if let (Some(dest), Some(h)) = (backup, host) {
        h.db.backup(dest)?;
        println!("backup written to {}", dest.display());
    }
    if let Some(h) = host {
        crate::report_embedder(h.db);
    }

    let health = kb.health()?;
    println!(
        "fts integrity: {}",
        if health.fts_ok { "ok" } else { "FAILED" }
    );
    println!("schema user_version: {}", health.schema_version);

    // Files needing sync attention: conflicts, refusals and failed reconciles (D25).
    if health.flagged_count == 0 {
        println!("sync journal: ok");
    } else {
        println!(
            "sync journal: {} file(s) need attention",
            health.flagged_count
        );
        for s in &health.flagged {
            let detail = s.detail.as_deref().unwrap_or("both sides changed");
            println!("  {} [{}]: {detail}", s.uri, s.status);
        }
        if health.flagged_count > health.flagged.len() {
            println!(
                "  … and {} more",
                health.flagged_count - health.flagged.len()
            );
        }
    }

    let (lines, _) = unplanned_check(&health);
    for line in lines {
        println!("{line}");
    }
    for line in overloaded_report(&health) {
        println!("{line}");
    }

    report_claims(kb, fix)?;
    report_unattributed(kb);

    // Whatever the vector-table count: the sweep also raises the item id sequence, which a store
    // with no vector table needs as much as any other.
    let swept = match (host, fix) {
        (Some(h), true) => Some(crate::sweep_stale(h.db)?),
        _ => None,
    };
    // Destructured exhaustively: a new derived index is a compile error here.
    let stale = swept.map(
        |crate::Swept {
             stale: jkb_index::StaleRows { vectors },
             ..
         }| vectors,
    );
    for line in vector_report(&health, stale) {
        println!("{line}");
    }
    println!("{}", sequence_report(&health, swept.as_ref()));

    // Task sessions in this repo (design D36.6). A session's worktree keeps its claim on purpose, so a
    // session is never reported as orphaned; doctor lists every one.
    crate::report_sessions(kb);
    // Directories under `.jkb/work` git no longer lists: what nothing above is tracking.
    crate::report_untracked_sessions(kb, fix);

    if let Some(h) = host {
        crate::report_worktree_removals(h.db, h.path, fix);
        // Cloud-sync-folder warning (design D23).
        match jkb_core::cloud_sync_warning(h.path) {
            Some(w) => println!("warning: {w}"),
            None => println!("db location: ok ({})", h.path.display()),
        }
    }
    // The last write `--fix` makes, so a bare `jkb undo` straight after it reaches this transaction.
    let unbound = match (host, fix) {
        (Some(h), true) if health.retired.as_ref().is_some_and(|r| !r.is_empty()) => {
            Some(h.db.write_txn("doctor", |conn, meta| {
                Ok((jkb_core::retire::apply(conn, meta)?, meta.txn_id))
            })?)
        }
        _ => None,
    };
    for line in retired_report(health.retired.as_ref(), unbound.as_ref()) {
        println!("{line}");
    }
    report_main_ci(kb);
    let (log, load) = serve_load();
    for line in serve_load_lines(load.as_ref(), &log) {
        println!("{line}");
    }
    // LAST, once every section has printed: the report is the remedy, so it is never cut short.
    let mut health = health;
    if unbound.is_some() {
        health.retired = Some(jkb_core::retire::Retirement::default());
    }
    let failed = failures(&health, swept.as_ref());
    anyhow::ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

/// `jkb --json doctor`: the database's report as data — what `kb.health` found, `retired` among it,
/// and every finding that fails the run, which fails it here too. A repair prints its own report, so
/// none is offered here.
fn report_json(kb: &Kb<'_>) -> Result<()> {
    let health = kb.health()?;
    let failed = failures(&health, None);
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "health": health,
            "failures": failed,
            // `null` when there is no op log.
            "serve_load": serve_load().1,
        }))?
    );
    anyhow::ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

/// Whether the forge requires CI on this repository's main, as the host's CI poller last read it: the
/// assumption the staging CI ledger rests on. A warning, never a failure: requiring the checks is the
/// repository owner's forge setting. Nothing outside a repository.
fn report_main_ci(kb: &Kb<'_>) {
    let Ok(ctx) = crate::repo::repo_ctx() else {
        return;
    };
    let request = jkb_api::Request::StagingCiState {
        repo: ctx.key.clone(),
        branch: "main".to_owned(),
    };
    if let Ok(jkb_api::Response::StagingCi { state }) = kb.call(request) {
        match state.main_warning() {
            Some(w) => println!("warning: {w}"),
            None => println!("main requires CI on the forge: ok"),
        }
    }
}

/// Every finding that fails `jkb doctor`, each as the sentence it fails with; empty when the run
/// passes. One list, so a finding the report prints cannot be left out of the exit status by a
/// second, separate check.
///
/// `swept` is what `--fix` repaired, when it ran: stale rows it removed and a sequence it raised
/// are no longer findings, as the reports say.
fn failures(health: &jkb_api::health::Health, swept: Option<&crate::Swept>) -> Vec<String> {
    let mut out = Vec::new();
    if !health.fts_ok {
        out.push("the full-text index failed its integrity check".to_owned());
    }
    if health.flagged_count > 0 {
        out.push(format!(
            "{} sync file(s) need attention (listed above)",
            health.flagged_count
        ));
    }
    if swept.is_none() && health.stale_vectors > 0 {
        out.push(format!(
            "{} stale vector row(s): `jkb index --sweep` (or `jkb doctor --fix`) on the host \
             removes them",
            health.stale_vectors
        ));
    }
    if swept.is_none() && health.item_sequence.is_some_and(|s| !s.is_healthy()) {
        out.push(
            "the item id sequence is not one row above every id already used (listed above): \
             `jkb doctor --fix` on the host repairs it"
                .to_owned(),
        );
    }
    out.extend(unplanned_check(health).1);
    if let Some(r) = health.retired.as_ref().filter(|r| !r.is_empty()) {
        out.push(format!(
            "{} mount(s) and {} override(s) still name the retired {} serializer (listed above): \
             `jkb doctor --fix` on the host unbinds them",
            r.mounts.len(),
            r.overrides.len(),
            r.serializer
        ));
    }
    out
}

/// The retired-serializer lines of `jkb doctor`: what `--fix` will unbind, or, given `unbound`
/// (what it unbound and in which transaction), what it did. Every mount and override is listed.
fn retired_report(
    planned: Option<&jkb_core::retire::Retirement>,
    unbound: Option<&(jkb_core::retire::Retirement, i64)>,
) -> Vec<String> {
    let listing = |r: &jkb_core::retire::Retirement| {
        let mut lines: Vec<String> = r
            .mounts
            .iter()
            .map(|m| {
                format!(
                    "  {} → {} ({} files, {} items, {} flagged)",
                    m.namespace, m.backing_uri, m.files, m.items, m.flagged
                )
            })
            .collect();
        lines.extend(
            r.overrides
                .iter()
                .map(|o| format!("  override {} → {}", o.uid, o.uri)),
        );
        if r.parked_needs > 0 {
            lines.push(format!(
                "  {} of the items keep parked `needs:^id`s as they are (`jkb task show` lists \
                 them; `jkb task depend` records one)",
                r.parked_needs
            ));
        }
        lines
    };
    let head = |r: &jkb_core::retire::Retirement| {
        format!(
            "retired serializer: {} — {} mount(s), {} override(s), {} bound item(s)",
            r.serializer,
            r.mounts.len(),
            r.overrides.len(),
            r.items
        )
    };
    if let Some((r, txn)) = unbound {
        let mut lines = vec![head(r), "  unbound:".to_owned()];
        lines.extend(listing(r));
        lines.push(format!(
            "  in transaction {txn}; undo with `jkb undo {txn}`"
        ));
        return lines;
    }
    match planned {
        None => vec!["retired serializers: not checked (the daemon predates the check)".to_owned()],
        Some(r) if r.is_empty() => vec!["retired serializers: none in use".to_owned()],
        Some(r) => {
            let mut lines = vec![head(r)];
            lines.extend(listing(r));
            lines.push(
                "  jkb doctor --fix unbinds them: their tasks, edges, tags and statuses stay in \
                 jkb, and their files stay on disk as they are"
                    .to_owned(),
            );
            lines
        }
    }
}

/// The item-id line of `jkb doctor`. `swept` is what `--fix` repaired, when it ran.
///
/// Read from `kb.health`, which covers `items` and the changelog; `--fix` also raises past the
/// vector tables' highest id, so it can raise a sequence this line called `ok`.
fn sequence_report(health: &jkb_api::health::Health, swept: Option<&crate::Swept>) -> String {
    if let Some(raise) = swept.and_then(|s| s.sequence) {
        return format!(
            "item ids: raised the sequence from {} to {}",
            crate::sequence_value(raise.from),
            raise.to
        );
    }
    match health.item_sequence {
        None => "item ids: not checked (the daemon predates the check)".to_owned(),
        // `--fix` ran and changed nothing, so the sequence is one row above every id used.
        Some(_) if swept.is_some() => "item ids: ok".to_owned(),
        Some(s) if s.is_healthy() => "item ids: ok".to_owned(),
        // Not below, but more than one row: the V010 shape, which SQLite reads by its first.
        Some(s) if s.effective.is_some_and(|seq| seq >= s.high_water) => format!(
            "item ids: the sequence is stored in {} rows, and SQLite reads only the first; run \
             `jkb doctor --fix`",
            s.rows
        ),
        Some(s) => format!(
            "item ids: the sequence ({}, {} rows) is below id {} already used, so ids can be \
             reissued; run `jkb doctor --fix`",
            crate::sequence_value(s.effective),
            s.rows,
            s.high_water
        ),
    }
}

/// The unplanned-task lines of `jkb doctor` — every open task no execution plan's step reaches, as
/// many as `kb.health` listed, and how many it left out — and the sentence doctor fails with: `None`
/// only when the count is known to be zero. A daemon too old to say fails too, as an unreadable
/// answer is never read as none.
fn unplanned_check(health: &jkb_api::health::Health) -> (Vec<String>, Option<String>) {
    let (Some(listed), Some(count)) = (&health.unplanned, health.unplanned_count) else {
        return (
            vec!["unplanned tasks: not reported (the daemon predates the check)".to_owned()],
            Some(
                "the daemon predates the unplanned check, so whether any task is unplanned is \
                 unknown: restart `jkb serve` from this build"
                    .to_owned(),
            ),
        );
    };
    if count == 0 {
        return (vec!["unplanned tasks: none".to_owned()], None);
    }
    let mut lines = vec![format!(
        "unplanned tasks: {count} open task(s) under no sprint \
         (`jkb task move <uid> --under <sprint>` homes one)"
    )];
    lines.extend(listed.iter().map(|t| format!("  {}  {}", t.uid, t.title)));
    if count > listed.len() {
        lines.push(format!(
            "  … and {} more (`jkb --global query \"kind:task is:unplanned\"` lists them all)",
            count - listed.len()
        ));
    }
    let failure = format!(
        "{count} unplanned task(s): every open task belongs under a sprint (listed above; \
         `jkb task move <uid> --under <sprint>` homes one)"
    );
    (lines, Some(failure))
}

/// The oversized-sprint lines of `jkb doctor`: every sprint (plan step) at or over the open-task
/// cap, largest first, each as `<uid>  <design> › <milestone> › <sprint>  <open> open, <k>
/// over-cap`, with the remedy. A **warning**, never a failure — a sprint can be over the cap with
/// recorded reasons, and a failing doctor would gate landing. A daemon too old to report them says
/// "not reported", never reads as none.
fn overloaded_report(health: &jkb_api::health::Health) -> Vec<String> {
    let cap = jkb_core::plan::SPRINT_OPEN_CAP;
    let Some(steps) = &health.overloaded_steps else {
        return vec!["oversized sprints: not reported (the daemon predates the check)".to_owned()];
    };
    if steps.is_empty() {
        return vec![format!("oversized sprints: none (cap {cap})")];
    }
    let mut lines = vec![format!(
        "oversized sprints: {} (cap {cap}; warning: a sprint is a finishable batch of up to {cap} \
         open tasks)",
        steps.len()
    )];
    // An older daemon names no titles: the design's uid, or `?`, stands in.
    let or = |title: &str, fallback: &str| {
        if title.is_empty() {
            fallback.to_owned()
        } else {
            title.to_owned()
        }
    };
    for s in steps {
        let triage = if s.triage {
            " — triage: the operator's to empty, never capped"
        } else {
            ""
        };
        lines.push(format!(
            "  {}  {} \u{203a} {} \u{203a} {}  {} open, {} over-cap{triage}",
            s.uid,
            or(&s.design_title, &s.design),
            or(&s.plan_title, "?"),
            s.title,
            s.open,
            s.over_cap
        ));
    }
    let example = steps
        .iter()
        .find(|s| !s.triage)
        .map_or("<sprint>", |s| s.uid.as_str());
    lines.push(format!(
        "  cut one: `jkb design milestone split {example} <text> --move <uid>… --dry-run`, or \
         re-home a task: `jkb task suggest-sprint --uid <task>`, then `jkb task move <uid>… \
         --under <sprint> --dry-run`"
    ));
    lines
}

/// The vector-index lines of `jkb doctor`. `swept` is the stale-row count `--fix` removed, when it
/// ran.
///
/// Healthy needs two things, not one: no stale rows now, and the delete-GC trigger on every vector
/// table so no more appear. A database written before the trigger can have no stale rows today and
/// still orphan a vector on every item delete, and reporting it `ok` on the row count alone hid
/// exactly that. The repair (`sweep_stale`, behind both `jkb index --sweep` and `--fix`) installs
/// the trigger, so the `--fix` arm reports the tables it guarded.
///
/// Vectors that predate provenance (`V030`) are reported too, and suppress `ok`: every embedding
/// inherited through `V010`'s id reuse is among them, and nothing else says so. They are not a
/// failure and `--fix` leaves the line as it is — it is the normal state right after an upgrade,
/// and only `jkb index` (which needs the embedder) replaces them.
fn vector_report(health: &jkb_api::health::Health, swept: Option<usize>) -> Vec<String> {
    if health.vector_tables == 0 {
        return vec!["vector index: no vector table yet".to_owned()];
    }
    let unguarded = health.unguarded_vector_tables.as_deref();
    let provenance = match health.unprovenanced_vectors {
        Some(0) => None,
        Some(n) => Some(format!(
            "vector index: {n} vector(s) predate provenance (written before V030), so any \
             embedding inherited through V010's id reuse is among them; `jkb index` replaces them"
        )),
        None => Some(
            "vector index: provenance was not checked (the daemon predates the check)".to_owned(),
        ),
    };
    if let Some(removed) = swept {
        let mut lines = vec![format!("vector index: removed {removed} stale row(s)")];
        if let Some(tables) = unguarded.filter(|t| !t.is_empty()) {
            lines.push(format!(
                "vector index: installed the GC triggers on {}",
                tables.join(", ")
            ));
        }
        lines.extend(provenance);
        return lines;
    }
    let mut lines = Vec::new();
    if health.stale_vectors > 0 {
        lines.push(format!(
            "vector index: {} stale row(s) whose item is gone or has no content",
            health.stale_vectors
        ));
    }
    match unguarded {
        Some([]) => {}
        Some(tables) => lines.push(format!(
            "vector index: a GC trigger is missing on {}, so an item delete or a cleared content \
             leaves its vector behind",
            tables.join(", ")
        )),
        None => lines.push(
            "vector index: the GC trigger was not checked (the daemon predates the check)"
                .to_owned(),
        ),
    }
    if health.stale_vectors > 0 || unguarded.is_some_and(|t| !t.is_empty()) {
        lines.push(
            "  run `jkb index --sweep` (or `jkb doctor --fix`) on the host to repair it".to_owned(),
        );
    }
    lines.extend(provenance);
    if lines.is_empty() {
        return vec!["vector index: ok".to_owned()];
    }
    lines
}

/// How far back the serve-load report reads `jkb serve`'s op log.
const SERVE_LOAD_WINDOW_MS: i64 = 15 * 60 * 1000;

/// What the last [`SERVE_LOAD_WINDOW_MS`] of `jkb serve`'s op log (`~/.jkb/logs/serve-ops.log`) says
/// of its load: `jkb doctor`'s `serve load` section, and `serve_load` in its JSON.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ServeLoad {
    /// The window, in seconds.
    window_s: i64,
    /// Ops logged in it.
    ops: usize,
    /// Ops refused `busy`: the daemon at a concurrency limit.
    busy: usize,
    /// Reads stopped past their lane's time budget.
    read_timeout: usize,
    /// Ops that ran past their soft budget (`over_budget_ms`).
    over_budget: usize,
    /// `slow_sql` lines.
    slow_sql: usize,
    /// Watchdog stalls: a database thread held past its stall time.
    stalls: usize,
    /// The ops most often over budget, with how often (at most three).
    top_over_budget: Vec<(String, usize)>,
    /// The slow statements most often logged (their first 80 characters), with how often and their
    /// plan's first `SCAN` line (at most three).
    top_slow_sql: Vec<SlowSql>,
}

/// One slow statement in [`ServeLoad::top_slow_sql`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct SlowSql {
    /// Its text's first 80 characters.
    sql: String,
    /// How many `slow_sql` lines named it.
    count: usize,
    /// Its plan's first `SCAN` line, if it has one.
    scan: Option<String>,
}

impl ServeLoad {
    /// Whether readers were starved: at least five `busy` or `read_timeout` refusals and at least 1%
    /// of the ops, or any stall.
    fn starved(&self) -> bool {
        let refused = self.busy + self.read_timeout;
        (refused >= 5 && refused * 100 >= self.ops) || self.stalls > 0
    }
}

/// The `count` most frequent of `tally`, most first, then by name.
fn top<K: Ord + Clone>(tally: &BTreeMap<K, usize>, count: usize) -> Vec<(K, usize)> {
    let mut all: Vec<(K, usize)> = tally.iter().map(|(k, n)| (k.clone(), *n)).collect();
    all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    all.truncate(count);
    all
}

/// The serve-load report over `lines` of `jkb serve`'s op log (each `<stamp> pid <n> <message>`),
/// counting those stamped in the [`SERVE_LOAD_WINDOW_MS`] up to `now_ms`. A line it cannot read, or
/// an older daemon's line (no `over_budget_ms`, no plan in its `slow_sql`), counts for what it says.
pub(crate) fn serve_load_report<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    now_ms: i64,
) -> ServeLoad {
    let since = now_ms - SERVE_LOAD_WINDOW_MS;
    let mut load = ServeLoad {
        window_s: SERVE_LOAD_WINDOW_MS / 1000,
        ..ServeLoad::default()
    };
    let mut over: BTreeMap<String, usize> = BTreeMap::new();
    let mut slow: BTreeMap<String, usize> = BTreeMap::new();
    let mut scans: BTreeMap<String, Option<String>> = BTreeMap::new();
    for line in lines {
        let mut parts = line.splitn(4, ' ');
        let (Some(stamp), Some("pid"), Some(_), Some(message)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if jkb_core::trace::spool::iso_ms(stamp).is_none_or(|at| at < since || at > now_ms) {
            continue;
        }
        if let Some(rest) = message.strip_prefix("op ") {
            load.ops += 1;
            let op = rest.split(' ').next().unwrap_or("-");
            if rest.contains(" error busy ") {
                load.busy += 1;
            }
            if rest.contains(" error read_timeout ") {
                load.read_timeout += 1;
            }
            if rest.contains(" over_budget_ms ") {
                load.over_budget += 1;
                *over.entry(op.to_owned()).or_default() += 1;
            }
        } else if message.starts_with("slow_sql ") {
            load.slow_sql += 1;
            let sql = message.split_once(" sql ").map_or("", |(_, s)| s);
            let key: String = sql.chars().take(80).collect();
            *slow.entry(key.clone()).or_default() += 1;
            let scan = message
                .split_once(" plan ")
                .and_then(|(_, r)| r.split_once(" sql "))
                .and_then(|(plan, _)| plan.split("; ").find(|l| l.starts_with("SCAN ")))
                .map(str::to_owned);
            let known = scans.entry(key).or_default();
            if known.is_none() {
                *known = scan;
            }
        } else if message.starts_with("jkb serve: ") && message.contains(" stalled: ") {
            load.stalls += 1;
        }
    }
    load.top_over_budget = top(&over, 3);
    load.top_slow_sql = top(&slow, 3)
        .into_iter()
        .map(|(sql, count)| SlowSql {
            scan: scans.get(&sql).cloned().flatten(),
            sql,
            count,
        })
        .collect();
    load
}

/// The lines of `jkb doctor`'s `serve load` section: `load` read from the log at `path`, or `None`
/// when there is no log. A **warning**, never a failure: a loaded daemon is a fact to act on, not a
/// fault in the database, and failing doctor on it would gate landing.
fn serve_load_lines(load: Option<&ServeLoad>, path: &Path) -> Vec<String> {
    let Some(load) = load else {
        return vec![format!("serve load: no op log ({})", path.display())];
    };
    let minutes = load.window_s / 60;
    if !load.starved() {
        return vec![format!(
            "serve load: ok ({} ops in {minutes} min)",
            load.ops
        )];
    }
    let mut lines = vec![format!(
        "serve load: warning: readers starved in the last {minutes} min: {} busy and {} \
         read_timeout refusals of {} ops, {} stalls ({} ops over budget, {} slow statements)",
        load.busy, load.read_timeout, load.ops, load.stalls, load.over_budget, load.slow_sql
    )];
    for (op, n) in &load.top_over_budget {
        lines.push(format!("  over budget: {op} ({n}x)"));
    }
    for s in &load.top_slow_sql {
        lines.push(format!(
            "  slow sql ({}x): {}{}",
            s.count,
            s.sql,
            s.scan
                .as_ref()
                .map_or_else(String::new, |l| format!(" [{l}]"))
        ));
    }
    lines.push(format!("  the op log: {}", path.display()));
    lines
}

/// `jkb serve`'s op log, where `jkb serve` writes it, and what its last window says: `None` when
/// neither it nor its older generation is there or readable.
fn serve_load() -> (std::path::PathBuf, Option<ServeLoad>) {
    let home = std::env::var_os("HOME")
        .map_or_else(|| std::path::PathBuf::from("."), std::path::PathBuf::from);
    let log = jkb_daemon::log::LogFile::under_home(&home, "serve-ops.log");
    let path = log.path();
    let Ok(generations) = log.read_generations() else {
        return (path, None);
    };
    if generations.iter().all(Option::is_none) {
        return (path, None);
    }
    let text: String = generations
        .iter()
        .flatten()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    let load = serve_load_report(text.lines(), jkb_core::mq::now_ms());
    (path, Some(load))
}

#[cfg(test)]
mod tests {
    use super::{failures, free, probe_with, sequence_report, unplanned_check, vector_report};
    use jkb_api::health::{Health, ItemSequenceHealth};

    fn health(vector_tables: usize, stale: usize, unguarded: Option<&[&str]>) -> Health {
        Health {
            schema_version: 0,
            fts_ok: true,
            flagged: Vec::new(),
            flagged_count: 0,
            vector_tables,
            stale_vectors: stale,
            unguarded_vector_tables: unguarded.map(|t| t.iter().map(|s| (*s).to_owned()).collect()),
            unprovenanced_vectors: Some(0),
            unplanned: Some(Vec::new()),
            unplanned_count: Some(0),
            item_sequence: Some(sequence(Some(5), 1, 5)),
            retired: Some(jkb_core::retire::Retirement::default()),
            overloaded_steps: Some(Vec::new()),
        }
    }

    #[test]
    fn doctor_reports_oversized_sprints_with_the_split_remedy() {
        let mut h = health(0, 0, Some(&[]));
        assert_eq!(
            super::overloaded_report(&h)[0],
            "oversized sprints: none (cap 10)"
        );
        h.overloaded_steps = Some(vec![
            jkb_api::health::StepLoad {
                uid: "step:inbox@jkb".to_owned(),
                title: "Inbox".to_owned(),
                design: "design:open-work@jkb".to_owned(),
                design_title: "Open work".to_owned(),
                plan_title: "Open work".to_owned(),
                open: 40,
                over_cap: 0,
                triage: true,
            },
            jkb_api::health::StepLoad {
                uid: "step:running-agents".to_owned(),
                title: "Running agents".to_owned(),
                design: "design:sessions".to_owned(),
                design_title: "Sessions".to_owned(),
                plan_title: "Agents run unattended".to_owned(),
                open: 11,
                over_cap: 1,
                triage: false,
            },
            // From a daemon that names no titles.
            jkb_api::health::StepLoad {
                uid: "step:old".to_owned(),
                title: "Old".to_owned(),
                design: "design:old".to_owned(),
                design_title: String::new(),
                plan_title: String::new(),
                open: 10,
                over_cap: 0,
                triage: false,
            },
        ]);
        let lines = super::overloaded_report(&h);
        assert!(
            lines[0].starts_with("oversized sprints: 3 (cap 10"),
            "{lines:?}"
        );
        assert!(
            lines[1].starts_with("  step:inbox@jkb  Open work \u{203a} Open work \u{203a} Inbox  40 open, 0 over-cap")
                && lines[1].contains("triage"),
            "{lines:?}"
        );
        assert_eq!(
            lines[2],
            "  step:running-agents  Sessions \u{203a} Agents run unattended \u{203a} Running agents  \
             11 open, 1 over-cap"
        );
        assert!(
            lines[3].starts_with("  step:old  design:old \u{203a} ? \u{203a} Old  10 open"),
            "{lines:?}"
        );
        assert!(
            lines[4].contains(
                "jkb design milestone split step:running-agents <text> --move <uid>… --dry-run"
            ) && lines[4].contains("jkb task suggest-sprint --uid"),
            "the example is a capped sprint, never the triage one: {lines:?}"
        );
        assert!(
            failures(&h, None).is_empty(),
            "an oversized sprint is a warning, never a failure: {:?}",
            failures(&h, None)
        );
    }

    #[test]
    fn doctor_says_not_reported_for_an_older_daemon() {
        let mut h = health(0, 0, Some(&[]));
        h.overloaded_steps = None;
        assert!(super::overloaded_report(&h)[0].contains("not reported"));
        let old: Health = serde_json::from_value(serde_json::json!({
            "schema_version": 1, "fts_ok": true, "flagged": [], "flagged_count": 0,
            "vector_tables": 0, "stale_vectors": 0
        }))
        .unwrap();
        assert_eq!(old.overloaded_steps, None);
    }

    /// One retired mount with two bound items.
    fn retirement() -> jkb_core::retire::Retirement {
        jkb_core::retire::Retirement {
            serializer: "tasks".to_owned(),
            mounts: vec![jkb_core::retire::RetiredMount {
                namespace: "repos/jkb/openspec".to_owned(),
                backing_uri: "file:///r/openspec".to_owned(),
                files: 1,
                flagged: 0,
                items: 2,
            }],
            overrides: Vec::new(),
            items: 2,
            parked_needs: 0,
        }
    }

    /// The section lists every mount and its remedy, says what `--fix` unbound and how to undo it,
    /// and an old daemon's silence is said rather than read as none.
    #[test]
    fn the_retired_serializer_section_lists_then_reports_what_was_unbound() {
        let r = retirement();
        let planned = super::retired_report(Some(&r), None);
        assert_eq!(
            planned[0],
            "retired serializer: tasks — 1 mount(s), 0 override(s), 2 bound item(s)"
        );
        assert_eq!(
            planned[1],
            "  repos/jkb/openspec → file:///r/openspec (1 files, 2 items, 0 flagged)"
        );
        assert!(planned[2].starts_with("  jkb doctor --fix unbinds them"));
        let done = super::retired_report(Some(&r), Some(&(r.clone(), 42)));
        assert!(done.iter().any(|l| l == "  unbound:"), "{done:?}");
        assert!(done.last().unwrap().contains("jkb undo 42"), "{done:?}");
        let none = jkb_core::retire::Retirement::default();
        assert_eq!(
            super::retired_report(Some(&none), None),
            ["retired serializers: none in use"]
        );
        assert!(super::retired_report(None, None)[0].contains("not checked"));
    }

    fn sequence(effective: Option<i64>, rows: usize, high_water: i64) -> ItemSequenceHealth {
        ItemSequenceHealth {
            effective,
            rows,
            high_water,
        }
    }

    /// What `--fix` repaired: `vectors` stale rows, and a raise when given one.
    fn swept(vectors: usize, raise: Option<(Option<i64>, i64)>) -> crate::Swept {
        crate::Swept {
            stale: jkb_index::StaleRows { vectors },
            sequence: raise.map(|(from, to)| jkb_core::id_sequence::SequenceRaise { from, to }),
        }
    }

    /// The item-id line: ok, below (with the value or `missing`), the V010 two-row shape, an old
    /// daemon's `not checked`, and what `--fix` raised. Only an unhealthy sequence `--fix` did not
    /// repair fails doctor; an old daemon does not, as an unguarded vector table does not.
    #[test]
    fn the_item_sequence_is_reported_and_fails_doctor_until_fixed() {
        let mut h = health(0, 0, Some(&[]));
        assert_eq!(sequence_report(&h, None), "item ids: ok");
        assert!(failures(&h, None).is_empty());

        h.item_sequence = Some(sequence(Some(1), 1, 3));
        assert_eq!(
            sequence_report(&h, None),
            "item ids: the sequence (1, 1 rows) is below id 3 already used, so ids can be \
             reissued; run `jkb doctor --fix`"
        );
        let f = failures(&h, None);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].contains("item id sequence"), "{f:?}");

        h.item_sequence = Some(sequence(None, 0, 3));
        assert!(sequence_report(&h, None).contains("(missing, 0 rows) is below id 3"));

        h.item_sequence = Some(sequence(Some(3), 2, 3));
        assert!(
            sequence_report(&h, None).contains("stored in 2 rows"),
            "{}",
            sequence_report(&h, None)
        );
        assert_eq!(failures(&h, None).len(), 1, "two rows is not healthy");

        let fixed = swept(0, Some((None, 3)));
        assert_eq!(
            sequence_report(&h, Some(&fixed)),
            "item ids: raised the sequence from missing to 3"
        );
        assert!(failures(&h, Some(&fixed)).is_empty(), "--fix repaired it");

        h.item_sequence = None;
        assert_eq!(
            sequence_report(&h, None),
            "item ids: not checked (the daemon predates the check)"
        );
        assert!(failures(&h, None).is_empty());
    }

    /// None, some, past the cap, and a daemon too old to say — which is not read as none. Only a
    /// count known to be zero passes; every other case fails, naming the count.
    #[test]
    fn unplanned_tasks_are_counted_listed_and_never_assumed_absent() {
        let unplanned_report = |h: &Health| unplanned_check(h).0;
        let mut h = health(0, 0, Some(&[]));
        assert_eq!(unplanned_report(&h), ["unplanned tasks: none"]);
        assert_eq!(unplanned_check(&h).1, None, "none unplanned passes");

        h.unplanned = Some(vec![jkb_api::health::Unplanned {
            uid: "task:a".to_owned(),
            title: "A".to_owned(),
        }]);
        h.unplanned_count = Some(1);
        let lines = unplanned_report(&h);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with("unplanned tasks: 1 open task(s)"),
            "{lines:?}"
        );
        assert_eq!(lines[1], "  task:a  A");
        let failure = unplanned_check(&h)
            .1
            .expect("one unplanned task fails doctor");
        assert!(failure.starts_with("1 unplanned task(s)"), "{failure}");

        h.unplanned_count = Some(3);
        let lines = unplanned_report(&h);
        assert!(lines[2].starts_with("  … and 2 more"), "{lines:?}");
        // The hint is unscoped, as `kb.health`'s count is: an ambient-scoped query run from a
        // mounted repo would list fewer than the count it is offered beside.
        assert!(lines[2].contains("jkb --global query"), "{lines:?}");

        h.unplanned = None;
        h.unplanned_count = None;
        assert!(unplanned_report(&h)[0].contains("not reported"));
        let failure = unplanned_check(&h).1.expect("an old daemon fails doctor");
        assert!(failure.contains("predates"), "{failure}");
    }

    /// Each fault the report prints fails the run, every one of them named at once; a healthy
    /// database, an unguarded table with nothing stale yet, and stale rows `--fix` swept all pass.
    #[test]
    fn every_fault_the_report_prints_fails_doctor() {
        assert!(failures(&health(1, 0, Some(&[])), None).is_empty());
        assert!(
            failures(&health(1, 0, Some(&["vec_items_16"])), None).is_empty(),
            "a missing trigger is reported, not failed"
        );

        let mut h = health(1, 0, Some(&[]));
        h.fts_ok = false;
        let f = failures(&h, None);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].contains("full-text index failed"), "{f:?}");

        let mut h = health(1, 0, Some(&[]));
        h.flagged_count = 2;
        let f = failures(&h, None);
        assert_eq!(f, ["2 sync file(s) need attention (listed above)"]);

        let f = failures(&health(1, 3, Some(&[])), None);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].starts_with("3 stale vector row(s)"), "{f:?}");
        assert!(
            failures(&health(1, 3, Some(&[])), Some(&swept(3, None))).is_empty(),
            "rows `--fix` swept are no longer a finding"
        );

        // A mount still naming a retired serializer fails until `--fix` unbinds it; an old
        // daemon that cannot say does not.
        let mut h = health(1, 0, Some(&[]));
        h.retired = Some(retirement());
        let f = failures(&h, None);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(
            f[0].contains("retired tasks serializer") && f[0].contains("jkb doctor --fix"),
            "{f:?}"
        );
        h.retired = None;
        assert!(failures(&h, None).is_empty());

        // All at once, unplanned included, in the report's order.
        let mut h = health(1, 3, Some(&[]));
        h.fts_ok = false;
        h.flagged_count = 1;
        h.unplanned_count = Some(1);
        h.unplanned = Some(Vec::new());
        h.retired = Some(retirement());
        let f = failures(&h, None);
        assert_eq!(f.len(), 5, "{f:?}");
        assert!(f[0].contains("full-text"), "{f:?}");
        assert!(f[1].contains("sync file"), "{f:?}");
        assert!(f[2].contains("stale vector"), "{f:?}");
        assert!(f[3].contains("unplanned"), "{f:?}");
        assert!(f[4].contains("retired"), "{f:?}");
    }

    /// A legacy database with no stale rows yet but no GC trigger is NOT reported ok: the row count
    /// alone hid that every item delete still orphans a vector.
    #[test]
    fn a_missing_gc_trigger_is_not_reported_ok() {
        let lines = vector_report(&health(1, 0, Some(&["vec_items_16"])), None);
        assert!(
            !lines.iter().any(|l| l.ends_with(": ok")),
            "an unguarded table was reported healthy: {lines:?}"
        );
        assert!(lines[0].contains("a GC trigger is missing on vec_items_16"));
        assert!(lines.last().unwrap().contains("jkb index --sweep"));

        // Healthy needs both: no stale rows AND every table guarded.
        assert_eq!(
            vector_report(&health(1, 0, Some(&[])), None),
            ["vector index: ok"]
        );
        // Stale rows and a missing trigger are both reported, with one repair hint.
        let both = vector_report(&health(1, 3, Some(&["vec_items_16"])), None);
        assert_eq!(both.len(), 3, "{both:?}");
        // An older daemon that cannot say is not read as healthy either.
        let unknown = vector_report(&health(1, 0, None), None);
        assert!(unknown[0].contains("not checked"), "{unknown:?}");
        // `--fix` installs it, and says so.
        let fixed = vector_report(&health(1, 2, Some(&["vec_items_16"])), Some(2));
        assert_eq!(
            fixed,
            [
                "vector index: removed 2 stale row(s)",
                "vector index: installed the GC triggers on vec_items_16"
            ]
        );
        assert_eq!(
            vector_report(&health(0, 0, Some(&[])), None),
            ["vector index: no vector table yet"]
        );
    }

    /// Vectors that predate provenance suppress `ok` and are named with their remedy, with or
    /// without `--fix`, and never fail the run: nothing `--fix` does can replace them. An older
    /// daemon's missing count is said, not read as none.
    #[test]
    fn vectors_without_provenance_are_reported_but_do_not_fail_doctor() {
        let mut h = health(1, 0, Some(&[]));
        h.unprovenanced_vectors = Some(4);
        let lines = vector_report(&h, None);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("vector index: 4 vector(s) predate provenance"),
            "{lines:?}"
        );
        assert!(lines[0].contains("`jkb index` replaces them"), "{lines:?}");
        assert!(failures(&h, None).is_empty(), "not a failure");

        // `--fix` leaves the line as it is.
        let fixed = vector_report(&h, Some(0));
        assert_eq!(fixed[0], "vector index: removed 0 stale row(s)");
        assert_eq!(fixed[1], lines[0], "{fixed:?}");
        assert!(failures(&h, Some(&swept(0, None))).is_empty());

        // Beside stale rows: the repair hint stays with the sweepable finding, the line follows.
        h.stale_vectors = 2;
        let both = vector_report(&h, None);
        assert_eq!(both.len(), 3, "{both:?}");
        assert!(both[1].contains("jkb index --sweep"), "{both:?}");
        assert!(both[2].contains("predate provenance"), "{both:?}");

        h.stale_vectors = 0;
        h.unprovenanced_vectors = None;
        let unknown = vector_report(&h, None);
        assert_eq!(
            unknown,
            ["vector index: provenance was not checked (the daemon predates the check)"]
        );
        assert!(failures(&h, None).is_empty());
    }
    use crate::session_cli::Kb;
    use jkb_api::{Backend as _, LocalBackend};
    use jkb_fsm::Fact;

    /// Each owner is probed once, a kept owner never, and only a proven absence is sent to be freed.
    #[test]
    fn owners_are_probed_once_and_only_the_proven_gone_are_freed() {
        let backend = LocalBackend::new(crate::known_repo_t_db());
        let mut uids = Vec::new();
        for (text, owner) in [
            ("a", "box:1"),
            ("b", "box:1"),
            ("c", "box:2"),
            ("d", "box:3"),
            ("e", "box:4"),
        ] {
            let added = backend
                .call(
                    serde_json::from_value(serde_json::json!({
                        "op": "task.add", "text": text, "managed": true,
                        // In repo `t`, so it is filed in `t`'s Open work › Inbox.
                        "home": "tasks/repos/t/inbox"
                    }))
                    .unwrap(),
                )
                .unwrap();
            let jkb_api::Response::Added { added } = added else {
                panic!("added")
            };
            backend
                .call(
                    serde_json::from_value(serde_json::json!({
                        "op": "task.claim", "uid": added.uid, "owner": owner
                    }))
                    .unwrap(),
                )
                .unwrap();
            uids.push(added.uid);
        }
        let kb = Kb::new(&backend);
        let asked = std::cell::RefCell::new(Vec::new());
        let probed = probe_with(&kb, &["box:4".to_owned()], |o| {
            asked.borrow_mut().push(o.to_owned());
            match o {
                "box:1" => Fact::No,
                "box:2" => Fact::Unknown,
                _ => Fact::Yes,
            }
        })
        .unwrap();
        assert_eq!(asked.into_inner(), ["box:1", "box:2", "box:3"]);
        assert_eq!(probed.held, 5);
        assert_eq!(probed.dead_owners(), ["box:1"]);
        assert_eq!(probed.unknown.len(), 1);
        let freed = free(&kb, probed).unwrap();
        let cleared: Vec<&str> = freed.cleared.iter().map(|c| c.uid.as_str()).collect();
        assert_eq!(cleared, [uids[0].as_str(), uids[1].as_str()]);
        assert!(freed.held_back.is_empty());
        assert_eq!(kb.claims().unwrap().len(), 3);
    }

    /// The real probe: a Claude session's claim is judged by the registry (gone once every process
    /// ended, held while one runs or none is known), and a process owner of pid 1 or 2 — what every
    /// command in a sandboxed PID namespace records — is unverifiable, on this host as on another.
    #[test]
    fn the_registry_judges_a_claude_session_s_claim_and_pid_one_or_two_is_unverifiable() {
        use jkb_core::claude_session::{ended, started, Process};
        let db = crate::known_repo_t_db();
        let backend = LocalBackend::new(db.clone());
        let here = crate::owner::hostname_for_test();
        let owners = [
            "claude-session:s-gone".to_owned(),
            "claude-session:s-live:ag-1".to_owned(),
            "claude-session:s-none".to_owned(),
            format!("{here}:2"),
            "fdbcfccee41c:2".to_owned(),
            format!("{here}:1:run-1"),
        ];
        let mut uids = Vec::new();
        for (n, owner) in owners.iter().enumerate() {
            let jkb_api::Response::Added { added } = backend
                .call(
                    serde_json::from_value(serde_json::json!({
                        "op": "task.add", "text": format!("t{n}"), "managed": true,
                        "home": "tasks/repos/t/inbox"
                    }))
                    .unwrap(),
                )
                .unwrap()
            else {
                panic!("added")
            };
            backend
                .call(
                    serde_json::from_value(serde_json::json!({
                        "op": "task.claim", "uid": added.uid, "owner": owner
                    }))
                    .unwrap(),
                )
                .unwrap();
            uids.push(added.uid);
        }
        db.write_txn("t", |c, m| {
            for s in ["s-gone", "s-live"] {
                let p = Process {
                    session: s,
                    pid: "7",
                    instance: "h",
                };
                started(c, m, &p, "/w", "startup", 1)?;
            }
            let p = Process {
                session: "s-gone",
                pid: "7",
                instance: "h",
            };
            ended(c, m, &p, "other", 2)?;
            Ok(())
        })
        .unwrap();
        let kb = Kb::new(&backend);
        let probed = super::probe(&kb, &[]).unwrap();
        assert_eq!(probed.dead_owners(), ["claude-session:s-gone"]);
        let mut unknown: Vec<&str> = probed.unknown.iter().map(|c| c.owner.as_str()).collect();
        unknown.sort_unstable();
        let mut want = vec![
            "claude-session:s-none".to_owned(),
            format!("{here}:2"),
            "fdbcfccee41c:2".to_owned(),
            format!("{here}:1:run-1"),
        ];
        want.sort_unstable();
        assert_eq!(unknown, want);
        for owner in [format!("{here}:2"), "fdbcfccee41c:2".to_owned()] {
            assert!(super::unverifiable_why(&owner).contains("PID namespace"));
        }
        let freed = free(&kb, probed).unwrap();
        let cleared: Vec<&str> = freed.cleared.iter().map(|c| c.uid.as_str()).collect();
        assert_eq!(cleared, [uids[0].as_str()]);
    }

    /// A line of the op log stamped `secs_ago` before [`NOW`].
    fn logged(secs_ago: i64, message: &str) -> String {
        let at = std::time::UNIX_EPOCH
            + std::time::Duration::from_millis(u64::try_from(NOW - secs_ago * 1000).unwrap());
        jkb_daemon::log::format_line(at, 42, message)
    }

    /// The report's clock.
    const NOW: i64 = 1_798_200_000_000;

    fn op(name: &str, outcome: &str, over: bool) -> String {
        format!(
            "op {name} {outcome} lane agent queued_ms 0.1 writer_wait_ms 0.0 reader_wait_ms 0.0 \
             run_ms 1.0 total_ms 1.2{}",
            if over { " over_budget_ms 1000" } else { "" }
        )
    }

    fn report(lines: &[String]) -> super::ServeLoad {
        super::serve_load_report(lines.iter().map(String::as_str), NOW)
    }

    /// Only the last 15 minutes count; a line from an older daemon (no `over_budget_ms`, a
    /// `slow_sql` with no plan) and a line that is not one of the log's parse cleanly.
    #[test]
    fn the_serve_load_report_reads_only_its_window() {
        let lines = vec![
            logged(16 * 60, &op("task.show", "error busy", false)),
            logged(14 * 60, &op("task.show", "ok", false)),
            logged(
                60,
                "op task.add ok lane writer queued_ms 0.1 writer_wait_ms 0.0 reader_wait_ms \
                         0.0 run_ms 3.0 total_ms 3.1",
            ),
            logged(
                30,
                "slow_sql op task.board ms 412.0 sql SELECT id FROM items WHERE id = ?1",
            ),
            "not a line of the log".to_owned(),
        ];
        let load = report(&lines);
        assert_eq!((load.ops, load.busy, load.slow_sql), (2, 0, 1), "{load:?}");
        assert_eq!(load.window_s, 900);
        assert_eq!(load.top_slow_sql[0].scan, None, "{load:?}");
        let said = super::serve_load_lines(Some(&load), std::path::Path::new("/l"));
        assert_eq!(said, ["serve load: ok (2 ops in 15 min)"]);
    }

    /// Starvation is five refusals and 1% of the ops, or any stall; under either it is ok.
    #[test]
    fn the_serve_load_thresholds() {
        let refusals = |n: usize, of: usize| {
            let mut lines: Vec<String> = (0..n)
                .map(|i| {
                    logged(
                        10,
                        &op(
                            "kb.read",
                            if i % 2 == 0 {
                                "error busy"
                            } else {
                                "error read_timeout"
                            },
                            false,
                        ),
                    )
                })
                .collect();
            lines.extend((n..of).map(|_| logged(10, &op("kb.read", "ok", false))));
            report(&lines)
        };
        assert!(!refusals(4, 10).starved(), "four refusals are not five");
        assert!(refusals(5, 10).starved());
        assert!(refusals(5, 500).starved(), "1% exactly");
        assert!(!refusals(5, 501).starved(), "under 1%");
        let stalled = report(&[logged(
            5,
            "jkb serve: summary stalled: session.summary has held it for 6.0 s; 2 waiting behind it",
        )]);
        assert_eq!(stalled.stalls, 1);
        assert!(stalled.starved());
        let cleared = report(&[logged(
            5,
            "jkb serve: summary stall cleared after 9.0-10.0 s: session.summary let it go; 0 waiting",
        )]);
        assert!(!cleared.starved(), "a clearing is no stall");
    }

    /// The warning names the ops most often over budget and the slow statements most often logged,
    /// most first, with each one's first SCAN line; it is a warning, which fails nothing.
    #[test]
    fn the_serve_load_warning_names_the_top_offenders() {
        let mut lines = vec![logged(
            5,
            "jkb serve: writer stalled: task.add has held it for 6.0 s; 0 waiting behind it",
        )];
        for (name, n) in [
            ("task.board", 2),
            ("session.summary", 5),
            ("task.add", 1),
            ("kb.grep", 3),
        ] {
            lines.extend((0..n).map(|_| logged(20, &op(name, "ok", true))));
        }
        let slow = |sql: &str, plan: &str| {
            logged(
                20,
                &format!(
                    "slow_sql op task.board ms 300.0 steps 10 fullscan 4 plan {plan} sql {sql}"
                ),
            )
        };
        lines.extend(
            (0..3).map(|_| slow("SELECT a FROM items", "SEARCH x; SCAN items; SCAN edges")),
        );
        lines.extend((0..2).map(|_| slow("SELECT b FROM changelog", "SCAN changelog")));
        lines.push(slow("SELECT c", "(unavailable)"));
        lines.extend((0..3).map(|_| slow(&"x".repeat(200), "SCAN tag_applications")));
        let load = report(&lines);
        assert_eq!(
            load.top_over_budget,
            [
                ("session.summary".to_owned(), 5),
                ("kb.grep".to_owned(), 3),
                ("task.board".to_owned(), 2)
            ]
        );
        assert_eq!(load.top_slow_sql.len(), 3);
        assert_eq!(load.top_slow_sql[0].sql, "SELECT a FROM items");
        assert_eq!(load.top_slow_sql[0].scan.as_deref(), Some("SCAN items"));
        // A tie goes by text; a text is cut to its first 80 characters.
        assert_eq!(load.top_slow_sql[1].sql.chars().count(), 80, "{load:?}");
        assert_eq!(
            load.top_slow_sql[1].scan.as_deref(),
            Some("SCAN tag_applications")
        );
        assert_eq!(load.top_slow_sql[2].count, 2, "{load:?}");
        let said = super::serve_load_lines(Some(&load), std::path::Path::new("/l/serve-ops.log"));
        assert!(
            said[0].starts_with("serve load: warning: readers starved in the last 15 min: 0 busy"),
            "{said:#?}"
        );
        assert!(
            said.contains(&"  over budget: session.summary (5x)".to_owned()),
            "{said:#?}"
        );
        assert!(
            said.contains(&"  slow sql (3x): SELECT a FROM items [SCAN items]".to_owned()),
            "{said:#?}"
        );
        assert_eq!(said.last().unwrap(), "  the op log: /l/serve-ops.log");
    }

    /// No log is its own state.
    #[test]
    fn the_serve_load_without_a_log() {
        assert_eq!(
            super::serve_load_lines(None, std::path::Path::new("/h/.jkb/logs/serve-ops.log")),
            ["serve load: no op log (/h/.jkb/logs/serve-ops.log)"]
        );
    }
}
