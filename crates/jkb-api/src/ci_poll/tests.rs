//! `ci.watch`, `ci.state` and the CI watch credential, over a poller that calls no forge.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use jkb_core::Db;
use serde_json::{json, Value};

use super::{CiPoll, CiPollHook, PollStatus, WatchAsk, WatchOpened, WatchView};
use crate::rbac::{
    Caller, OpPermission, Principal, Tickets, WatchCredentials, CI_SPEND_GRACE, CI_WATCH_GRACE,
    CI_WATCH_PREFIX, MAX_PRINCIPAL_WATCH_CREDENTIALS, MAX_WATCH_CREDENTIALS,
};
use crate::{ApiError, Backend as _, ErrorCode, LocalBackend, Request, Response};

const COMMIT: &str = "1111111111111111111111111111111111111111";

/// A hook [`Watches::watch`] runs once, before it answers.
type OnWatch = Box<dyn FnOnce() + Send>;

/// Opens every watch it is asked for a two-hour episode, recording each ask; calls no forge.
#[derive(Default)]
struct Watches {
    asks: Mutex<Vec<WatchAsk>>,
    views: AtomicUsize,
    /// Every watch reads as closed.
    closed: AtomicBool,
    /// Refuse every watch.
    refuse: AtomicBool,
    /// While set, `watch` waits until it is cleared (`gate`'s condition variable).
    hold: Mutex<bool>,
    gate: Condvar,
    on_watch: Mutex<Option<OnWatch>>,
}

impl Watches {
    fn release_hold(&self) {
        *self.hold.lock().unwrap() = false;
        self.gate.notify_all();
    }
}

