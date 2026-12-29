//! `jkb trace report`: where the agents' wall time went, folded from the spool and jkb's tables at
//! read time. Six tables, each answering one of the questions agent tracing was built for, and a
//! footer counting what could not be read or attributed.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use jkb_types::trace::{Body, Record};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::fold::{self, AgentInputs, Breakdown, ProcNode, RunFilter};
use crate::Result;

/// Cold at or above this share of units rebuilt.
const COLD_FROM: f64 = 0.5;
/// Warm below this share.
const WARM_BELOW: f64 = 0.1;
/// Rows a "slowest" table keeps.
const SLOWEST: usize = 15;

/// Time per category for one agent type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeShare {
    /// The agent type (`main` for a session's main agent).
    pub agent_type: String,
    /// How many agents.
    pub agents: u32,
    /// Their summed time.
    pub time: Breakdown,
}

/// Durations of one group of processes or steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Durations {
    /// What the group is.
    pub name: String,
    /// How many.
    pub count: u32,
    /// Median (ms).
    pub p50_ms: i64,
    /// 90th percentile (ms).
    pub p90_ms: i64,
    /// Longest (ms).
    pub max_ms: i64,
    /// How many failed (a nonzero exit or failed tests).
    pub failed: u32,
}

/// Process time against pressure, filesystems and concurrency.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Contention {
    /// Process time summed (ms).
    pub proc_ms: i64,
    /// CPU some-pressure summed over processes (ms).
    pub psi_cpu_some_ms: u64,
    /// I/O some-pressure summed (ms).
    pub psi_io_some_ms: u64,
    /// Durations by `cwd_fs`/`target_fs`.
    pub by_fs: Vec<Durations>,
    /// Durations by builds already in the same pool at the start.
    pub by_same_pool: Vec<Durations>,
    /// Time waiting for a pool's shared lock (ms).
    pub pool_lock_wait_ms: u64,
    /// Time cargo waited on its own build lock (ms).
    pub cargo_lock_wait_ms: u64,
}

/// One task's builds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskBuilds {
    /// The task.
    pub task: String,
    /// Whole-workspace processes.
    pub workspace: u32,
    /// Cold processes.
    pub cold: u32,
    /// Units rebuilt, summed.
    pub rebuilt_units: u64,
    /// Pool cleans its builds triggered.
    pub pool_cleans: u32,
}

/// One build pool over the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolHistory {
    /// The pool.
    pub pool: String,
    /// Size readings.
    pub samples: u32,
    /// First size (KB).
    pub first_kb: u64,
    /// Last size (KB).
    pub last_kb: u64,
    /// Largest size (KB).
    pub max_kb: u64,
    /// Cleans.
    pub cleans: u32,
    /// GB the cleans freed.
    pub freed_gb: u64,
    /// Least host-disk free space seen (GB).
    pub min_host_free_gb: Option<u64>,
    /// Least VM-disk free space seen (GB).
    pub min_vm_free_gb: Option<u64>,
}

/// The report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// From (Unix ms).
    pub since_ms: i64,
    /// To.
    pub until_ms: i64,
    /// 1. Time per agent type.
    pub by_agent_type: Vec<TypeShare>,
    /// 2. Processes by script, command and cold/warm bucket.
    pub cold_warm: Vec<Durations>,
    /// 3. Pressure, filesystems and concurrency.
    pub contention: Contention,
    /// 4a. Slowest test binaries.
    pub slowest_tests: Vec<Durations>,
    /// 4b. Slowest gate steps.
    pub slowest_gates: Vec<Durations>,
    /// 5. Builds per task.
    pub per_task: Vec<TaskBuilds>,
    /// 6. Build pools.
    pub pools: Vec<PoolHistory>,
    /// Spool lines that could not be read.
    pub skipped: u64,
    /// Top-level processes no tool call or run request could be found for.
    pub unattributed: u32,
    /// Their time (ms).
    pub unattributed_ms: i64,
    /// Every top-level process's time (ms).
    pub proc_ms: i64,
    /// Harnesses with no activity feed, whose agents' turns and tools are missing.
    pub harnesses_without_feed: Vec<String>,
}

