//! `jkb serve` and `RemoteBackend` over real loopback TCP — the path the dev container's `jkb` will
//! take to the host, minus the container. Runs on Linux CI.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use jkb_api::{Backend, ErrorCode, Request, Response, SpecInput};
use jkb_core::Db;
use jkb_daemon::client::RemoteBackend;
use jkb_daemon::server::{spawn, spawn_listening, ServeConfig, ServeError};
use serde_json::json;

struct Fixture {
    _dir: tempfile::TempDir,
    db: Db,
    token: PathBuf,
    handle: Option<jkb_daemon::server::Handle>,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(tune: impl FnOnce(&mut ServeConfig)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("jkb.db")).unwrap();
        // The repo `t` the requests' homes name is one this knowledge base knows.
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let token = dir.path().join("daemon/token");
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let mut cfg = ServeConfig::new(addr, token.clone());
        tune(&mut cfg);
        let handle = spawn(db.clone(), &cfg).unwrap();
        let base = format!("http://{}", handle.addr);
        Self {
            _dir: dir,
            db,
            token,
            handle: Some(handle),
            base,
        }
    }

    fn client(&self) -> RemoteBackend {
        RemoteBackend::new(&self.base, self.token.clone()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.shutdown();
        }
    }
}

fn topic_and_group(b: &dyn Backend) {
    b.call(Request::MqTopicCreate {
        topic: "t".into(),
        spec: SpecInput::default(),
    })
    .unwrap();
    b.call(Request::MqGroupCreate {
        topic: "t".into(),
        group: "g".into(),
        from_start: true,
    })
    .unwrap();
}

fn send(b: &dyn Backend, n: i64) -> i64 {
    match b
        .call(Request::MqSend {
            topic: "t".into(),
            key: "k".into(),
            kind: "k.m".into(),
            payload: json!(n),
            ttl_ms: None,
            producer: "test".into(),
        })
        .unwrap()
    {
        Response::Sent { seq } => seq,
        other => panic!("{other:?}"),
    }
}

#[test]
fn operations_round_trip_over_http_exactly_as_they_do_locally() {
    let f = Fixture::new();
    let c = f.client();
    topic_and_group(&c);
    let seq = send(&c, 7);
    let Response::Messages { messages } = c
        .call(Request::MqPoll {
            topic: "t".into(),
            group: "g".into(),
            max: 10,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected messages")
    };
    assert_eq!(
        (messages[0].seq, messages[0].payload.clone()),
        (seq, json!(7))
    );
    assert_eq!(
        c.call(Request::MqAck {
            topic: "t".into(),
            group: "g".into(),
            seq
        })
        .unwrap(),
        Response::Position { position: seq }
    );
    // A refusal keeps its code across the wire.
    let err = c
        .call(Request::MqAck {
            topic: "t".into(),
            group: "nope".into(),
            seq,
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NoSuchGroup);
    let hello = c.hello().unwrap();
    assert_eq!(hello["protocol"], 1);
    assert_eq!(
        hello["schema_version"],
        jkb_core::supported_schema_version()
    );
    assert!(hello["ops"].as_array().unwrap().contains(&json!("mq.send")));
}

#[test]
fn a_long_poll_is_woken_by_a_send_rather_than_waiting_out_its_timeout() {
    // The floor is pushed out past the test, so ONLY the send's wake-up can deliver in time.
    //
    // What this does NOT pin: the narrow race `enable()` in `serve_op` closes — a send landing
    // between the poll's read and its wait. The 300 ms sleep puts the send well inside the wait, and
    // no sleep can place it in a window of microseconds; deleting `enable()` leaves this green. The
    // floor bounds that miss at 250 ms in production.
    let f = Fixture::with(|cfg| cfg.poll_floor = Duration::from_mins(1));
    let c = f.client().with_poll_wait(Duration::from_secs(20));
    topic_and_group(&c);
    let base = f.base.clone();
    let token = f.token.clone();
    let sender = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        send(&RemoteBackend::new(&base, token).unwrap(), 1)
    });
    let started = Instant::now();
    let Response::Messages { messages } = c
        .call(Request::MqPoll {
            topic: "t".into(),
            group: "g".into(),
            max: 10,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected messages")
    };
    let seq = sender.join().unwrap();
    assert_eq!(
        messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![seq]
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "woken by the send, not the 20 s wait: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_message_written_outside_the_daemon_wakes_a_long_poll_within_the_floor() {
    // The host CLI opens the database directly, so the daemon's own send notification never fires
    // for it; the 250 ms floor is what delivers it.
    let f = Fixture::new();
    let c = f.client().with_poll_wait(Duration::from_secs(20));
    topic_and_group(&c);
    let direct = jkb_api::LocalBackend::new(f.db.clone());
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        send(&direct, 2)
    });
    let started = Instant::now();
    let Response::Messages { messages } = c
        .call(Request::MqPoll {
            topic: "t".into(),
            group: "g".into(),
            max: 10,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected messages")
    };
    writer.join().unwrap();
    assert_eq!(messages.len(), 1);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_wrong_or_missing_token_is_unauthorized_and_a_rotated_one_is_picked_up() {
    let f = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let wrong = dir.path().join("token");
    std::fs::write(&wrong, "0000").unwrap();
    let c = RemoteBackend::new(&f.base, wrong).unwrap();
    let err = c.call(Request::MqInspect {}).unwrap_err();
    assert_eq!(err.code, ErrorCode::Unauthorized);

    let missing = RemoteBackend::new(&f.base, dir.path().join("absent")).unwrap();
    assert_eq!(
        missing.call(Request::MqInspect {}).unwrap_err().code,
        ErrorCode::Unavailable
    );

    // Rotation: daemon B writes a NEW token over A's file. A client that read the file before the
    // rotation holds A's token; on 401 it re-reads the file once and carries on.
    let token_a = std::fs::read_to_string(&f.token).unwrap();
    let b = spawn(
        f.db.clone(),
        &ServeConfig::new("127.0.0.1:0".parse().unwrap(), f.token.clone()),
    )
    .unwrap();
    let token_b = std::fs::read_to_string(&f.token).unwrap();
    assert_ne!(token_a, token_b, "each start rotates the token");
    jkb_daemon::token::write(&f.token, &token_a).unwrap();
    let client_b = RemoteBackend::new(&format!("http://{}", b.addr), f.token.clone()).unwrap();
    let stale = client_b.call(Request::MqInspect {}).unwrap_err();
    assert_eq!(
        stale.code,
        ErrorCode::Unauthorized,
        "a stale token, still stale on re-read, is refused (once — not retried in a loop)"
    );
    assert!(
        stale.message.contains(&format!(
            "the token file {} holds no newer token to retry with",
            f.token.display()
        )),
        "the refusal says the one source it re-reads had nothing newer: {stale:?}"
    );
    // A newer token that is wrong too: re-read, sent once, and its refusal is the answer.
    jkb_daemon::token::write(&f.token, &"f".repeat(64)).unwrap();
    let wrong = client_b.call(Request::MqInspect {}).unwrap_err();
    assert_eq!(wrong.code, ErrorCode::Unauthorized);
    assert!(
        wrong
            .message
            .contains("was re-read, and its token was refused too"),
        "{wrong:?}"
    );
    jkb_daemon::token::write(&f.token, &token_b).unwrap();
    client_b
        .call(Request::MqInspect {})
        .expect("the cached stale token is replaced after the 401");
    b.shutdown().unwrap();
}

/// A start a second ago: an allocated row's finish key lives a day from its start.
fn just_now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    jkb_types::check::utc_timestamp(u64::try_from(now).unwrap() - 1000)
}

fn check_begin() -> Request {
    serde_json::from_value(json!({
        "op": "check.begin", "repo": "t", "command": "true", "commit_sha": "ab".repeat(20),
        "tree": "cd".repeat(20), "started_at": just_now(), "clean_before": true,
    }))
    .unwrap()
}

fn check_finish_body() -> serde_json::Value {
    json!({ "op": "check.finish", "outcome": "pass", "exit_code": 0, "clean_after": true })
}

fn finished_runs(db: &Db) -> usize {
    let commit = "ab".repeat(20);
    db.read(move |c| {
        jkb_core::check_run::show(c, "t", &[jkb_core::check_run::Selector::Commit(&commit)])
    })
    .unwrap()
    .len()
}

/// A check run's finish key authenticates while its row is running, and not once it has filled it:
/// an unknown or a spent one is refused at the door, with the text that says what to do.
#[test]
fn a_finish_key_authenticates_only_while_its_row_is_running() {
    let f = Fixture::new();
    let finish = || -> Request { serde_json::from_value(check_finish_body()).unwrap() };
    let Response::CheckBegun { token } = f.client().call(check_begin()).unwrap() else {
        panic!("expected a finish key")
    };
    assert!(token.starts_with(jkb_api::rbac::CHECK_RECORD_PREFIX));
    let as_key = |token: String| {
        RemoteBackend::new(&f.base, PathBuf::new())
            .unwrap()
            .with_token(token)
    };
    for unknown in [
        format!("{}{}", jkb_api::rbac::CHECK_RECORD_PREFIX, "0".repeat(64)),
        format!(
            "{}999_{}",
            jkb_api::rbac::CHECK_RECORD_PREFIX,
            "0".repeat(64)
        ),
    ] {
        let e = as_key(unknown).call(finish()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Unauthorized, "{e:?}");
        assert!(e.message.contains("spent, expired or wrong"), "{e:?}");
    }
    assert!(matches!(
        as_key(token.clone()).call(finish()).unwrap(),
        Response::CheckRecorded { .. }
    ));
    let e = as_key(token).call(finish()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized, "spent: {e:?}");
    assert!(
        e.message.contains("drops it for jkb serve to collect"),
        "{e:?}"
    );
}

/// The failure this pins: a `jkb serve` restart between a run's begin and its finish lost the
/// in-memory credential, so the run went unrecorded. The key's hash is the row's now: a new daemon on
/// the same database finishes the run with the key the old one minted.
#[test]
fn a_finish_survives_a_daemon_restart() {
    let mut f = Fixture::new();
    let Response::CheckBegun { token } = f.client().call(check_begin()).unwrap() else {
        panic!("expected a finish key")
    };
    f.handle.take().unwrap().shutdown().unwrap();
    let cfg = ServeConfig::new("127.0.0.1:0".parse().unwrap(), f.token.clone());
    let b = spawn(f.db.clone(), &cfg).unwrap();
    f.base = format!("http://{}", b.addr);
    f.handle = Some(b);
    let (status, body) = post(&f, &token, Some("k-after"), &check_finish_body());
    assert_eq!(status, 200, "{body}");
    assert_eq!(finished_runs(&f.db), 1);
}

/// `post`, and whether the answer closed the connection.
fn post_closing(
    f: &Fixture,
    token: &str,
    key: &str,
    body: &serde_json::Value,
) -> (u16, String, bool) {
    let resp = reqwest::blocking::Client::new()
        .post(format!("{}{}", f.base, jkb_daemon::server::KEYED_PATH))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .body(body.to_string())
        .send()
        .unwrap();
    let close = resp
        .headers()
        .get("connection")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"close"));
    (resp.status().as_u16(), resp.text().unwrap(), close)
}