impl CiPoll for Watches {
    fn attach(&self, _db: &Db) {}
    fn watch(&self, _db: &Db, ask: &WatchAsk) -> Result<WatchOpened, String> {
        self.asks.lock().unwrap().push(ask.clone());
        let held = self.hold.lock().unwrap();
        drop(self.gate.wait_while(held, |h| *h).unwrap());
        if let Some(hook) = self.on_watch.lock().unwrap().take() {
            hook();
        }
        if self.refuse.load(Ordering::SeqCst) {
            return Err("refused by the poller".to_owned());
        }
        Ok(WatchOpened {
            opened_at: 10_000,
            expires_at: 10_000 + 7_200_000,
        })
    }
    fn watch_view(&self, _repo: &str, _commit: &str) -> Option<WatchView> {
        self.views.fetch_add(1, Ordering::SeqCst);
        let closed = self.closed.load(Ordering::SeqCst);
        Some(WatchView {
            open: !closed,
            closed: closed.then(|| "settled".to_owned()),
            opened_at: 10_000,
            expires_at: 10_000 + 7_200_000,
            ..WatchView::default()
        })
    }
    fn poll_now(&self, _db: &Db, _r: &str, _b: &str, _p: &str) -> Result<(), String> {
        Ok(())
    }
    fn status(&self, _repo: &str, _branch: &str) -> PollStatus {
        PollStatus::default()
    }
    fn origin(&self, _db: &Db, _repo: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

struct Kb {
    db: Db,
    op: LocalBackend,
    tickets: Arc<Tickets>,
    watches: Arc<WatchCredentials>,
    poller: Arc<Watches>,
    container: String,
}

impl Kb {
    fn new() -> Self {
        let db = Db::open_in_memory().unwrap();
        let tickets = Arc::new(Tickets::default());
        let watches = Arc::new(WatchCredentials::default());
        let poller = Arc::new(Watches::default());
        let op = LocalBackend::new(db.clone())
            .with_tickets(Arc::clone(&tickets))
            .with_watch_credentials(Arc::clone(&watches))
            .with_ci_poll(CiPollHook(Arc::clone(&poller) as Arc<dyn CiPoll>));
        let container = match op
            .call(serde_json::from_value(json!({ "op": "role.rotate_container" })).unwrap())
            .unwrap()
        {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        for (agent_type, role) in [("implementer", "implementer"), ("reviewer", "reviewer")] {
            call(
                &op,
                json!({ "op": "role.map", "agent_type": agent_type, "role": role }),
            )
            .unwrap();
        }
        Self {
            db,
            op,
            tickets,
            watches,
            poller,
            container,
        }
    }

    fn as_token(&self, token: &str) -> LocalBackend {
        self.op.clone().with_caller(Caller::Token(token.to_owned()))
    }

    /// A ticket of session `s`: its main agent's, or `agent`'s, as the harness mints one per call.
    fn ticket(&self, agent: Option<(&str, &str)>, tool: &str) -> LocalBackend {
        let mut ask = json!({ "op": "attest.mint", "session": "s", "tool_use_id": tool });
        if let Some((agent_type, agent_id)) = agent {
            ask["agent_type"] = json!(agent_type);
            ask["agent_id"] = json!(agent_id);
        }
        match call(&self.as_token(&self.container), ask).unwrap() {
            Response::Ticket { token } => self.as_token(&token),
            other => panic!("{other:?}"),
        }
    }

    fn release(&self, r: Value) {
        call(&self.as_token(&self.container), r).unwrap();
    }
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its request inline
fn call(b: &LocalBackend, r: Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(r).expect("request parses"))
}

fn sha(n: u64) -> String {
    format!("{n:040x}")
}

fn watch_req(commit: &str) -> Value {
    json!({ "op": "ci.watch", "repo": "r", "commit": commit })
}

fn state_req(commit: &str) -> Value {
    json!({ "op": "ci.state", "repo": "r", "commit": commit })
}

/// Watch `commit` as `b`, answering the credential.
fn watched(b: &LocalBackend, commit: &str) -> String {
    match call(b, watch_req(commit)).unwrap() {
        Response::CiWatching {
            credential,
            opened_at,
            expires_at,
        } => {
            assert!(credential.starts_with(CI_WATCH_PREFIX), "{credential}");
            assert_eq!((opened_at, expires_at), (10_000, 7_210_000));
            credential
        }
        other => panic!("{other:?}"),
    }
}

/// `ci.watch` is admitted to exactly the roles `staging.ci.poll` is, and `ci.state` is a read.
#[test]
fn ci_watch_is_classed_with_staging_ci_poll_and_ci_state_is_a_read() {
    let watch: Request = serde_json::from_value(watch_req(COMMIT)).unwrap();
    let poll: Request =
        serde_json::from_value(json!({ "op": "staging.ci.poll", "repo": "r", "branch": "b" }))
            .unwrap();
    let state: Request = serde_json::from_value(state_req(COMMIT)).unwrap();
    assert_eq!(watch.permission(), poll.permission());
    assert_eq!(state.permission(), OpPermission::Read);
    assert!(state.is_agent_read() && !state.mutates());
    assert!(
        !watch.is_agent_read(),
        "its clear writes: served on the writer"
    );
}

/// A backend with no poller refuses `ci.watch`, and still answers `ci.state` from the ledger.
#[test]
fn a_backend_without_a_poller_refuses_ci_watch() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db);
    let e = call(&b, watch_req(COMMIT)).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unavailable, "{e:?}");
    match call(&b, state_req(COMMIT)).unwrap() {
        Response::CiCommit { state } => {
            assert_eq!(state.verdict, jkb_core::staging::CiVerdict::Unknown);
            assert!(state.watch.is_none());
        }
        other => panic!("{other:?}"),
    }
}

