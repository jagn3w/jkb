//! `jkb exec request`'s wait: the output it prints and the status it exits with, against a backend
//! standing in for the daemon, with the runner's moves made directly on the record.

use std::path::Path;
use std::time::Duration;

use jkb_api::exec::ExecView;
use jkb_api::{Backend, LocalBackend, Request, Response};
use jkb_core::exec::{self, Ask, ExecTarget, Finished, Outcome, RefuseReason, Requester};
use jkb_core::Db;

use super::{
    check_visible, escape_for_terminal, exit_code, parse_timeout, print_view, wait, TargetArg,
};

fn requested(db: &Db, argv: &str) -> (i64, ExecView) {
    let argv = argv.to_owned();
    let id = db
        .write_txn("t", move |c, m| {
            let r = exec::request(
                c,
                m,
                &Requester {
                    session: "s1".into(),
                    agent_type: None,
                    agent_id: None,
                    role: "coordinator".into(),
                    task: None,
                },
                &Ask {
                    target: ExecTarget::Host,
                    dir: "/w".into(),
                    dir_side: ExecTarget::Host,
                    argv: vec![argv],
                    reason: String::new(),
                    pin: None,
                    timeout_ms: None,
                },
                jkb_core::mq::now_ms(),
            )?;
            Ok(r.row.id)
        })
        .unwrap();
    let b = LocalBackend::new(db.clone());
    let view = match b
        .call(Request::ExecStatus {
            id: exec::wire_id(id),
        })
        .unwrap()
    {
        Response::ExecRequest { request } => request,
        other => panic!("{other:?}"),
    };
    (id, view)
}

fn ran(db: &Db, id: i64, chunks: &[&[u8]], outcome: Outcome, status: Option<i64>) {
    let chunks: Vec<Vec<u8>> = chunks.iter().map(|c| c.to_vec()).collect();
    db.write_txn("t", move |c, m| {
        let now = jkb_core::mq::now_ms();
        exec::begin(c, m, id, None, None, "app", now)?;
        for chunk in &chunks {
            exec::output(c, m, id, "app", chunk, now)?;
        }
        exec::finish(
            c,
            m,
            id,
            &Finished {
                runner: "app",
                outcome,
                exit_status: status,
                tail: b"",
                total_bytes: 0,
                log_path: Some("/logs/x.log"),
            },
            now,
        )?;
        Ok(())
    })
    .unwrap();
}

fn waited(db: &Db, view: &ExecView) -> (i32, String, String) {
    let b = LocalBackend::new(db.clone());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = wait(&b, view, &mut out, &mut err, Duration::from_millis(10)).unwrap();
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn the_output_streams_and_the_exit_status_passes_through() {
    let db = Db::open_in_memory().unwrap();
    let (id, view) = requested(&db, "make");
    ran(&db, id, &[b"one\n", b"two\n"], Outcome::Exited, Some(3));
    let (code, out, _) = waited(&db, &view);
    assert_eq!(code, 3);
    assert_eq!(out, "one\ntwo\n");
}

#[test]
fn a_request_answered_while_waiting_is_followed_to_its_end() {
    let db = Db::open_in_memory().unwrap();
    let (id, view) = requested(&db, "make");
    let runner = {
        let db = db.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            ran(&db, id, &[b"late\n"], Outcome::Exited, Some(0));
        })
    };
    let (code, out, err) = waited(&db, &view);
    runner.join().unwrap();
    assert_eq!((code, out.as_str()), (0, "late\n"));
    assert!(err.contains("/logs/x.log"), "{err}");
}

#[test]
fn a_decline_exits_77_with_the_note_on_stderr() {
    let db = Db::open_in_memory().unwrap();
    let (id, view) = requested(&db, "make");
    db.write_txn("t", move |c, m| {
        exec::decline(
            c,
            m,
            id,
            "ask for `make check` instead",
            jkb_core::mq::now_ms(),
        )
    })
    .unwrap();
    let (code, out, err) = waited(&db, &view);
    assert_eq!(code, super::EXIT_DECLINED);
    assert!(out.is_empty());
    assert!(err.contains("ask for `make check` instead"), "{err}");
}

#[test]
fn a_refusal_and_an_expiry_have_their_own_codes() {
    let db = Db::open_in_memory().unwrap();
    let (a, va) = requested(&db, "a");
    db.write_txn("t", move |c, m| {
        exec::refuse(c, m, a, RefuseReason::TreeChanged, jkb_core::mq::now_ms())
    })
    .unwrap();
    let (code, _, err) = waited(&db, &va);
    assert_eq!(code, super::EXIT_REFUSED);
    assert!(err.contains("tree_changed"), "{err}");

    let (_, vb) = requested(&db, "b");
    db.write_txn("t", |c, m| {
        exec::expire_session(c, m, "s1", jkb_core::mq::now_ms())
    })
    .unwrap();
    assert_eq!(waited(&db, &vb).0, super::EXIT_EXPIRED);
}

#[test]
fn a_signal_and_a_timeout_map_as_a_shell_would() {
    let db = Db::open_in_memory().unwrap();
    let (a, va) = requested(&db, "a");
    ran(&db, a, &[], Outcome::Signalled, Some(9));
    assert_eq!(waited(&db, &va).0, 137);
    let (b, vb) = requested(&db, "b");
    ran(&db, b, &[], Outcome::TimedOut, None);
    assert_eq!(waited(&db, &vb).0, super::EXIT_TIMED_OUT);
}