/// The failure this pins: the first `check.finish` spent its key while it ran, so a keyed resend of
/// that same finish — its answer lost to a stalled proxy — was refused 401, and the client printed
/// "not recorded" for a run that was. The resend is now answered from the first attempt's record,
/// replay-only: nothing runs, one row, and the connection closes after it.
#[test]
fn a_keyed_resend_of_a_spent_finish_is_replayed() {
    let f = Fixture::new();
    let Response::CheckBegun { token } = f.client().call(check_begin()).unwrap() else {
        panic!("expected a finish key")
    };
    let first = post_closing(&f, &token, "k1", &check_finish_body());
    assert_eq!(first.0, 200, "{first:?}");
    let again = post_closing(&f, &token, "k1", &check_finish_body());
    assert_eq!((again.0, &again.1), (200, &first.1), "replayed");
    assert!(again.2, "a replay-only answer closes its connection");
    assert_eq!(finished_runs(&f.db), 1);
    // A key never recorded under this token is the bearer's refusal, unread.
    let other = post_closing(&f, &token, "k2", &check_finish_body());
    assert_eq!(other.0, 401, "{other:?}");
    assert!(other.1.contains("spent, expired or wrong"), "{other:?}");
    // The same body under another key is a different request.
    let mismatch = post_closing(
        &f,
        &token,
        "k1",
        &json!({ "op": "check.finish", "outcome": "fail", "exit_code": 1, "clean_after": true }),
    );
    assert_eq!(mismatch.0, 400, "{mismatch:?}");
}

/// Replay-only never runs anything: with answers kept for no time at all, the record is there for
/// the admission and gone for the peek, and the resend gets the bearer's refusal, not a run.
#[test]
fn a_replay_only_resend_whose_record_expired_runs_nothing() {
    let f = Fixture::with(|cfg| cfg.idempotency_ttl = Duration::ZERO);
    let Response::CheckBegun { token } = f.client().call(check_begin()).unwrap() else {
        panic!("expected a finish key")
    };
    assert_eq!(post(&f, &token, Some("k1"), &check_finish_body()).0, 200);
    let again = post_closing(&f, &token, "k1", &check_finish_body());
    assert_eq!(again.0, 401, "{again:?}");
    assert_eq!(finished_runs(&f.db), 1);
}

/// A grant is never admitted replay-only: once revoked, its recorded answers are not replayed.
#[test]
fn a_revoked_grant_replays_nothing() {
    let f = Fixture::new();
    let root = root_token(&f);
    let (status, body) = post(
        &f,
        &root,
        None,
        &json!({ "op": "role.grant", "role": "coordinator", "agent": "c-1" }),
    );
    assert_eq!(status, 200, "{body}");
    let granted: serde_json::Value = serde_json::from_str(&body).unwrap();
    let (grant, id) = (
        granted["token"].as_str().unwrap().to_owned(),
        granted["grant"]["id"].as_i64().unwrap(),
    );
    let whoami = json!({ "op": "role.whoami" });
    assert_eq!(post(&f, &grant, Some("g1"), &whoami).0, 200);
    let (status, body) = post(&f, &root, None, &json!({ "op": "role.revoke", "id": id }));
    assert_eq!(status, 200, "{body}");
    // A refused call evicts the grant from the door's cache, so the revocation is seen there.
    assert_eq!(post(&f, &grant, None, &whoami).0, 401);
    // Its recorded answer is not replayed: replay-only admits a ticket or a finish key, never a
    // grant.
    let again = post(&f, &grant, Some("g1"), &whoami);
    assert_eq!(again.0, 401, "{again:?}");
}

/// A poller that opens every watch at once, for a fixed episode, and calls no forge.
struct FakeWatches;

impl jkb_api::ci_poll::CiPoll for FakeWatches {
    fn attach(&self, _db: &Db) {}
    fn watch(
        &self,
        _db: &Db,
        _ask: &jkb_api::ci_poll::WatchAsk,
    ) -> Result<jkb_api::ci_poll::WatchOpened, String> {
        Ok(jkb_api::ci_poll::WatchOpened {
            opened_at: 1_000,
            expires_at: 1_000 + 7_200_000,
        })
    }
    fn watch_view(&self, _repo: &str, _commit: &str) -> Option<jkb_api::ci_poll::WatchView> {
        // Open: a read that saw it closed or gone would be the credential's last.
        Some(jkb_api::ci_poll::WatchView {
            open: true,
            ..jkb_api::ci_poll::WatchView::default()
        })
    }
    fn poll_now(&self, _db: &Db, _r: &str, _b: &str, _p: &str) -> Result<(), String> {
        Ok(())
    }
    fn status(&self, _repo: &str, _branch: &str) -> jkb_api::ci_poll::PollStatus {
        jkb_api::ci_poll::PollStatus::default()
    }
    fn origin(&self, _db: &Db, _repo: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// A CI watch credential authenticates at the door, and reads its own commit's `ci.state` and
/// nothing else: not another commit, not another op, not another `ci.watch`. An unknown one is
/// refused before any op runs.
#[test]
fn a_watch_credential_reads_its_own_commit_and_nothing_else() {
    let f = Fixture::with(|cfg| {
        cfg.ci_poll = Some(jkb_api::ci_poll::CiPollHook(std::sync::Arc::new(
            FakeWatches,
        )));
    });
    let commit = "ab".repeat(20);
    let watch = |commit: &str| Request::CiWatch {
        repo: "t".into(),
        commit: commit.to_owned(),
        branch: None,
    };
    let state = |commit: &str| Request::CiState {
        repo: "t".into(),
        commit: commit.to_owned(),
    };
    let Response::CiWatching {
        credential,
        opened_at,
        expires_at,
    } = f.client().call(watch(&commit)).unwrap()
    else {
        panic!("expected a watch credential")
    };
    assert!(credential.starts_with(jkb_api::rbac::CI_WATCH_PREFIX));
    assert_eq!((opened_at, expires_at), (1_000, 7_201_000));
    let Response::CiWatching {
        credential: again, ..
    } = f.client().call(watch(&commit)).unwrap()
    else {
        panic!("expected a watch credential")
    };
    assert_eq!(
        again, credential,
        "a re-watch gets back the same credential"
    );
    let as_credential = RemoteBackend::new(&f.base, PathBuf::new())
        .unwrap()
        .with_token(credential.clone());
    assert!(matches!(
        as_credential.call(state(&commit)).unwrap(),
        Response::CiCommit { .. }
    ));
    assert!(matches!(
        as_credential
            .call(state(&commit.to_ascii_uppercase()))
            .unwrap(),
        Response::CiCommit { .. }
    ));
    for refused in [
        state(&"cd".repeat(20)),
        watch(&commit),
        Request::MqInspect {},
        Request::CheckShow {
            repo: "t".into(),
            commit: Some(commit.clone()),
            tree: None,
        },
    ] {
        let op = refused.op();
        assert_eq!(
            as_credential.call(refused).unwrap_err().code,
            ErrorCode::Forbidden,
            "{op}"
        );
    }
    let unknown = RemoteBackend::new(&f.base, PathBuf::new())
        .unwrap()
        .with_token(format!(
            "{}{}",
            jkb_api::rbac::CI_WATCH_PREFIX,
            "0".repeat(64)
        ));
    assert_eq!(
        unknown.call(state(&commit)).unwrap_err().code,
        ErrorCode::Unauthorized
    );
}

#[test]
fn an_unspecified_address_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    // The repo `t` the requests' homes name is one this knowledge base knows.
    db.write_txn("t", |c, m| {
        jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
    })
    .unwrap();
    for addr in ["0.0.0.0:0", "[::]:0"] {
        let err = spawn(
            db.clone(),
            &ServeConfig::new(addr.parse().unwrap(), dir.path().join("t")),
        )
        .err()
        .expect("refused");
        assert!(matches!(err, ServeError::Unspecified(_)), "{err}");
    }
}

/// A listener the caller holds is never closed between two daemons, so nothing else can take its
/// port in the gap a shutdown-then-rebind leaves open: the gap the exec wait tests' restarts lost
/// their port in, to another test's bind or outgoing connect.
#[test]
fn a_held_listener_keeps_its_port_across_a_restart() {
    let f = Fixture::new();
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = held.local_addr().unwrap();
    let cfg = ServeConfig::new(addr, f.token.clone());
    let a = spawn_listening(f.db.clone(), held.try_clone().unwrap(), &cfg).unwrap();
    assert_eq!(a.addr, addr, "the daemon serves on the held socket");
    let token_a = std::fs::read_to_string(&f.token).unwrap();
    let base = format!("http://{addr}");
    RemoteBackend::new(&base, f.token.clone())
        .unwrap()
        .call(Request::MqInspect {})
        .expect("the first daemon answers an authenticated call");
    a.shutdown().unwrap();

    let rebind =
        std::net::TcpListener::bind(addr).expect_err("the port was free between the two daemons");
    assert_eq!(
        rebind.kind(),
        std::io::ErrorKind::AddrInUse,
        "between the daemons the held socket still owns the port: {rebind}"
    );

    let b = spawn_listening(f.db.clone(), held.try_clone().unwrap(), &cfg).unwrap();
    assert_eq!(b.addr, addr, "the second daemon serves at the same address");
    let token_b = std::fs::read_to_string(&f.token).unwrap();
    assert_ne!(token_a, token_b, "each start rotates the token");
    RemoteBackend::new(&base, f.token.clone())
        .unwrap()
        .call(Request::MqInspect {})
        .expect("the second daemon answers with the new token at the same address");
    b.shutdown().unwrap();
}

/// A held socket gets the refusal an address to bind gets: serving on one bound to every interface
/// would expose the knowledge base as `spawn` on `0.0.0.0` would.
#[test]
fn a_held_listener_on_an_unspecified_address_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    let token = dir.path().join("daemon/token");
    let mut refused = 0;
    for addr in ["0.0.0.0:0", "[::]:0"] {
        // A host without IPv6 cannot bind `::`; the IPv4 case still holds the rule.
        let Ok(held) = std::net::TcpListener::bind(addr) else {
            continue;
        };
        let err = spawn_listening(
            db.clone(),
            held,
            &ServeConfig::new("127.0.0.1:0".parse().unwrap(), token.clone()),
        )
        .err()
        .expect("refused");
        assert!(matches!(err, ServeError::Unspecified(_)), "{err}");
        refused += 1;
    }
    assert!(refused > 0, "no unspecified address could be bound to test");
    assert!(
        !token.exists(),
        "a token was written for a daemon that refused to serve"
    );
}

