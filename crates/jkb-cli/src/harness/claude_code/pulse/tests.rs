use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jkb_api::{ApiError, Backend, Request, Response};

use super::{read_all, tick, Fs, Reading, Sampler, HEARTBEAT_MS};

/// A disk of directories and stat results only: there is no way to ask it for a file's bytes, so
/// a sampler built on it reads none. It counts every question.
#[derive(Default)]
struct FakeFs {
    dirs: BTreeMap<PathBuf, Vec<String>>,
    files: RefCell<BTreeMap<PathBuf, (u64, i64)>>,
    asked: RefCell<Vec<PathBuf>>,
}

impl Fs for FakeFs {
    fn list(&self, dir: &Path) -> Vec<String> {
        self.asked.borrow_mut().push(dir.to_owned());
        self.dirs.get(dir).cloned().unwrap_or_default()
    }

    fn stat(&self, path: &Path) -> Option<(u64, i64)> {
        self.asked.borrow_mut().push(path.to_owned());
        self.files.borrow().get(path).copied()
    }
}

const S: &str = "11111111-2222-4333-8444-555555555555";

fn disk() -> FakeFs {
    let mut fs = FakeFs::default();
    let p = PathBuf::from("/p");
    fs.dirs
        .insert(p.clone(), vec!["-w-a".into(), "-w-b".into()]);
    let sub = p.join("-w-b").join(S).join("subagents");
    fs.dirs.insert(
        sub.clone(),
        vec![
            "agent-ab12.jsonl".into(),
            "agent-ab12.meta.json".into(),
            "agent-../x.jsonl".into(),
        ],
    );
    fs.files
        .borrow_mut()
        .insert(p.join("-w-b").join(format!("{S}.jsonl")), (100, 1_000));
    fs.files
        .borrow_mut()
        .insert(sub.join("agent-ab12.jsonl"), (50, 2_000));
    fs
}

/// The main transcript is found in whichever project holds it, and its subagents beside it; a name
/// that is not a subagent's transcript, or not a safe id, is skipped.
#[test]
fn readings_are_the_main_transcript_and_its_subagents() {
    let fs = disk();
    let r = read_all(&fs, Path::new("/p"), &[S.to_owned(), "../etc".to_owned()]);
    assert_eq!(
        r,
        vec![
            Reading {
                session: S.into(),
                agent_id: None,
                size: 100,
                mtime_ms: 1_000
            },
            Reading {
                session: S.into(),
                agent_id: Some("ab12".into()),
                size: 50,
                mtime_ms: 2_000
            },
        ]
    );
    assert!(
        fs.asked
            .borrow()
            .iter()
            .all(|p| !p.to_string_lossy().contains("..")),
        "an unsafe id is never put in a path: {:?}",
        fs.asked.borrow()
    );
}

fn reading(size: u64, mtime_ms: i64) -> Reading {
    Reading {
        session: S.into(),
        agent_id: None,
        size,
        mtime_ms,
    }
}

/// A pulse is sent on first sight and on a change of growing state; while a transcript keeps
/// growing, at most once per heartbeat; a quiet one is never sent again; a forgotten one is new.
#[test]
fn a_pulse_is_sent_only_on_a_state_change_or_the_heartbeat() {
    let mut s = Sampler::default();
    let t0 = 1_000_000;
    let r = [reading(10, t0)];
    assert_eq!(s.due(&r, t0).len(), 1, "first sight");
    let due = s.due(&r, t0);
    s.sent(&r, &due, t0);
    assert!(s.due(&r, t0 + 15_000).is_empty(), "unchanged and growing");
    let grown = [reading(20, t0 + 15_000)];
    assert!(
        s.due(&grown, t0 + 15_000).is_empty(),
        "still growing, inside the heartbeat"
    );
    let later = [reading(30, t0 + HEARTBEAT_MS)];
    assert_eq!(s.due(&later, t0 + HEARTBEAT_MS).len(), 1, "the heartbeat");
    let due = s.due(&later, t0 + HEARTBEAT_MS);
    s.sent(&later, &due, t0 + HEARTBEAT_MS);
    // It stops: a change of state once 90 s pass, then nothing however long it stays quiet.
    let quiet_at = t0 + HEARTBEAT_MS + 91_000;
    assert_eq!(s.due(&later, quiet_at).len(), 1, "growing -> quiet");
    let due = s.due(&later, quiet_at);
    s.sent(&later, &due, quiet_at);
    assert!(
        s.due(&later, quiet_at + 3_600_000).is_empty(),
        "quiet stays unsent"
    );
    // Its session ends: the transcript is forgotten, and seen again it is new.
    s.sent(&[], &[], quiet_at + 1);
    assert_eq!(s.due(&later, quiet_at + 2).len(), 1);
}

struct FakeDaemon {
    sessions: Vec<String>,
    stored: RefCell<Vec<jkb_core::claude_session::Pulse>>, // harness-leak: the registry's pulse row
}

impl Backend for FakeDaemon {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        match request {
            Request::SessionList { all: false, .. } => Ok(Response::ClaudeSessions {
                sessions: self
                    .sessions
                    .iter()
                    .map(|s| {
                        serde_json::from_value(serde_json::json!({
                            "session": s, "pid": "1", "instance": "h", "cwd": "/w", "seen_at": 1
                        }))
                        .expect("a session row")
                    })
                    .collect(),
                next: None,
            }),
            Request::SessionPulse { pulses } => {
                let n = pulses.len();
                self.stored.borrow_mut().extend(pulses);
                Ok(Response::Pulsed { stored: n })
            }
            other => panic!("the sampler asked {other:?}"),
        }
    }
}

/// A tick stats the live sessions' transcripts and sends what is due as one `session.pulse`; a
/// second tick with nothing changed sends nothing.
#[test]
fn a_tick_sends_what_is_due_and_nothing_twice() {
    let fs = disk();
    let d = FakeDaemon {
        sessions: vec![S.to_owned()],
        stored: RefCell::default(),
    };
    let mut s = Sampler::default();
    assert_eq!(tick(&d, &fs, Path::new("/p"), &mut s, 3_000).unwrap(), 2);
    assert_eq!(d.stored.borrow().len(), 2);
    assert_eq!(tick(&d, &fs, Path::new("/p"), &mut s, 4_000).unwrap(), 0);
    assert_eq!(d.stored.borrow().len(), 2);
}