/// A full topic drops chunks; the waiter says so, naming the log, rather than passing the run off
/// as complete.
#[test]
fn output_the_topic_dropped_is_reported_as_a_gap() {
    let db = Db::open_in_memory().unwrap();
    let (id, view) = requested(&db, "make");
    db.write_txn("t", move |c, m| {
        let now = jkb_core::mq::now_ms();
        exec::begin(c, m, id, None, None, "app", now)?;
        let chunk = vec![b'x'; exec::MAX_CHUNK_BYTES];
        // Fill the topic, then one more chunk that is dropped.
        while exec::output(c, m, id, "app", &chunk, now)?.0.is_some() {}
        exec::finish(
            c,
            m,
            id,
            &Finished {
                runner: "app",
                outcome: Outcome::Exited,
                exit_status: Some(0),
                tail: b"",
                total_bytes: 0,
                log_path: Some("/logs/x.log"),
            },
            now,
        )?;
        Ok(())
    })
    .unwrap();
    let (code, out, err) = waited(&db, &view);
    assert_eq!(code, 0);
    assert!(!out.is_empty(), "what reached the stream is printed");
    assert!(err.contains("did not reach this stream"), "{err}");
    assert!(
        err.contains("output missing") && err.contains("/logs/x.log"),
        "{err}"
    );
}

/// A gap in the middle of the stream is reported where it happens.
#[test]
fn a_missing_chunk_number_is_reported() {
    let mut f = super::Follow {
        after: 0,
        next_n: 0,
        printed: 0,
        gaps: Vec::new(),
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    for n in [0, 3, 3, 4] {
        f.chunk(
            &serde_json::json!({ "n": n, "b64": "eA==" }),
            &mut out,
            &mut err,
        )
        .unwrap();
    }
    assert_eq!(out, b"xxx", "a repeated chunk is printed once");
    assert_eq!(f.gaps, vec![(1, 2)]);
    assert!(String::from_utf8(err).unwrap().contains("chunks 1–2"));
}

/// A waiter gives up once nothing it waits for can still arrive.
#[test]
fn a_wait_past_the_latest_end_gives_up() {
    let db = Db::open_in_memory().unwrap();
    let (_, mut view) = requested(&db, "make");
    view.created_at = 0;
    let b = LocalBackend::new(db.clone());
    let e = wait(
        &b,
        &view,
        &mut Vec::new(),
        &mut Vec::new(),
        Duration::from_millis(1),
    )
    .unwrap_err();
    assert!(e.to_string().contains("latest a request can end"), "{e}");
}

#[test]
fn exit_codes_are_none_until_the_request_ends() {
    let db = Db::open_in_memory().unwrap();
    let (_, view) = requested(&db, "make");
    assert_eq!(exit_code(&view), None);
}

#[test]
fn a_timeout_reads_as_seconds_minutes_or_hours() {
    assert_eq!(parse_timeout("90s"), Ok(90_000));
    assert_eq!(parse_timeout("15m"), Ok(900_000));
    assert_eq!(parse_timeout("2h"), Ok(7_200_000));
    assert_eq!(parse_timeout("30"), Ok(30_000));
    for bad in ["", "m", "1d", "1.5h", "-1s"] {
        assert!(parse_timeout(bad).is_err(), "{bad}");
    }
}

/// The rule is the op's (`jkb_core::exec::check_reachable`), asked by the CLI before the pin.
#[test]
fn the_host_runs_only_what_it_can_see() {
    let repos = format!("{}/jkb", crate::session::CONTAINER_REPOS);
    check_visible(&repos, TargetArg::Container, TargetArg::Host).unwrap();
    let e = check_visible("/tmp/x", TargetArg::Container, TargetArg::Host).unwrap_err();
    assert!(e.to_string().contains("--target container"), "{e}");
    check_visible("/tmp/x", TargetArg::Container, TargetArg::Container).unwrap();
    check_visible("/tmp/x", TargetArg::Host, TargetArg::Host).unwrap();
}

#[test]
fn exec_runs_through_the_daemon_and_its_pin_needs_neither() {
    use crate::remote::{support, Support};
    use clap::Parser as _;
    let parse = |args: &[&str]| {
        crate::Cli::try_parse_from(std::iter::once("jkb").chain(args.iter().copied()))
            .unwrap()
            .command
    };
    assert_eq!(
        support(&parse(&[
            "exec", "request", "--target", "host", "--dir", ".", "--", "ls"
        ])),
        Support::Ported
    );
    assert_eq!(
        support(&parse(&["exec", "status", "exec-1"])),
        Support::Ported
    );
    assert_eq!(support(&parse(&["exec", "pin"])), Support::NoDatabase);
    // The argv is everything after `--`, options included.
    match parse(&[
        "exec",
        "request",
        "--target",
        "container",
        "--dir",
        "/w",
        "--",
        "ls",
        "-la",
    ]) {
        crate::Command::Exec {
            cmd: super::ExecCmd::Request { argv, .. },
        } => assert_eq!(argv, vec!["ls", "-la"]),
        _ => panic!("not an exec request"),
    }
}

/// Begin `id` as long ago as a settle needs to call it interrupted at the next read.
fn began_long_ago(db: &Db, id: i64) {
    db.write_txn("t", move |c, m| {
        let long_ago =
            jkb_core::mq::now_ms() - exec::DEFAULT_TIMEOUT_MS - exec::RUN_GRACE_MS - 60_000;
        exec::begin(c, m, id, None, None, "app", long_ago)?;
        Ok(())
    })
    .unwrap();
}

/// `settle`'s interrupted is provisional: the waiter keeps following, and exits with the runner's
/// own late ending.
#[test]
fn a_settled_interrupt_is_waited_past_for_the_runner_s_own_end() {
    let db = Db::open_in_memory().unwrap();
    let (id, view) = requested(&db, "make");
    began_long_ago(&db, id);
    let runner = {
        let db = db.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            db.write_txn("t", move |c, m| {
                exec::finish(
                    c,
                    m,
                    id,
                    &Finished {
                        runner: "app",
                        outcome: Outcome::Exited,
                        exit_status: Some(0),
                        tail: b"",
                        total_bytes: 0,
                        log_path: None,
                    },
                    jkb_core::mq::now_ms(),
                )
            })
            .unwrap();
        })
    };
    let (code, _, err) = waited(&db, &view);
    runner.join().unwrap();
    assert_eq!(
        code, 0,
        "the waiter acted on the provisional interrupt: {err}"
    );
    assert!(err.contains("waiting for its runner"), "{err}");
}