// The Mac failure of 2026-09-14: something else held the port, and the daemon said only "Address
// already in use". The refusal must name the port and how to find the holder — and write no token,
// or a client would find a fresh token with no daemon behind it.
#[test]
fn a_port_held_by_another_process_is_named_with_how_to_find_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    // The repo `t` the requests' homes name is one this knowledge base knows.
    db.write_txn("t", |c, m| {
        jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
    })
    .unwrap();
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = holder.local_addr().unwrap();
    let token = dir.path().join("daemon/token");
    let err = spawn(db, &ServeConfig::new(addr, token.clone()))
        .err()
        .expect("refused");
    assert!(
        matches!(err, ServeError::AddrInUse(a) if a == addr),
        "{err}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains(&format!("lsof -nP -iTCP:{} -sTCP:LISTEN", addr.port())),
        "{msg}"
    );
    assert!(
        !token.exists(),
        "a token was written with no daemon behind it"
    );

    // ...and a daemon that opens its own database must not open it first: under a supervisor that
    // restarts it for as long as the port is held, that is a migration attempt per restart.
    let opens = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = opens.clone();
    let path = dir.path().join("jkb.db");
    let opener: jkb_daemon::server::Opener = Box::new(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Db::open(&path).map_err(jkb_api::ApiError::from)
    });
    let err = jkb_daemon::server::spawn_opening(opener, &ServeConfig::new(addr, token.clone()))
        .err()
        .expect("refused");
    assert!(matches!(err, ServeError::AddrInUse(_)), "{err}");
    assert_eq!(
        opens.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the database was opened by a daemon that could not listen"
    );
}

#[test]
fn raw_http_is_held_to_the_same_rules() {
    let f = Fixture::new();
    let token = std::fs::read_to_string(&f.token).unwrap();
    // No connection pooling: the 413 below closes its connection mid-upload, and a pooled client
    // would send the NEXT request down that dead connection and fail on the transport, not the rule.
    let http = reqwest::blocking::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();
    let post = |body: String| {
        http.post(format!("{}/v1/op", f.base))
            .bearer_auth(token.trim())
            .header("content-type", "application/json")
            .body(body)
            .send()
            .unwrap()
    };
    // An unknown field or op is refused, not ignored.
    let r = post(json!({ "op": "mq.inspect", "filter": "x" }).to_string());
    assert_eq!(r.status(), 400);
    assert_eq!(
        r.json::<serde_json::Value>().unwrap()["code"],
        "bad_request"
    );
    let r = post(json!({ "op": "fs.read", "path": "/etc/passwd" }).to_string());
    assert_eq!(r.status(), 400);
    // An oversized body is refused before it is parsed.
    let r = post("x".repeat(2 * 1024 * 1024));
    assert_eq!(r.status(), 413);
    // No token at all — and the connection is closed after the refusal, so an unauthenticated client
    // cannot keep a slot by sending refused requests down one kept-alive connection.
    let r = http
        .post(format!("{}/v1/op", f.base))
        .body("{}")
        .send()
        .unwrap();
    assert_eq!(r.status(), 401);
    assert_eq!(
        r.headers().get("connection").map(|v| v.to_str().unwrap()),
        Some("close")
    );
    // No such endpoint.
    let r = http
        .get(format!("{}/etc/passwd", f.base))
        .bearer_auth(token.trim())
        .send()
        .unwrap();
    assert_eq!(r.status(), 400);
}

/// An oversized body is read to its end — to a bound — before the 413 is answered. Answering first
/// closed a socket with the upload unread, and the reset that sends can make the client's kernel drop
/// the 413 unread: `raw_http_is_held_to_the_same_rules` failed that way on macOS under load.
#[test]
fn an_oversized_body_is_drained_before_the_refusal() {
    use std::io::{Read as _, Write as _};
    let f = Fixture::new();
    let token = std::fs::read_to_string(&f.token).unwrap();
    let addr = f.base.trim_start_matches("http://").to_owned();
    let mut sock = std::net::TcpStream::connect(&addr).unwrap();
    let len = 2 * jkb_daemon::MAX_BODY_BYTES;
    write!(
        sock,
        "POST /v1/op HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {}\r\n\
         content-type: application/json\r\ncontent-length: {len}\r\n\r\n",
        token.trim()
    )
    .unwrap();
    let most = len * 3 / 4;
    sock.write_all(&vec![b'x'; most]).unwrap();
    // Past the limit, but the body is not all here: no answer yet.
    sock.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut early = [0u8; 1];
    let premature = sock.read(&mut early);
    assert!(
        premature.is_err(),
        "the refusal went out with the upload unread: {premature:?}"
    );
    sock.write_all(&vec![b'x'; len - most]).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut head = [0u8; 12];
    sock.read_exact(&mut head).unwrap();
    assert_eq!(&head, b"HTTP/1.1 413", "{}", String::from_utf8_lossy(&head));
}

#[test]
fn a_database_migrated_past_this_build_is_refused() {
    let f = Fixture::new();
    let c = f.client();
    assert!(
        c.schema_newer_clears(),
        "setup.sh restarts a daemon on the newer jkb, so its subscribers wait for that"
    );
    let future = jkb_core::supported_schema_version() + 1;
    f.db.write_txn("test", move |conn, _| {
        conn.execute(
            "INSERT INTO refinery_schema_history (version, name, applied_on, checksum) \
                 VALUES (?1, 'from_the_future', '2030-01-01T00:00:00Z', '0')",
            [future],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        c.call(Request::MqInspect {}).unwrap_err().code,
        ErrorCode::SchemaNewer
    );
    let sent = c.call(Request::MqSend {
        topic: "t".into(),
        key: "k".into(),
        kind: "k.m".into(),
        payload: json!(1),
        ttl_ms: None,
        producer: "test".into(),
    });
    assert_eq!(sent.unwrap_err().code, ErrorCode::SchemaNewer);
}

#[test]
fn an_unreachable_daemon_is_remembered_briefly_across_clients() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    jkb_daemon::token::write(&token, "t").unwrap();
    let marker = dir.path().join("unreachable");
    // Nothing listens on this port, and nothing else can take it while `refusing` holds it.
    let refusing = RefusingPort::new();
    let base = format!("http://127.0.0.1:{}", refusing.port());
    let c = RemoteBackend::new(&base, token.clone())
        .unwrap()
        .with_down_marker(marker.clone());
    assert_eq!(
        c.call(Request::MqInspect {}).unwrap_err().code,
        ErrorCode::Unavailable
    );
    assert!(marker.exists(), "a failed connect is remembered");
    let started = Instant::now();
    let other = RemoteBackend::new(&base, token)
        .unwrap()
        .with_down_marker(marker);
    let err = other.call(Request::MqInspect {}).unwrap_err();
    assert_eq!(err.code, ErrorCode::Unavailable);
    assert!(err.message.contains("less than"), "{}", err.message);
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "no second connect attempt"
    );
}

