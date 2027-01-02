use jkb_types::trace::{
    ActivityFeed, AgentRun, Body, CommandKind, Common, Concurrent, FeedBatch, FeedCursor,
    HookEvent, HookKind, PoolSample, Proc, Psi, Record, Step, ToolCall, Turn,
};
use jkb_types::ItemId;
use proptest::prelude::*;
use rusqlite::{params, Connection};

use super::fold::{self, partition, Category, RunFilter, RunFilterShape};
use super::{report, spool};
use crate::task::{create, NewTask};
use crate::Db;

const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;
const S1: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const ISO: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')";

// ---------------------------------------------------------------------------------------------
// The test double: a harness feed emitting scripted records, which keeps the seam honest.
// ---------------------------------------------------------------------------------------------

struct FakeFeed {
    script: Vec<Record>,
}

impl ActivityFeed for FakeFeed {
    fn harness(&self) -> &'static str {
        "fake"
    }

    fn hook_event(&self, payload: &str) -> Option<HookEvent> {
        Some(HookEvent {
            kind: HookKind::TurnEnded,
            session: payload.to_owned(),
            agent_id: None,
            agent_type: None,
            main_log: None,
            agent_log: None,
        })
    }

    fn fold(&self, event: &HookEvent, cursor: &mut FeedCursor) -> FeedBatch {
        let from = cursor.offsets.get("main").copied().unwrap_or(0);
        let records: Vec<Record> = self
            .script
            .iter()
            .skip(usize::try_from(from).unwrap())
            .filter(|r| r.common.session.as_deref() == Some(event.session.as_str()))
            .cloned()
            .collect();
        cursor
            .offsets
            .insert("main".into(), self.script.len() as u64);
        FeedBatch {
            records,
            skipped: 0,
        }
    }

    fn command_kind(&self, command: &str) -> CommandKind {
        command
            .strip_prefix("./scripts/")
            .and_then(|c| c.strip_suffix(".sh"))
            .map_or_else(CommandKind::other, |n| CommandKind(format!("script:{n}")))
    }
}

fn common(
    kind: &str,
    n: &str,
    session: Option<&str>,
    agent: Option<&str>,
    s: i64,
    e: i64,
) -> Common {
    Common {
        id: spool::id_for(&[kind, n]),
        session: session.map(str::to_owned),
        agent_id: agent.map(str::to_owned),
        start_ms: s,
        end_ms: Some(e),
        harness: Some("fake".into()),
        ..Common::default()
    }
}

fn tool(feed: &FakeFeed, n: &str, agent: Option<&str>, cmd: &str, s: i64, e: i64) -> Record {
    Record {
        common: common("tool", n, Some(S1), agent, s, e),
        body: Body::Tool(ToolCall {
            tool_use_id: n.into(),
            tool: "Bash".into(),
            error: false,
            command_kind: Some(feed.command_kind(cmd).0),
            child_agent: None,
        }),
    }
}

fn turn(n: &str, agent: Option<&str>, s: i64, e: i64, out: u64) -> Record {
    Record {
        common: common("turn", n, Some(S1), agent, s, e),
        body: Body::Turn(Turn {
            request_id: n.into(),
            model: Some("m".into()),
            input: 10,
            cache_read: 100,
            cache_write: 5,
            out,
        }),
    }
}

fn proc_rec(n: &str, script: &str, s: i64, e: i64) -> Record {
    Record {
        common: common("proc", n, Some(S1), None, s, e),
        body: Body::Proc(Box::new(Proc {
            script: script.into(),
            cmd: "test".into(),
            packages: vec!["jkb-core".into()],
            workspace: false,
            target_pool: Some("target-pool-1".into()),
            target_fs: Some("overlayfs".into()),
            cwd_fs: Some("fuseblk".into()),
            branch: Some("b".into()),
            exit: 0,
            cpu_ms: 1000,
            psi: Some(Psi {
                cpu_some_ms: 100,
                io_some_ms: 10,
                io_full_ms: 1,
            }),
            loadavg1: Some(2.5),
            concurrent: Concurrent {
                all: 1,
                same_pool: 0,
            },
            rebuilt_units: 3,
            total_units: 100,
            lock_wait_ms: Some(20),
            pool_kb: Some(2 * 1_048_576),
            pool_budget_gb: Some(40),
            pool_lock_wait_ms: Some(5),
            pool_cleaned: Some(false),
            pool_freed_gb: None,
            host_free_gb: Some(500),
            vm_free_gb: Some(800),
        })),
    }
}

fn fed(feed: &FakeFeed) -> Vec<Record> {
    let ev = feed.hook_event(S1).unwrap();
    feed.fold(&ev, &mut FeedCursor::default()).records
}

// ---------------------------------------------------------------------------------------------
// Attribution
// ---------------------------------------------------------------------------------------------