/// With no runner report by the latest a request can end, the provisional ending stands.
#[test]
fn a_settled_interrupt_stands_at_the_deadline() {
    let db = Db::open_in_memory().unwrap();
    let (id, mut view) = requested(&db, "make");
    began_long_ago(&db, id);
    view.created_at = jkb_core::mq::now_ms() - exec::LATEST_END_MS - 60_000 + 300;
    assert_eq!(waited(&db, &view).0, super::EXIT_TIMED_OUT);
}

/// A git command for a fixture repository, isolated from the developer's own git.
pub(super) fn fixture_git(at: &Path, args: &[&str]) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(at).args(args);
    crate::gitrepo::fixture_env::isolate_git_env(&mut cmd);
    cmd
}

/// Run a [`fixture_git`] command, which must succeed.
fn git_ok(at: &Path, args: &[&str]) {
    let out = fixture_git(at, args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// `fixture_git` scrubs the caller's repository selection (gitrepo's `SCRUBBERS` names this test).
#[test]
fn the_exec_fixture_does_not_reach_another_repository() {
    crate::gitrepo::fixture_env::assert_isolated(
        "exec_cli fixture",
        &fixture_git(Path::new("/somewhere"), &["status"]),
    );
}

/// A clean one-commit repository at `at`.
fn committed_repo(at: &Path) {
    std::fs::create_dir_all(at).unwrap();
    git_ok(at, &["init", "-q", "-b", "main"]);
    std::fs::write(at.join("a.txt"), "a").unwrap();
    git_ok(at, &["add", "-A"]);
    git_ok(
        at,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "a",
        ],
    );
}

/// Whether this process can read past a mode-000 directory (root can): the fault cases need it not to.
fn permissions_hold(locked: &Path) -> bool {
    std::fs::read_dir(locked).is_err()
}

/// `jkb exec pin --json` tells a runner WHY a directory cannot be pinned, because the runner answers
/// each with a different refusal: a directory that is gone, a repository whose config the hooks-off
/// audit refuses, and a tree that cannot be pinned are three answers, not one error string.
#[test]
fn a_pin_refusal_names_its_reason() {
    use super::{pin_refusal, PinRefusal};
    let t = tempfile::tempdir().unwrap();

    let gone = t.path().join("gone");
    assert_eq!(pin_refusal(&gone).unwrap_err().0, Some(PinRefusal::DirGone));
    let file = t.path().join("file");
    std::fs::write(&file, "").unwrap();
    assert_eq!(
        pin_refusal(&file.join("below")).unwrap_err().0,
        Some(PinRefusal::DirGone),
        "a component that is not a directory"
    );

    let plain = t.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let (_, tree) = pin_refusal(&plain).expect("a directory in no repository is pinned as none");
    assert!(tree.is_none());

    let empty = t.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    git_ok(&empty, &["init", "-q", "-b", "main"]);
    let (reason, e) = pin_refusal(&empty).unwrap_err();
    assert_eq!(reason, Some(PinRefusal::Unpinnable), "{e:#}");

    let nested = t.path().join("nested");
    committed_repo(&nested);
    committed_repo(&nested.join("inner"));
    let (reason, e) = pin_refusal(&nested).unwrap_err();
    assert_eq!(reason, Some(PinRefusal::Unpinnable), "{e:#}");

    let repo = t.path().join("repo");
    committed_repo(&repo);
    let (_, tree) = pin_refusal(&repo).expect("a clean repository pins");
    assert!(tree.is_some());

    git_ok(&repo, &["config", "filter.x.clean", "touch /tmp/x"]);
    let (reason, e) = pin_refusal(&repo).unwrap_err();
    assert_eq!(reason, Some(PinRefusal::AuditRefused), "{e:#}");
    assert!(format!("{e:#}").contains("filter.x.clean"), "{e:#}");
}

/// An entry the sandbox masks is its own refusal, `sandbox_masked`, with the remedy in its message;
/// read through `NotPinnable` (as `jkb exec diff` reads it) it is still unpinnable. No test can mknod
/// a mask into a tree, so the walk's own classifier is pinned in `gitrepo`, and the error it returns
/// is classified here.
#[test]
fn a_masked_entry_is_refused_as_sandbox_masked_with_its_remedy() {
    use super::{pin_failure_json, pin_tree_refusal, PinRefusal};
    let e = anyhow::Error::new(crate::gitrepo::SandboxMasked::at(Path::new(
        "/r/.claude/settings.json",
    )))
    .context("pinning /r");
    assert_eq!(pin_tree_refusal(&e), Some(PinRefusal::SandboxMasked));
    assert!(super::in_chain::<crate::gitrepo::NotPinnable>(&e));
    let printed = pin_failure_json(Path::new("/r"), pin_tree_refusal(&e), &e);
    assert_eq!(printed["refused"]["reason"], "sandbox_masked");
    let message = printed["refused"]["message"].as_str().unwrap();
    assert!(
        message.contains("/r/.claude/settings.json is masked by your sandbox")
            && message.contains("--dir at the repository root")
            && message.contains("--manifest-path <worktree>/Cargo.toml"),
        "{message}"
    );
    let plain = anyhow::Error::new(crate::gitrepo::NotPinnable("not pinnable: x".into()));
    assert_eq!(pin_tree_refusal(&plain), Some(PinRefusal::Unpinnable));
    assert_eq!(pin_tree_refusal(&anyhow::anyhow!("io")), None);
}

/// A fault on the host is no refusal: a request must not be consumed as "tree changed" or "gone"
/// because the host could not read a file or a directory. Each stays unclassified, and the runner
/// reports it and refuses nothing.
#[test]
fn a_fault_on_the_host_is_not_classified() {
    use super::pin_refusal;
    use std::os::unix::fs::PermissionsExt as _;
    let t = tempfile::tempdir().unwrap();

    let locked = t.path().join("locked");
    std::fs::create_dir_all(locked.join("inside")).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let holds = permissions_hold(&locked);
    let denied = pin_refusal(&locked.join("inside"));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !holds {
        return; // Run as root: no permission fault can be made.
    }
    let (reason, e) = denied.unwrap_err();
    assert_eq!(
        reason, None,
        "EACCES is not a directory that is gone: {e:#}"
    );

    let repo = t.path().join("repo");
    committed_repo(&repo);
    let secret = repo.join("secret.txt");
    std::fs::write(&secret, "s").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (reason, e) = pin_refusal(&repo).unwrap_err();
    assert_eq!(
        reason, None,
        "an unreadable file is a fault, not an unpinnable tree: {e:#}"
    );
}

/// The object a runner parses, pinned exactly: renaming a key or a reason would make every refusal
/// reach Code Factory as an error that refuses nothing.
#[test]
fn the_pin_failure_object_has_one_exact_shape() {
    use super::{pin_failure_json, PinRefusal};
    let e = anyhow::anyhow!("why");
    let dir = Path::new("/r");
    for (r, wire) in [
        (PinRefusal::DirGone, "dir_gone"),
        (PinRefusal::AuditRefused, "audit_refused"),
        (PinRefusal::Unpinnable, "unpinnable"),
        (PinRefusal::SandboxMasked, "sandbox_masked"),
    ] {
        assert_eq!(
            pin_failure_json(dir, Some(r), &e),
            serde_json::json!({ "dir": "/r", "refused": { "reason": wire, "message": "why" } })
        );
    }
    assert_eq!(
        pin_failure_json(dir, None, &e),
        serde_json::json!({ "dir": "/r", "error": { "message": "why" } })
    );
}

/// Standard base64 with padding, as Code Factory's frame codec writes it (`@jkb/core`'s
/// `bytesToBase64`); this crate has no base64 dependency of its own.
fn standard_base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i <= c.len() {
                char::from(A[((n >> shift) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

/// The runner's side over the wire: Code Factory begins, publishes and finishes through the
/// `exec.*` ops (base64 frames, cut wherever the chunk limit falls — inside a UTF-8 sequence here),
/// and the waiter prints exactly the bytes it was sent and exits with the run's status.
#[test]
fn frames_published_through_the_ops_reach_the_waiter_byte_for_byte() {
    let db = Db::open_in_memory().unwrap();
    let (_, view) = requested(&db, "make");
    let b = LocalBackend::new(db.clone());
    let b64 = |bytes: &[u8]| standard_base64(bytes);
    match b
        .call(Request::ExecBegin {
            id: view.id.clone(),
            recomputed_pin: None,
            repin_base: None,
            runner: "code-factory:1@boot".into(),
        })
        .unwrap()
    {
        Response::ExecBegun { begun, .. } => assert_eq!(begun, "running"),
        other => panic!("{other:?}"),
    }
    let text = "build ✓ done\n".as_bytes();
    // "✓" is three bytes; cut after its first.
    let cut = text.iter().position(|&c| c == 0xE2).unwrap() + 1;
    for chunk in [&text[..cut], &text[cut..]] {
        b.call(Request::ExecOutput {
            id: view.id.clone(),
            runner: "code-factory:1@boot".into(),
            chunk_b64: b64(chunk),
        })
        .unwrap();
    }
    b.call(Request::ExecFinish {
        id: view.id.clone(),
        runner: "code-factory:1@boot".into(),
        outcome: "signalled".into(),
        exit_status: Some(15),
        // Not the frames: a waiter that printed this instead would fail the byte check below.
        tail_b64: b64(b"TAIL"),
        total_bytes: i64::try_from(text.len()).unwrap(),
        log_path: Some("/logs/exec-1.log".into()),
        land_result: None,
    })
    .unwrap();
    let (code, out, err) = waited(&db, &view);
    assert_eq!(code, 128 + 15, "{err}");
    assert_eq!(out.as_bytes(), text, "the frames, not the row's tail");
    assert!(!err.contains("did not reach this stream"), "{err}");
    assert!(err.contains("/logs/exec-1.log"), "{err}");
}

/// A patch printed for a person cannot move the cursor, erase lines or reorder text.
#[test]
fn a_patch_printed_to_a_terminal_is_escaped() {
    assert_eq!(
        escape_for_terminal("+ok\n\x1b[1A\x1b[2K\trm\u{202e}x\u{85}\u{7f}"),
        "+ok\n\\u{001b}[1A\\u{001b}[2K\trm\\u{202e}x\\u{0085}\\u{007f}"
    );
    assert_eq!(escape_for_terminal("plain é 漢\n"), "plain é 漢\n");
}

fn status_waited(db: &Db, id: i64, json: bool) -> (i32, String, String) {
    let b = LocalBackend::new(db.clone());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = super::status_wait(&b, &exec::wire_id(id), json, &mut out, &mut err).unwrap();
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn status_wait_re_attaches_and_ends_with_the_result_message() {
    let db = Db::open_in_memory().unwrap();
    let (id, _) = requested(&db, "land");
    let runner = {
        let db = db.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            ran(
                &db,
                id,
                &[b"building\n", b"warning: 1 task is unplanned\n"],
                Outcome::Exited,
                Some(4),
            );
        })
    };
    let (code, out, err) = status_waited(&db, id, false);
    runner.join().unwrap();
    assert_eq!(code, 4);
    assert_eq!(out, "building\nwarning: 1 task is unplanned\n");
    let text = err.split("\n\n").last().unwrap().trim_end();
    assert!(
        text.starts_with(&format!("[jkb run request] exec-{id} finished exit 4")),
        "{err}"
    );
    assert!(text.contains("\nwarning: 1 task is unplanned\n"), "{text}");
    assert!(text.ends_with(jkb_core::exec::NOT_AN_INSTRUCTION));

    // An ended request: its tail again, and the same message; and it was never marked delivered.
    let (code, out, _) = status_waited(&db, id, false);
    assert_eq!(
        (code, out.as_str()),
        (4, "building\nwarning: 1 task is unplanned\n")
    );
    let d = db
        .read(move |c| jkb_core::exec_delivery::get(c, id))
        .unwrap()
        .unwrap();
    assert_eq!(d.state, jkb_core::exec_delivery::DeliveryState::Waiting);
}

#[test]
fn status_wait_with_json_prints_only_the_final_view() {
    let db = Db::open_in_memory().unwrap();
    let (id, _) = requested(&db, "make");
    db.write_txn("t", move |c, m| {
        exec::decline(c, m, id, "no", jkb_core::mq::now_ms())
    })
    .unwrap();
    let (code, out, _) = status_waited(&db, id, true);
    assert_eq!(code, super::EXIT_DECLINED);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["state"], "declined");
    assert!(v["delivery_text"]
        .as_str()
        .unwrap()
        .contains(&format!("exec-{id} declined: no")));
}

/// A tool call's backend in session `s1`, as the container's hook would mint it.
fn s1_ticket(db: &Db) -> LocalBackend {
    use jkb_api::rbac::{Caller, Tickets};
    use serde_json::json;
    let tickets = std::sync::Arc::new(Tickets::default());
    let op = LocalBackend::new(db.clone()).with_tickets(std::sync::Arc::clone(&tickets));
    let call = |b: &LocalBackend, v: serde_json::Value| {
        b.call(serde_json::from_value(v).unwrap()).unwrap()
    };
    let container = match call(&op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let hook = LocalBackend::new(db.clone())
        .with_tickets(std::sync::Arc::clone(&tickets))
        .with_caller(Caller::Token(container));
    let ticket = match call(
        &hook,
        json!({ "op": "attest.mint", "session": "s1", "tool_use_id": "t1" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    LocalBackend::new(db.clone())
        .with_tickets(tickets)
        .with_caller(Caller::Token(ticket))
}

#[test]
fn withdraw_prints_the_request_and_exits_79_once_it_has_expired() {
    use clap::Parser as _;
    match crate::Cli::try_parse_from(["jkb", "exec", "withdraw", "exec-7"])
        .unwrap()
        .command
    {
        crate::Command::Exec {
            cmd: super::ExecCmd::Withdraw { id },
        } => assert_eq!(id, "exec-7"),
        _ => panic!("not an exec withdraw"),
    }

    let db = Db::open_in_memory().unwrap();
    let (_, view) = requested(&db, "make");
    let b = s1_ticket(&db);
    let mut out = Vec::new();
    assert_eq!(super::withdraw(&b, &view.id, false, &mut out).unwrap(), 0);
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.starts_with(&format!("{}  expired\n", view.id)),
        "{text}"
    );
    assert!(text.contains("expired  withdrawn"), "{text}");

    let mut out = Vec::new();
    assert_eq!(
        super::withdraw(&b, &view.id, true, &mut out).unwrap(),
        super::EXIT_EXPIRED,
        "already expired"
    );
    let shown: ExecView = serde_json::from_slice(&out).unwrap();
    assert_eq!(shown.expire_reason.as_deref(), Some("withdrawn"));

    // Run already: an error, not an exit code of its own.
    let (ran_id, ran_view) = requested(&db, "make check");
    ran(&db, ran_id, &[], Outcome::Exited, Some(0));
    let e = super::withdraw(&b, &ran_view.id, false, &mut Vec::new()).unwrap_err();
    assert!(e.to_string().contains("finished"), "{e}");
    // The operator declines instead.
    let (_, other) = requested(&db, "ls");
    let e = super::withdraw(
        &LocalBackend::new(db.clone()),
        &other.id,
        false,
        &mut Vec::new(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("decline"), "{e}");
}

/// A chain of three host steps, filed straight on the record, and its view.
fn chained(db: &Db) -> jkb_api::exec::chain::ChainView {
    let id = db
        .write_txn("t", move |c, m| {
            let step = |a: &str| exec::chain::StepAsk {
                target: ExecTarget::Host,
                dir: "/w".into(),
                dir_side: ExecTarget::Host,
                argv: vec![a.to_owned()],
                pin: None,
                timeout_ms: None,
                pin_mode: exec::PinMode::Filed,
            };
            let r = exec::chain::request(
                c,
                m,
                &Requester {
                    session: "s1".into(),
                    agent_type: None,
                    agent_id: None,
                    role: "coordinator".into(),
                    task: None,
                },
                &exec::chain::ChainAsk {
                    reason: String::new(),
                    steps: vec![step("one"), step("two"), step("three")],
                },
                jkb_core::mq::now_ms(),
            )?;
            exec::chain::approve(
                c,
                m,
                r.chain.id,
                "operator",
                None,
                &[],
                jkb_core::mq::now_ms(),
            )?;
            Ok(r.chain.id)
        })
        .unwrap();
    chain_view(db, id)
}

fn chain_view(db: &Db, id: i64) -> jkb_api::exec::chain::ChainView {
    match LocalBackend::new(db.clone())
        .call(Request::ExecChainStatus {
            id: exec::chain::wire_id(id),
        })
        .unwrap()
    {
        Response::ExecChain { chain } => chain,
        other => panic!("{other:?}"),
    }
}

fn chain_waited(db: &Db, id: i64) -> (i32, String, String) {
    let view = chain_view(db, id);
    let b = LocalBackend::new(db.clone());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = super::chain_wait(&b, &view, &mut out, &mut err, Duration::from_millis(1)).unwrap();
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn step_id(view: &jkb_api::exec::chain::ChainView, i: usize) -> i64 {
    exec::parse_id(&view.steps[i].id).unwrap()
}

#[test]
fn a_chain_s_wait_prints_each_step_in_order_and_exits_0() {
    let db = Db::open_in_memory().unwrap();
    let c = chained(&db);
    for (i, out) in [b"first\n", b"secnd\n", b"third\n"].iter().enumerate() {
        ran(&db, step_id(&c, i), &[*out], Outcome::Exited, Some(0));
    }
    let id = exec::chain::parse_id(&c.id).unwrap();
    let (code, out, err) = chain_waited(&db, id);
    assert_eq!(code, 0, "{err}");
    let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("{s:?} in {out}"));
    assert!(at("step 1/3") < at("first") && at("first") < at("step 2/3"));
    assert!(at("step 2/3") < at("secnd") && at("secnd") < at("step 3/3"));
    assert!(at("step 3/3") < at("third"));
    assert!(err.contains("every step exited 0"), "{err}");
}

#[test]
fn a_chain_s_wait_exits_with_the_stopping_step_s_code() {
    let db = Db::open_in_memory().unwrap();
    let c = chained(&db);
    ran(&db, step_id(&c, 0), &[b"ok\n"], Outcome::Exited, Some(0));
    ran(&db, step_id(&c, 1), &[b"boom\n"], Outcome::Exited, Some(3));
    let id = exec::chain::parse_id(&c.id).unwrap();
    let (code, out, err) = chain_waited(&db, id);
    assert_eq!(code, 3);
    assert!(
        !out.contains("step 3/3"),
        "the step never run is not followed: {out}"
    );
    assert!(err.contains("stopped at step 2"), "{err}");

    // An operator's stop before a step begins exits 77.
    let c = chained(&db);
    let id = exec::chain::parse_id(&c.id).unwrap();
    ran(&db, step_id(&c, 0), &[b"ok\n"], Outcome::Exited, Some(0));
    db.write_txn("t", move |cn, m| {
        exec::chain::stop(cn, m, id, jkb_core::mq::now_ms())
    })
    .unwrap();
    assert_eq!(chain_waited(&db, id).0, super::EXIT_DECLINED);
    assert_eq!(
        exit_code(&chain_view(&db, id).steps[2]),
        Some(super::EXIT_EXPIRED),
        "a step never run has an exit code"
    );
}

/// `jkb exec status` names a re-pinned run's filed pin and the verified base it ran on — and says
/// nothing of either for a request never re-pinned.
#[test]
fn status_prints_a_re_pinned_run_s_filed_pin_and_base() {
    let db = Db::open_in_memory().unwrap();
    let (_, mut view) = requested(&db, "jkb");
    let mut plain = Vec::new();
    print_view(&view, &mut plain).unwrap();
    let plain = String::from_utf8(plain).unwrap();
    assert!(
        !plain.contains("filed pin") && !plain.contains("re-pinned"),
        "{plain}"
    );
    let base = "c8".repeat(20);
    view.pin = Some(jkb_api::exec::Pin {
        head: base.clone(),
        changes: "09".repeat(32),
    });
    view.filed_pin = Some(jkb_api::exec::Pin {
        head: "62".repeat(20),
        changes: "25".repeat(32),
    });
    view.repin_base = Some(base.clone());
    let mut out = Vec::new();
    print_view(&view, &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains(&format!("pin      {base} + {}", "09".repeat(32))),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "filed pin {} + {}",
            "62".repeat(20),
            "25".repeat(32)
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("re-pinned onto verified {base}")),
        "{out}"
    );
}

/// A view of a landing admitted on `gate`, with nothing reported yet.
fn landing_view(db: &Db, gate: Option<jkb_types::Gate>) -> ExecView {
    let (_, mut view) = requested(db, "land");
    let mut l = jkb_types::exec::land::Landing::admitted(
        "jkb",
        "task/x",
        "fleet/next",
        "~/repos/jkb",
        &"1a".repeat(20),
        vec![],
    );
    l.gate = gate;
    view.land = Some(l);
    view
}

fn printed(view: &ExecView) -> String {
    let mut out = Vec::new();
    print_view(view, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// The index of the first line of `out` starting with `prefix`, or a failure naming it.
fn line_at(out: &str, prefix: &str) -> usize {
    out.lines()
        .position(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("no line starting {prefix:?} in:\n{out}"))
}

/// `jkb exec show` on a recorded landing prints its tier and the run that vouched for it before the
/// outcome, and the runner's detail after it.
#[test]
fn show_prints_a_recorded_landing_s_gate_check_run_and_detail() {
    let db = Db::open_in_memory().unwrap();
    let mut view = landing_view(&db, Some(jkb_types::Gate::Recorded));
    let l = view.land.as_mut().unwrap();
    l.check_run = Some(jkb_types::exec::land::LandCheckRun {
        id: 547,
        base: "9f".repeat(20),
    });
    l.outcome = Some("landed (exit 0)".into());
    l.detail = Some("landed: task/x -> fleet/next in 9s".into());
    let out = printed(&view);
    let gate = line_at(&out, "gate     recorded");
    let check = line_at(
        &out,
        &format!("check    run #547 (base {})", "9f".repeat(20)),
    );
    let queue = line_at(&out, "queue    landed (exit 0)");
    let detail = line_at(&out, "detail   landed: task/x -> fleet/next in 9s");
    assert!(gate < check && check < queue && queue < detail, "{out}");
}

/// A fast landing names its tier and no run; one admitted before tiers says it ran the full gate.
#[test]
fn show_prints_a_fast_or_untiered_landing_s_gate_without_a_check_line() {
    let db = Db::open_in_memory().unwrap();
    let fast = printed(&landing_view(&db, Some(jkb_types::Gate::Fast)));
    line_at(&fast, "gate     fast");
    assert!(!fast.lines().any(|l| l.starts_with("check")), "{fast}");
    let old = printed(&landing_view(&db, None));
    line_at(&old, "gate     full (no tier was recorded at admission)");
    assert!(!old.lines().any(|l| l.starts_with("check")), "{old}");
}

/// A recorded landing that names no run (a corrupt row: admission refuses it) shows the gap.
#[test]
fn show_names_a_recorded_landing_s_missing_check_run() {
    let db = Db::open_in_memory().unwrap();
    let out = printed(&landing_view(&db, Some(jkb_types::Gate::Recorded)));
    line_at(
        &out,
        "check    none named (a recorded landing should name one)",
    );
}

/// A detail is stored text: a newline or a terminal control in it is escaped onto its one line, so
/// it cannot write a line of the view of its own.
#[test]
fn show_escapes_a_landing_s_detail_onto_one_line() {
    let db = Db::open_in_memory().unwrap();
    let mut view = landing_view(&db, Some(jkb_types::Gate::Full));
    view.land.as_mut().unwrap().detail = Some("ejected\nrecorded task:forged\u{1b}[2J".into());
    let out = printed(&view);
    let detail = out.lines().nth(line_at(&out, "detail   ")).unwrap();
    assert!(
        detail.contains("ejected") && detail.contains("forged"),
        "{out}"
    );
    assert!(!out.contains('\u{1b}'), "{out}");
    assert!(!out.lines().any(|l| l.starts_with("recorded")), "{out}");
}

/// A landing still queued or running prints its admission facts but no outcome or detail.
#[test]
fn show_prints_no_queue_or_detail_before_a_landing_ends() {
    let db = Db::open_in_memory().unwrap();
    let out = printed(&landing_view(&db, Some(jkb_types::Gate::Fast)));
    line_at(&out, "gate     fast");
    assert!(
        !out.lines()
            .any(|l| l.starts_with("queue") || l.starts_with("detail")),
        "{out}"
    );
}

/// A real `jkb serve` over a database on disk, its token in a file, as the host runs it — and
/// restartable on the same port, which writes a new token over the old. It holds its port-0
/// listener for its whole life and serves each start on a copy, so a restart can never lose the
/// port to another test's bind or connect in the gap between two daemons.
struct Daemon {
    _dir: tempfile::TempDir,
    db: Db,
    token: std::path::PathBuf,
    handle: Option<jkb_daemon::server::Handle>,
    listener: std::net::TcpListener,
}

impl Daemon {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("jkb.db")).unwrap();
        let token = dir.path().join("daemon/token");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let handle = Self::start(&db, &token, &listener);
        Self {
            _dir: dir,
            db,
            token,
            handle: Some(handle),
            listener,
        }
    }

    fn addr(&self) -> std::net::SocketAddr {
        self.listener.local_addr().unwrap()
    }

    /// Serve on a copy of `listener`, which stays open when this daemon shuts down.
    fn start(
        db: &Db,
        token: &Path,
        listener: &std::net::TcpListener,
    ) -> jkb_daemon::server::Handle {
        let cfg = jkb_daemon::server::ServeConfig::new(
            listener.local_addr().unwrap(),
            token.to_path_buf(),
        );
        jkb_daemon::server::spawn_listening(db.clone(), listener.try_clone().unwrap(), &cfg)
            .unwrap()
    }

    /// Stop it and start another on its port, which rotates the token.
    fn restart(&mut self) {
        let before = self.token_now();
        self.handle.take().unwrap().shutdown().unwrap();
        let handle = Self::start(&self.db, &self.token, &self.listener);
        assert_eq!(handle.addr, self.addr(), "the restart serves the held port");
        self.handle = Some(handle);
        assert_ne!(before, self.token_now(), "each start rotates the token");
    }

    fn token_now(&self) -> String {
        std::fs::read_to_string(&self.token).unwrap()
    }

    /// A client authenticating with the token file, re-read on a refusal.
    fn client(&self) -> jkb_daemon::client::RemoteBackend {
        jkb_daemon::client::RemoteBackend::new(
            &format!("http://{}", self.addr()),
            self.token.clone(),
        )
        .unwrap()
    }

    fn call(b: &dyn Backend, v: &serde_json::Value) -> Response {
        b.call(serde_json::from_value(v.clone()).unwrap())
            .unwrap_or_else(|e| panic!("{v}: {e:?}"))
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.shutdown();
        }
    }
}

/// `jkb exec status <id> --wait` on its own thread, through `client`: its result, and its stdout.
fn status_waiting(
    client: jkb_daemon::client::RemoteBackend,
    id: String,
) -> std::thread::JoinHandle<(anyhow::Result<i32>, String)> {
    std::thread::spawn(move || {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = super::status_wait(&client, &id, false, &mut out, &mut err);
        (code, String::from_utf8(out).unwrap())
    })
}

/// Long enough for a waiter to have read the topic and settled into following it.
const SETTLED: Duration = Duration::from_millis(300);

/// `jkb serve` restarts while a client waits on a request: the waiter's token is refused, it re-reads
/// the rotated one from the same file, and goes on to the request's end — which it prints and exits
/// with, as if nothing had happened.
#[test]
fn a_wait_carries_on_across_a_jkb_serve_restart_with_the_rotated_token() {
    let mut d = Daemon::new();
    let (id, view) = requested(&d.db, "make");
    let waiter = status_waiting(d.client(), view.id.clone());
    std::thread::sleep(SETTLED);
    d.restart();
    std::thread::sleep(SETTLED);
    ran(
        &d.db,
        id,
        &[b"after the restart\n"],
        Outcome::Exited,
        Some(4),
    );
    let (code, out) = waiter.join().unwrap();
    assert_eq!(code.unwrap(), 4);
    assert_eq!(out, "after the restart\n");
}

/// The token file never yields a token the new daemon accepts: the waiter re-reads it once per call,
/// is refused again, and stops at once — never retrying in a loop — saying so, and that the request
/// is still recorded.
#[test]
fn a_wait_whose_re_read_token_is_refused_too_stops_and_says_why() {
    let mut d = Daemon::new();
    let (_, view) = requested(&d.db, "make");
    let waiter = status_waiting(d.client(), view.id.clone());
    std::thread::sleep(SETTLED);
    d.restart();
    // Not what the new daemon wrote: a file the waiter can re-read but never get past.
    jkb_daemon::token::write(&d.token, &"f".repeat(64)).unwrap();
    let refused_from = std::time::Instant::now();
    let (code, _) = waiter.join().unwrap();
    let e = format!("{:#}", code.unwrap_err());
    assert!(
        refused_from.elapsed() < Duration::from_secs(10),
        "refused, so not waited out: {:?}",
        refused_from.elapsed()
    );
    assert!(
        e.contains(&format!(
            "stopped waiting for {}; it is still recorded",
            view.id
        )),
        "{e}"
    );
    assert!(e.contains("missing or wrong bearer token"), "{e}");
    assert!(
        e.contains(&format!(
            "the token file {} was re-read, and its token was refused too",
            d.token.display()
        )),
        "{e}"
    );
}

/// A tool call's ticket is not re-read — it is no file's — and it dies with its call or at its
/// backstop, while the request goes on. The waiter stops saying exactly that, not that jkb serve
/// rotated a token.
#[test]
fn a_wait_whose_ticket_dies_says_how_tickets_die() {
    let d = Daemon::new();
    let op = d.client();
    let Response::Granted {
        token: container, ..
    } = Daemon::call(&op, &serde_json::json!({ "op": "role.rotate_container" }))
    else {
        panic!("rotated")
    };
    let hook = d.client().with_token(container);
    let Response::Ticket { token: ticket } = Daemon::call(
        &hook,
        &serde_json::json!({ "op": "attest.mint", "session": "s1", "tool_use_id": "t1" }),
    ) else {
        panic!("ticket")
    };
    let (_, view) = requested(&d.db, "make");
    let waiter = status_waiting(d.client().with_token(ticket), view.id.clone());
    std::thread::sleep(SETTLED);
    Daemon::call(
        &hook,
        &serde_json::json!({ "op": "attest.release", "session": "s1", "tool_use_id": "t1" }),
    );
    let (code, _) = waiter.join().unwrap();
    let e = format!("{:#}", code.unwrap_err());
    assert!(
        e.contains(&format!(
            "stopped waiting for {}; it is still recorded",
            view.id
        )),
        "{e}"
    );
    assert!(e.contains(&jkb_api::rbac::dead_ticket()), "{e}");
    assert!(!e.contains("rotated each time jkb serve starts"), "{e}");
}