/// A loopback port that refuses every connect and that no other process can take: a socket bound to
/// it and not listening, held until dropped or [`RefusingPort::listen`]. On Linux a connect to a
/// bound, non-listening TCP port is answered with a reset (`ECONNREFUSED`), exactly as for a port
/// nobody holds, and the bind keeps another `bind` (without `SO_REUSEADDR`) or an outgoing connect's
/// ephemeral port off it.
///
/// This replaced binding a listener on port 0 and releasing it: the port was free until the test
/// bound it again ~120 ms later, and under a loaded parallel run another process took it in between
/// (`AddrInUse` at the rebind, then the client's call failed `Unavailable`).
struct RefusingPort {
    socket: tokio::net::TcpSocket,
    port: u16,
}

impl RefusingPort {
    fn new() -> Self {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = socket.local_addr().unwrap().port();
        Self { socket, port }
    }

    fn port(&self) -> u16 {
        self.port
    }

    /// Start listening on the held port — it never was free, so nothing can have taken it.
    /// `TcpSocket::listen` registers the listener with a tokio reactor, so one is entered just for
    /// the call and the listener handed back as a blocking std one.
    fn listen(self) -> std::net::TcpListener {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let _entered = rt.enter();
        let listener = self.socket.listen(16).unwrap().into_std().unwrap();
        listener.set_nonblocking(false).unwrap();
        listener
    }
}

/// A connect that fails transiently — measured at about 0.5% through Docker Desktop's port forward,
/// with the daemon up throughout — is retried, and does not mark the daemon down. Before the retry,
/// the first refused connect failed the call and wrote the marker, and every client then failed
/// untried for `UNREACHABLE_FOR`. Both send paths are held to it: `call` and `hello`.
#[test]
fn a_connect_refused_briefly_is_retried_and_does_not_mark_the_daemon_down() {
    use std::io::{Read as _, Write as _};
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    jkb_daemon::token::write(&token, "t").unwrap();
    let marker = dir.path().join("unreachable");
    let body = serde_json::to_string(&Response::Position { position: 1 }).unwrap();
    let hello: &dyn Fn(&RemoteBackend) -> serde_json::Value = &|c| c.hello().unwrap();
    let call: &dyn Fn(&RemoteBackend) -> serde_json::Value =
        &|c| serde_json::to_value(c.call(Request::MqInspect {}).unwrap()).unwrap();
    for (name, ask) in [("call", call), ("hello", hello)] {
        let refusing = RefusingPort::new();
        let port = refusing.port();
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: \
             close\r\n\r\n{body}",
            body.len()
        );
        // Nothing listens when the call starts (the port is held, refusing); it starts listening
        // ~120 ms in, between the first retry (at 100 ms) and the second (at 400 ms).
        let server = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            let listener = refusing.listen();
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            stream.write_all(reply.as_bytes()).unwrap();
        });
        let c = RemoteBackend::new(&format!("http://127.0.0.1:{port}"), token.clone())
            .unwrap()
            .with_down_marker(marker.clone());
        assert_eq!(
            ask(&c),
            serde_json::to_value(Response::Position { position: 1 }).unwrap(),
            "{name}"
        );
        server.join().unwrap();
        assert!(
            !marker.exists(),
            "{name}: a retried connect is not remembered as down"
        );
    }
}

/// When every attempt fails to connect, the call fails after all the retries — and only then is the
/// daemon remembered as down.
#[test]
fn a_daemon_refusing_every_connect_is_marked_down_after_the_retries() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    jkb_daemon::token::write(&token, "t").unwrap();
    let marker = dir.path().join("unreachable");
    let refusing = RefusingPort::new();
    let c = RemoteBackend::new(&format!("http://127.0.0.1:{}", refusing.port()), token)
        .unwrap()
        .with_down_marker(marker.clone());
    let started = Instant::now();
    let err = c.call(Request::MqInspect {}).unwrap_err();
    let took = started.elapsed();
    assert_eq!(err.code, ErrorCode::Unavailable, "{}", err.message);
    let retried: Duration = jkb_daemon::client::CONNECT_RETRY_DELAYS.iter().sum();
    assert!(
        took >= retried,
        "gave up after {took:?}, before the {retried:?} of retries"
    );
    assert!(marker.exists(), "every attempt failed: remembered as down");
}

/// The retries live inside the request's own deadline. Two refused connects, then a daemon that
/// accepts and never answers: the call ends by the deadline it started with. When each attempt got a
/// fresh deadline of its own, this ran to ~400 ms of retries plus a whole second deadline — a hook's
/// request past Claude Code's `SessionEnd` budget.
#[test]
fn connect_retries_and_a_slow_answer_finish_by_the_one_deadline() {
    use std::io::Read as _;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    jkb_daemon::token::write(&token, "t").unwrap();
    let marker = dir.path().join("unreachable");
    let refusing = RefusingPort::new();
    let port = refusing.port();
    // Listening ~200 ms in: after the first retry (100 ms), before the second (400 ms).
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        let listener = refusing.listen();
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 8192];
        let _ = stream.read(&mut buf);
        std::thread::sleep(Duration::from_secs(5));
    });
    let total = Duration::from_millis(700);
    let c = RemoteBackend::new(&format!("http://127.0.0.1:{port}"), token)
        .unwrap()
        .with_deadlines(Duration::from_millis(200), total)
        .unwrap()
        .with_down_marker(marker.clone());
    let started = Instant::now();
    let err = c.call(Request::NotifyOpenSessions {}).unwrap_err();
    let took = started.elapsed();
    assert_eq!(err.code, ErrorCode::Unavailable, "{}", err.message);
    // The second retry connected, so it was the slow answer that ended it, at the deadline.
    assert!(
        took < total + Duration::from_millis(200),
        "took {took:?}, past the request's {total:?} deadline"
    );
    assert!(
        !marker.exists(),
        "the last attempt connected: busy, not down"
    );
}

/// A retry whose pause and connect timeout would not fit before the request's deadline is not made:
/// with 250 ms in all and 200 ms to connect, even the first (100 ms) pause leaves no room, so the
/// refused connect is the only attempt — at once, and remembered as down.
#[test]
fn a_retry_that_would_not_fit_before_the_deadline_is_not_made() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    jkb_daemon::token::write(&token, "t").unwrap();
    let marker = dir.path().join("unreachable");
    let refusing = RefusingPort::new();
    let c = RemoteBackend::new(&format!("http://127.0.0.1:{}", refusing.port()), token)
        .unwrap()
        .with_deadlines(Duration::from_millis(200), Duration::from_millis(250))
        .unwrap()
        .with_down_marker(marker.clone());
    let started = Instant::now();
    let err = c.call(Request::NotifyOpenSessions {}).unwrap_err();
    let took = started.elapsed();
    assert_eq!(err.code, ErrorCode::Unavailable, "{}", err.message);
    assert!(
        took < Duration::from_millis(90),
        "a retry was made: took {took:?}"
    );
    assert!(
        marker.exists(),
        "the only attempt failed to connect: remembered as down"
    );
}

/// A request that CONNECTED and then ran past its deadline is not retried: its one attempt had the
/// whole deadline (a hook's is shorter than the attempt budget), and nothing is left for another.
/// Exactly one connection is made.
#[test]
fn a_request_that_connected_and_timed_out_is_not_retried() {
    use std::io::Read as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    jkb_daemon::token::write(&token, "t").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let accepted = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&accepted);
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            held.push(stream);
        }
    });
    let marker = dir.path().join("unreachable");
    let c = RemoteBackend::new(&base, token)
        .unwrap()
        .with_deadlines(Duration::from_millis(200), Duration::from_millis(300))
        .unwrap()
        .with_down_marker(marker.clone());
    let err = c.call(Request::NotifyOpenSessions {}).unwrap_err();
    assert_eq!(err.code, ErrorCode::Unavailable, "{}", err.message);
    // Long enough for a retry, had there been one, to have connected.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        1,
        "sent once, never retried"
    );
    assert!(
        !marker.exists(),
        "a timeout after connecting is not a daemon down"
    );
}

/// A stub HTTP server answering every request with `response`, counting the requests it saw.
fn stub(response: &'static str) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (base, seen)
}

#[test]
fn an_answer_from_something_other_than_jkb_serve_means_unavailable_not_internal() {
    // A proxy in the path answers for a daemon that is down. That is not the daemon refusing the
    // request, so it is `unavailable` — retried by a subscriber, remembered by the down marker —
    // and it is not a jkb `unauthorized`, so the token is not re-read and the request not re-sent.
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    jkb_daemon::token::write(&token, "t").unwrap();
    for response in [
        "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 11\r\nConnection: close\r\n\r\nBad Gateway",
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope",
    ] {
        let (base, seen) = stub(response);
        let marker = dir.path().join("unreachable");
        let _ = std::fs::remove_file(&marker);
        let c = RemoteBackend::new(&base, token.clone())
            .unwrap()
            .with_down_marker(marker.clone());
        let err = c.call(Request::MqInspect {}).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::Unavailable,
            "{response}: {}",
            err.message
        );
        assert!(marker.exists(), "{response}: remembered as down");
        assert_eq!(
            seen.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "{response}: sent once"
        );
    }
}