fn dur(r: &Record) -> i64 {
    (r.end_or_start() - r.common.start_ms).max(0)
}

fn pct(sorted: &[i64], p: usize) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    let i = (sorted.len() * p).div_ceil(100).saturating_sub(1);
    sorted[i.min(sorted.len() - 1)]
}

fn durations(name: String, mut v: Vec<i64>, failed: u32) -> Durations {
    v.sort_unstable();
    Durations {
        name,
        count: u32::try_from(v.len()).unwrap_or(u32::MAX),
        p50_ms: pct(&v, 50),
        p90_ms: pct(&v, 90),
        max_ms: v.last().copied().unwrap_or(0),
        failed,
    }
}

fn group(items: Vec<(String, i64, bool)>) -> Vec<Durations> {
    let mut g: BTreeMap<String, (Vec<i64>, u32)> = BTreeMap::new();
    for (k, d, failed) in items {
        let e = g.entry(k).or_default();
        e.0.push(d);
        e.1 += u32::from(failed);
    }
    g.into_iter()
        .map(|(k, (v, f))| durations(k, v, f))
        .collect()
}

/// `cold`, `warm`, `mixed` or `forced_cold` (a run that cleaned its pool first).
#[must_use]
pub fn bucket(p: &jkb_types::trace::Proc) -> &'static str {
    if p.pool_cleaned == Some(true) {
        return "forced_cold";
    }
    if p.total_units == 0 {
        return if p.rebuilt_units > 0 { "cold" } else { "warm" };
    }
    #[allow(clippy::cast_precision_loss)]
    let share = p.rebuilt_units as f64 / p.total_units as f64;
    if share >= COLD_FROM {
        "cold"
    } else if share < WARM_BELOW {
        "warm"
    } else {
        "mixed"
    }
}

fn flatten<'a>(nodes: &'a [ProcNode], out: &mut Vec<&'a ProcNode>) {
    for n in nodes {
        out.push(n);
        flatten(&n.children, out);
    }
}

fn subagent_tasks(conn: &Connection) -> Result<HashMap<fold::AgentKey, String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT b.session, b.agent_id, i.uid FROM agent_bindings b JOIN items i ON i.id = b.item_id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                (r.get::<_, String>(0)?, Some(r.get::<_, String>(1)?)),
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

/// Record one reading of `pool` (its size, and the free space seen with it).
fn reading<'m>(
    pools: &'m mut BTreeMap<String, PoolHistory>,
    pool: &str,
    kb: Option<u64>,
    host: Option<u64>,
    vm: Option<u64>,
) -> &'m mut PoolHistory {
    let e = pools.entry(pool.to_owned()).or_insert_with(|| PoolHistory {
        pool: pool.to_owned(),
        samples: 0,
        first_kb: 0,
        last_kb: 0,
        max_kb: 0,
        cleans: 0,
        freed_gb: 0,
        min_host_free_gb: None,
        min_vm_free_gb: None,
    });
    if let Some(kb) = kb {
        if e.samples == 0 {
            e.first_kb = kb;
        }
        e.samples += 1;
        e.last_kb = kb;
        e.max_kb = e.max_kb.max(kb);
    }
    if let Some(h) = host {
        e.min_host_free_gb = Some(e.min_host_free_gb.map_or(h, |m| m.min(h)));
    }
    if let Some(v) = vm {
        e.min_vm_free_gb = Some(e.min_vm_free_gb.map_or(v, |m| m.min(v)));
    }
    e
}