#[test]
fn a_build_inside_one_matching_tool_call_is_attributed_to_it() {
    let mut feed = FakeFeed { script: Vec::new() };
    feed.script = vec![
        tool(
            &feed,
            "t1",
            Some("a1"),
            "./scripts/test.sh",
            T0,
            T0 + 10 * MIN,
        ),
        tool(
            &feed,
            "t2",
            Some("a1"),
            "./scripts/build.sh",
            T0,
            T0 + 10 * MIN,
        ),
    ];
    let mut records = fed(&feed);
    records.push(proc_rec("p1", "test.sh", T0 + MIN, T0 + 2 * MIN));
    let a = fold::attribute(&records);
    assert!(a.unattributed.is_empty());
    let tid = &records[0].common.id;
    assert_eq!(a.by_tool[tid].len(), 1);
}

#[test]
fn a_build_two_overlapping_same_script_calls_could_have_run_is_unattributed() {
    let mut feed = FakeFeed { script: Vec::new() };
    feed.script = vec![
        tool(
            &feed,
            "t1",
            Some("a1"),
            "./scripts/test.sh",
            T0,
            T0 + 10 * MIN,
        ),
        tool(
            &feed,
            "t2",
            Some("a2"),
            "./scripts/test.sh",
            T0,
            T0 + 10 * MIN,
        ),
    ];
    let mut records = fed(&feed);
    records.push(proc_rec("p1", "test.sh", T0 + MIN, T0 + 2 * MIN));
    let a = fold::attribute(&records);
    assert!(a.by_tool.is_empty());
    assert_eq!(a.unattributed.len(), 1, "listed, never dropped");
}

#[test]
fn a_build_no_tool_call_contains_is_unattributed() {
    let mut feed = FakeFeed { script: Vec::new() };
    feed.script = vec![tool(&feed, "t1", None, "./scripts/test.sh", T0, T0 + MIN)];
    let mut records = fed(&feed);
    records.push(proc_rec("p1", "test.sh", T0 + 2 * MIN, T0 + 3 * MIN));
    let a = fold::attribute(&records);
    assert!(a.by_tool.is_empty());
    assert_eq!(a.unattributed.len(), 1);
}

#[test]
fn a_build_under_a_run_request_hangs_under_it_and_nested_builds_under_their_parent() {
    let mut p = proc_rec("p1", "check.sh", T0, T0 + 5 * MIN);
    p.common.exec_request = Some(7);
    let mut child = proc_rec("p2", "test.sh", T0 + MIN, T0 + 2 * MIN);
    child.common.parent = Some(p.common.id.clone());
    let step = Record {
        common: Common {
            parent: Some(child.common.id.clone()),
            ..common("step", "s1", Some(S1), None, T0 + MIN, T0 + MIN + 500)
        },
        body: Body::Step(Step {
            name: "test-binary:jkb_core".into(),
            exit: None,
            passed: Some(3),
            failed: Some(0),
        }),
    };
    let a = fold::attribute(&[p, child, step]);
    let under = &a.by_exec[&7];
    assert_eq!(under.len(), 1);
    assert_eq!(under[0].children.len(), 1);
    assert_eq!(under[0].children[0].steps.len(), 1);
    assert!(a.unattributed.is_empty());
}

// ---------------------------------------------------------------------------------------------
// The partition
// ---------------------------------------------------------------------------------------------

fn category() -> impl Strategy<Value = Category> {
    prop_oneof![
        Just(Category::BuildTest),
        Just(Category::Model),
        Just(Category::ToolOther),
        Just(Category::OperatorRunWait),
        Just(Category::AwaitingUser),
    ]
}

proptest! {
    #[test]
    fn the_partition_is_disjoint_and_sums_exactly_to_the_wall_time(
        start in -1000i64..1000,
        len in 0i64..5000,
        spans in prop::collection::vec((category(), -2000i64..7000, 0i64..3000), 0..30),
    ) {
        let spans: Vec<(Category, i64, i64)> =
            spans.into_iter().map(|(c, s, l)| (c, s, s + l)).collect();
        let b = partition(start, start + len, &spans);
        let parts: i64 = b.parts().iter().map(|(_, ms)| *ms).sum();
        prop_assert_eq!(parts, len);
        prop_assert_eq!(b.wall_ms, len);
        for (_, ms) in b.parts() {
            prop_assert!(ms >= 0);
        }
        // Disjoint: each category's time is at most its own union clipped to the wall.
        let mut covered = vec![false; usize::try_from(len).unwrap()];
        for &(_, s, e) in &spans {
            for t in s.max(start)..e.min(start + len) {
                covered[usize::try_from(t - start).unwrap()] = true;
            }
        }
        let busy = covered.iter().filter(|c| **c).count();
        prop_assert_eq!(i64::try_from(busy).unwrap(), len - b.idle_ms);
    }
}