/// The credential reads its own commit's `ci.state` and nothing else; a re-watch by the same
/// principal answers the same credential, and another principal gets its own. Reading through it
/// opens nothing: the poller is asked only by `ci.watch`.
#[test]
fn a_watch_credential_reads_only_its_own_commit() {
    let kb = Kb::new();
    let main = kb.ticket(None, "tool-1");
    let credential = watched(&main, COMMIT);
    assert_eq!(
        watched(&kb.ticket(None, "tool-2"), COMMIT),
        credential,
        "the same principal, on its next call, gets back the same credential"
    );
    let implementer = kb.ticket(Some(("implementer", "i1")), "tool-3");
    assert_ne!(watched(&implementer, COMMIT), credential);
    let asks = kb.poller.asks.lock().unwrap().len();
    let reader = kb.as_token(&credential);
    for commit in [COMMIT.to_owned(), COMMIT.to_ascii_uppercase()] {
        match call(&reader, state_req(&commit)).unwrap() {
            Response::CiCommit { state } => {
                assert_eq!(state.commit, COMMIT);
                assert!(state.watch.is_some_and(|w| w.open));
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(
        kb.poller.asks.lock().unwrap().len(),
        asks,
        "ci.state never opens or extends a watch"
    );
    for refused in [
        state_req(&sha(2)),
        json!({ "op": "ci.state", "repo": "other", "commit": COMMIT }),
        watch_req(COMMIT),
        json!({ "op": "staging.ci.poll", "repo": "r", "branch": "b" }),
        json!({ "op": "mq.inspect" }),
        json!({ "op": "check.finish", "outcome": "pass", "exit_code": 0, "clean_after": true }),
    ] {
        let e = call(&reader, refused.clone()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{refused}: {e:?}");
    }
    let forged = kb.as_token(&format!("{CI_WATCH_PREFIX}{}", "0".repeat(64)));
    assert_eq!(
        call(&forged, state_req(COMMIT)).unwrap_err().code,
        ErrorCode::Unauthorized
    );
}

/// A credential's principal is the one that minted it: a watch's ask names that principal, and the
/// credential mints nothing itself.
#[test]
fn the_watch_names_its_principal_and_a_credential_mints_no_credential() {
    let kb = Kb::new();
    let implementer = kb.ticket(Some(("implementer", "i1")), "tool-1");
    let credential = watched(&implementer, COMMIT);
    assert_eq!(
        kb.poller.asks.lock().unwrap()[0].principal,
        "implementer@i1"
    );
    let entry = kb.watches.get(&credential).unwrap().unwrap();
    let as_credential = Principal {
        roles: Vec::new(),
        scope: None,
        label: "ci-watch:implementer@i1".into(),
        kind: crate::rbac::PrincipalKind::CiWatch(Box::new(entry)),
    };
    let e = kb.watches.reserve(&as_credential, "r", COMMIT).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
}

/// `SubagentStop` releases its subagent's credentials and `SessionEnd` the session's; one tool
/// call's end releases none, so `jkb ci wait` outlives the call that started it.
#[test]
fn a_stopped_agent_or_ended_session_takes_its_watch_credentials_with_it() {
    let kb = Kb::new();
    let i1 = watched(&kb.ticket(Some(("implementer", "i1")), "tool-1"), COMMIT);
    let i2 = watched(&kb.ticket(Some(("implementer", "i2")), "tool-2"), COMMIT);
    let main = watched(&kb.ticket(None, "tool-3"), COMMIT);
    kb.release(json!({ "op": "attest.release", "session": "s", "tool_use_id": "tool-1" }));
    assert!(kb.watches.contains(&i1), "a tool call's end keeps it");
    kb.release(json!({ "op": "attest.release", "session": "s", "agent_id": "i1" }));
    assert!(!kb.watches.contains(&i1), "its subagent stopped");
    assert!(kb.watches.contains(&i2) && kb.watches.contains(&main));
    kb.release(json!({ "op": "attest.release", "session": "other" }));
    assert!(kb.watches.contains(&i2), "another session's end");
    kb.release(json!({ "op": "attest.release", "session": "s" }));
    assert!(!kb.watches.contains(&i2) && !kb.watches.contains(&main));
    assert_eq!(
        call(&kb.as_token(&main), state_req(COMMIT))
            .unwrap_err()
            .code,
        ErrorCode::Unauthorized
    );
    let _ = &kb.tickets;
}

/// A credential minted under a grant stops resolving once the grant is revoked.
#[test]
fn a_revoked_grant_takes_its_watch_credentials_with_it() {
    let kb = Kb::new();
    let (grant, id) = match call(
        &kb.op,
        json!({ "op": "role.grant", "role": "coordinator", "agent": "c-1" }),
    )
    .unwrap()
    {
        Response::Granted { token, grant } => (token, grant.id),
        other => panic!("{other:?}"),
    };
    let credential = watched(&kb.as_token(&grant), COMMIT);
    call(&kb.as_token(&credential), state_req(COMMIT)).unwrap();
    call(&kb.op, json!({ "op": "role.revoke", "id": id })).unwrap();
    let e = call(&kb.as_token(&credential), state_req(COMMIT)).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized, "{e:?}");
    assert!(e.message.contains("revoked"), "{e:?}");
}

/// A credential dies its watch's episode plus the grace after it was minted, and a re-watch
/// moves it to the new episode's end — nothing else does.
#[test]
fn a_watch_credential_expires_with_its_episode_and_a_grace() {
    let store = WatchCredentials::default();
    let p = Principal::operator();
    let at = Instant::now();
    let episode = Duration::from_hours(2);
    let token = mint_at(&store, &p, COMMIT, episode, at).unwrap();
    let end = at + episode + CI_WATCH_GRACE;
    assert!(store
        .get_at(&token, end.checked_sub(Duration::from_secs(1)).unwrap())
        .unwrap()
        .is_some());
    assert!(store.get_at(&token, end).unwrap().is_none(), "expired");
    assert_eq!(store.len(), 0, "dropped on sight");
    let token = mint_at(&store, &p, COMMIT, episode, at).unwrap();
    let later = at + Duration::from_hours(3);
    assert_eq!(
        mint_at(
            &store,
            &p,
            COMMIT,
            episode,
            later.checked_sub(episode).unwrap()
        )
        .unwrap(),
        token,
        "a re-watch answers the same credential"
    );
    assert!(store.get_at(&token, later).unwrap().is_some());
    // Reserved and not yet confirmed, a fresh credential holds only the unconfirmed grace.
    let r = store.reserve_at(&p, "r", &sha(5), at).unwrap();
    assert!(r.fresh);
    assert!(store
        .get_at(&r.token, at + CI_WATCH_GRACE)
        .unwrap()
        .is_none());
}

/// `ci.watch`'s two steps at `now`: reserve, then confirm for `remaining`.
fn mint_at(
    store: &WatchCredentials,
    p: &Principal,
    commit: &str,
    remaining: Duration,
    now: Instant,
) -> Result<String, ApiError> {
    let r = store.reserve_at(p, "r", commit, now)?;
    store.confirm_at(&r, remaining, now)?;
    Ok(r.token)
}

/// [`mint_at`], now.
fn mint(
    store: &WatchCredentials,
    p: &Principal,
    commit: &str,
    remaining: Duration,
) -> Result<String, ApiError> {
    mint_at(store, p, commit, remaining, Instant::now())
}

/// The operator principal under `label`: a principal of its own for the caps.
fn principal(label: &str) -> Principal {
    let mut p = Principal::operator();
    label.clone_into(&mut p.label);
    p
}

/// The `n`th filler principal.
fn holder(n: usize) -> Principal {
    principal(&format!("holder-{n}"))
}

/// One credential per principal and watch; at most four per principal and 256 in all, refused past
/// a cap and never by evicting another. A credential past its own deadline makes room.
#[test]
fn watch_credentials_are_capped_per_principal_and_in_all() {
    let store = WatchCredentials::default();
    let two_h = Duration::from_hours(2);
    let p = Principal::operator();
    let at = Instant::now();
    let held: Vec<String> = (0..MAX_PRINCIPAL_WATCH_CREDENTIALS)
        .map(|n| {
            // The first one's episode ends first.
            let episode = if n == 0 {
                Duration::from_hours(1)
            } else {
                two_h
            };
            mint_at(&store, &p, &sha(n as u64 + 1), episode, at).unwrap()
        })
        .collect();
    assert_eq!(
        mint_at(&store, &p, &sha(1), Duration::from_hours(1), at).unwrap(),
        held[0],
        "a re-watch is not a new credential"
    );
    let e = mint_at(&store, &p, &sha(99), two_h, at).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    let e = store.reserve_at(&p, "r", &sha(99), at).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert!(held.iter().all(|t| store.contains(t)), "none evicted");
    // The oldest's own deadline passes: a new one is admitted, and the others are kept.
    let past = at + Duration::from_hours(1) + CI_WATCH_GRACE;
    assert!(store.get_at(&held[0], past).unwrap().is_none());
    let fresh = mint_at(&store, &p, &sha(99), two_h, past).unwrap();
    assert!(held[1..]
        .iter()
        .all(|t| store.get_at(t, past).unwrap().is_some()));
    assert!(store.get_at(&fresh, past).unwrap().is_some());

    let store = WatchCredentials::default();
    for n in 0..MAX_WATCH_CREDENTIALS {
        mint(&store, &holder(n), COMMIT, two_h).unwrap();
    }
    let e = mint(&store, &principal("one-more"), COMMIT, two_h).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert_eq!(store.len(), MAX_WATCH_CREDENTIALS);
}

/// One principal reads four watches to their close, as `jkb ci wait` does: once the minute after
/// each close-read has passed, its fifth sequential push is admitted. A second before, it is refused,
/// saying the soonest frees in a second, and the four still read.
#[test]
fn the_fifth_sequential_push_is_admitted_once_the_fourth_s_wait_read_its_close() {
    let store = WatchCredentials::default();
    let p = Principal::operator();
    let at = Instant::now();
    let held: Vec<String> = (1..=MAX_PRINCIPAL_WATCH_CREDENTIALS)
        .map(|n| mint_at(&store, &p, &sha(n as u64), Duration::from_hours(2), at).unwrap())
        .collect();
    let read = at + Duration::from_secs(10);
    for t in &held {
        store.spend_at(t, read).unwrap();
    }
    let early = (read + CI_SPEND_GRACE)
        .checked_sub(Duration::from_secs(1))
        .unwrap();
    let e = store.reserve_at(&p, "r", &sha(99), early).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert!(e.message.contains("frees in 1 s"), "{e:?}");
    assert!(held
        .iter()
        .all(|t| store.get_at(t, early).unwrap().is_some()));
    let r = store
        .reserve_at(&p, "r", &sha(99), read + CI_SPEND_GRACE)
        .unwrap();
    assert!(r.fresh);
    assert!(held
        .iter()
        .all(|t| store.get_at(t, read + CI_SPEND_GRACE).unwrap().is_none()));
}

/// The same through the ops: four watches, each read closed through its credential (which spends
/// it); a minute later the store has room again.
#[test]
fn a_read_closed_through_ci_state_frees_its_slot_after_the_grace() {
    let kb = Kb::new();
    let main = kb.ticket(None, "tool-1");
    let held: Vec<String> = (1..=MAX_PRINCIPAL_WATCH_CREDENTIALS)
        .map(|n| watched(&main, &sha(n as u64)))
        .collect();
    kb.poller.closed.store(true, Ordering::SeqCst);
    for (n, t) in held.iter().enumerate() {
        call(&kb.as_token(t), state_req(&sha(n as u64 + 1))).unwrap();
    }
    // The caps count a holder by its label: one under the same label is at the same cap.
    let holder = principal(&kb.watches.get(&held[0]).unwrap().unwrap().principal_label);
    let later = Instant::now() + CI_SPEND_GRACE;
    let r = kb
        .watches
        .reserve_at(&holder, "r", &sha(99), later)
        .unwrap();
    assert!(r.fresh);
}

/// A cap never frees another principal's credential, not even one spent just now: `main`'s new
/// watch is refused and the other still reads; at the global cap a newcomer is refused and nothing
/// is freed.
#[test]
fn a_cap_never_frees_another_principal_s_credential() {
    let kb = Kb::new();
    let other = watched(&kb.ticket(Some(("implementer", "i1")), "tool-1"), &sha(50));
    let main = kb.ticket(None, "tool-2");
    for n in 1..=MAX_PRINCIPAL_WATCH_CREDENTIALS {
        watched(&main, &sha(n as u64));
    }
    kb.poller.closed.store(true, Ordering::SeqCst);
    call(&kb.as_token(&other), state_req(&sha(50))).unwrap();
    let e = call(&main, watch_req(&sha(99))).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    call(&kb.as_token(&other), state_req(&sha(50))).unwrap();

    let store = WatchCredentials::default();
    let at = Instant::now();
    let two_h = Duration::from_hours(2);
    for n in 0..MAX_WATCH_CREDENTIALS - 1 {
        mint_at(&store, &holder(n), COMMIT, two_h, at).unwrap();
    }
    let spent = mint_at(&store, &principal("spent"), &sha(7), two_h, at).unwrap();
    store.spend_at(&spent, at).unwrap();
    let e = store
        .reserve_at(
            &principal("late"),
            "r",
            &sha(8),
            at + Duration::from_secs(1),
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert_eq!(store.len(), MAX_WATCH_CREDENTIALS, "nothing freed");
    assert!(store
        .get_at(&spent, at + Duration::from_secs(1))
        .unwrap()
        .is_some());
}

/// A cap never frees a credential still opening its watch: a fresh unconfirmed reservation at the
/// global cap, or a reused reservation of a spent credential, still confirms after a newcomer is
/// refused — the reused one to the new episode's end.
#[test]
fn a_cap_never_frees_a_credential_still_opening() {
    let store = WatchCredentials::default();
    let two_h = Duration::from_hours(2);
    let at = Instant::now();
    for n in 0..MAX_WATCH_CREDENTIALS - 1 {
        mint_at(&store, &holder(n), COMMIT, two_h, at).unwrap();
    }
    let opening = store
        .reserve_at(&principal("opening"), "r", &sha(7), at)
        .unwrap();
    assert!(opening.fresh);
    let e = store
        .reserve_at(&principal("late"), "r", &sha(8), at)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    store.confirm_at(&opening, two_h, at).unwrap();

    // A principal at its own cap re-watches a spent credential (reused, not fresh) while the store
    // is full: another principal's newcomer is refused, and the reused one confirms.
    let store = WatchCredentials::default();
    let main = principal("main");
    let mine: Vec<String> = (1..=MAX_PRINCIPAL_WATCH_CREDENTIALS)
        .map(|n| mint_at(&store, &main, &sha(n as u64), two_h, at).unwrap())
        .collect();
    for n in 0..MAX_WATCH_CREDENTIALS - MAX_PRINCIPAL_WATCH_CREDENTIALS {
        mint_at(&store, &holder(n), COMMIT, two_h, at).unwrap();
    }
    store.spend_at(&mine[0], at).unwrap();
    let reused = store.reserve_at(&main, "r", &sha(1), at).unwrap();
    assert!(!reused.fresh);
    assert_eq!(reused.token, mine[0]);
    let e = store
        .reserve_at(&principal("late"), "r", &sha(8), at)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    store.confirm_at(&reused, two_h, at).unwrap();
    assert!(store
        .get_at(&mine[0], at + Duration::from_hours(2))
        .unwrap()
        .is_some());
}

/// At a cap of live, unread credentials the refusal says when the soonest frees: its episode's end
/// plus the grace. Nothing is freed. The same holds at the global cap, with its own words.
#[test]
fn busy_at_a_cap_of_live_unread_credentials() {
    let store = WatchCredentials::default();
    let p = Principal::operator();
    let at = Instant::now();
    let held: Vec<String> = [30, 60, 60, 120]
        .iter()
        .enumerate()
        .map(|(n, mins)| {
            let remaining = Duration::from_mins(*mins)
                .checked_sub(CI_WATCH_GRACE)
                .unwrap();
            mint_at(&store, &p, &sha(n as u64 + 1), remaining, at).unwrap()
        })
        .collect();
    let now = at + Duration::from_mins(10);
    let e = store.reserve_at(&p, "r", &sha(99), now).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert!(e.message.contains("frees in 20 min"), "{e:?}");
    assert!(held.iter().all(|t| store.get_at(t, now).unwrap().is_some()));

    let store = WatchCredentials::default();
    for n in 0..MAX_WATCH_CREDENTIALS {
        let remaining = Duration::from_mins(if n == 7 { 30 } else { 120 })
            .checked_sub(CI_WATCH_GRACE)
            .unwrap();
        mint_at(&store, &holder(n), COMMIT, remaining, at).unwrap();
    }
    let e = store
        .reserve_at(&principal("late"), "r", COMMIT, now)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert!(
        e.message.contains("are live: the soonest frees in 20 min"),
        "{e:?}"
    );
    assert_eq!(store.len(), MAX_WATCH_CREDENTIALS);
}

/// A principal at its credential cap is refused **before** the poller is asked: no watch opened
/// and no settle cleared for a credential that could not be minted.
#[test]
fn a_credential_cap_refuses_before_the_watch_opens() {
    let kb = Kb::new();
    let main = kb.ticket(None, "tool-1");
    for n in 1..=MAX_PRINCIPAL_WATCH_CREDENTIALS {
        watched(&main, &sha(n as u64));
    }
    let asks = kb.poller.asks.lock().unwrap().len();
    let e = call(&main, watch_req(&sha(99))).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert_eq!(kb.poller.asks.lock().unwrap().len(), asks, "nothing opened");
}

/// A read that sees its watch closed spends the credential: it still reads for `CI_SPEND_GRACE`, so
/// two waiters sharing it both get the closed answer, and then it is gone.
#[test]
fn a_closed_watch_is_its_credential_s_last_read() {
    let kb = Kb::new();
    let main = kb.ticket(None, "tool-1");
    let credential = watched(&main, COMMIT);
    kb.poller.closed.store(true, Ordering::SeqCst);
    let spent_at = Instant::now();
    for waiter in ["first", "second"] {
        match call(&kb.as_token(&credential), state_req(COMMIT)).unwrap() {
            Response::CiCommit { state } => {
                assert!(state.watch.is_some_and(|w| !w.open), "{waiter}");
            }
            other => panic!("{waiter}: {other:?}"),
        }
    }
    assert!(kb
        .watches
        .get_at(
            &credential,
            (spent_at + CI_SPEND_GRACE)
                .checked_sub(Duration::from_secs(1))
                .unwrap()
        )
        .unwrap()
        .is_some());
    assert!(
        kb.watches
            .get_at(&credential, Instant::now() + CI_SPEND_GRACE)
            .unwrap()
            .is_none(),
        "spent: gone after the grace"
    );
    assert_eq!(
        call(&kb.as_token(&credential), state_req(COMMIT))
            .unwrap_err()
            .code,
        ErrorCode::Unauthorized
    );
}

/// A spend inside the grace never lengthens a credential, and a re-watch inside it confirms the
/// credential to the new episode's end.
#[test]
fn a_spent_credential_is_kept_by_a_re_watch_inside_the_grace() {
    let store = WatchCredentials::default();
    let p = Principal::operator();
    let at = Instant::now();
    let token = mint_at(&store, &p, COMMIT, Duration::from_hours(2), at).unwrap();
    store.spend_at(&token, at).unwrap();
    store
        .spend_at(&token, at + Duration::from_secs(30))
        .unwrap();
    let last = (at + CI_SPEND_GRACE)
        .checked_sub(Duration::from_secs(1))
        .unwrap();
    assert!(store.get_at(&token, last).unwrap().is_some());
    assert!(
        store.get_at(&token, at + CI_SPEND_GRACE).unwrap().is_none(),
        "spent to the first spend's grace: a later spend does not lengthen it"
    );
    let short = mint_at(&store, &p, &sha(7), Duration::from_secs(10), at).unwrap();
    store.spend_at(&short, at + Duration::from_mins(5)).unwrap();
    assert!(
        store
            .get_at(&short, at + Duration::from_secs(10) + CI_WATCH_GRACE)
            .unwrap()
            .is_none(),
        "a spend never outlives the episode's own end"
    );
    let token = mint_at(&store, &p, COMMIT, Duration::from_hours(2), at).unwrap();
    store.spend_at(&token, at).unwrap();
    let again = mint_at(
        &store,
        &p,
        COMMIT,
        Duration::from_hours(2),
        at + Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(again, token, "the re-watch reuses it");
    assert!(store
        .get_at(&token, at + Duration::from_hours(2))
        .unwrap()
        .is_some());
}

/// Two `ci.watch` calls by one principal at its cap minus one, at once: exactly one is admitted,
/// and the other is refused **before** its watch is asked for — the reservation counts at once, so
/// the refused call opened no watch and cleared no settle.
#[test]
fn two_concurrent_watches_at_the_cap_open_exactly_one() {
    let kb = Kb::new();
    let main = kb.ticket(None, "tool-1");
    for n in 1..MAX_PRINCIPAL_WATCH_CREDENTIALS {
        watched(&main, &sha(n as u64));
    }
    let asks = kb.poller.asks.lock().unwrap().len();
    *kb.poller.hold.lock().unwrap() = true;
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let (tx, rx) = std::sync::mpsc::channel();
    let threads: Vec<_> = [(sha(90), "tool-2"), (sha(91), "tool-3")]
        .into_iter()
        .map(|(commit, tool)| {
            let (b, barrier, tx) = (kb.ticket(None, tool), Arc::clone(&barrier), tx.clone());
            std::thread::spawn(move || {
                barrier.wait();
                tx.send(call(&b, watch_req(&commit))).unwrap();
            })
        })
        .collect();
    // The refused call answers while the admitted one is still held in its watch.
    let first = rx.recv_timeout(Duration::from_secs(10));
    kb.poller.release_hold();
    let second = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    for t in threads {
        t.join().unwrap();
    }
    let first = first.expect("one call answered while the other was held opening its watch");
    let e = first.unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert!(
        matches!(second, Ok(Response::CiWatching { .. })),
        "{second:?}"
    );
    assert_eq!(
        kb.poller.asks.lock().unwrap().len(),
        asks + 1,
        "the refused call asked for no watch"
    );
}

/// A refused watch cancels a fresh reservation, and keeps a holder's existing credential.
#[test]
fn a_refused_watch_cancels_a_fresh_reservation_and_keeps_a_reused_one() {
    let kb = Kb::new();
    let main = kb.ticket(None, "tool-1");
    let held = watched(&main, COMMIT);
    kb.poller.refuse.store(true, Ordering::SeqCst);
    let before = kb.watches.len();
    let e = call(&main, watch_req(&sha(2))).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    assert_eq!(
        kb.watches.len(),
        before,
        "the fresh reservation is cancelled"
    );
    let e = call(&main, watch_req(COMMIT)).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    assert!(kb.watches.contains(&held), "the reused credential is kept");
}

/// A session that ends while its watch opens takes the reservation with it: the watch answers
/// `Unauthorized`, never a credential that no longer resolves.
#[test]
fn a_release_while_the_watch_opens_refuses_the_credential() {
    let kb = Kb::new();
    let main = kb.ticket(None, "tool-1");
    let watches = Arc::clone(&kb.watches);
    *kb.poller.on_watch.lock().unwrap() = Some(Box::new(move || {
        watches.release("s", None).unwrap();
    }));
    let e = call(&main, watch_req(COMMIT)).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized, "{e:?}");
    assert_eq!(kb.watches.len(), 0);
}

/// A spelling of the repository in another case is the same watch and the same credential.
#[test]
fn a_repo_spelled_in_another_case_is_one_watch() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["jkb"]);
    let main = kb.ticket(None, "tool-1");
    let lower = match call(
        &main,
        json!({ "op": "ci.watch", "repo": "jkb", "commit": COMMIT }),
    )
    .unwrap()
    {
        Response::CiWatching { credential, .. } => credential,
        other => panic!("{other:?}"),
    };
    let upper = match call(
        &main,
        json!({ "op": "ci.watch", "repo": "JKB", "commit": COMMIT }),
    )
    .unwrap()
    {
        Response::CiWatching { credential, .. } => credential,
        other => panic!("{other:?}"),
    };
    assert_eq!(lower, upper);
    assert!(kb
        .poller
        .asks
        .lock()
        .unwrap()
        .iter()
        .all(|a| a.repo == "jkb"));
    match call(
        &kb.as_token(&lower),
        json!({ "op": "ci.state", "repo": "JKB", "commit": COMMIT }),
    )
    .unwrap()
    {
        Response::CiCommit { state } => assert_eq!(state.repo, "jkb"),
        other => panic!("{other:?}"),
    }
}

/// A commit that is not 40 hex digits is refused before the poller is asked.
#[test]
fn a_watch_names_a_full_commit() {
    let kb = Kb::new();
    for bad in ["abc", &"g".repeat(40)] {
        let e = call(&kb.op, watch_req(bad)).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
        let e = call(&kb.op, state_req(bad)).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    }
    assert!(kb.poller.asks.lock().unwrap().is_empty());
    let _ = &kb.db;
}