#[test]
fn a_daemon_whose_database_will_not_open_answers_why_and_recovers_when_it_does() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("daemon/token");
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    // The repo `t` the requests' homes name is one this knowledge base knows.
    db.write_txn("t", |c, m| {
        jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
    })
    .unwrap();
    let fixed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let opener: jkb_daemon::server::Opener = {
        let (fixed, attempts) = (fixed.clone(), attempts.clone());
        Box::new(move || {
            attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if fixed.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(db.clone())
            } else {
                Err(jkb_api::ApiError::with_code(
                    ErrorCode::SchemaNewer,
                    "migrated by a newer jkb",
                ))
            }
        })
    };
    let mut cfg = ServeConfig::new("127.0.0.1:0".parse().unwrap(), token.clone());
    cfg.reopen_every = Duration::from_millis(300);
    let h = jkb_daemon::server::spawn_opening(opener, &cfg).unwrap();
    let c = RemoteBackend::new(&format!("http://{}", h.addr), token).unwrap();
    assert_eq!(
        c.call(Request::MqInspect {}).unwrap_err().code,
        ErrorCode::SchemaNewer
    );
    assert_eq!(c.hello().unwrap_err().code, ErrorCode::SchemaNewer);
    let tried = attempts.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(tried, 1, "re-opens are rate-limited, not one per request");
    fixed.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(400));
    c.call(Request::MqInspect {})
        .expect("served once the database opens, with no restart");
    h.shutdown().unwrap();
}

/// The authentication deadline closes only connections that never authenticated: an authenticated
/// long-poll held past `read_timeout` still returns normally.
#[test]
fn an_authenticated_long_poll_outlives_the_authentication_deadline() {
    let f = Fixture::with(|cfg| cfg.read_timeout = Duration::from_millis(300));
    let c = f.client().with_poll_wait(Duration::from_millis(1200));
    topic_and_group(&c);
    let started = Instant::now();
    let polled = c.call(Request::MqPoll {
        topic: "t".into(),
        group: "g".into(),
        max: 10,
        after: None,
    });
    assert_eq!(
        polled.unwrap(),
        Response::Messages {
            messages: Vec::new()
        },
        "held for its wait, then answered — not cut at the deadline"
    );
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}

/// One re-open at a time even when the request that started it goes away mid-open: the open holds the
/// guard itself, so a second request waits for it rather than starting another beside it.
#[test]
fn a_re_open_is_single_flight_even_when_its_request_is_cancelled() {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("daemon/token");
    let (inflight, most) = (
        std::sync::Arc::new(AtomicUsize::new(0)),
        std::sync::Arc::new(AtomicUsize::new(0)),
    );
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let opener: jkb_daemon::server::Opener = {
        let (inflight, most, calls) = (inflight.clone(), most.clone(), calls.clone());
        Box::new(move || {
            // The first open, at start, fails at once; each re-open is slow, and fails too.
            if calls.fetch_add(1, Ordering::SeqCst) > 0 {
                let now = inflight.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(600));
                inflight.fetch_sub(1, Ordering::SeqCst);
            }
            Err(jkb_api::ApiError::with_code(
                ErrorCode::Unavailable,
                "not yet",
            ))
        })
    };
    let mut cfg = ServeConfig::new("127.0.0.1:0".parse().unwrap(), token.clone());
    cfg.reopen_every = Duration::ZERO;
    let h = jkb_daemon::server::spawn_opening(opener, &cfg).unwrap();
    let secret = std::fs::read_to_string(&token).unwrap();
    // A raw request that starts a re-open, then goes away while it runs.
    let mut first = std::net::TcpStream::connect(h.addr).unwrap();
    write!(
        first,
        "GET /v1/hello HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {}\r\n\r\n",
        secret.trim()
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(150));
    drop(first);
    std::thread::sleep(Duration::from_millis(100));
    let c = RemoteBackend::new(&format!("http://{}", h.addr), token).unwrap();
    assert_eq!(
        c.call(Request::MqInspect {}).unwrap_err().code,
        ErrorCode::Unavailable
    );
    assert_eq!(most.load(Ordering::SeqCst), 1, "two re-opens ran at once");
    h.shutdown().unwrap();
}

#[test]
fn a_connection_that_never_authenticates_is_closed_even_while_pipelining() {
    // Two guards close this connection — the refusal's `Connection: close` and the deadline to
    // authenticate — and this test needs only one of them (measured: it fails with both removed,
    // passes with either). `raw_http_is_held_to_the_same_rules` pins the first on its own.
    use std::io::Write as _;
    // One slot, so a held connection is a lockout the client below would see.
    let f = Fixture::with(|cfg| {
        cfg.max_connections = 1;
        cfg.read_timeout = Duration::from_millis(500);
    });
    let addr = f.handle.as_ref().unwrap().addr;
    let mut hog = std::net::TcpStream::connect(addr).unwrap();
    // Pipelined unauthenticated requests, never reading an answer: hyper stops reading once its
    // answers back up, and its header timer never restarts.
    let burst = "GET /v1/hello HTTP/1.1\r\nhost: x\r\n\r\n".repeat(20_000);
    let _ = hog.set_write_timeout(Some(Duration::from_millis(200)));
    let _ = hog.write_all(burst.as_bytes());
    std::thread::sleep(Duration::from_millis(1200));
    f.client()
        .call(Request::MqInspect {})
        .expect("the hog was closed within the read timeout");
    drop(hog);
}

#[test]
fn a_long_poll_slot_is_released_when_its_client_goes_away() {
    use std::io::Write as _;
    let f = Fixture::new();
    let c = f.client();
    topic_and_group(&c);
    let token = std::fs::read_to_string(&f.token).unwrap();
    let body = json!({ "op": "mq.poll", "topic": "t", "group": "g", "max": 10 }).to_string();
    let mut raw = std::net::TcpStream::connect(f.handle.as_ref().unwrap().addr).unwrap();
    write!(
        raw,
        "POST /v1/op?wait_ms=20000 HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        token.trim(),
        body.len()
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let short = f.client().with_poll_wait(Duration::from_millis(200));
    let poll = || {
        short.call(Request::MqPoll {
            topic: "t".into(),
            group: "g".into(),
            max: 10,
            after: None,
        })
    };
    assert_eq!(
        poll().unwrap_err().code,
        ErrorCode::Busy,
        "held by the raw poll"
    );
    drop(raw);
    let started = Instant::now();
    while poll().is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the slot outlived its client"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_group_holds_one_long_poll_at_a_time() {
    let f = Fixture::new();
    let c = f.client();
    topic_and_group(&c);
    c.call(Request::MqGroupCreate {
        topic: "t".into(),
        group: "other".into(),
        from_start: true,
    })
    .unwrap();
    let poll = |group: &str| Request::MqPoll {
        topic: "t".into(),
        group: group.into(),
        max: 10,
        after: None,
    };
    let held = {
        let (base, token) = (f.base.clone(), f.token.clone());
        std::thread::spawn(move || {
            RemoteBackend::new(&base, token)
                .unwrap()
                .with_poll_wait(Duration::from_secs(3))
                .call(Request::MqPoll {
                    topic: "t".into(),
                    group: "g".into(),
                    max: 10,
                    after: None,
                })
        })
    };
    std::thread::sleep(Duration::from_millis(500));
    let short = f.client().with_poll_wait(Duration::from_millis(300));
    let err = short.call(poll("g")).unwrap_err();
    assert_eq!(err.code, ErrorCode::Busy, "{}", err.message);
    short
        .call(poll("other"))
        .expect("another group is not held up");
    held.join().unwrap().expect("the first poll ends normally");
    short
        .call(poll("g"))
        .expect("released once the first poll returned");
}

#[test]
fn wait_ms_holds_only_a_poll() {
    let f = Fixture::new();
    let c = f.client();
    topic_and_group(&c);
    let token = std::fs::read_to_string(&f.token).unwrap();
    let started = Instant::now();
    let r = reqwest::blocking::Client::new()
        .post(format!("{}/v1/op?wait_ms=5000", f.base))
        .bearer_auth(token.trim())
        .body(json!({ "op": "mq.tail", "topic": "t", "limit": 10 }).to_string())
        .send()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "an empty tail is answered at once, not held: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_long_poll_notices_a_newer_schema_while_it_waits() {
    let f = Fixture::new();
    let c = f.client().with_poll_wait(Duration::from_secs(20));
    topic_and_group(&c);
    let db = f.db.clone();
    let migrator = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        let future = jkb_core::supported_schema_version() + 1;
        db.write_txn("test", move |conn, _| {
            conn.execute(
                "INSERT INTO refinery_schema_history (version, name, applied_on, checksum) \
                 VALUES (?1, 'from_the_future', '2030-01-01T00:00:00Z', '0')",
                [future],
            )?;
            Ok(())
        })
        .unwrap();
    });
    let started = Instant::now();
    let err = c
        .call(Request::MqPoll {
            topic: "t".into(),
            group: "g".into(),
            max: 10,
            after: None,
        })
        .unwrap_err();
    migrator.join().unwrap();
    assert_eq!(err.code, ErrorCode::SchemaNewer);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn connections_are_capped_and_a_silent_one_is_closed() {
    use std::io::{Read as _, Write as _};
    let f = Fixture::with(|cfg| {
        cfg.max_connections = 2;
        cfg.read_timeout = Duration::from_millis(600);
    });
    let addr = f.handle.as_ref().unwrap().addr;
    let closed_within = |stream: &mut std::net::TcpStream| {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let started = Instant::now();
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).unwrap_or(0);
        (
            started.elapsed(),
            String::from_utf8_lossy(&buf[..n]).into_owned(),
        )
    };
    let mut first = std::net::TcpStream::connect(addr).unwrap();
    let mut second = std::net::TcpStream::connect(addr).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let mut third = std::net::TcpStream::connect(addr).unwrap();
    let (took, said) = closed_within(&mut third);
    assert!(
        took < Duration::from_millis(500) && said.is_empty(),
        "over the cap: {took:?} {said}"
    );

    // An authorized request whose body never finishes is answered within the read timeout.
    let token = std::fs::read_to_string(&f.token).unwrap();
    write!(
        second,
        "POST /v1/op HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {}\r\ncontent-length: 50\r\n\r\n{{",
        token.trim()
    )
    .unwrap();
    let (took, said) = closed_within(&mut second);
    assert!(
        said.starts_with("HTTP/1.1 400") && took < Duration::from_secs(3),
        "{took:?} {said}"
    );
    // Headers that never arrive: the connection is closed after the read timeout.
    let (took, said) = closed_within(&mut first);
    assert!(
        said.is_empty() && took < Duration::from_secs(3),
        "{took:?} {said}"
    );
    drop((first, second));
    std::thread::sleep(Duration::from_millis(300));
    f.client()
        .call(Request::MqInspect {})
        .expect("slots freed when connections close");
}