#[test]
fn an_earlier_category_takes_an_overlap() {
    let b = partition(
        0,
        100,
        &[
            (Category::ToolOther, 0, 100),
            (Category::BuildTest, 20, 40),
            (Category::Model, 30, 60),
        ],
    );
    assert_eq!(b.build_test_ms, 20);
    assert_eq!(b.model_ms, 20);
    assert_eq!(b.tool_other_ms, 60);
    assert_eq!(b.idle_ms, 0);
}

// ---------------------------------------------------------------------------------------------
// The spool
// ---------------------------------------------------------------------------------------------

#[test]
fn a_record_round_trips_through_its_spool_line() {
    let r = proc_rec("p", "test.sh", T0, T0 + 1);
    let line = spool::encode(&r).unwrap();
    assert!(line.contains("\"v\":1"));
    assert_eq!(spool::decode_line(&line), Some(r));
}

#[test]
fn load_skips_and_counts_unknown_fields_long_lines_and_oversized_files() {
    let dir = tempfile::tempdir().unwrap();
    let day = dir.path().join(spool::day_name(T0));
    std::fs::create_dir_all(&day).unwrap();
    let good = spool::encode(&turn("r1", None, T0, T0 + 10, 3)).unwrap();
    let extra = good.replace("\"v\":1", "\"v\":1,\"prompt\":\"secret\"");
    let inner_extra = spool::encode(&proc_rec("p", "test.sh", T0, T0 + 1))
        .unwrap()
        .replace("\"cmd\":", "\"argv\":\"x\",\"cmd\":");
    let long = format!(
        "{},\"x\":\"{}\"}}",
        &good[..good.len() - 1],
        "a".repeat(spool::MAX_LINE_BYTES)
    );
    std::fs::write(
        day.join("a.1.1.ndjson"),
        format!("{good}\n{extra}\n{inner_extra}\n{long}\nnot json\n"),
    )
    .unwrap();
    let big = day.join("b.1.1.ndjson");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(spool::MAX_FILE_BYTES + 1).unwrap();
    let loaded = spool::load(dir.path(), T0 - MIN, T0 + MIN);
    assert_eq!(loaded.records.len(), 1);
    assert_eq!(loaded.skipped, 5, "four bad lines and one oversized file");
}

#[test]
fn a_replayed_fold_is_de_duplicated_and_a_split_turn_spans_both_halves() {
    let mut first = turn("r1", None, T0 + 5, T0 + 10, 3);
    first.common.start_ms = T0;
    let second = turn("r1", None, T0 + 8, T0 + 20, 9);
    let out = spool::dedup(vec![first.clone(), first, second]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].common.start_ms, T0);
    assert_eq!(out[0].common.end_ms, Some(T0 + 20));
    let Body::Turn(t) = &out[0].body else {
        panic!()
    };
    assert_eq!(t.out, 9);
}

#[test]
fn prune_removes_only_old_day_directories() {
    let dir = tempfile::tempdir().unwrap();
    for d in [T0 - 40 * 86_400_000, T0 - 2 * 86_400_000, T0] {
        std::fs::create_dir_all(dir.path().join(spool::day_name(d))).unwrap();
    }
    std::fs::create_dir_all(dir.path().join("state")).unwrap();
    let root = spool::Root::new(dir.path(), std::path::Path::new("")).unwrap();
    assert_eq!(spool::prune(&root, T0, 30), 1);
    assert!(dir.path().join("state").exists());
    assert!(dir
        .path()
        .join(spool::day_name(T0 - 2 * 86_400_000))
        .exists());
}

#[cfg(unix)]
#[test]
fn a_root_refuses_every_write_through_a_link_below_it() {
    use std::os::unix::fs::symlink;
    use std::path::Path;
    let home = tempfile::tempdir().unwrap();
    let victim = home.path().join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("settings.json"), "keep").unwrap();
    std::fs::create_dir_all(home.path().join(".jkb/logs/trace/state")).unwrap();
    let root = spool::Root::under_home(home.path()).unwrap();

    // At the file: a replace and an append each refuse it.
    symlink(
        victim.join("settings.json"),
        home.path().join(".jkb/logs/trace/state/s.main.off"),
    )
    .unwrap();
    assert!(root.replace(Path::new("state/s.main.off"), b"284").is_err());
    assert!(root.append(Path::new("state/s.main.off"), b"284").is_err());
    // At a directory on the way.
    symlink(&victim, home.path().join(".jkb/logs/trace/2026-01-01")).unwrap();
    assert!(root
        .append(Path::new("2026-01-01/settings.json"), b"x")
        .is_err());
    assert!(root
        .remove_tree(Path::new("2026-01-01/settings.json"))
        .is_err());
    // At the root itself.
    std::fs::remove_dir_all(home.path().join(".jkb/logs/trace")).unwrap();
    symlink(&victim, home.path().join(".jkb/logs/trace")).unwrap();
    assert!(root.replace(Path::new("settings.json"), b"x").is_err());
    assert!(root.read(Path::new("settings.json")).is_err());
    // A path that leaves the root.
    assert!(root
        .append(Path::new("../victim/settings.json"), b"x") // fast-tier-inputs: a traversal
        .is_err());

    assert_eq!(
        std::fs::read(victim.join("settings.json")).unwrap(),
        b"keep"
    );
    assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 1);
}

