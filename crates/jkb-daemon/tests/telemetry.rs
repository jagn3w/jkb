//! `jkb serve`'s op log and writer watchdog, over real loopback TCP: what a stall leaves behind.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jkb_api::{Backend as _, Request};
use jkb_core::Db;
use jkb_daemon::client::RemoteBackend;
use jkb_daemon::server::{spawn, Handle, ServeConfig};
use serde_json::json;

struct Fixture {
    dir: tempfile::TempDir,
    db: Db,
    token: PathBuf,
    handle: Option<Handle>,
    base: String,
}

impl Fixture {
    fn with(tune: impl FnOnce(&mut ServeConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("jkb.db")).unwrap();
        Self::serving(dir, db, tune)
    }

    fn serving(dir: tempfile::TempDir, db: Db, tune: impl FnOnce(&mut ServeConfig)) -> Self {
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let token = dir.path().join("daemon/token");
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let mut cfg = ServeConfig::new(addr, token.clone());
        cfg.ops_log = Some(jkb_daemon::log::LogFile::new(
            dir.path(),
            "logs/serve-ops.log",
        ));
        tune(&mut cfg);
        let handle = spawn(db.clone(), &cfg).unwrap();
        let base = format!("http://{}", handle.addr);
        Self {
            dir,
            db,
            token,
            handle: Some(handle),
            base,
        }
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("logs/serve-ops.log")
    }

    fn lines(&self) -> Vec<String> {
        lines(&self.log())
    }

    fn client(&self) -> RemoteBackend {
        RemoteBackend::new(&self.base, self.token.clone()).unwrap()
    }

    fn root_token(&self) -> String {
        jkb_daemon::token::read(&self.token).unwrap()
    }

    /// `POST /v1/op` with `bearer` and the raw `body`: the status.
    fn post(&self, bearer: &str, body: &str) -> u16 {
        reqwest::blocking::Client::new()
            .post(format!("{}/v1/op", self.base))
            .bearer_auth(bearer)
            .header("content-type", "application/json")
            .body(body.to_owned())
            .send()
            .unwrap()
            .status()
            .as_u16()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.shutdown();
        }
    }
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Wait, up to 10 s, for `done`.
fn wait_until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(10), "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A field of an op line: the number after `name`.
fn field(line: &str, name: &str) -> f64 {
    line.split(&format!(" {name} "))
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no {name} in {line}"))
}

/// A job held on the writer past the limit is named once — with how many wait behind it — and its
/// clearing once; an op that queued behind it says how long it waited for the writer.
#[test]
fn the_watchdog_names_a_writer_held_past_its_limit_and_its_clearing() {
    let f = Fixture::with(|cfg| {
        cfg.stall_after = Duration::from_millis(300);
        cfg.watch_every = Duration::from_millis(20);
    });
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let holder = {
        let db = f.db.clone();
        std::thread::spawn(move || {
            jkb_core::activity::labelled("test.hold_the_writer", || {
                db.write_txn("t", move |_, _| {
                    held_tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(900));
                    Ok(())
                })
            })
            .0
            .unwrap();
        })
    };
    held_rx.recv().unwrap();
    // An op through the daemon, which queues for the writer behind the held job.
    let add = json!({ "op": "task.add", "text": "behind the held writer", "home": "tasks/repos/t/inbox" });
    let root = f.root_token();
    std::thread::scope(|scope| {
        let queued = scope.spawn(|| f.post(&root, &add.to_string()));
        wait_until("the stall is named", || {
            f.lines().iter().any(|l| {
                l.contains("jkb serve: writer stalled: test.hold_the_writer has held it for")
                    && l.contains("; 1 waiting behind it")
            })
        });
        holder.join().unwrap();
        assert_eq!(queued.join().unwrap(), 200);
    });
    wait_until("the stall clears", || {
        f.lines().iter().any(|l| {
            l.contains("jkb serve: writer stall cleared after")
                && l.contains("test.hold_the_writer let it go")
        })
    });
    wait_until("the queued op's line", || {
        f.lines().iter().any(|l| l.contains(" op task.add ok "))
    });
    let said = f.lines();
    assert_eq!(
        said.iter().filter(|l| l.contains("writer stalled")).count(),
        1,
        "named once: {said:?}"
    );
    assert_eq!(
        said.iter().filter(|l| l.contains("stall cleared")).count(),
        1,
        "cleared once: {said:?}"
    );
    let op = said
        .iter()
        .find(|l| l.contains(" op task.add ok "))
        .unwrap();
    assert!(
        field(op, "writer_wait_ms") >= 200.0,
        "it waited behind the held job: {op}"
    );
    assert!(field(op, "total_ms") >= field(op, "run_ms"), "{op}");
}