#[test]
fn a_notification_event_wakes_a_long_poll_like_a_send() {
    // `notify.event` puts its effects on `claude/notify` inside the daemon, so it must announce them
    // as `mq.send` does (`Response::announces_a_send`) — or a consumer's long-poll hears about a
    // permission prompt only at the floor. The floor is pushed out past the test, so only the wake
    // can deliver.
    let f = Fixture::with(|cfg| cfg.poll_floor = Duration::from_mins(1));
    let c = f.client().with_poll_wait(Duration::from_secs(20));
    c.call(Request::MqTopicCreate {
        topic: jkb_core::notify::TOPIC.into(),
        spec: SpecInput::default(),
    })
    .unwrap();
    c.call(Request::MqGroupCreate {
        topic: jkb_core::notify::TOPIC.into(),
        group: "g".into(),
        from_start: true,
    })
    .unwrap();
    let base = f.base.clone();
    let token = f.token.clone();
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        RemoteBackend::new(&base, token)
            .unwrap()
            .call(Request::NotifyEvent {
                session: "s1".into(),
                event: jkb_api::HookEvent::Needed,
                tool: String::new(),
                message: "Claude needs your permission to use Bash".into(),
                cwd: "/w/wt".into(),
                owner: "4242".into(),
                instance: "host".into(),
                inbox: None,
            })
            .unwrap()
    });
    let started = Instant::now();
    let Response::Messages { messages } = c
        .call(Request::MqPoll {
            topic: jkb_core::notify::TOPIC.into(),
            group: "g".into(),
            max: 10,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected messages")
    };
    let Response::Notified { sent, .. } = producer.join().unwrap() else {
        panic!("expected notified")
    };
    assert_eq!(sent, 1);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].kind, jkb_core::notify::KIND_POST);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "woken by the event, not the 20 s wait: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_hook_deadline_bounds_a_daemon_that_accepts_and_never_answers() {
    // A hook blocks the Claude Code session for as long as it runs. A daemon wedged mid-request
    // accepts the connection, so the connect timeout does not help; the total deadline must.
    use std::io::Read as _;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    jkb_daemon::token::write(&token, "t").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            held.push(stream);
        }
    });
    let marker = dir.path().join("unreachable");
    let c = RemoteBackend::new(&base, token)
        .unwrap()
        .with_deadlines(Duration::from_millis(200), Duration::from_millis(700))
        .unwrap()
        .with_down_marker(marker.clone());
    let started = Instant::now();
    let err = c.call(Request::NotifyOpenSessions {}).unwrap_err();
    assert_eq!(err.code, ErrorCode::Unavailable, "{}", err.message);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "bounded by the total deadline, not the default 30 s: {:?}",
        started.elapsed()
    );
    // ...and a daemon that CONNECTED and was slow is busy, not down. Marking it down made every
    // other hook in the next few seconds — a permission prompt's among them — give up untried.
    assert!(
        !marker.exists(),
        "a timeout after connecting must not mark the daemon unreachable"
    );
}

/// Reads wait under a budget of their own, so a burst of them cannot take the op permits a hook's
/// write needs; and the daemon bounds each read's answer, which says when it was cut.
#[test]
fn reads_have_their_own_permits_and_a_bounded_answer() {
    let f = Fixture::with(|cfg| cfg.max_reads = 0);
    let c = f.client();
    let refused = c
        .call(Request::KbLs {
            path: None,
            all: false,
            recursive: false,
        })
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Busy, "{refused:?}");
    assert!(refused.message.contains("read limit"), "{refused:?}");
    c.call(Request::MqTopicCreate {
        topic: "claude/notify".into(),
        spec: SpecInput::default(),
    })
    .expect("a write is served while reads are at their limit");

    let f = Fixture::with(|cfg| cfg.read_budget_bytes = 512);
    f.db.write_txn("t", |c, m| {
        for i in 0..100 {
            jkb_core::ns::ensure(c, m, &format!("n/{i:03}"))?;
        }
        Ok(())
    })
    .unwrap();
    let Response::Listing { rows, truncated } = f
        .client()
        .call(Request::KbLs {
            path: Some("n".into()),
            all: false,
            recursive: false,
        })
        .unwrap()
    else {
        panic!("kb.ls answers with a listing")
    };
    assert!(truncated && rows.len() < 100, "{} rows", rows.len());
}

/// Ingests run under a budget of their own too, in place of an op permit: a burst of large captures,
/// each holding the one writer, is refused past its small limit rather than queued ahead of the hook's
/// writes.
#[test]
fn ingests_have_their_own_permits() {
    // One at a time by default: a capture at the body cap holds the writer about half a second, and two
    // left a hook's write most of its 1 s (measured by the stage-6.3 review; see `max_ingests`).
    let defaults = ServeConfig::new("127.0.0.1:0".parse().unwrap(), "token".into());
    assert_eq!(defaults.max_ingests, 1);
    let f = Fixture::with(|cfg| cfg.max_ingests = 0);
    let c = f.client();
    let refused = c
        .call(Request::IngestText(jkb_api::ingest::IngestAsk {
            text: "t".into(),
            mime: "text/plain".into(),
            namespace: "inbox".into(),
            raw: None,
        }))
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Busy, "{refused:?}");
    assert!(refused.message.contains("ingest limit"), "{refused:?}");
    c.call(Request::MqTopicCreate {
        topic: "claude/notify".into(),
        spec: SpecInput::default(),
    })
    .expect("a write is served while ingests are at their limit");
}

/// A response body keeps its request's permit until it is written, and a client that never reads it
/// keeps that permit only until the write deadline closes the connection — not until the daemon
/// restarts, which is what a body holding a permit meant before there was a deadline.
///
/// Every wait here is on the event it means, bounded only by [`HANG`] against a hung daemon: in a
/// debug build the 16 MiB answer costs over a second of CPU before its head is written, and a
/// wall-clock bound on that failed under the merge queue's load.
#[test]
fn an_unread_answer_holds_its_permit_until_the_write_deadline() {
    use std::io::{BufRead as _, Read as _, Write as _};
    /// Reached only by a daemon that never does what is awaited.
    const HANG: Duration = Duration::from_mins(2);
    let f = Fixture::with(|cfg| {
        cfg.max_reads = 1;
        cfg.write_stall = Duration::from_secs(5);
    });
    let handle = f.handle.as_ref().unwrap();
    // `kb.cat` answers with the whole body, unbudgeted: far more than any socket buffer holds.
    let size = 16 * 1024 * 1024;
    f.db.write_txn("t", move |c, m| {
        jkb_core::item::upsert(
            c,
            m,
            &jkb_core::item::NewItem {
                uid: "doc:big".into(),
                kind: "note".into(),
                content: Some("x".repeat(size)),
                content_hash: None,
                mime: None,
            },
        )
        .map(|_| ())
    })
    .unwrap();
    let token = std::fs::read_to_string(&f.token).unwrap();
    let addr = f.base.trim_start_matches("http://");
    let mut stalled = std::net::TcpStream::connect(addr).unwrap();
    let body = r#"{"op":"kb.cat","uid":"doc:big"}"#;
    write!(
        stalled,
        "POST /v1/op HTTP/1.1\r\nHost: jkb\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        token.trim(),
        body.len()
    )
    .unwrap();
    // Read only the head: it is written after the call returned, so what holds the permit from here is
    // the unwritten body rather than the read still running. Then read nothing until the permit is free.
    stalled.set_read_timeout(Some(HANG)).unwrap();
    let mut head = std::io::BufReader::new(stalled);
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        let read = head
            .read_line(&mut line)
            .expect("the daemon never wrote the response head");
        assert_ne!(read, 0, "the daemon closed the connection before its head");
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
    }
    let length = length.expect("the answer states its length");
    assert!(length > size, "the answer carries the whole body: {length}");
    // Long enough for an answer that dropped its permit before writing a byte (the whole body taken as
    // one frame) to show it; the check itself is no round trip, so it cannot race the deadline.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        handle.reads_running(),
        1,
        "the unwritten answer still holds the one read permit"
    );

    let started = Instant::now();
    while handle.reads_running() != 0 {
        assert!(
            started.elapsed() < HANG,
            "the write deadline never freed the permit"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // What freed it is the deadline closing the connection mid-answer: nothing read the body, so
    // nothing else could have finished it.
    let mut received = head.buffer().len();
    let mut stalled = head.into_inner();
    let mut chunk = vec![0; 1 << 16];
    loop {
        match stalled.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => received += n,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(e) => panic!("the daemon never closed the stalled connection: {e:?}"),
        }
    }
    assert!(
        received < length,
        "the connection closed mid-answer: {received} of {length} bytes"
    );
    f.client()
        .call(Request::KbLs {
            path: None,
            all: false,
            recursive: false,
        })
        .expect("a read is served once the permit is free");
}