#[test]
fn iso_times_parse_to_unix_ms() {
    assert_eq!(spool::iso_ms("1970-01-01T00:00:01.5Z"), Some(1500));
    assert_eq!(
        spool::iso_ms("2026-12-10T10:00:05.000Z"),
        Some(1_796_896_805_000)
    );
    assert_eq!(spool::iso_ms("2026-12-10 10:00:05Z"), None);
    assert_eq!(spool::day_name(1_796_896_805_000), "2026-12-10");
}

// ---------------------------------------------------------------------------------------------
// A task's trace, over a database and a fixture spool
// ---------------------------------------------------------------------------------------------

fn exec_request(
    c: &Connection,
    task: ItemId,
    created: i64,
    started: Option<i64>,
    agent_type: &str,
) {
    c.execute(
        "INSERT INTO exec_requests (created_at, expires_at, session, agent_type, role, task_id,
                                    target, dir, dir_side, argv, reason, timeout_ms, state, runner,
                                    started_at, ended_at, exit_status, outcome)
         VALUES (?1, ?1 + 100000000, ?2, ?5, 'implementer', ?3, 'host', '/r', 'host', '[\"x\"]', 'r',
                 1000, CASE WHEN ?4 IS NULL THEN 'pending' ELSE 'finished' END,
                 CASE WHEN ?4 IS NULL THEN NULL ELSE 'operator' END, ?4,
                 CASE WHEN ?4 IS NULL THEN NULL ELSE ?4 + 60000 END,
                 CASE WHEN ?4 IS NULL THEN NULL ELSE 0 END,
                 CASE WHEN ?4 IS NULL THEN NULL ELSE 'exited' END)",
        params![created, S1, task.get(), started, agent_type],
    )
    .unwrap();
}

fn fixture_db() -> (Db, ItemId) {
    let db = Db::open_in_memory().unwrap();
    let id = db
        .write_txn("test", |c, m| {
            create(
                c,
                m,
                &NewTask::new("task:t", "a task", crate::task::Under::inbox_of("t")),
            )
        })
        .unwrap();
    db.write_txn("test", move |c, _| {
        c.execute(
            &format!(
                "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase, role, actor)
                 VALUES ('t', ?2, {ISO}, 'fire', 'design', 'build', 'implementer', 'jkb-implementer@a1')"
            ),
            params![T0, id.get()],
        )?;
        c.execute(
            &format!(
                "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase, role, actor)
                 VALUES ('t', ?2, {ISO}, 'fire', 'build', 'review', 'implementer', 'jkb-implementer@a1')"
            ),
            params![T0 + 30 * MIN, id.get()],
        )?;
        c.execute(
            "INSERT INTO agent_bindings (session, agent_id, item_id, bound_at) VALUES (?1, 'a1', ?2, 'x')",
            params![S1, id.get()],
        )?;
        c.execute(
            &format!("INSERT INTO review_rounds (ns, actor, recorded_at) VALUES ('ns', 'jkb-reviewer@r1', {ISO})"),
            params![T0 + 40 * MIN],
        )?;
        c.execute(
            &format!(
                "INSERT INTO reviews (item_id, kind, ns, sha, actor, at) VALUES (?2, 'recorded', 'ns', 'abc', 'jkb-reviewer@r1', {ISO})"
            ),
            params![T0 + 40 * MIN, id.get()],
        )?;
        c.execute(
            "INSERT INTO agent_bindings (session, agent_id, item_id, bound_at) VALUES (?1, 'r1', ?2, 'x')",
            params![S1, id.get()],
        )?;
        c.execute(
            "INSERT INTO claude_subagent_activity (session, agent_id, agent_type, started_at, last_active)
             VALUES (?1, 'a1', 'jkb-implementer', ?2, ?2)",
            params![S1, T0],
        )?;
        exec_request(c, id, T0 + 10 * MIN, Some(T0 + 14 * MIN), "jkb-implementer");
        exec_request(c, id, T0 + 20 * MIN, None, "jkb-implementer");
        Ok(())
    })
    .unwrap();
    (db, id)
}