/// A request refused for its token after the daemon read the grants says how long that read waited:
/// the time of a 401 is accounted for like any op's. In memory, the grants are read on the writer's
/// one connection, which the test holds.
#[test]
fn a_refused_tokens_grant_read_is_counted_in_its_line() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_in_memory().unwrap();
    let f = Fixture::serving(dir, db, |_| {});
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let holder = {
        let db = f.db.clone();
        std::thread::spawn(move || {
            db.write_txn("t", move |_, _| {
                held_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(500));
                Ok(())
            })
            .unwrap();
        })
    };
    held_rx.recv().unwrap();
    let add = json!({ "op": "task.add", "text": "x", "home": "tasks/repos/t/inbox" });
    assert_eq!(f.post("not-a-grant", &add.to_string()), 401);
    holder.join().unwrap();
    wait_until("the refusal's line", || {
        f.lines()
            .iter()
            .any(|l| l.contains(" op - error unauthorized "))
    });
    let said = f.lines();
    let refused = said
        .iter()
        .find(|l| l.contains(" op - error unauthorized "))
        .unwrap();
    assert!(
        field(refused, "writer_wait_ms") + field(refused, "reader_wait_ms") >= 200.0,
        "the grant read waited behind the held writer: {refused}"
    );
    assert!(field(refused, "run_ms") >= 200.0, "{refused}");
}

/// The op log holds names and timings: never the bearer token presented (right or wrong), nor
/// anything a request body said — a parsed one or one that would not parse.
#[test]
fn the_op_log_never_holds_a_token_or_a_body() {
    const SECRET: &str = "s3cr3t-0f-the-op-log-7d41";
    let f = Fixture::with(|_| {});
    let root = f.root_token();
    let add = json!({ "op": "task.add", "text": SECRET, "home": "tasks/repos/t/inbox" });
    assert_eq!(f.post(&root, &add.to_string()), 200);
    assert_eq!(f.post(&format!("{SECRET}-bearer"), &add.to_string()), 401);
    assert_eq!(f.post(&root, &format!("{{\"op\": \"{SECRET}\"}}")), 400);
    let show = json!({ "op": "task.show", "uid": format!("task:{SECRET}") });
    f.post(&root, &show.to_string());
    wait_until("four lines", || f.lines().len() >= 4);
    let said = std::fs::read_to_string(f.log()).unwrap();
    assert!(!said.contains(SECRET), "{said}");
    assert!(!said.contains(&root), "{said}");
    for expected in [
        " op task.add ok ",
        " op - error unauthorized ",
        " op - error bad_request ",
        " op task.show error ",
    ] {
        assert!(said.contains(expected), "{expected:?} in {said}");
    }
    // Each line is stamped as `serve.log` is: an RFC 3339 time, then the pid.
    for line in said.lines() {
        let mut words = line.split(' ');
        assert!(
            chrono::DateTime::parse_from_rfc3339(words.next().unwrap()).is_ok(),
            "{line}"
        );
        assert_eq!(words.next(), Some("pid"), "{line}");
    }
}