/// Roles over the wire (design D52.3): a role token and a harness ticket reach the daemon as the
/// bearer, are served as the principal they name and held to its role, and a token that names
/// nothing is refused before the body is read. The root token stays the operator.
#[test]
fn a_role_token_and_a_ticket_are_served_as_their_principal_over_http() {
    let f = Fixture::new();
    let op = f.client();
    let call = |b: &RemoteBackend, r: serde_json::Value| {
        b.call(serde_json::from_value(r).expect("request parses"))
    };
    let Response::Added { added } = call(
        &op,
        json!({ "op": "task.add", "text": "the work", "home": "tasks/repos/t/inbox" }),
    )
    .unwrap() else {
        panic!("added")
    };
    let uid = added.uid;
    let Response::Granted { token, .. } = call(
        &op,
        json!({ "op": "role.grant", "role": "reviewer", "task": uid, "agent": "rev" }),
    )
    .unwrap() else {
        panic!("granted")
    };
    let reviewer = f.client().with_token(token.clone());
    let Response::WhoAmI { whoami } = call(&reviewer, json!({ "op": "role.whoami" })).unwrap()
    else {
        panic!("whoami")
    };
    assert_eq!(whoami.roles, vec!["reviewer"]);
    let e = call(
        &reviewer,
        json!({ "op": "task.edit", "uid": uid, "text": "x", "append": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");

    // A token naming nothing is unauthorized — and not retried, having nothing fresher to try.
    let nobody = f.client().with_token("0".repeat(64));
    let e = call(&nobody, json!({ "op": "kb.ls" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized);
    assert!(
        e.message.starts_with("missing or wrong bearer token"),
        "a bearer that is not a ticket keeps the generic refusal: {e:?}"
    );

    // The container credential mints a ticket; the ticket authenticates; released, it does not.
    let Response::Granted {
        token: container, ..
    } = call(&op, json!({ "op": "role.rotate_container" })).unwrap()
    else {
        panic!("rotated")
    };
    let hook = f.client().with_token(container);
    let Response::Ticket { token: ticket } = call(
        &hook,
        json!({ "op": "attest.mint", "session": "s", "tool_use_id": "t1" }),
    )
    .unwrap() else {
        panic!("ticket")
    };
    let main = f.client().with_token(ticket.clone());
    call(&main, json!({ "op": "kb.ls" })).expect("a live ticket authenticates");
    call(
        &hook,
        json!({ "op": "attest.release", "session": "s", "tool_use_id": "t1" }),
    )
    .unwrap();
    let e = call(&main, json!({ "op": "kb.ls" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized);
    // It says how a ticket dies — its tool call, its backstop — not that jkb serve rotated a token:
    // a waiter that outlived its ticket went looking for a restart that never happened.
    assert_eq!(e.message, jkb_api::rbac::dead_ticket(), "{e:?}");
    assert!(e.message.contains("at most 10 minutes"), "{e:?}");
    // Decided from the prefix alone: a ticket that never was gets the same words, so they tell
    // nothing about which tickets exist.
    let e = call(
        &f.client().with_token(format!(
            "{}{}",
            jkb_api::rbac::TICKET_PREFIX,
            "0".repeat(64)
        )),
        json!({ "op": "kb.ls" }),
    )
    .unwrap_err();
    assert_eq!(e.message, jkb_api::rbac::dead_ticket(), "{e:?}");

    // A revoked grant is refused on its very next request, cache or no cache.
    let Response::Grants { listing } = call(&op, json!({ "op": "role.list" })).unwrap() else {
        panic!("listed")
    };
    let rev_id = listing.grants.iter().find(|g| g.agent == "rev").unwrap().id;
    call(&op, json!({ "op": "role.revoke", "id": rev_id })).unwrap();
    assert_eq!(
        call(&reviewer, json!({ "op": "kb.ls" })).unwrap_err().code,
        ErrorCode::Unauthorized
    );
}

/// A grant revoked behind the daemon's back — by the host CLI, straight into the database — is still
/// in the daemon's cache. Its next request is refused, and the connection with it, so the holder
/// cannot keep a slot open past the read timeout on a token that no longer names anything.
#[test]
fn a_grant_revoked_behind_the_cache_is_refused_and_its_connection_closed() {
    let f = Fixture::new();
    let op = f.client();
    let Response::Granted { token, grant } = op
        .call(
            serde_json::from_value(
                json!({ "op": "role.grant", "role": "coordinator", "agent": "c" }),
            )
            .unwrap(),
        )
        .unwrap()
    else {
        panic!("granted")
    };
    let http = reqwest::blocking::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();
    let ls = || {
        http.post(format!("{}/v1/op", f.base))
            .bearer_auth(&token)
            .header("content-type", "application/json")
            .body(json!({ "op": "kb.ls" }).to_string())
            .send()
            .unwrap()
    };
    assert_eq!(ls().status(), 200, "admitted, and now in the cache");
    let id = grant.id;
    f.db.write_txn("host-cli", move |c, m| jkb_core::roles::revoke(c, m, id))
        .unwrap();
    let r = ls();
    assert_eq!(r.status(), 401);
    assert_eq!(
        r.headers().get("connection").map(|v| v.to_str().unwrap()),
        Some("close"),
        "refused like any unauthenticated request, not served on a kept-alive connection"
    );
}

/// A grant this daemon serves authenticates on the grantee's very first request, even when a miss
/// has just refreshed the cache: without the post-grant invalidation the new token would wait out
/// the refresh interval and be refused `401` meanwhile.
#[test]
fn a_grant_authenticates_at_once_after_a_miss_refreshed_the_cache() {
    let f = Fixture::new();
    let root = root_token(&f);
    let ls = json!({ "op": "kb.ls" });
    // A token naming nothing misses, and that miss claims the refresh interval.
    let started = Instant::now();
    let (status, body) = post(&f, &"0".repeat(64), None, &ls);
    assert_eq!(status, 401, "{body}");
    let (status, granted) = post(
        &f,
        &root,
        None,
        &json!({ "op": "role.grant", "role": "reviewer", "agent": "rev" }),
    );
    assert_eq!(status, 200, "{granted}");
    let Response::Granted { token, .. } = serde_json::from_str(&granted).unwrap() else {
        panic!("granted")
    };
    let (status, body) = post(&f, &token, None, &ls);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the grantee's call must land inside the refresh interval to test anything: {:?}",
        started.elapsed()
    );
    assert_eq!(status, 200, "the new grant authenticates at once: {body}");
}

/// `POST /v1/op` with `token`, and an `Idempotency-Key` when one is given: the status and the body.
/// `POST /v1/op`, or the keyed route when there is a key.
fn post(f: &Fixture, token: &str, key: Option<&str>, body: &serde_json::Value) -> (u16, String) {
    let path = if key.is_some() {
        jkb_daemon::server::KEYED_PATH
    } else {
        "/v1/op"
    };
    post_at(f, path, token, key, body)
}

fn post_at(
    f: &Fixture,
    path: &str,
    token: &str,
    key: Option<&str>,
    body: &serde_json::Value,
) -> (u16, String) {
    let http = reqwest::blocking::Client::new();
    let mut req = http
        .post(format!("{}{path}", f.base))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(body.to_string());
    if let Some(key) = key {
        req = req.header("idempotency-key", key);
    }
    let resp = req.send().unwrap();
    (resp.status().as_u16(), resp.text().unwrap())
}

/// Wait, up to 5 s, for `done`.
fn wait_until(done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(5), "never happened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn root_token(f: &Fixture) -> String {
    jkb_daemon::token::read(&f.token).unwrap()
}

fn tasks(f: &Fixture) -> i64 {
    f.db.read(|c| {
        Ok(
            c.query_row("SELECT count(*) FROM items WHERE kind = 'task'", [], |r| {
                r.get(0)
            })?,
        )
    })
    .unwrap()
}

/// A write sent twice with one key is applied once, and both sends get the same answer. A key reused
/// for a different request is refused; a request refused before it ran (a body that does not parse)
/// records nothing, so its key then runs the real request.
#[test]
fn a_keyed_write_sent_twice_is_applied_once_and_answered_alike() {
    let f = Fixture::new();
    let token = root_token(&f);
    let add = json!({ "op": "task.add", "text": "once", "home": "tasks/repos/t/inbox" });
    let first = post(&f, &token, Some("k1"), &add);
    assert_eq!(first.0, 200, "{first:?}");
    assert_eq!(post(&f, &token, Some("k1"), &add), first, "replayed");
    assert_eq!(tasks(&f), 1, "applied once");

    let other = post(
        &f,
        &token,
        Some("k1"),
        &json!({ "op": "task.add", "text": "other", "home": "tasks/repos/t/inbox" }),
    );
    assert_eq!(other.0, 400, "{other:?}");
    assert!(other.1.contains("different request"), "{other:?}");

    let malformed = post(&f, &token, Some("k2"), &json!({ "op": "no.such.op" }));
    assert_eq!(malformed.0, 400, "{malformed:?}");
    assert_eq!(
        post(&f, &token, Some("k2"), &add).0,
        200,
        "the key was not spent"
    );
    assert_eq!(tasks(&f), 2);
}

/// `/v1/op` runs every request, as before keys existed — with or without the header, which it
/// ignores.
#[test]
fn a_request_to_v1_op_runs_every_time_key_or_not() {
    let f = Fixture::new();
    let token = root_token(&f);
    let add = json!({ "op": "task.add", "text": "twice", "home": "tasks/repos/t/inbox" });
    for key in [None, Some("k")] {
        let before = tasks(&f);
        let a = post_at(&f, "/v1/op", &token, key, &add);
        let b = post_at(&f, "/v1/op", &token, key, &add);
        assert_eq!((a.0, b.0), (200, 200), "{key:?}");
        assert_ne!(a.1, b.1, "{key:?}: two tasks, two answers");
        assert_eq!(tasks(&f) - before, 2, "{key:?}");
    }
}

/// The keyed route requires the header, and refuses a long-poll, which is never keyed (it must be
/// served on its handler, so a client that hangs up frees its group's slot). Neither runs the op.
#[test]
fn the_keyed_route_needs_a_key_and_refuses_a_long_poll() {
    let f = Fixture::new();
    topic_and_group(&f.client());
    let token = root_token(&f);
    let keyed = jkb_daemon::server::KEYED_PATH;
    let add = json!({ "op": "task.add", "text": "t", "home": "tasks/repos/t/inbox" });
    let missing = post_at(&f, keyed, &token, None, &add);
    assert_eq!(missing.0, 400, "{missing:?}");
    assert!(
        missing.1.contains("needs an Idempotency-Key"),
        "{missing:?}"
    );
    assert_eq!(tasks(&f), 0);
    let poll = json!({ "op": "mq.poll", "topic": "t", "group": "g", "max": 10 });
    let refused = post_at(
        &f,
        &format!("{keyed}?wait_ms=100"),
        &token,
        Some("k"),
        &poll,
    );
    assert_eq!(refused.0, 400, "{refused:?}");
    assert!(refused.1.contains("not keyed"), "{refused:?}");
}

/// A resend that arrives while the original is still running waits for it and gets its answer,
/// rather than running the write a second time. The original is held up by a write transaction the
/// test holds on the daemon's one writer, released only once the daemon reports the resend waiting.
///
/// A resend waits no longer than `duplicate_wait`: past it, it is told `unavailable` — the original
/// is still running and may yet apply, so not `busy`, which says nothing ran — and the original still
/// answers and is applied once.
///
/// With one op permit, held by the original, the resend still waits rather than being refused `busy`:
/// a known key is looked up before the permit is asked, and a client told `busy` would retry under a
/// fresh key.
#[test]
fn a_resend_while_the_original_runs_waits_for_its_answer() {
    // `outwait`: the resend's wait runs out before the original is released.
    let send_twice = |f: &Fixture, outwait: bool| {
        let token = root_token(f);
        let handle = f.handle.as_ref().unwrap();
        let (holding, held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let db = f.db.clone();
        let writer = std::thread::spawn(move || {
            db.write_txn("test", move |_, _| {
                holding.send(()).unwrap();
                let _ = released.recv();
                Ok(())
            })
            .unwrap();
        });
        held.recv().unwrap();
        let add = json!({ "op": "task.add", "text": "once", "home": "tasks/repos/t/inbox" });
        let answers = std::thread::scope(|s| {
            let first = s.spawn(|| post(f, &token, Some("k"), &add));
            wait_until(|| handle.keyed_in_progress() == 1);
            let second = s.spawn(|| post(f, &token, Some("k"), &add));
            // Or already answered: a resend that outwaited its original is no longer counted.
            wait_until(|| handle.keyed_waiting() == 1 || second.is_finished());
            let second = if outwait {
                let second = second.join().unwrap();
                release.send(()).unwrap();
                second
            } else {
                release.send(()).unwrap();
                second.join().unwrap()
            };
            (first.join().unwrap(), second)
        });
        writer.join().unwrap();
        answers
    };
    let f = Fixture::with(|cfg| cfg.max_ops = 1);
    let (first, second) = send_twice(&f, false);
    assert_eq!(first.0, 200, "{first:?}");
    assert_eq!(second, first, "the same answer");
    assert_eq!(tasks(&f), 1, "applied once");

    let f = Fixture::with(|cfg| cfg.duplicate_wait = Duration::from_millis(200));
    let (first, second) = send_twice(&f, true);
    assert_eq!(first.0, 200, "{first:?}");
    assert_eq!(second.0, 503, "{second:?}");
    assert!(
        second.1.contains("unavailable") && second.1.contains("may yet apply"),
        "{second:?}"
    );
    assert_eq!(tasks(&f), 1, "applied once");
}

/// Keys are scoped by the token presented: another caller sending the same key is served its own
/// answer, not the first caller's.
#[test]
fn another_caller_s_key_is_not_answered_from_mine() {
    let f = Fixture::new();
    let token = root_token(&f);
    let (status, granted) = post(
        &f,
        &token,
        None,
        &json!({ "op": "role.grant", "role": "reviewer", "agent": "rev" }),
    );
    assert_eq!(status, 200, "{granted}");
    let granted: Response = serde_json::from_str(&granted).unwrap();
    let Response::Granted {
        token: reviewer, ..
    } = granted
    else {
        panic!("granted")
    };
    let whoami = json!({ "op": "role.whoami" });
    let mine = post(&f, &token, Some("shared"), &whoami);
    let theirs = post(&f, &reviewer, Some("shared"), &whoami);
    assert_eq!((mine.0, theirs.0), (200, 200), "{mine:?} {theirs:?}");
    assert_ne!(theirs.1, mine.1, "served the operator's answer");
    assert!(theirs.1.contains("reviewer"), "{theirs:?}");
}

/// An answer is kept for the configured time and within the configured count: past either, the key
/// runs its request again.
#[test]
fn expired_and_evicted_keys_run_again() {
    let add = json!({ "op": "task.add", "text": "t", "home": "tasks/repos/t/inbox" });
    let f = Fixture::with(|cfg| cfg.idempotency_ttl = Duration::from_millis(300));
    let token = root_token(&f);
    post(&f, &token, Some("k"), &add);
    post(&f, &token, Some("k"), &add);
    assert_eq!(tasks(&f), 1, "within the TTL");
    std::thread::sleep(Duration::from_millis(400));
    post(&f, &token, Some("k"), &add);
    assert_eq!(tasks(&f), 2, "expired: run again");

    let f = Fixture::with(|cfg| cfg.idempotency_entries = 1);
    let token = root_token(&f);
    post(&f, &token, Some("a"), &add);
    post(&f, &token, Some("b"), &add);
    post(&f, &token, Some("b"), &add);
    assert_eq!(tasks(&f), 2, "b's answer kept");
    post(&f, &token, Some("a"), &add);
    assert_eq!(tasks(&f), 3, "a's answer was evicted for b's");
}

/// A keyed request refused before it ran — here an `ingest.text` refused `busy` while another
/// ingest holds the one ingest permit, a refusal on the keyed path — records nothing: once the permit
/// is free, a resend with the same key runs, rather than being answered with the refusal.
#[test]
fn a_keyed_request_refused_before_it_ran_is_not_recorded() {
    let f = Fixture::new();
    let token = root_token(&f);
    let handle = f.handle.as_ref().unwrap();
    // The writer held, so the first ingest keeps the ingest permit until the test lets it go.
    let (holding, held) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let db = f.db.clone();
    let writer = std::thread::spawn(move || {
        db.write_txn("test", move |_, _| {
            holding.send(()).unwrap();
            let _ = released.recv();
            Ok(())
        })
        .unwrap();
    });
    held.recv().unwrap();
    let ingest = |text: &str| json!({ "op": "ingest.text", "text": text, "mime": "text/plain", "namespace": "inbox" });
    let (refused, first) = std::thread::scope(|s| {
        let first = s.spawn(|| post_at(&f, "/v1/op", &token, None, &ingest("first")));
        wait_until(|| handle.ingests_running() == 1);
        let refused = post(&f, &token, Some("k"), &ingest("second"));
        release.send(()).unwrap();
        (refused, first.join().unwrap())
    });
    writer.join().unwrap();
    assert_eq!(first.0, 200, "{first:?}");
    assert_eq!(refused.0, 503, "{refused:?}");
    assert!(refused.1.contains("ingest limit"), "{refused:?}");
    let ran = post(&f, &token, Some("k"), &ingest("second"));
    assert_eq!(ran.0, 200, "the resend ran: {ran:?}");
    assert!(ran.1.contains("ingested"), "{ran:?}");
}

/// An answer past `idempotency_max_answer` is served but not recorded: a resend of its key is told
/// `unavailable` — the op ran, its answer cannot be replayed — and the op is not run again.
#[test]
fn an_answer_too_large_to_record_is_not_replayed_and_not_rerun() {
    let f = Fixture::with(|cfg| cfg.idempotency_max_answer = 10);
    let token = root_token(&f);
    let add = json!({ "op": "task.add", "text": "t", "home": "tasks/repos/t/inbox" });
    let first = post(&f, &token, Some("k"), &add);
    assert_eq!(first.0, 200, "{first:?}");
    let resent = post(&f, &token, Some("k"), &add);
    assert_eq!(resent.0, 503, "{resent:?}");
    assert!(
        resent.1.contains("unavailable") && resent.1.contains("too large"),
        "{resent:?}"
    );
    assert_eq!(tasks(&f), 1, "not run again");
}