fn fixture_spool() -> Vec<Record> {
    let feed = FakeFeed { script: Vec::new() };
    let mut r = vec![
        turn("q1", Some("a1"), T0, T0 + MIN, 100),
        tool(
            &feed,
            "t1",
            Some("a1"),
            "./scripts/test.sh",
            T0 + MIN,
            T0 + 6 * MIN,
        ),
        turn("q2", Some("a1"), T0 + 6 * MIN, T0 + 7 * MIN, 50),
        proc_rec("p1", "test.sh", T0 + 2 * MIN, T0 + 5 * MIN),
        Record {
            common: common("agent", "a1", Some(S1), Some("a1"), T0, T0 + 30 * MIN),
            body: Body::Agent(AgentRun {
                agent_type: Some("jkb-implementer".into()),
            }),
        },
        turn("q3", Some("r1"), T0 + 35 * MIN, T0 + 36 * MIN, 20),
        // Another task's agent, which the trace must not hold.
        turn("q4", Some("zz"), T0, T0 + MIN, 7),
    ];
    let mut run = proc_rec("p2", "check.sh", T0 + 15 * MIN, T0 + 18 * MIN);
    run.common.exec_request = Some(1);
    r.push(run);
    spool::dedup(r)
}

#[test]
fn a_tasks_trace_holds_its_phases_agents_builds_and_run_requests() {
    let (db, _) = fixture_db();
    let records = fixture_spool();
    let now = T0 + 60 * MIN;
    let t = db
        .read(move |c| fold::task_trace(c, &records, 0, "task:t", now))
        .unwrap();
    let phases: Vec<&str> = t.phases.iter().map(|p| p.phase.as_str()).collect();
    assert_eq!(phases, ["build", "review"]);
    assert_eq!(t.phases[0].end_ms, Some(T0 + 30 * MIN));
    let agents: Vec<Option<&str>> = t.agents.iter().map(|a| a.agent_id.as_deref()).collect();
    assert_eq!(agents, [Some("a1"), Some("r1")]);
    let a1 = &t.agents[0];
    assert_eq!(a1.agent_type.as_deref(), Some("jkb-implementer"));
    assert!(a1.ended);
    assert_eq!(a1.tokens.out, 150);
    assert_eq!(a1.tools.len(), 1);
    assert_eq!(a1.tools[0].procs.len(), 1, "the build under its tool call");
    assert_eq!(a1.breakdown.wall_ms, 30 * MIN);
    assert_eq!(a1.breakdown.build_test_ms, 3 * MIN);
    assert_eq!(a1.breakdown.model_ms, 2 * MIN);
    assert_eq!(a1.breakdown.tool_other_ms, 2 * MIN);
    // Run request 1 waited 4 minutes; 2 is still pending at `now`.
    assert_eq!(a1.breakdown.operator_run_wait_ms, 4 * MIN + 10 * MIN);
    assert_eq!(t.run_requests.len(), 2);
    let (first, procs) = &t.run_requests[0];
    assert_eq!(
        first.wait_ms(now),
        first.started_ms.unwrap() - first.created_ms
    );
    assert_eq!(first.wait_ms(now), 4 * MIN);
    assert_eq!(procs.len(), 1, "the build it ran");
    assert_eq!(t.run_requests[1].0.wait_ms(now), 40 * MIN);
    let text = super::render(&t, now);
    assert!(
        text.contains("phases: build 30m00s review 30m00s"),
        "{text}"
    );
    assert!(text.contains("run request #1"), "{text}");
}

// ---------------------------------------------------------------------------------------------
// The report
// ---------------------------------------------------------------------------------------------