/// Hold `lane` for `for_` in a job labelled `label`, on a thread of its own: returns once the hold is in
/// place, with the thread to join.
fn hold_lane(lane: &Db, label: &'static str, for_: Duration) -> std::thread::JoinHandle<()> {
    let lane = lane.clone();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        jkb_core::activity::labelled(label, || {
            lane.read(move |_| {
                held_tx.send(()).unwrap();
                std::thread::sleep(for_);
                Ok(())
            })
        })
        .0
        .unwrap();
    });
    held_rx.recv().unwrap();
    holder
}

/// A container credential minted on the host, as `jkb role rotate-container` does — so the daemon
/// learns of it only by reading the grants on its first call.
fn host_minted_container(f: &Fixture) -> String {
    f.db.write_txn("t", |c, m| jkb_core::roles::rotate_container(c, m))
        .unwrap()
        .1
}

/// The newest op line naming `op`, once written.
fn newest_line(f: &Fixture, op: &str, seen_before: usize) -> String {
    let needle = format!(" op {op} ");
    wait_until(op, || {
        f.lines().iter().filter(|l| l.contains(&needle)).count() > seen_before
    });
    f.lines()
        .into_iter()
        .rfind(|l| l.contains(&needle))
        .unwrap()
}

fn count_lines(f: &Fixture, op: &str) -> usize {
    let needle = format!(" op {op} ");
    f.lines().iter().filter(|l| l.contains(&needle)).count()
}

/// A fresh token's first call is not delayed by a running summary, nor by a held agent reader:
/// authentication reads the grants, and admits the caller, on a connection no op is served on.
/// Measured 2026-12-24 (`serve-ops.log`): with one reader, every new agent's first `attest.mint`
/// queued its grant read behind a 9-28 s `session.summary` and timed out on its client.
#[test]
fn a_mint_is_not_delayed_by_a_running_summary() {
    let f = Fixture::with(|_| {});
    let handle = f.handle.as_ref().unwrap();
    let lanes = handle.read_lanes().expect("the database is open");
    let all = [
        &lanes.agent,
        &lanes.summary,
        &lanes.board,
        &lanes.history,
        &lanes.control,
    ];
    for (i, a) in all.iter().enumerate() {
        for b in &all[..i] {
            assert!(
                !std::ptr::eq(a.activity(), b.activity()),
                "each lane has a connection of its own"
            );
        }
    }
    // Fill the grant cache, then let its refresh interval pass, so the next token's miss reads.
    let first = host_minted_container(&f);
    let mint = |token: &str, call: &str| {
        f.post(
            token,
            &json!({ "op": "attest.mint", "session": "s", "tool_use_id": call }).to_string(),
        )
    };
    assert_eq!(mint(&first, "t0"), 200);
    std::thread::sleep(Duration::from_millis(1_100));

    // The summary lane held by a summary: a fresh token's mint, and an agent read, answer at once.
    let fresh = host_minted_container(&f);
    let (mints, shows) = (count_lines(&f, "attest.mint"), count_lines(&f, "task.show"));
    let holder = hold_lane(&lanes.summary, "session.summary", Duration::from_secs(2));
    assert_eq!(mint(&fresh, "t1"), 200);
    let show = json!({ "op": "task.show", "uid": "task:none" });
    f.post(&f.root_token(), &show.to_string());
    for line in [
        newest_line(&f, "attest.mint", mints),
        newest_line(&f, "task.show", shows),
    ] {
        assert!(
            field(&line, "total_ms") < 250.0,
            "behind the summary: {line}"
        );
        assert!(field(&line, "reader_wait_ms") < 50.0, "{line}");
    }
    holder.join().unwrap();

    // The agent reader held by a long read: a fresh token's mint still answers at once. Before the
    // control connection, its grant read queued here.
    std::thread::sleep(Duration::from_millis(1_100));
    let fresh = host_minted_container(&f);
    let mints = count_lines(&f, "attest.mint");
    let holder = hold_lane(&lanes.agent, "kb.grep", Duration::from_secs(2));
    assert_eq!(mint(&fresh, "t2"), 200);
    let line = newest_line(&f, "attest.mint", mints);
    assert!(
        field(&line, "total_ms") < 250.0,
        "behind the agent reader: {line}"
    );
    assert!(field(&line, "reader_wait_ms") < 50.0, "{line}");
    holder.join().unwrap();
}