/// Fold `records` (the spool over `[since_ms, now]`) into the report.
///
/// # Errors
/// A database error.
#[allow(clippy::too_many_lines)]
pub fn report(
    conn: &Connection,
    records: &[Record],
    skipped: u64,
    since_ms: i64,
    now: i64,
) -> Result<Report> {
    let runs = fold::run_requests(conn, RunFilter::Since(since_ms))?;
    let types = fold::known_agent_types(conn)?;
    let attributed = fold::attribute(records);
    let inputs = AgentInputs {
        attributed: &attributed,
        runs: &runs,
        types: &types,
        now,
    };
    let agents = fold::agents(records, &inputs, &|_| true, Some((since_ms, now)));

    // 1. Time per agent type.
    let mut shares: BTreeMap<String, (u32, Breakdown)> = BTreeMap::new();
    for a in &agents {
        let t = match (&a.agent_id, &a.agent_type) {
            (None, _) => "main".to_owned(),
            (Some(_), Some(t)) => t.clone(),
            (Some(_), None) => "unknown".to_owned(),
        };
        let e = shares.entry(t).or_default();
        e.0 += 1;
        e.1.add(&a.breakdown);
    }
    let by_agent_type = shares
        .into_iter()
        .map(|(agent_type, (agents, time))| TypeShare {
            agent_type,
            agents,
            time,
        })
        .collect();

    // Every top-level process, and every process.
    let mut top: Vec<&ProcNode> = Vec::new();
    for v in attributed.by_tool.values() {
        top.extend(v.iter());
    }
    for v in attributed.by_exec.values() {
        top.extend(v.iter());
    }
    top.extend(attributed.unattributed.iter());
    top.sort_by_key(|n| (n.record.common.start_ms, n.record.common.id.clone()));
    let top_owned: Vec<ProcNode> = top.iter().map(|n| (*n).clone()).collect();
    let mut all: Vec<&ProcNode> = Vec::new();
    flatten(&top_owned, &mut all);
    let procs: Vec<(&Record, &jkb_types::trace::Proc)> = all
        .iter()
        .filter_map(|n| match &n.record.body {
            Body::Proc(p) => Some((&n.record, &**p)),
            _ => None,
        })
        .collect();

    // 2. Cold against warm.
    let cold_warm = group(
        procs
            .iter()
            .map(|(r, p)| {
                (
                    format!("{} {} {}", p.script, p.cmd, bucket(p)),
                    dur(r),
                    p.exit != 0,
                )
            })
            .collect(),
    );

    // 3. Contention.
    let mut c = Contention::default();
    for (r, p) in &procs {
        c.proc_ms += dur(r);
        if let Some(psi) = p.psi {
            c.psi_cpu_some_ms += psi.cpu_some_ms;
            c.psi_io_some_ms += psi.io_some_ms;
        }
        c.pool_lock_wait_ms += p.pool_lock_wait_ms.unwrap_or(0);
        c.cargo_lock_wait_ms += p.lock_wait_ms.unwrap_or(0);
    }
    c.by_fs = group(
        procs
            .iter()
            .map(|(r, p)| {
                (
                    format!(
                        "cwd {} / target {}",
                        p.cwd_fs.as_deref().unwrap_or("?"),
                        p.target_fs.as_deref().unwrap_or("?")
                    ),
                    dur(r),
                    p.exit != 0,
                )
            })
            .collect(),
    );
    c.by_same_pool = group(
        procs
            .iter()
            .map(|(r, p)| {
                (
                    format!("{} already in the pool", p.concurrent.same_pool.min(9)),
                    dur(r),
                    p.exit != 0,
                )
            })
            .collect(),
    );

    // 4. Slowest test binaries and gate steps.
    let steps: Vec<&Record> = all.iter().flat_map(|n| n.steps.iter()).collect();
    let step_rows = |prefix: &str| -> Vec<Durations> {
        let mut v = group(
            steps
                .iter()
                .filter_map(|r| match &r.body {
                    Body::Step(s) if s.name.starts_with(prefix) => Some((
                        s.name.clone(),
                        dur(r),
                        s.exit.is_some_and(|e| e != 0) || s.failed.is_some_and(|f| f > 0),
                    )),
                    _ => None,
                })
                .collect(),
        );
        v.sort_by(|a, b| b.max_ms.cmp(&a.max_ms).then_with(|| a.name.cmp(&b.name)));
        v.truncate(SLOWEST);
        v
    };
    let slowest_tests = step_rows("test-binary:");
    let slowest_gates = step_rows("gate:");

    // 5. Builds per task, through the subagents bound to tasks.
    let tasks = subagent_tasks(conn)?;
    let mut per: BTreeMap<String, TaskBuilds> = BTreeMap::new();
    for a in &agents {
        let Some(task) = tasks.get(&(a.session.clone(), a.agent_id.clone())) else {
            continue;
        };
        let e = per.entry(task.clone()).or_insert_with(|| TaskBuilds {
            task: task.clone(),
            workspace: 0,
            cold: 0,
            rebuilt_units: 0,
            pool_cleans: 0,
        });
        let nodes: Vec<ProcNode> = a.tools.iter().flat_map(|t| t.procs.clone()).collect();
        let mut flat = Vec::new();
        flatten(&nodes, &mut flat);
        for n in flat {
            if let Body::Proc(p) = &n.record.body {
                e.workspace += u32::from(p.workspace && p.cmd != "-");
                e.cold += u32::from(matches!(bucket(p), "cold" | "forced_cold"));
                e.rebuilt_units += p.rebuilt_units;
                e.pool_cleans += u32::from(p.pool_cleaned == Some(true));
            }
        }
    }
    let per_task = per.into_values().collect();

    // 6. Build pools, from the samples and the processes' own readings.
    let mut pools: BTreeMap<String, PoolHistory> = BTreeMap::new();
    let mut timed: Vec<&Record> = records
        .iter()
        .filter(|r| matches!(r.body, Body::Pool(_)))
        .collect();
    timed.extend(procs.iter().map(|(r, _)| *r));
    timed.sort_by_key(|r| r.end_or_start());
    for r in timed {
        match &r.body {
            Body::Pool(s) => {
                reading(
                    &mut pools,
                    &s.pool,
                    Some(s.kb),
                    s.host_free_gb,
                    s.vm_free_gb,
                );
            }
            Body::Proc(p) => {
                let Some(pool) = &p.target_pool else { continue };
                let e = reading(&mut pools, pool, p.pool_kb, p.host_free_gb, p.vm_free_gb);
                if p.pool_cleaned == Some(true) {
                    e.cleans += 1;
                    e.freed_gb += p.pool_freed_gb.unwrap_or(0);
                }
            }
            _ => {}
        }
    }

    let unattributed_ms = attributed.unattributed.iter().map(|n| dur(&n.record)).sum();
    Ok(Report {
        since_ms,
        until_ms: now,
        by_agent_type,
        cold_warm,
        contention: c,
        slowest_tests,
        slowest_gates,
        per_task,
        pools: pools.into_values().collect(),
        skipped,
        unattributed: u32::try_from(attributed.unattributed.len()).unwrap_or(u32::MAX),
        unattributed_ms,
        proc_ms: top.iter().map(|n| dur(&n.record)).sum(),
        harnesses_without_feed: Vec::new(),
    })
}