#[test]
fn the_report_renders_its_six_tables_golden() {
    let (db, _) = fixture_db();
    let mut records = fixture_spool();
    records.push(Record {
        common: common("pool", "s1", None, None, T0 + 50 * MIN, T0 + 50 * MIN),
        body: Body::Pool(PoolSample {
            pool: "target-pool-1".into(),
            kb: 3 * 1_048_576,
            budget_gb: 40,
            host_free_gb: Some(450),
            vm_free_gb: Some(790),
        }),
    });
    records.push(Record {
        common: Common {
            parent: Some(spool::id_for(&["proc", "p2"])),
            ..common("step", "g1", None, None, T0 + 15 * MIN, T0 + 16 * MIN)
        },
        body: Body::Step(Step {
            name: "gate:clippy".into(),
            exit: Some(0),
            passed: None,
            failed: None,
        }),
    });
    records.push(Record {
        common: Common {
            parent: Some(spool::id_for(&["proc", "p1"])),
            ..common("step", "b1", None, None, T0 + 3 * MIN, T0 + 4 * MIN)
        },
        body: Body::Step(Step {
            name: "test-binary:cli".into(),
            exit: None,
            passed: Some(40),
            failed: Some(1),
        }),
    });
    // A build no tool call ran: unattributed, and counted.
    records.push(proc_rec("p3", "build.sh", T0 + 50 * MIN, T0 + 52 * MIN));
    let now = T0 + 60 * MIN;
    let r = db
        .read(move |c| report::report(c, &records, 2, T0 - MIN, now))
        .unwrap();
    let text = report::render(&r);
    let golden = "\
1. Where each agent type's wall time went
  jkb-implementer            1 agent(s)  wall   30m00s:  build_test 10%  model 7%  tool_other 7%  operator_run_wait 47%  awaiting_user 0%  idle 30%
  unknown                    2 agent(s)  wall    2m00s:  build_test 0%  model 100%  tool_other 0%  operator_run_wait 0%  awaiting_user 0%  idle 0%

2. Cold against warm builds (script, command, bucket)
  build.sh test warm                               1  p50    2m00s  p90    2m00s  max    2m00s
  check.sh test warm                               1  p50    3m00s  p90    3m00s  max    3m00s
  test.sh test warm                                1  p50    3m00s  p90    3m00s  max    3m00s

3. Filesystem against CPU contention
  over 8m00s of build time: cpu pressure 0%, io pressure 0%; waiting for a pool's lock 15ms, for cargo's lock 60ms
  by filesystem:
  cwd fuseblk / target overlayfs                   3  p50    3m00s  p90    3m00s  max    3m00s
  by builds already in the same pool:
  0 already in the pool                            3  p50    3m00s  p90    3m00s  max    3m00s

4. Slowest test binaries
  test-binary:cli                                  1  p50    1m00s  p90    1m00s  max    1m00s  (1 failed)
   Slowest gate steps
  gate:clippy                                      1  p50    1m00s  p90    1m00s  max    1m00s

5. Builds per task
  task:t                                               workspace   0  cold   0  units rebuilt      3  pool cleans 0

6. Build pools
  target-pool-1    4 reading(s): 2.0 GB -> 2.0 GB (max 3.0 GB); 0 clean(s) freed 0 GB; least free: host 450 GB, VM 790 GB

2 unreadable spool line(s); 1 unattributed build(s), 2m00s of 8m00s build time (25%)
";
    assert_eq!(text, golden, "\n{text}");
}

// ---------------------------------------------------------------------------------------------
// The status
// ---------------------------------------------------------------------------------------------

#[test]
fn the_status_lists_running_agents_with_tokens_and_pending_runs() {
    let (db, _) = fixture_db();
    db.write_txn("test", |c, _| {
        c.execute(
            "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source, seen_at)
             VALUES (?1, '7', 'h', '/w', ?2, 'startup', ?2)",
            params![S1, T0 - MIN],
        )?;
        Ok(())
    })
    .unwrap();
    let records = fixture_spool();
    let live = vec![crate::timeline::LiveAgent {
        session: S1.into(),
        agent_id: Some("a1".into()),
        agent_type: None,
        minted_by: 1,
    }];
    let now = T0 + 60 * MIN;
    let s = db
        .read(move |c| super::status::agents_now(c, &records, 0, &live, now))
        .unwrap();
    let ids: Vec<Option<&str>> = s.agents.iter().map(|a| a.agent_id.as_deref()).collect();
    assert_eq!(ids, [None, Some("a1")]);
    let a1 = &s.agents[1];
    assert_eq!(a1.task.as_deref(), Some("task:t"));
    assert_eq!(a1.tokens.out, 150);
    assert!(a1.in_call);
    assert_eq!(a1.last_active_ms, now);
    assert_eq!(s.pending.len(), 1);
    assert_eq!(s.pending[0].wait_ms(now), 40 * MIN);
}

// ---------------------------------------------------------------------------------------------
// The harness seam
// ---------------------------------------------------------------------------------------------