/// Each heavy lane has its own permits: with the summary lane held, a burst of five summaries admits
/// four and refuses the fifth `busy`, naming the lane, while the board is still admitted and sixteen
/// agent reads are all still admitted and answered.
#[test]
fn each_heavy_lane_has_its_own_permits() {
    let f = Fixture::with(|_| {});
    let lanes = f.handle.as_ref().unwrap().read_lanes().unwrap();
    let root = f.root_token();
    let holder = hold_lane(&lanes.summary, "session.summary", Duration::from_secs(3));
    let summary = json!({ "op": "session.summary" }).to_string();
    let show = json!({ "op": "task.show", "uid": "task:none" }).to_string();
    let board = json!({ "op": "task.board" }).to_string();
    std::thread::scope(|scope| {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let summaries: Vec<_> = (0..5)
            .map(|_| {
                let done = done_tx.clone();
                let (f, root, summary) = (&f, &root, &summary);
                scope.spawn(move || {
                    let answer = reqwest::blocking::Client::new()
                        .post(format!("{}/v1/op", f.base))
                        .bearer_auth(root)
                        .header("content-type", "application/json")
                        .body(summary.clone())
                        .send()
                        .unwrap();
                    let status = answer.status().as_u16();
                    let body = answer.text().unwrap();
                    done.send((status, body)).unwrap();
                    status
                })
            })
            .collect();
        // The one refused answers at once, naming its lane; the four admitted wait on the held lane.
        let (status, body) = done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(status, 503, "the fifth summary is refused busy: {body}");
        assert!(
            body.contains("\"busy\"") && body.contains("summary-lane"),
            "{body}"
        );
        assert_eq!(
            f.post(&root, &board),
            200,
            "the board was refused for the summaries' burst"
        );
        let shows: Vec<_> = (0..16)
            .map(|_| {
                let (f, root, show) = (&f, &root, &show);
                scope.spawn(move || f.post(root, show))
            })
            .collect();
        for s in shows {
            let status = s.join().unwrap();
            assert_ne!(
                status, 503,
                "an agent read was refused for the summary lane's burst"
            );
        }
        assert!(
            !holder.is_finished(),
            "the board and the agent reads answered only after the summary lane was let go"
        );
        let mut statuses: Vec<u16> = summaries.into_iter().map(|s| s.join().unwrap()).collect();
        statuses.sort_unstable();
        assert_eq!(statuses, vec![200, 200, 200, 200, 503]);
    });
    holder.join().unwrap();
}