/// `ms` as a short duration: `850ms`, `12.3s`, `4m05s`, `2h03m`.
#[must_use]
pub fn human_ms(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{}.{}s", ms / 1000, (ms % 1000) / 100)
    } else if ms < 3_600_000 {
        format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1000)
    } else {
        format!("{}h{:02}m", ms / 3_600_000, (ms % 3_600_000) / 60_000)
    }
}

/// `part` as a whole percentage of `whole`.
fn share(part: i64, whole: i64) -> String {
    if whole <= 0 {
        return "-".to_owned();
    }
    format!("{}%", (part * 100 + whole / 2) / whole)
}

fn kb_gb(kb: u64) -> String {
    format!("{}.{}", kb / 1_048_576, (kb % 1_048_576) * 10 / 1_048_576)
}

fn durations_table(out: &mut String, rows: &[Durations]) {
    if rows.is_empty() {
        out.push_str("  (none)\n");
        return;
    }
    for d in rows {
        let _ = writeln!(
            out,
            "  {:<44} {:>5}  p50 {:>8}  p90 {:>8}  max {:>8}{}",
            d.name,
            d.count,
            human_ms(d.p50_ms),
            human_ms(d.p90_ms),
            human_ms(d.max_ms),
            if d.failed > 0 {
                format!("  ({} failed)", d.failed)
            } else {
                String::new()
            }
        );
    }
}