#[test]
fn the_read_side_names_no_harness() {
    let dir = crate::manifest_dir().join("src/trace");
    // Claude Code's own vocabulary: its environment, its log's fields and files, its name. jkb's
    // own session registry (`claude_session`) is jkb's, not the harness's format.
    let banned = [
        "CLAUDE_",
        "Claude Code",
        "claude-code",
        "transcript",
        "toolUseResult",
        "requestId",
        "tool_use\"",
        "tool_result",
        ".jsonl",
        "SubagentStop",
        "SessionEnd",
    ];
    let mut found = Vec::new();
    for e in std::fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        if path.file_name().is_some_and(|n| n == "tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for b in banned {
            if text.contains(b) {
                found.push(format!("{}: {b}", path.display()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "harness-specific strings in the read side: {found:?}"
    );
}

#[test]
fn run_requests_filter_by_task_and_pending() {
    let (db, id) = fixture_db();
    let (by_task, pending) = db
        .read(move |c| {
            Ok((
                fold::run_requests(c, RunFilter::Task(id.get()))?,
                fold::run_requests(c, RunFilter::Pending)?,
            ))
        })
        .unwrap();
    assert_eq!(by_task.len(), 2);
    assert_eq!(pending.len(), 1);
}

/// `sql`'s plan, its first line (the scan of the pairs, whose index number is the JSON extension's
/// own) checked and dropped.
fn plan_of(db: &Db, sql: &'static str) -> Vec<String> {
    let mut plan = db
        .read(move |c| {
            let rows: Vec<String> = c
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
                .query_map(["[]"], |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .unwrap();
    assert!(
        plan.first()
            .is_some_and(|l| l.starts_with("SCAN k VIRTUAL TABLE")),
        "the pairs are not the outer loop: {plan:#?}"
    );
    plan.remove(0);
    plan
}

/// The agent-type and bound-task reads answer only for the agents asked about, by a primary-key
/// search per agent, never reading the registry's every row: a subagent the records do not name is
/// absent, however much the registry holds.
#[test]
fn the_type_and_binding_reads_search_only_the_agents_asked_about() {
    let (db, id) = fixture_db();
    db.write_txn("test", move |c, _| {
        let activity = "claude_subagent_activity"; // harness-leak: the session registry's table the fixture seeds
        c.execute(
            &format!(
                "INSERT INTO {activity} (session, agent_id, agent_type, started_at, last_active)
                 VALUES (?1, 'gone', 'jkb-reviewer', ?2, ?2), (?1, 'r1', NULL, ?2, ?2)"
            ),
            params![S1, T0],
        )?;
        c.execute(
            "INSERT INTO agent_bindings (session, agent_id, item_id, bound_at) VALUES (?1, 'gone', ?2, 'x')",
            params![S1, id.get()],
        )?;
        Ok(())
    })
    .unwrap();
    let records = fixture_spool();
    let types = db
        .read(move |c| fold::known_agent_types(c, &records))
        .unwrap();
    assert_eq!(
        types,
        [(
            (S1.to_owned(), Some("a1".to_owned())),
            "jkb-implementer".to_owned()
        )]
        .into()
    );
    let tasks = db
        .read(|c| fold::bound_tasks(c, [(S1, "a1"), (S1, "r1"), (S1, "zz")]))
        .unwrap();
    assert_eq!(
        tasks,
        [
            ((S1.to_owned(), "a1".to_owned()), "task:t".to_owned()),
            ((S1.to_owned(), "r1".to_owned()), "task:t".to_owned()),
        ]
        .into()
    );
    assert!(db
        .read(|c| fold::bound_tasks(c, std::iter::empty()))
        .unwrap()
        .is_empty());
    assert_eq!(
        plan_of(&db, fold::AGENT_TYPES_SQL),
        ["SEARCH a USING PRIMARY KEY (session=? AND agent_id=?)"]
    );
    assert_eq!(
        plan_of(&db, fold::BOUND_TASKS_SQL),
        [
            "SEARCH b USING INDEX sqlite_autoindex_agent_bindings_1 (session=? AND agent_id=?)",
            "SEARCH i USING INTEGER PRIMARY KEY (rowid=?)"
        ]
    );
}

// ---------------------------------------------------------------------------------------------
// The run-request reads' plans
// ---------------------------------------------------------------------------------------------

/// **The run-request reads' plan pins**: a task's, a session's and a window's each search an index
/// (the window `idx_exec_requests_created`, exec migration V4, in the read's order, with no sort),
/// and the pending ones walk only `exec_requests_pending`, the partial index of the pending rows
/// that the suite list allows. Without the V4 index the window scans the ledger, so its pin can fail.
#[test]
fn the_run_request_reads_search_their_indexes_and_the_window_scans_without_its_own() {
    let db = Db::open_in_memory().unwrap();
    let (with, without) = db
        .read(|c| {
            let plan = |f: RunFilter<'_>| {
                crate::tracer::plan_lines(c, &fold::run_requests_sql(f)).unwrap()
            };
            let with: Vec<(RunFilterShape, Vec<String>)> = RunFilter::every()
                .into_iter()
                .map(|f| (f.shape(), plan(f)))
                .collect();
            c.execute_batch("DROP INDEX idx_exec_requests_created;")?;
            Ok((with, plan(RunFilterShape::Since.sample())))
        })
        .unwrap();
    let ledger =
        |l: &String| l == "SCAN e" || (l.starts_with("SCAN e ") && !l.contains("COVERING"));
    for (shape, plan) in &with {
        // No `_` arm: a new shape must name its own expected plan here.
        let (op, index, may_scan_ledger) = match shape {
            RunFilterShape::Task => (
                "SEARCH e USING ",
                "INDEX idx_exec_requests_task (task_id=?)",
                false,
            ),
            RunFilterShape::Session => (
                "SEARCH e USING ",
                "INDEX exec_requests_session (session=?)",
                false,
            ),
            RunFilterShape::Since => (
                "SEARCH e USING ",
                "INDEX idx_exec_requests_created (created_at>?)",
                false,
            ),
            RunFilterShape::Pending => ("SCAN e USING ", "INDEX exec_requests_pending", true),
        };
        assert!(
            plan.iter().any(|l| l.starts_with(op) && l.ends_with(index)),
            "{shape:?}: {plan:#?}"
        );
        if !may_scan_ledger {
            assert!(
                !plan.iter().any(ledger),
                "{shape:?} scans the ledger: {plan:#?}"
            );
        }
    }
    let window = &with
        .iter()
        .find(|(s, _)| *s == RunFilterShape::Since)
        .expect("every() holds the window")
        .1;
    assert!(
        !window.iter().any(|l| l.contains("TEMP B-TREE")),
        "the window sorts: {window:#?}"
    );
    assert!(
        without.iter().any(ledger),
        "the window does not scan without its index, so its pin proves nothing: {without:#?}"
    );
}

/// **The run-request reads answer as they did before exec V4**: on mixed run requests, created out
/// of id order and with ties, in several states, sessions and tasks, every filter reads the same
/// requests in the same order as its text before V4 (plain `e.created_at` throughout) read without
/// `idx_exec_requests_created`.
#[test]
fn the_run_request_reads_answer_as_before_exec_v4_on_mixed_rows() {
    fn filters() -> Vec<RunFilter<'static>> {
        let mut out = vec![RunFilter::Pending];
        out.extend((1..=3).map(RunFilter::Task));
        out.extend(["s0", "s1", "s2"].map(RunFilter::Session));
        out.extend([T0 - 1, T0, T0 + 5 * MIN, T0 + 12 * MIN, T0 + 13 * MIN].map(RunFilter::Since));
        out
    }
    let db = Db::open_in_memory().unwrap();
    db.read(|c| {
        let states = ["pending", "running", "finished", "declined", "expired"];
        for n in 1..=40_i64 {
            // Out of id order, with ties: the read's tiebreak is the id.
            let created = T0 + (n * 7) % 13 * MIN;
            let state = states[usize::try_from(n % 5).unwrap()];
            let started = matches!(state, "running" | "finished").then_some(created + 1);
            let finished = state == "finished";
            c.execute(
                "INSERT INTO exec_requests (id, created_at, expires_at, session, role, task_id, \
                     target, dir, dir_side, argv, reason, timeout_ms, state, runner, started_at, \
                     ended_at, exit_status, outcome) \
                 VALUES (?1, ?2, ?2 + 1, ?3, 'implementer', ?4, 'host', '/w', 'host', \
                         json_array(?1), 'r', 60000, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    n,
                    created,
                    format!("s{}", n % 3),
                    (n % 4 != 0).then_some(n % 4),
                    state,
                    started.map(|_| "app"),
                    started,
                    finished.then_some(created + 2),
                    finished.then_some(0),
                    finished.then_some("exited"),
                ],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let with: Vec<Vec<i64>> = db
        .read(|c| {
            Ok(filters()
                .into_iter()
                .map(|f| {
                    fold::run_requests(c, f)
                        .unwrap()
                        .into_iter()
                        .map(|r| r.id)
                        .collect()
                })
                .collect())
        })
        .unwrap();
    // The reference reads scan, by design: the suite audit allows this label's scans.
    let (before, _) = crate::activity::labelled(crate::plan_audit::suite::TABLE_DUMP, || {
        db.read(|c| {
            c.execute_batch("DROP INDEX idx_exec_requests_created;")?;
            Ok(filters()
                .into_iter()
                .map(|f| {
                    let bound: rusqlite::types::Value = match f {
                        RunFilter::Task(id) => id.into(),
                        RunFilter::Session(s) => s.to_owned().into(),
                        RunFilter::Since(ms) => ms.into(),
                        RunFilter::Pending => rusqlite::types::Value::Null,
                    };
                    let old = fold::run_requests_sql(f).replace("+e.created_at", "e.created_at");
                    c.prepare(&old)
                        .unwrap()
                        .query_map([bound], |r| r.get(0))
                        .unwrap()
                        .collect::<rusqlite::Result<Vec<i64>>>()
                        .unwrap()
                })
                .collect::<Vec<_>>())
        })
        .unwrap()
    });
    assert_eq!(with, before);
    assert!(
        with[..7].iter().all(|ids| !ids.is_empty()),
        "a filter reads nothing, so it proves nothing: {with:?}"
    );
    let windows = &with[7..];
    assert_eq!(windows[0].len(), 40);
    assert!(
        windows[3].len() < 40 && !windows[3].is_empty(),
        "{windows:?}"
    );
}

#[test]
fn every_run_filter_shape_samples_itself() {
    for &s in RunFilterShape::ALL {
        assert_eq!(s.sample().shape(), s, "{s:?}'s sample is another shape");
    }
    assert_eq!(RunFilter::every().len(), RunFilterShape::ALL.len());
}