/// The task's acceptance test: with the summary lane held and a `session.summary` waiting behind the
/// hold, `task.board` and `timeline.sessions` answer before it is let go. Their op lines name their
/// own lanes, with almost no reader wait; the summary's names the summary lane, having waited about
/// as long as the hold.
#[test]
fn a_held_summary_lane_does_not_hold_up_the_board_or_the_timeline() {
    let f = Fixture::with(|_| {});
    let lanes = f.handle.as_ref().unwrap().read_lanes().unwrap();
    let root = f.root_token();
    let hold = Duration::from_secs(3);
    let holder = hold_lane(&lanes.summary, "session.summary", hold);
    std::thread::scope(|scope| {
        let waiting = {
            let (f, root) = (&f, &root);
            scope.spawn(move || f.post(root, &json!({ "op": "session.summary" }).to_string()))
        };
        // The summary is queued behind the hold before the others are asked.
        wait_until("the summary queues on its lane", || {
            lanes.summary.activity().snapshot().queued > 0
        });
        assert_eq!(
            f.post(&root, &json!({ "op": "task.board" }).to_string()),
            200
        );
        assert_eq!(
            f.post(&root, &json!({ "op": "timeline.sessions" }).to_string()),
            200
        );
        assert!(
            !holder.is_finished(),
            "the board and the timeline answered only after the summary lane was let go"
        );
        assert_eq!(waiting.join().unwrap(), 200);
    });
    holder.join().unwrap();
    let hold_ms = u32::try_from(hold.as_millis()).unwrap();
    for (op, lane) in [("task.board", "board"), ("timeline.sessions", "history")] {
        let line = newest_line(&f, op, 0);
        assert!(
            line.contains(&format!(" op {op} ok lane {lane} ")),
            "{line}"
        );
        assert!(
            field(&line, "reader_wait_ms") < f64::from(hold_ms) / 2.0,
            "{line}"
        );
    }
    let line = newest_line(&f, "session.summary", 0);
    assert!(
        line.contains(" op session.summary ok lane summary "),
        "{line}"
    );
    assert!(
        field(&line, "reader_wait_ms") > f64::from(hold_ms) / 2.0,
        "the summary waited behind the hold on its own lane: {line}"
    );
}

/// A held designs lane (the Design tab's review bars, which read every design's document) does not
/// hold up an agent read: one such listing once ran 19 s on the agent reader and every read queued
/// behind it (op log, 2026-12-30).
#[test]
fn a_held_designs_lane_does_not_hold_up_an_agent_read() {
    let f = Fixture::with(|_| {});
    let lanes = f.handle.as_ref().unwrap().read_lanes().unwrap();
    let root = f.root_token();
    let hold = Duration::from_secs(3);
    let holder = hold_lane(&lanes.designs, "design.list", hold);
    std::thread::scope(|scope| {
        let waiting = {
            let (f, root) = (&f, &root);
            scope.spawn(move || {
                f.post(
                    root,
                    &json!({ "op": "design.list", "review": true }).to_string(),
                )
            })
        };
        wait_until("the review listing queues on its lane", || {
            lanes.designs.activity().snapshot().queued > 0
        });
        assert_eq!(
            f.post(&root, &json!({ "op": "design.list" }).to_string()),
            200
        );
        assert_eq!(
            f.post(&root, &json!({ "op": "workflow.strategies" }).to_string()),
            200
        );
        assert!(
            !holder.is_finished(),
            "the agent reads answered only after the designs lane was let go"
        );
        assert_eq!(waiting.join().unwrap(), 200);
    });
    holder.join().unwrap();
    let hold_ms = u32::try_from(hold.as_millis()).unwrap();
    let line = newest_line(&f, "workflow.strategies", 0);
    assert!(
        line.contains(" op workflow.strategies ok lane agent "),
        "{line}"
    );
    assert!(
        field(&line, "reader_wait_ms") < f64::from(hold_ms) / 2.0,
        "{line}"
    );
}

/// A read past its lane's budget is stopped and answered `read_timeout` (503), its op line says so
/// with its lane, and the lane's connection is free afterwards.
#[test]
fn a_read_past_its_budget_is_answered_read_timeout_and_logged() {
    let f = Fixture::with(|cfg| {
        cfg.time_budgets = jkb_api::TimeBudgets {
            summary: Duration::ZERO,
            ..jkb_api::TimeBudgets::SERVE
        };
    });
    let lanes = f.handle.as_ref().unwrap().read_lanes().unwrap();
    let answer = reqwest::blocking::Client::new()
        .post(format!("{}/v1/op", f.base))
        .bearer_auth(f.root_token())
        .header("content-type", "application/json")
        .body(json!({ "op": "session.summary" }).to_string())
        .send()
        .unwrap();
    assert_eq!(answer.status().as_u16(), 503);
    let err: jkb_api::ApiError = serde_json::from_str(&answer.text().unwrap()).unwrap();
    assert_eq!(err.code, jkb_api::ErrorCode::ReadTimeout, "{err:?}");
    assert!(err.message.contains("session.summary"), "{err:?}");
    let line = newest_line(&f, "session.summary", 0);
    assert!(
        line.contains(" op session.summary error read_timeout lane summary "),
        "{line}"
    );
    assert_eq!(lanes.summary.activity().snapshot().busy_for, None);
    // Another lane is not stopped by the summary's budget.
    assert_eq!(
        f.post(&f.root_token(), &json!({ "op": "task.board" }).to_string()),
        200
    );
}