/// The report as text: six tables and a footer.
#[must_use]
pub fn render(r: &Report) -> String {
    let mut out = String::new();
    out.push_str("1. Where each agent type's wall time went\n");
    if r.by_agent_type.is_empty() {
        out.push_str("  (no agent activity in the spool)\n");
    }
    for t in &r.by_agent_type {
        let b = &t.time;
        let _ = write!(
            out,
            "  {:<24} {:>3} agent(s)  wall {:>8}:",
            t.agent_type,
            t.agents,
            human_ms(b.wall_ms)
        );
        for (name, ms) in b.parts() {
            let _ = write!(out, "  {name} {}", share(ms, b.wall_ms));
        }
        out.push('\n');
    }
    out.push_str("\n2. Cold against warm builds (script, command, bucket)\n");
    durations_table(&mut out, &r.cold_warm);
    let c = &r.contention;
    out.push_str("\n3. Filesystem against CPU contention\n");
    let _ = writeln!(
        out,
        "  over {} of build time: cpu pressure {}, io pressure {}; waiting for a pool's lock {}, for cargo's lock {}",
        human_ms(c.proc_ms),
        share(i64::try_from(c.psi_cpu_some_ms).unwrap_or(i64::MAX), c.proc_ms),
        share(i64::try_from(c.psi_io_some_ms).unwrap_or(i64::MAX), c.proc_ms),
        human_ms(i64::try_from(c.pool_lock_wait_ms).unwrap_or(i64::MAX)),
        human_ms(i64::try_from(c.cargo_lock_wait_ms).unwrap_or(i64::MAX)),
    );
    out.push_str("  by filesystem:\n");
    durations_table(&mut out, &c.by_fs);
    out.push_str("  by builds already in the same pool:\n");
    durations_table(&mut out, &c.by_same_pool);
    out.push_str("\n4. Slowest test binaries\n");
    durations_table(&mut out, &r.slowest_tests);
    out.push_str("   Slowest gate steps\n");
    durations_table(&mut out, &r.slowest_gates);
    out.push_str("\n5. Builds per task\n");
    if r.per_task.is_empty() {
        out.push_str("  (none)\n");
    }
    for t in &r.per_task {
        let _ = writeln!(
            out,
            "  {:<52} workspace {:>3}  cold {:>3}  units rebuilt {:>6}  pool cleans {}",
            t.task, t.workspace, t.cold, t.rebuilt_units, t.pool_cleans
        );
    }
    out.push_str("\n6. Build pools\n");
    if r.pools.is_empty() {
        out.push_str("  (none)\n");
    }
    for p in &r.pools {
        let _ = writeln!(
            out,
            "  {:<16} {} reading(s): {} GB -> {} GB (max {} GB); {} clean(s) freed {} GB; least free: host {} GB, VM {} GB",
            p.pool,
            p.samples,
            kb_gb(p.first_kb),
            kb_gb(p.last_kb),
            kb_gb(p.max_kb),
            p.cleans,
            p.freed_gb,
            p.min_host_free_gb.map_or("?".to_owned(), |v| v.to_string()),
            p.min_vm_free_gb.map_or("?".to_owned(), |v| v.to_string()),
        );
    }
    let _ = writeln!(
        out,
        "\n{} unreadable spool line(s); {} unattributed build(s), {} of {} build time ({})",
        r.skipped,
        r.unattributed,
        human_ms(r.unattributed_ms),
        human_ms(r.proc_ms),
        share(r.unattributed_ms, r.proc_ms),
    );
    for h in &r.harnesses_without_feed {
        let _ = writeln!(out, "no agent activity feed for harness {h}");
    }
    out
}