/// The op log is rolled over at its cap, so a daemon serving a hook per tool call for months does
/// not fill the disk.
#[test]
fn the_op_log_holds_to_its_cap() {
    let f = Fixture::with(|cfg| cfg.ops_log_cap = 2_000);
    let c = f.client();
    for _ in 0..60 {
        c.call(Request::NotifyOpenSessions {}).unwrap();
    }
    let older = {
        let mut name = f.log().into_os_string();
        name.push(".1");
        PathBuf::from(name)
    };
    wait_until("rolled over", || older.exists());
    // Every line is written by the log's thread: let it catch up.
    std::thread::sleep(Duration::from_millis(200));
    for path in [f.log(), older] {
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len <= 2_000, "{} is {len} bytes", path.display());
    }
    assert!(f
        .lines()
        .iter()
        .all(|l| l.contains(" op notify.open_sessions ok ")));
}

/// With a threshold, a statement that reaches it is named in a `slow_sql` line under the op that ran
/// it — on the writer and on a reader alike — as prepared, never with the values bound to it; with
/// none, no such line is written. The op's answer is the same either way.
#[test]
fn a_slow_statement_is_named_under_its_op_without_its_values() {
    const TEXT: &str = "a distinctive title nobody logs";
    // A zero threshold names every statement (the profile clock is in whole milliseconds).
    let f = Fixture::with(|cfg| cfg.slow_sql = Some(Duration::ZERO));
    let add = json!({ "op": "task.add", "text": TEXT, "home": "tasks/repos/t/inbox" });
    assert_eq!(f.post(&f.root_token(), &add.to_string()), 200);
    f.client().call(Request::NotifyOpenSessions {}).unwrap();
    wait_until("a slow_sql line for each op", || {
        let said = f.lines();
        ["task.add", "notify.open_sessions"].iter().all(|op| {
            said.iter()
                .any(|l| l.contains(&format!(" slow_sql op {op} ms ")))
        })
    });
    let said = f.lines();
    let slow: Vec<&String> = said
        .iter()
        .filter(|l| l.contains(" slow_sql op "))
        .collect();
    assert!(
        slow.iter().any(|l| l.contains(" sql ") && l.contains('?')),
        "a statement is named with its placeholders: {slow:#?}"
    );
    // Each line carries the run's work and its plan, before its text.
    assert!(
        slow.iter().all(|l| {
            l.contains(" steps ")
                && l.contains(" fullscan ")
                && l.find(" plan ")
                    .is_some_and(|p| l.find(" sql ").is_some_and(|q| p < q))
        }),
        "every slow_sql line has its steps, fullscan steps and plan: {slow:#?}"
    );
    assert!(
        slow.iter().any(|l| l
            .split_once(" plan ")
            .is_some_and(|(_, r)| !r.starts_with("(unavailable)"))),
        "a statement's plan was read: {slow:#?}"
    );
    assert!(
        !said.iter().any(|l| l.contains(TEXT)),
        "a bound value reached the log: {said:#?}"
    );

    let off = Fixture::with(|_| {});
    assert_eq!(off.post(&off.root_token(), &add.to_string()), 200);
    wait_until("the op's line", || {
        off.lines().iter().any(|l| l.contains(" op task.add ok "))
    });
    assert!(
        !off.lines().iter().any(|l| l.contains("slow_sql")),
        "{:#?}",
        off.lines()
    );
}
