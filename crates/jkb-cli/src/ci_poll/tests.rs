use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use jkb_api::ci_poll::{CiPoll as _, CiPollHook, Opener, WatchAsk, WatchOpened};
use jkb_api::{Backend as _, Request, Response};
use jkb_core::staging::{CiState, CiVerdict};
use jkb_core::Db;

use super::{auth_for, log_host_allowed, trunk_rules, Answer, Ask, Bucket, Forge, Poller};

const POST: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222";
const HEAD: &str = "3333333333333333333333333333333333333333";
const BR: &str = "fleet/x";
const TOKEN: &str = "ghp_s3cr3t_token_value";
const API: &str = "https://api.github.com/repos/o/r";
const RUNS: &str = "https://api.github.com/repos/o/r/actions/runs?head_sha=1111111111111111111111111111111111111111&per_page=100&page=1";
const JOBS7: &str =
    "https://api.github.com/repos/o/r/actions/runs/7/jobs?filter=latest&per_page=100&page=1";
const JOBS8: &str =
    "https://api.github.com/repos/o/r/actions/runs/8/jobs?filter=latest&per_page=100&page=1";
const MIN: u64 = 60_000;

/// The runs query of `commit`, page `page`.
fn runs_url(commit: &str, page: u32) -> String {
    format!("{API}/actions/runs?head_sha={commit}&per_page=100&page={page}")
}

/// Run `id`'s jobs, page `page`.
fn jobs_url(id: u64, page: u32) -> String {
    format!("{API}/actions/runs/{id}/jobs?filter=latest&per_page=100&page={page}")
}

/// A hook a [`Canned`] forge runs once, when it is asked a URL starting with the given prefix.
type Hook = (String, Box<dyn FnOnce() + Send>);

/// Canned answers by URL (anything else a 404), and every request with the token it carried.
#[derive(Default)]
struct Canned {
    answers: Mutex<BTreeMap<String, Answer>>,
    asked: Mutex<Vec<(String, Option<String>)>>,
    /// Fail every request with an error naming the token it was given.
    leak: bool,
    /// Answer 404 to every request that carries a token.
    refuse_tokens: bool,
    hook: Mutex<Option<Hook>>,
    /// Per URL, answers given in turn before its canned one: `None` is a transport error.
    seq: Mutex<BTreeMap<String, VecDeque<Option<Answer>>>>,
}

impl Canned {
    fn answer(&self, url: &str, status: u16, body: &str) {
        self.answer_with(url, Answer::of(status, body));
    }

    /// Answer `url` with each of `answers` in turn (`None`: a transport error), then as canned.
    fn answer_seq(&self, url: &str, answers: Vec<Option<Answer>>) {
        self.seq
            .lock()
            .unwrap()
            .entry(url.to_owned())
            .or_default()
            .extend(answers);
    }

    fn answer_with(&self, url: &str, answer: Answer) {
        self.answers.lock().unwrap().insert(url.to_owned(), answer);
    }

    fn calls(&self) -> usize {
        self.asked.lock().unwrap().len()
    }

    fn asked(&self, url: &str) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(u, _)| u == url)
            .count()
    }
}

impl Forge for Arc<Canned> {
    fn get(&self, url: &str, _owner: &str, token: Option<&str>) -> Result<super::Answer> {
        self.asked
            .lock()
            .unwrap()
            .push((url.to_owned(), token.map(str::to_owned)));
        let hook = {
            let mut h = self.hook.lock().unwrap();
            if h.as_ref()
                .is_some_and(|(prefix, _)| url.starts_with(prefix.as_str()))
            {
                h.take()
            } else {
                None
            }
        };
        if let Some((_, run)) = hook {
            run();
        }
        if self.leak {
            anyhow::bail!(
                "connection reset while sending Bearer {}",
                token.unwrap_or("")
            );
        }
        if self.refuse_tokens && token.is_some() {
            return Ok(Answer::of(404, "{\"message\":\"Not Found\"}"));
        }
        let next = self
            .seq
            .lock()
            .unwrap()
            .get_mut(url)
            .and_then(VecDeque::pop_front);
        match next {
            Some(Some(answer)) => return Ok(answer),
            Some(None) => anyhow::bail!("connection reset"),
            None => {}
        }
        Ok(self
            .answers
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .unwrap_or_else(|| Answer::of(404, "{\"message\":\"Not Found\"}")))
    }
}

fn now_ms() -> u64 {
    u64::try_from(jkb_core::mq::now_ms()).unwrap()
}

/// A test's jkb home in `dir`: its canonical path, since a token is read only on a path with no
/// link in it (macOS's temporary directory is under the `/var` link). Never the host's own.
fn home(dir: &tempfile::TempDir) -> PathBuf {
    std::fs::canonicalize(dir.path()).unwrap()
}

/// Where the fallback token goes in `dir`.
fn token_path(dir: &tempfile::TempDir) -> PathBuf {
    home(dir).join(super::TOKEN_FILE)
}

/// Write `token` as the fallback `~/.jkb/github-token`, mode 600.
fn write_fallback(dir: &tempfile::TempDir, token: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = token_path(dir);
    std::fs::write(&path, format!("{token}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Write `token` as owner `o`'s token file, as the host keeps it: mode 600.
fn write_token(dir: &tempfile::TempDir, token: &str) -> PathBuf {
    write_owner_token(dir, "o", token)
}

fn write_owner_token(dir: &tempfile::TempDir, owner: &str, token: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let tokens = home(dir).join(super::OWNER_TOKENS_DIR);
    std::fs::create_dir_all(&tokens).unwrap();
    let path = tokens.join(owner);
    std::fs::write(&path, format!("{token}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path
}

/// A clock a test moves by hand.
#[derive(Clone)]
struct Clock(Arc<AtomicU64>);

impl Clock {
    fn new() -> Self {
        Self(Arc::new(AtomicU64::new(now_ms())))
    }

    fn get(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

/// A poller over `forge`, its home in `dir` (owner `o`'s token written when `token`), on `clock`,
/// with a host checkout whose origin matches the pin.
fn poller_on(forge: &Arc<Canned>, dir: &tempfile::TempDir, token: bool, clock: &Clock) -> Poller {
    if token {
        write_token(dir, TOKEN);
    }
    let c = clock.clone();
    Poller::new(
        Box::new(Arc::clone(forge)),
        home(dir),
        Box::new(move || c.get()),
    )
    .with_origin(Box::new(|_, _| {
        Ok(Some("git@github.com:o/r.git".to_owned()))
    }))
}

/// [`poller_on`] at a clock of its own.
fn poller(forge: &Arc<Canned>, dir: &tempfile::TempDir, token: bool) -> (Poller, Clock) {
    let clock = Clock::new();
    (poller_on(forge, dir, token, &clock), clock)
}

/// `principal` opens (or joins) the watch on `r`'s `commit` through `ci.watch`'s path.
fn watch(p: &Poller, db: &Db, commit: &str, principal: &str) -> Result<WatchOpened, String> {
    p.open(
        db,
        &WatchAsk {
            repo: "r".into(),
            commit: commit.into(),
            branch: Some(BR.into()),
            principal: principal.into(),
            opener: Opener::Watch,
        },
    )
}

/// Move the clock on by `ms`, then poll what is due.
fn tick(p: &Poller, db: &Db, clock: &Clock, ms: u64) -> Option<u64> {
    clock.advance(ms);
    p.run_due(db)
}

fn verdict(db: &Db, commit: &str) -> CiVerdict {
    let c = commit.to_owned();
    db.read(move |conn| jkb_core::staging::verdict_of(conn, "r", &c))
        .unwrap()
}

fn ledger(db: &Db, commit: &str) -> jkb_core::ci_ledger::CiCommit {
    let c = commit.to_owned();
    db.read(move |conn| jkb_core::ci_ledger::commit(conn, "r", &c))
        .unwrap()
}

/// A database with one task of repo `r` landed onto `BR` at post `post`, and `r`'s forge slug.
fn landed_db(post: &str) -> Db {
    let db = Db::open_in_memory().unwrap();
    land(&db, "task:a", post);
    db
}

fn land(db: &Db, uid: &str, post: &str) {
    let (uid, post) = (uid.to_owned(), post.to_owned());
    db.write_txn_with("t", move |c, m| {
        let id = jkb_core::task::create(
            c,
            m,
            &jkb_core::task::NewTask::new(uid.clone(), "t", jkb_core::task::Under::inbox_of("t")),
        )?;
        jkb_core::location::set_facet(c, m, id, jkb_core::location::FACET_REPO, "r")?;
        jkb_core::task::set_status(c, m, id, jkb_types::TaskStatus::InProgress)?;
        jkb_api::sessions::landed(
            c,
            m,
            &uid,
            &jkb_api::sessions::Landed {
                post: Some(post.clone()),
                ..jkb_api::sessions::Landed::new("w", BR, Some(HEAD.to_owned()))
            },
            None,
        )?;
        jkb_core::repo_forge::set(
            c,
            m,
            "r",
            Some((jkb_types::forge::ForgeId::parse("github:o/r").unwrap(), 42)),
            false,
            "operator",
        )?;
        Ok::<_, jkb_api::ApiError>(())
    })
    .unwrap();
}

fn run(id: u64, sha: &str, status: &str) -> String {
    run_attempt(id, 1, sha, status)
}

/// Attempt `attempt` of run `id`: GitHub's "Re-run jobs" keeps the id. Completed runs conclude
/// `success`.
fn run_attempt(id: u64, attempt: u64, sha: &str, status: &str) -> String {
    let conclusion = if status == "completed" {
        "\"success\""
    } else {
        "null"
    };
    run_full(id, attempt, sha, status, conclusion, 42)
}

/// A run with every field named; its `jobs_url`, `html_url` and `url` point at a hostile host, which
/// the poller never reads.
fn run_full(id: u64, attempt: u64, sha: &str, status: &str, conclusion: &str, repo: u64) -> String {
    format!(
        r#"{{"id":{id},"run_attempt":{attempt},"name":"CI","head_sha":"{sha}","status":"{status}",
            "conclusion":{conclusion},"event":"push","repository":{{"id":{repo}}},
            "jobs_url":"https://evil.example/jobs","html_url":"https://evil.example/run",
            "url":"https://evil.example/api"}}"#
    )
}

/// A run concluded `conclusion`.
fn run_concluded(id: u64, conclusion: &str) -> String {
    run_full(id, 1, POST, "completed", &format!("\"{conclusion}\""), 42)
}

fn runs(list: &[String]) -> String {
    format!(
        r#"{{"total_count":{},"workflow_runs":[{}]}}"#,
        list.len(),
        list.join(",")
    )
}

fn job(id: u64, name: &str, status: &str, conclusion: Option<&str>) -> String {
    job_with(id, name, status, conclusion, "2026-12-20T09:00:00Z")
}

/// A completed job started at `started` (a re-run starts later than the attempt it replaces).
fn job_at(id: u64, name: &str, conclusion: Option<&str>, started: &str) -> String {
    job_with(id, name, "completed", conclusion, started)
}

fn job_with(id: u64, name: &str, status: &str, conclusion: Option<&str>, started: &str) -> String {
    let conclusion = conclusion.map_or("null".to_owned(), |c| format!("\"{c}\""));
    format!(
        r#"{{"id":{id},"name":"{name}","status":"{status}","conclusion":{conclusion},
            "html_url":"https://evil.example/job/{id}",
            "started_at":"{started}","completed_at":"2026-12-20T11:02:30Z",
            "steps":[{{"name":"test","conclusion":"{}"}}]}}"#,
        if conclusion.contains("failure") {
            "failure"
        } else {
            "success"
        }
    )
}

fn jobs(list: &[String]) -> String {
    format!(
        r#"{{"total_count":{},"jobs":[{}]}}"#,
        list.len(),
        list.join(",")
    )
}

fn state(db: &Db) -> CiState {
    db.read(|c| jkb_core::staging::ci_state(c, "r", BR))
        .unwrap()
}

/// A watch's whole life: it polls the commit's runs by `head_sha`, records a completed run's jobs
/// with their run id and links built from the pin, settles only after two polls across [`SETTLE`],
/// and then closes; a closed watch makes no further call.
#[test]
fn a_watch_records_its_runs_settles_and_closes() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run(7, POST, "completed")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[
            job(1, "check", "completed", Some("success")),
            job(2, "ui", "completed", Some("success")),
        ]),
    );
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    let opened = watch(&p, &db, POST, "coord").unwrap();
    assert_eq!(opened.expires_at, opened.opened_at + 2 * 3_600_000);
    tick(&p, &db, &clock, 1);
    let rows = db
        .read(|c| jkb_core::check_run::show(c, "r", &[jkb_core::check_run::Selector::Commit(POST)]))
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.report.run_id == Some(7)));
    let mut urls: Vec<String> = rows.iter().filter_map(|r| r.report.url.clone()).collect();
    urls.sort();
    assert_eq!(
        urls,
        [
            "https://github.com/o/r/actions/runs/7/job/1",
            "https://github.com/o/r/actions/runs/7/job/2"
        ],
        "built from the pin and the ids, never the answer's html_url"
    );
    assert!(forge
        .asked
        .lock()
        .unwrap()
        .iter()
        .all(|(u, _)| u.starts_with("https://api.github.com/repos/o/r/")));
    assert_eq!(verdict(&db, POST), CiVerdict::Unknown, "not settled yet");
    tick(&p, &db, &clock, MIN);
    assert_eq!(
        verdict(&db, POST),
        CiVerdict::Unknown,
        "one minute is not SETTLE"
    );
    tick(&p, &db, &clock, MIN);
    assert_eq!(verdict(&db, POST), CiVerdict::Green);
    let l = ledger(&db, POST);
    assert!(l.settled_at.unwrap() > i64::try_from(opened.opened_at).unwrap());
    let view = p.watch_view("r", POST).unwrap();
    assert_eq!(view.closed.as_deref(), Some("settled"));
    assert_eq!(state(&db).verified_through, Some(1));
    let calls = forge.calls();
    assert_eq!(tick(&p, &db, &clock, 10 * MIN), None, "no watch open");
    assert_eq!(forge.calls(), calls, "a closed watch makes no call");
}

/// With no token file nothing carries a token, and the bearer header is only ever for
/// `api.github.com`.
#[test]
fn no_token_sends_no_authorization_and_a_token_goes_to_the_api_only() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, false);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    let asked = forge.asked.lock().unwrap().clone();
    assert!(!asked.is_empty());
    assert!(asked.iter().all(|(_, t)| t.is_none()), "{asked:?}");
    assert_eq!(
        auth_for("https://api.github.com/repos/o/r", "o", None),
        None
    );
    assert_eq!(
        auth_for("https://api.github.com/repos/o/r", "o", Some("t")).as_deref(),
        Some("Bearer t")
    );
    assert_eq!(
        auth_for(
            "https://api.github.com/repos/O/r/actions/runs",
            "o",
            Some("t")
        )
        .as_deref(),
        Some("Bearer t"),
        "an owner compares ignoring case"
    );
    for elsewhere in [
        "https://github.com/o/r",
        "https://api.github.com.evil.example/x",
        "http://api.github.com/repos/o/r",
        "https://productionresultssa1.blob.core.windows.net/log",
        // Owner A's token is never sent for owner B, nor outside `repos/<owner>/`.
        "https://api.github.com/repos/b/r",
        "https://api.github.com/repos/ob/r",
        "https://api.github.com/repos/o",
        "https://api.github.com/user/repos",
    ] {
        assert_eq!(auth_for(elsewhere, "o", Some("t")), None, "{elsewhere}");
    }
    assert_eq!(
        auth_for("https://api.github.com/repos//r", "", Some("t")),
        None
    );
}

/// The trunk rules come from the rulesets alone (the branch-protection call is dropped): a
/// `required_status_checks` rule says yes, none says no, a refusal (a 403 included) says unknown
/// and changes nothing else.
#[test]
fn the_trunk_rules_say_whether_main_requires_ci() {
    const RULES: &str = "https://api.github.com/repos/o/r/rules/branches/main";
    let ask_with = |status: u16, rules: &str| {
        let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
        forge.answer(RULES, status, rules);
        let (p, _) = poller(&forge, &dir, false);
        let pin = pin();
        let token = super::owner_token(&home(&dir), "o", &no_gh);
        let ask = Ask {
            poller: &p,
            pin: &pin,
            token: &token,
        };
        let out = trunk_rules(&ask, "main").unwrap();
        assert_eq!(forge.calls(), 1, "rulesets only");
        assert_eq!(p.charged(Bucket::Housekeeping), 1);
        out
    };
    assert_eq!(
        ask_with(
            200,
            r#"[{"type":"pull_request"},{"type":"required_status_checks","parameters":{}}]"#
        ),
        Some(true)
    );
    assert_eq!(ask_with(200, r#"[{"type":"deletion"}]"#), Some(false));
    assert_eq!(ask_with(403, r#"{"message":"Forbidden"}"#), None);
}

/// The pin the tests' database holds.
fn pin() -> jkb_types::forge::PinnedForge {
    let db = landed_db(POST);
    db.read(|c| jkb_core::repo_forge::get(c, "r"))
        .unwrap()
        .unwrap()
}

/// `staging.ci.poll` opens a watch on the branch's newest unverified post (no forge call of its
/// own), and answers the state; the watch is then polled; a backend with no poller refuses it.
#[test]
fn staging_ci_poll_opens_a_watch_on_the_newest_unverified_post() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run(7, POST, "completed")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "check", "completed", Some("success"))]),
    );
    forge.answer(
        "https://api.github.com/repos/o/r/rules/branches/main",
        200,
        r#"[{"type":"required_status_checks"}]"#,
    );
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    let p = Arc::new(p);
    let b = jkb_api::LocalBackend::new(db.clone()).with_ci_poll(CiPollHook(p.clone()));
    let ask = Request::StagingCiPoll {
        repo: "r".into(),
        branch: BR.into(),
    };
    let Response::StagingCi { .. } = b.call(ask.clone()).unwrap() else {
        panic!("not a CI state");
    };
    assert_eq!(forge.calls(), 0, "opening makes no forge call");
    assert!(p.watch_view("r", POST).unwrap().open);
    for _ in 0..3 {
        tick(&p, &db, &clock, MIN);
    }
    let Response::StagingCi { state } = b
        .call(Request::StagingCiState {
            repo: "r".into(),
            branch: BR.into(),
        })
        .unwrap()
    else {
        panic!("not a CI state");
    };
    assert_eq!(state.verified_through, Some(1), "{state:?}");
    assert_eq!(state.main_requires_ci, Some(true));
    assert!(
        state.polled_at.is_some() && state.poll_error.is_none(),
        "{state:?}"
    );
    assert!(jkb_api::LocalBackend::new(db).call(ask).is_err());
}

/// `task.landed` writes no forge metadata, and a landing body naming a forge is refused as an
/// unknown field: the container cannot choose where the host's token goes.
#[test]
fn a_landing_writes_no_forge_metadata() {
    let db = Db::open_in_memory().unwrap();
    db.write_txn_with("t", |c, m| {
        let id = jkb_core::task::create(
            c,
            m,
            &jkb_core::task::NewTask::new("task:a", "t", jkb_core::task::Under::inbox_of("t")),
        )?;
        jkb_core::location::set_facet(c, m, id, jkb_core::location::FACET_REPO, "r")?;
        jkb_core::task::set_status(c, m, id, jkb_types::TaskStatus::InProgress)?;
        jkb_api::sessions::landed(
            c,
            m,
            "task:a",
            &jkb_api::sessions::Landed {
                post: Some(POST.to_owned()),
                ..jkb_api::sessions::Landed::new("w", BR, Some(HEAD.to_owned()))
            },
            None,
        )?;
        Ok::<_, jkb_api::ApiError>(())
    })
    .unwrap();
    db.read(|c| {
        assert_eq!(jkb_core::repo_forge::get(c, "r")?, None);
        if let Some(id) = jkb_core::ns::get(c, "repos/r")? {
            let md = jkb_core::ns::get_metadata(c, id)?.unwrap_or_default();
            assert!(
                md.get("forge").is_none() && md.get("forge_slug").is_none(),
                "{md}"
            );
        }
        Ok(())
    })
    .unwrap();
    let mut body = serde_json::json!({
        "op": "task.landed", "uid": "task:a", "landed": { "branch": "w", "onto": BR },
    });
    assert!(serde_json::from_value::<Request>(body.clone()).is_ok());
    // A client one build older still sends a slug: accepted for that one build, and dropped, so it
    // can reach neither the store nor the poller.
    body["landed"]["forge"] = serde_json::json!("github:evil/r");
    let parsed = serde_json::from_value::<Request>(body).expect("an older client's landing parses");
    let sent = serde_json::to_value(&parsed).unwrap();
    assert!(sent["landed"].get("forge").is_none(), "{sent}");
}

/// Live: this checkout's repository's newest run, read through the poller's own calls with the
/// host's token for its owner, and the job log's 302 measured against [`super::LOG_HOSTS`]. The pin
/// is made as `jkb repo forge --set` makes it (the id looked up, stored, and read back), in a
/// scratch database. Needs the network and a token at `~/.jkb/github-tokens/<owner>` (or the
/// fallback).
#[test]
#[ignore = "needs api.github.com and the host's token"]
fn live_a_real_run_is_read() {
    let home = PathBuf::from(std::env::var("HOME").unwrap()).join(".jkb");
    let p = Poller::host(&home);
    let origin = crate::gitrepo::remote_url(&crate::git_checkout(), "origin")
        .unwrap()
        .expect("an origin");
    let id = jkb_types::forge::github_slug(&origin).expect("origin is on GitHub");
    let token = super::owner_token(&home, id.owner(), &|| super::gh_login(&home));
    let repo_id = super::lookup_repo_id(p.forge.as_ref(), &id, &token, now_ms()).unwrap();
    let db = Db::open_in_memory().unwrap();
    let pinned = id.clone();
    let pin = db
        .write_txn("live", move |c, m| {
            jkb_core::repo_forge::set(c, m, "live", Some((pinned, repo_id)), false, "operator")
        })
        .unwrap()
        .expect("pinned");
    let ask = Ask {
        poller: &p,
        pin: &pin,
        token: &token,
    };
    let newest: super::Runs = ask
        .json(&ask.api("actions/runs?per_page=1"), Bucket::Polls)
        .unwrap_or_else(|f| panic!("{f:?}"));
    let run = newest.workflow_runs.first().expect("a run");
    let seen = super::seen_of(run, &run.head_sha, repo_id);
    assert_ne!(seen.status, jkb_core::ci_ledger::UNACCOUNTABLE, "{seen:?}");
    let (jobs, complete) = super::jobs_of(&ask, run.id).unwrap_or_else(|f| panic!("{f:?}"));
    assert!(complete && !jobs.is_empty());
    eprintln!("main requires CI: {:?}", trunk_rules(&ask, "main"));
    // The log's redirect, measured: where GitHub sends it, and whether LOG_HOSTS admits it.
    let log = ask
        .answer(
            &ask.api(&format!("actions/jobs/{}/logs", jobs[0].id)),
            Bucket::Finishing,
        )
        .unwrap_or_else(|f| panic!("{f:?}"));
    eprintln!("log answer: {}", log.status);
    if let Some(to) = &log.location {
        let host = to
            .strip_prefix("https://")
            .and_then(|r| r.split('/').next())
            .unwrap_or("not https");
        eprintln!("log redirect host: {host}");
        assert!(log_host_allowed(to), "LOG_HOSTS does not admit {host}");
    }
}

/// The passing jobs of a half-finished run are not recorded: they would green a commit whose
/// remaining jobs have not run. Its failures are, at once.
#[test]
fn a_pending_run_records_only_its_failures() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run(7, POST, "in_progress")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[
            job(1, "check", "completed", Some("success")),
            job(2, "static", "completed", Some("failure")),
            job(3, "ui", "in_progress", None),
        ]),
    );
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    for _ in 0..4 {
        tick(&p, &db, &clock, MIN);
    }
    let s = state(&db);
    assert_eq!(s.verified_through, None, "{s:?}");
    assert!(
        s.red.is_none(),
        "a first attempt still running is not red: {s:?}"
    );
    let rows = db
        .read(|c| jkb_core::check_run::show(c, "r", &[jkb_core::check_run::Selector::Commit(POST)]))
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].report.command, "CI/static");
    assert!(p.watch_view("r", POST).unwrap().open, "still running: open");
}

/// Every text value in every table of `db`: the changelog, the check runs, everything a poll wrote.
fn every_stored_text(db: &Db) -> String {
    // Whole by design: jkb-core's plan audit allows this label's scans (its `plan_audit::suite`).
    jkb_core::activity::labelled("test.table_dump", || every_stored_text_now(db)).0
}

/// [`every_stored_text`], read now.
fn every_stored_text_now(db: &Db) -> String {
    db.read(|c| {
        let tables: Vec<String> = c
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut all = String::new();
        for t in tables {
            let mut stmt = c.prepare(&format!("SELECT * FROM \"{}\"", t.replace('"', "\"\"")))?;
            let n = stmt.column_count();
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                for i in 0..n {
                    match row.get_ref(i)? {
                        rusqlite::types::ValueRef::Text(b) | rusqlite::types::ValueRef::Blob(b) => {
                            all.push_str(&String::from_utf8_lossy(b));
                            all.push('\n');
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(all)
    })
    .unwrap()
}

/// The sentinel token of [`a_sentinel_token_appears_in_no_output_on_any_path`].
const SENTINEL: &str = "github_pat_SENTINEL_9f3c2a7e_do_not_print";

/// The forge for one case of [`a_sentinel_token_appears_in_no_output_on_any_path`].
fn sentinel_forge(case: &str) -> Arc<Canned> {
    let forge = Arc::new(Canned {
        leak: case == "unreachable",
        ..Canned::default()
    });
    match case {
        "success" | "refused" => {
            forge.answer(RUNS, 200, &runs(&[run(7, POST, "completed")]));
            forge.answer(
                JOBS7,
                200,
                &jobs(&[
                    job(1, "check", "completed", Some("success")),
                    job(2, "ui", "completed", Some("failure")),
                ]),
            );
        }
        "401" | "403" | "404" => {
            let status: u16 = case.parse().unwrap();
            // A forge's error body naming the token is never carried either.
            forge.answer(RUNS, status, &format!(r#"{{"message":"bad {SENTINEL}"}}"#));
        }
        _ => {}
    }
    forge
}

/// What one case's poll error and token warning say, and that `staging.ci.state` (`state`, as
/// JSON) carries the warning.
fn assert_sentinel_poll_facts(case: &str, why: Option<&str>, warning: Option<&str>, state: &str) {
    if case == "refused" {
        let w = warning.unwrap_or_default();
        assert!(
            w.contains("~/.jkb/github-tokens/o was not used") && w.contains("unauthenticated"),
            "{case}: {w:?}"
        );
        assert!(
            state.contains(w),
            "{case}: staging.ci.state carries the warning"
        );
    } else {
        assert_eq!(warning, None, "{case}");
    }
    let expect = match case {
        "success" | "refused" => {
            assert_eq!(why, None, "{case}");
            return;
        }
        "401" | "403" => "o's token was refused",
        "404" => "not covered by o's token",
        _ => "could not reach api.github.com",
    };
    assert!(why.unwrap().contains(expect), "{case}: {why:?}");
}

/// A sentinel token, sent on every request, appears in no output on any path: success, 401, 403,
/// 404 and a transport failure that names it, and a refused file holding it, which a public
/// repository polls past unauthenticated. Looked for in the poll error, the token warning, the poll
/// status, the log line a poll error prints (which is the poll error), both ops' answers, and every
/// value stored in the database, the changelog included. The token warning names the file only as
/// `~/.jkb/github-token`, never by its host path.
#[test]
fn a_sentinel_token_appears_in_no_output_on_any_path() {
    use std::os::unix::fs::PermissionsExt as _;
    for case in ["success", "401", "403", "404", "unreachable", "refused"] {
        let dir = tempfile::tempdir().unwrap();
        let forge = sentinel_forge(case);
        let db = landed_db(POST);
        let path = write_token(&dir, SENTINEL);
        if case == "refused" {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let host_path = path.display().to_string();
        let clock = Clock::new();
        let p = Arc::new(poller_on(&forge, &dir, false, &clock));
        let b = jkb_api::LocalBackend::new(db.clone()).with_ci_poll(CiPollHook(p.clone()));
        let polled = b
            .call(Request::StagingCiPoll {
                repo: "r".into(),
                branch: BR.into(),
            })
            .unwrap();
        tick(&p, &db, &clock, 1);
        let state = b
            .call(Request::StagingCiState {
                repo: "r".into(),
                branch: BR.into(),
            })
            .unwrap();
        let state = serde_json::to_string(&state).unwrap();
        let asked = forge.asked.lock().unwrap().clone();
        assert!(!asked.is_empty(), "{case}");
        let sent = (case != "refused").then_some(SENTINEL);
        assert!(
            asked.iter().all(|(_, t)| t.as_deref() == sent),
            "{case}: {asked:?}"
        );
        let status = p.status("r", BR);
        let why = status.poll_error.clone();
        let warning = status.token_warning.clone();
        assert_sentinel_poll_facts(case, why.as_deref(), warning.as_deref(), &state);
        for (what, text) in [
            ("poll error", why.unwrap_or_default()),
            ("token warning", warning.unwrap_or_default()),
            ("poll status", format!("{status:?}")),
            ("poll answer", serde_json::to_string(&polled).unwrap()),
            ("state answer", state.clone()),
            (
                "poller",
                format!("{:?}", super::owner_token(&home(&dir), "o", &no_gh)),
            ),
            ("watch", format!("{:?}", p.watch_view("r", POST))),
            ("database", every_stored_text(&db)),
        ] {
            assert!(
                !text.contains(SENTINEL),
                "{case}: the {what} holds the token: {text}"
            );
            assert!(
                !text.contains(&host_path),
                "{case}: the {what} holds the file's host path: {text}"
            );
        }
        if case == "success" || case == "refused" {
            assert!(
                every_stored_text(&db).contains("ci-poll"),
                "the jobs were recorded"
            );
        }
    }
}

/// A token file that is not a mode-600 regular file of this user with no link on its path is not
/// read: nothing carries a token, and a refused request says why the token was not used.
#[test]
fn a_token_file_that_is_not_private_is_not_used() {
    use std::os::unix::fs::{symlink, PermissionsExt as _};
    let refused_hint = "was not used: it must be a regular file this user owns, mode 600";
    let source = tempfile::tempdir().unwrap();
    let real = write_token(&source, TOKEN);
    let linked_dir = tempfile::tempdir().unwrap();
    let loose_dir = tempfile::tempdir().unwrap();
    for (what, dir) in [("loose", &loose_dir), ("link", &linked_dir)] {
        let at = home(dir).join(super::OWNER_TOKENS_DIR).join("o");
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        if what == "loose" {
            std::fs::write(&at, TOKEN).unwrap();
            std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o644)).unwrap();
        } else {
            symlink(&real, &at).unwrap();
        }
        // A fallback that would be used is not: the owner has a file, which fails the rule.
        write_fallback(dir, "ghp_fallback_never_sent");
        let forge = Arc::new(Canned::default());
        let db = landed_db(POST);
        let (p, clock) = poller(&forge, dir, false);
        watch(&p, &db, POST, "coord").unwrap();
        tick(&p, &db, &clock, 1);
        let asked = forge.asked.lock().unwrap().clone();
        assert!(!asked.is_empty(), "{what}");
        assert!(asked.iter().all(|(_, t)| t.is_none()), "{what}: {asked:?}");
        let status = p.status("r", BR);
        let why = status.poll_error.unwrap();
        assert!(why.contains("private or missing"), "{what}: {why}");
        assert!(!why.contains(TOKEN), "{what}: {why}");
        let warning = status.token_warning.unwrap();
        assert!(warning.contains(refused_hint), "{what}: {warning}");
        assert!(!warning.contains(TOKEN), "{what}: {warning}");
    }
    // The same file at mode 600 is used.
    let loose = home(&loose_dir).join(super::OWNER_TOKENS_DIR).join("o");
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o600)).unwrap();
    let forge = Arc::new(Canned::default());
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &loose_dir, false);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    let asked = forge.asked.lock().unwrap().clone();
    assert!(
        asked.iter().all(|(_, t)| t.as_deref() == Some(TOKEN)),
        "{asked:?}"
    );
    assert_eq!(
        p.status("r", BR).token_warning,
        None,
        "a used token warns of nothing"
    );
}

/// A proposal is shown and never used: with no pin, an `origin` on GitHub is only a proposal, and
/// the poll makes no forge call.
#[test]
fn a_proposal_is_shown_and_never_used() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    db.write_txn("t", |c, m| {
        jkb_core::repo_forge::set(c, m, "r", None, false, "operator")
    })
    .unwrap();
    let (p, clock) = poller(&forge, &dir, true);
    let p = Arc::new(p);
    let b = jkb_api::LocalBackend::new(db.clone()).with_ci_poll(CiPollHook(p.clone()));
    match b.call(Request::RepoForgeShow { repo: "r".into() }).unwrap() {
        Response::RepoForge { pin, proposal, .. } => {
            assert_eq!(pin, None);
            assert_eq!(proposal.as_deref(), Some("github:o/r"));
        }
        other => panic!("{other:?}"),
    }
    let why = watch(&p, &db, POST, "coord").unwrap_err();
    assert!(why.contains("no forge pinned for r"), "{why}");
    assert_eq!(tick(&p, &db, &clock, MIN), None, "nothing opened");
    assert!(forge.asked.lock().unwrap().is_empty(), "no forge call");
}

/// The host reads `origin` only from a mounted checkout under its `~/repos`.
#[test]
fn the_host_origin_is_read_only_from_a_mount_under_repos() {
    let root = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(root.path()).unwrap();
    let repos = root.join("repos");
    let inside = repos.join("r");
    let outside = root.join("elsewhere");
    for dir in [&inside, &outside] {
        std::fs::create_dir_all(dir).unwrap();
        crate::gitrepo::init_new(dir).unwrap();
        let config = dir.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("[remote \"origin\"]\n\turl = git@github.com:o/r.git\n");
        std::fs::write(&config, text).unwrap();
    }
    let db = Db::open_in_memory().unwrap();
    let mount = |dir: &std::path::Path, repo: &str| {
        let (uri, ns) = (format!("file://{}", dir.display()), format!("repos/{repo}"));
        db.write_txn("t", move |c, m| {
            let id = jkb_core::ns::ensure(c, m, &ns)?;
            jkb_core::mount::create(
                c,
                m,
                id,
                &uri,
                jkb_types::SyncMode::Bidirectional,
                "document",
                None,
                None,
                jkb_types::ConflictPolicy::Manual,
            )
        })
        .unwrap();
    };
    mount(&inside, "r");
    mount(&outside, "q");
    assert_eq!(
        super::host_origin(&db, "R", &repos).unwrap().as_deref(),
        Some("git@github.com:o/r.git")
    );
    let e = super::host_origin(&db, "q", &repos).unwrap_err();
    assert!(
        e.contains("not a directory under the host's ~/repos"),
        "{e}"
    );
    let e = super::host_origin(&db, "none", &repos).unwrap_err();
    assert!(e.contains("no mount"), "{e}");
}

/// No token file and no usable `gh` login: the poll is unauthenticated, and its warning names `gh
/// auth status` on the host, not a refused file.
#[test]
fn no_token_file_and_no_gh_login_warns_to_check_gh() {
    let dir = tempfile::tempdir().unwrap();
    let forge = Arc::new(Canned::default());
    forge.answer(RUNS, 200, &runs(&[]));
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, false);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    let warning = p.status("r", BR).token_warning.unwrap_or_default();
    assert!(
        warning.contains("`gh auth status` on the host") && warning.contains("unauthenticated"),
        "{warning}"
    );
    assert!(!warning.contains("was not used"), "{warning}");
    assert!(forge.asked.lock().unwrap().iter().all(|(_, t)| t.is_none()));
}

/// The pin's and the poller's `gh` login when a test has none: `gh` is never run by a test.
fn no_gh() -> super::GhLogin {
    super::GhLogin::NotInstalled
}

/// `gh` asked through a counter: how many times `owner_token` consulted it.
fn counting_login(
    login: fn() -> super::GhLogin,
) -> (Arc<AtomicU64>, Box<super::LoginReader<'static>>) {
    let n = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&n);
    (
        n,
        Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            login()
        }),
    )
}

/// Write `contents` (no newline added) at `path`, mode `mode`.
fn write_mode(path: &std::path::Path, contents: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A token file as an [`owner_token`](super::owner_token) case lays it out.
#[derive(Clone, Copy)]
enum TokenFileIs {
    Valid,
    Refused,
    Empty,
    Absent,
}

/// One case of the token sources: the owner's file, the shared file, what `gh` answers, and the
/// expected bearer, source and number of times `gh` is asked.
struct SourceCase {
    owner: TokenFileIs,
    shared: TokenFileIs,
    login: fn() -> super::GhLogin,
    bearer: Option<&'static str>,
    source: super::TokenSource,
    asked: u64,
}

const GH_LOGIN_TOKEN: &str = "gho_from_gh";

/// Lay `file` out at `path` holding `token`: mode 600, a refused mode 644, empty, or nothing.
fn lay_out(file: TokenFileIs, path: &std::path::Path, token: &str) {
    match file {
        TokenFileIs::Valid => write_mode(path, &format!("{token}\n"), 0o600),
        TokenFileIs::Refused => write_mode(path, &format!("{token}\n"), 0o644),
        TokenFileIs::Empty => write_mode(path, "", 0o600),
        TokenFileIs::Absent => {}
    }
}

/// Run one [`SourceCase`] in a fresh home.
fn check_source_case(i: usize, case: &SourceCase) {
    let dir = tempfile::tempdir().unwrap();
    let h = home(&dir);
    lay_out(
        case.owner,
        &h.join(super::OWNER_TOKENS_DIR).join("o"),
        "owner_t",
    );
    lay_out(case.shared, &h.join(super::TOKEN_FILE), "shared_t");
    let (n, reader) = counting_login(case.login);
    let got = super::owner_token(&h, "o", &*reader);
    assert_eq!(got.token.bearer(), case.bearer, "case {i}");
    assert_eq!(got.source, case.source, "case {i}");
    assert_eq!(
        n.load(Ordering::SeqCst),
        case.asked,
        "case {i}: gh consulted"
    );
    let refused = matches!(case.owner, TokenFileIs::Refused)
        || matches!(
            (case.owner, case.shared),
            (TokenFileIs::Absent, TokenFileIs::Refused)
        );
    assert_eq!(
        matches!(got.token, super::Token::Refused),
        refused,
        "case {i}"
    );
    assert!(!format!("{got:?}").contains(GH_LOGIN_TOKEN), "case {i}");
}

/// The order of sources: the owner's file (valid, refused or empty) decides, else the shared file,
/// else `gh`'s login; `gh` is never asked while a file applies, and never falls in for a refused or
/// empty one.
#[test]
fn owner_token_reads_the_files_first_and_gh_only_when_neither_exists() {
    use super::{GhLogin, TokenSource};
    use TokenFileIs::{Absent, Empty, Refused, Valid};
    let gh = || GhLogin::Token(GH_LOGIN_TOKEN.to_owned());
    let failed = || GhLogin::Failed;
    let case = |owner, shared, login: fn() -> GhLogin, bearer, source, asked| SourceCase {
        owner,
        shared,
        login,
        bearer,
        source,
        asked,
    };
    let cases = [
        case(Valid, Valid, gh, Some("owner_t"), TokenSource::OwnerFile, 0),
        case(
            Valid,
            Absent,
            gh,
            Some("owner_t"),
            TokenSource::OwnerFile,
            0,
        ),
        case(Refused, Valid, gh, None, TokenSource::None, 0),
        case(Refused, Absent, gh, None, TokenSource::None, 0),
        case(Empty, Valid, gh, None, TokenSource::None, 0),
        case(Empty, Absent, gh, None, TokenSource::None, 0),
        case(
            Absent,
            Valid,
            gh,
            Some("shared_t"),
            TokenSource::SharedFile,
            0,
        ),
        case(Absent, Refused, gh, None, TokenSource::None, 0),
        case(Absent, Empty, gh, None, TokenSource::None, 0),
        case(
            Absent,
            Absent,
            gh,
            Some(GH_LOGIN_TOKEN),
            TokenSource::GhLogin,
            1,
        ),
        case(Absent, Absent, failed, None, TokenSource::None, 1),
        case(Absent, Absent, no_gh, None, TokenSource::None, 1),
    ];
    for (i, c) in cases.iter().enumerate() {
        check_source_case(i, c);
    }
}

/// `gh auth token`'s output is a token only as one short line of `[A-Za-z0-9_]`; anything else is
/// unusable, and no part of it shows in the answer's `Debug`.
#[test]
fn gh_s_output_is_a_token_only_as_one_short_word() {
    use super::{parse_login, GhLogin};
    assert!(matches!(parse_login(b"gho_abc123\n"), GhLogin::Token(t) if t == "gho_abc123"));
    let long = "a".repeat(256);
    for bad in [
        &b"gho_abc\nsecond"[..],
        b"gho abc",
        long.as_bytes(),
        b"",
        b"  \n",
        b"\xff\xfegho",
        b"gho-abc",
    ] {
        let got = parse_login(bad);
        assert!(matches!(got, GhLogin::Unusable), "{bad:?}: {got:?}");
        assert_eq!(format!("{got:?}"), "Unusable");
    }
    assert_eq!(
        format!("{:?}", GhLogin::Token("gho_secret_value".into())),
        "Token(..)"
    );
}

/// `gh auth token` runs by absolute path, in the jkb home, with gh's selection, the enterprise
/// tokens and its debug output removed, and stderr discarded.
#[test]
fn gh_is_run_by_absolute_path_with_its_selection_removed() {
    let home = std::path::Path::new("/jkb-home");
    for program in super::GH_PROGRAMS {
        assert!(program.starts_with('/'), "{program}");
    }
    let cmd = super::gh_cmd(super::GH_PROGRAMS[0], home);
    assert_eq!(cmd.get_program(), "/opt/homebrew/bin/gh");
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        ["auth", "token", "--hostname", "github.com"]
    );
    assert_eq!(cmd.get_current_dir(), Some(home));
    let mut removed: Vec<String> = cmd
        .get_envs()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    removed.sort();
    let mut expected: Vec<String> = super::GH_REMOVED_ENV
        .iter()
        .chain(crate::gitrepo::REPO_SELECTION_VARS)
        .map(|v| (*v).to_owned())
        .collect();
    expected.sort();
    expected.dedup();
    assert_eq!(removed, expected);
    for var in [
        "GH_DEBUG",
        "GH_ENTERPRISE_TOKEN",
        "GH_HOST",
        "GH_REPO",
        "GITHUB_ENTERPRISE_TOKEN",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
    ] {
        assert!(removed.iter().any(|r| r == var), "{var} is removed");
    }
    for keep in ["GH_TOKEN", "GITHUB_TOKEN"] {
        assert!(
            !removed.iter().any(|r| r == keep),
            "{keep} stays: it is the operator's way to choose gh's login"
        );
    }
    let debug = format!("{cmd:?}");
    assert!(debug.contains("auth") && debug.contains("token"), "{debug}");
}

/// A poll with `gh`'s login sends it only to `api.github.com/repos/<owner>/` URLs, and a 404 with it
/// is retried once without it, as the shared file's is: it was not chosen for this owner.
#[test]
fn a_gh_login_goes_only_to_the_owner_s_api_urls_and_is_retried_anonymously() {
    let dir = tempfile::tempdir().unwrap();
    let forge = Arc::new(Canned {
        refuse_tokens: true,
        ..Canned::default()
    });
    forge.answer(RUNS, 200, &runs(&[]));
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, false);
    let (n, reader) = counting_login(|| super::GhLogin::Token(TOKEN.to_owned()));
    let p = p.with_login(reader);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    let asked = forge.asked.lock().unwrap().clone();
    assert!(n.load(Ordering::SeqCst) >= 1, "gh was asked");
    assert!(
        asked.iter().any(|(_, t)| t.as_deref() == Some(TOKEN)),
        "{asked:?}"
    );
    for (url, t) in &asked {
        if t.is_some() {
            assert!(url.starts_with("https://api.github.com/repos/o/"), "{url}");
        }
    }
    let runs_asked: Vec<_> = asked.iter().filter(|(u, _)| u == RUNS).cloned().collect();
    assert_eq!(
        runs_asked,
        [
            (RUNS.to_owned(), Some(TOKEN.to_owned())),
            (RUNS.to_owned(), None)
        ],
        "one retry without gh's login"
    );
    assert_eq!(p.status("r", BR).token_warning, None);
}

/// Live, on the host: with `gh` logged in, a private repository of the operator's pins with its
/// login. Needs the network and `gh auth login`; name the repository in `JKB_LIVE_PRIVATE_REPO`
/// (`github:<owner>/<name>`).
#[test]
#[ignore = "needs api.github.com and a logged-in gh on the host"]
fn live_a_private_repo_pins_with_gh_s_login() {
    let home = PathBuf::from(std::env::var("HOME").unwrap()).join(".jkb");
    let repo = std::env::var("JKB_LIVE_PRIVATE_REPO").expect("JKB_LIVE_PRIVATE_REPO");
    let login = {
        let home = home.clone();
        move || super::gh_login(&home)
    };
    let ask = crate::gate_cli::pin_ask(&super::Http::new(), &home, &repo, &login).unwrap();
    assert!(ask.repo_id > 0);
}

/// The 40-digit commit numbered `n`.
fn sha(n: u64) -> String {
    format!("{n:040x}")
}

/// A forge where `commit` has one completed green run 7 with one passing job.
fn green_forge(commit: &str) -> Arc<Canned> {
    let forge = Arc::new(Canned::default());
    forge.answer(
        &runs_url(commit, 1),
        200,
        &runs(&[run(7, commit, "completed")]),
    );
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "check", "completed", Some("success"))]),
    );
    forge
}

/// Poll the watch three times a minute apart: enough to settle a complete run set.
fn settle(p: &Poller, db: &Db, clock: &Clock) {
    for _ in 0..3 {
        tick(p, db, clock, MIN);
    }
}

/// M2: a commit settled green, then the daemon restarts (a new poller on the same database, its
/// memory gone). The first `ci.watch` clears the old settle, so nothing reads green until a poll
/// after its own open settles again.
#[test]
fn a_restart_never_trusts_a_settle_from_before_the_open() {
    let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let clock = Clock::new();
    let first = poller_on(&forge, &dir, true, &clock);
    watch(&first, &db, POST, "coord").unwrap();
    settle(&first, &db, &clock);
    assert_eq!(verdict(&db, POST), CiVerdict::Green);
    let restarted = poller_on(&forge, &dir, true, &clock);
    clock.advance(MIN);
    let opened = watch(&restarted, &db, POST, "coord").unwrap();
    assert_eq!(ledger(&db, POST).settled_at, None, "the open cleared it");
    assert_eq!(verdict(&db, POST), CiVerdict::Unknown);
    tick(&restarted, &db, &clock, MIN);
    let l = ledger(&db, POST);
    assert!(l.polled_at.unwrap() > i64::try_from(opened.opened_at).unwrap());
    assert_eq!(l.settled_at, None, "one poll does not settle");
    settle(&restarted, &db, &clock);
    let settled = ledger(&db, POST).settled_at.unwrap();
    assert!(settled > i64::try_from(opened.opened_at).unwrap());
    assert_eq!(verdict(&db, POST), CiVerdict::Green);
}

/// A watch's episode outlives its record: 31 min after a settle the closed watch is pruned, yet
/// `staging.ci.poll` reopens it inside its episode with the same expiry, and `ci.watch` gets no
/// fresh 2 h either.
#[test]
fn a_pruned_watch_keeps_its_episode() {
    let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    let first = watch(&p, &db, POST, "coord").unwrap();
    settle(&p, &db, &clock);
    assert!(!p.watch_view("r", POST).unwrap().open, "settled and closed");
    clock.advance(31 * MIN);
    p.run_due(&db);
    assert!(p.watch_view("r", POST).is_none(), "its record was pruned");
    let staged = p
        .open(
            &db,
            &WatchAsk {
                repo: "r".into(),
                commit: POST.into(),
                branch: Some(BR.into()),
                principal: "coord".into(),
                opener: Opener::StagingPoll,
            },
        )
        .unwrap();
    assert_eq!(
        staged.expires_at, first.expires_at,
        "reopened inside its episode"
    );
    let again = watch(&p, &db, POST, "other").unwrap();
    assert_eq!(again.expires_at, first.expires_at, "no fresh 2 h");
}

/// `R` and `r` are one repository key: one watch, one episode, one ledger.
#[test]
fn a_repo_spelled_in_another_case_is_one_watch() {
    let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let (p, _clock) = poller(&forge, &dir, true);
    let lower = watch(&p, &db, POST, "coord").unwrap();
    let upper = p
        .open(
            &db,
            &WatchAsk {
                repo: "R".into(),
                commit: POST.into(),
                branch: None,
                principal: "coord".into(),
                opener: Opener::Watch,
            },
        )
        .unwrap();
    assert_eq!(
        upper.expires_at, lower.expires_at,
        "a join, not a second watch"
    );
    assert_eq!(p.memory().watches.len(), 1);
    assert!(p.watch_view("R", POST).is_some());
}

/// `jkb ci wait`'s decision on one `ci.state`, read through `credential`.
fn waited(b: &jkb_api::LocalBackend, credential: &str, opened_at: u64) -> crate::ci_cli::Decision {
    match b
        .call_with_bearer(
            credential,
            Request::CiState {
                repo: "r".into(),
                commit: POST.into(),
            },
        )
        .unwrap()
    {
        Response::CiCommit { state } => crate::ci_cli::judge(&state, opened_at),
        other => panic!("{other:?}"),
    }
}

/// M2 through the ops `jkb ci wait` sends: a commit settled green, the daemon restarts, and the
/// first `ci.watch` clears the settle — so `ci.state` through its credential reads no settle, and
/// the wait keeps waiting until a poll after its own open settles the commit again.
#[test]
fn ci_wait_after_a_restart_waits_for_a_settle_after_its_open() {
    use crate::ci_cli::Decision;
    let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let clock = Clock::new();
    let first = poller_on(&forge, &dir, true, &clock);
    watch(&first, &db, POST, "coord").unwrap();
    settle(&first, &db, &clock);
    assert_eq!(verdict(&db, POST), CiVerdict::Green);
    let restarted = Arc::new(poller_on(&forge, &dir, true, &clock));
    let b = jkb_api::LocalBackend::new(db.clone()).with_ci_poll(CiPollHook(restarted.clone()));
    clock.advance(MIN);
    let Response::CiWatching {
        credential,
        opened_at,
        ..
    } = b
        .call(Request::CiWatch {
            repo: "r".into(),
            commit: POST.into(),
            branch: Some(BR.into()),
        })
        .unwrap()
    else {
        panic!("expected a watch credential")
    };
    assert_eq!(ledger(&db, POST).settled_at, None, "the open cleared it");
    assert_eq!(waited(&b, &credential, opened_at), Decision::Keep);
    tick(&restarted, &db, &clock, MIN);
    assert_eq!(
        waited(&b, &credential, opened_at),
        Decision::Keep,
        "one poll does not settle"
    );
    settle(&restarted, &db, &clock);
    assert_eq!(waited(&b, &credential, opened_at), Decision::Green);
}

/// A red run read through `ci.state` ends the wait red, naming the failing job.
#[test]
fn ci_wait_reads_a_red_run_as_red() {
    use crate::ci_cli::Decision;
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(
        &runs_url(POST, 1),
        200,
        &runs(&[run_concluded(7, "failure")]),
    );
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "test", "completed", Some("failure"))]),
    );
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    let p = Arc::new(p);
    let b = jkb_api::LocalBackend::new(db.clone()).with_ci_poll(CiPollHook(p.clone()));
    let Response::CiWatching {
        credential,
        opened_at,
        ..
    } = b
        .call(Request::CiWatch {
            repo: "r".into(),
            commit: POST.into(),
            branch: None,
        })
        .unwrap()
    else {
        panic!("expected a watch credential")
    };
    assert_eq!(waited(&b, &credential, opened_at), Decision::Keep);
    tick(&p, &db, &clock, MIN);
    assert!(
        matches!(waited(&b, &credential, opened_at), Decision::Red(why) if why.contains("test")),
        "{:?}",
        waited(&b, &credential, opened_at)
    );
}

/// M2: a clear that fails refuses the watch, and leaves nothing open.
#[test]
fn a_failing_clear_refuses_the_watch() {
    let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    let p = p.with_clear(Box::new(|_, _, _| anyhow::bail!("the writer refused")));
    let why = watch(&p, &db, POST, "coord").unwrap_err();
    assert!(why.contains("the watch is refused"), "{why}");
    assert!(p.watch_view("r", POST).is_none());
    assert_eq!(tick(&p, &db, &clock, MIN), None);
    assert_eq!(forge.calls(), 0);
}

/// A join during a poll that would settle the watch: that poll neither settles nor closes it, and
/// every open or join resets the settle window, so two fresh polls across SETTLE are needed again.
#[test]
fn a_join_resets_the_settle_window_and_a_poll_in_flight_cannot_settle() {
    let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    let p = Arc::new(p);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, MIN);
    tick(&p, &db, &clock, MIN);
    // The third poll would settle: a second principal joins while it is asking the forge.
    let (joiner, db2) = (Arc::clone(&p), db.clone());
    *forge.hook.lock().unwrap() = Some((
        runs_url(POST, 1),
        Box::new(move || {
            watch(&joiner, &db2, POST, "reviewer").unwrap();
        }),
    ));
    tick(&p, &db, &clock, MIN);
    assert!(p.watch_view("r", POST).unwrap().open, "not closed");
    assert_eq!(ledger(&db, POST).settled_at, None, "not settled");
    tick(&p, &db, &clock, MIN);
    tick(&p, &db, &clock, MIN);
    assert_eq!(ledger(&db, POST).settled_at, None, "the window restarted");
    tick(&p, &db, &clock, MIN);
    assert!(ledger(&db, POST).settled_at.is_some());
}

/// A run the poller cannot account for (a foreign `head_sha`, or another repository's id) is
/// recorded unaccountable: the commit never reads green, and the row does not disappear.
#[test]
fn an_unaccountable_run_keeps_the_commit_unknown() {
    for foreign in [
        run(8, OTHER, "completed"),
        run_full(8, 1, POST, "completed", "\"success\"", 99),
    ] {
        let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
        forge.answer(RUNS, 200, &runs(&[run(7, POST, "completed"), foreign]));
        let db = landed_db(POST);
        let (p, clock) = poller(&forge, &dir, true);
        watch(&p, &db, POST, "coord").unwrap();
        for _ in 0..6 {
            tick(&p, &db, &clock, MIN);
        }
        assert_eq!(verdict(&db, POST), CiVerdict::Unknown);
        let rows = db
            .read(|c| jkb_core::ci_ledger::runs(c, "r", POST))
            .unwrap();
        let odd = rows.iter().find(|r| r.seen.run_id == 8).unwrap();
        assert!(odd.unaccountable() && odd.seen.reason.is_some(), "{odd:?}");
        assert_eq!(forge.asked(JOBS8), 0, "its jobs are never read");
        assert!(p.watch_view("r", POST).unwrap().open, "never settles");
    }
}

/// Runs and jobs past one page of 100 are all read; the runs cap (5 pages) and the jobs cap (10)
/// each read as unknown.
#[test]
fn pages_are_followed_and_the_caps_read_as_unknown() {
    // Runs: 101 across two pages, every run green with no jobs.
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    let all: Vec<String> = (1..=101).map(|id| run(id, POST, "completed")).collect();
    let page = |list: &[String], total: usize| {
        format!(
            r#"{{"total_count":{total},"workflow_runs":[{}]}}"#,
            list.join(",")
        )
    };
    forge.answer(&runs_url(POST, 1), 200, &page(&all[..100], 101));
    forge.answer(&runs_url(POST, 2), 200, &page(&all[100..], 101));
    for id in 1..=101 {
        forge.answer(&jobs_url(id, 1), 200, &jobs(&[]));
    }
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    settle(&p, &db, &clock);
    let n = db
        .read(|c| jkb_core::ci_ledger::runs(c, "r", POST))
        .unwrap()
        .len();
    assert_eq!(n, 101);
    assert_eq!(verdict(&db, POST), CiVerdict::Green);
    // Runs past the cap.
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    for k in 1..=5 {
        forge.answer(&runs_url(POST, k), 200, &page(&all[..100], 900));
    }
    for id in 1..=100 {
        forge.answer(&jobs_url(id, 1), 200, &jobs(&[]));
    }
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    settle(&p, &db, &clock);
    assert_eq!(verdict(&db, POST), CiVerdict::Unknown);
    let view = p.watch_view("r", POST).unwrap();
    assert!(view.poll_error.unwrap().contains("more than 500 runs"));
    assert_eq!(forge.asked(&runs_url(POST, 6)), 0, "never past the cap");
    // Jobs: 101 across two pages complete the set; past ten pages they never do.
    for (total, pages, green) in [(101, 2, true), (5000, 10, false)] {
        let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
        let hundred: Vec<String> = (1..=100)
            .map(|i| job(i, &format!("j{i}"), "completed", Some("success")))
            .collect();
        for k in 1..=pages {
            let list = if total == 101 && k == 2 {
                vec![job(101, "j101", "completed", Some("success"))]
            } else {
                hundred.clone()
            };
            forge.answer(
                &jobs_url(7, k),
                200,
                &format!(r#"{{"total_count":{total},"jobs":[{}]}}"#, list.join(",")),
            );
        }
        let db = landed_db(POST);
        let (p, clock) = poller(&forge, &dir, true);
        watch(&p, &db, POST, "coord").unwrap();
        settle(&p, &db, &clock);
        let expect = if green {
            CiVerdict::Green
        } else {
            CiVerdict::Unknown
        };
        assert_eq!(verdict(&db, POST), expect, "{total} jobs");
        assert_eq!(forge.asked(&jobs_url(7, 11)), 0);
    }
}

/// The jobs cap of [`pages_are_followed_and_the_caps_read_as_unknown`], on a red run: a completed
/// red run whose jobs hit the cap, its fetched failing job recorded, is in `jobs_capped` by attempt
/// (its set is final), and its pages are not asked again. Not while that failing job waits for the
/// budget.
#[test]
fn a_capped_red_run_is_final_and_its_jobs_are_not_asked_again() {
    for anonymous in [false, true] {
        let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
        forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
        capped_jobs(&forge, &job(1, "test", "completed", Some("failure")));
        let db = landed_db(POST);
        let (p, clock) = poller(&forge, &dir, !anonymous);
        if anonymous {
            // The ten jobs pages are affordable, the failing job's annotations are not.
            for _ in 0..2 {
                p.charge("o", true, Bucket::Finishing).unwrap();
            }
        }
        watch(&p, &db, POST, "coord").unwrap();
        tick(&p, &db, &clock, MIN);
        let view = p.watch_view("r", POST).unwrap();
        if anonymous {
            assert!(rows_of(&db).is_empty());
            assert!(view.jobs_capped.is_empty(), "a failing job waits: {view:?}");
            tick(&p, &db, &clock, 61 * MIN);
        }
        assert_eq!(rows_of(&db).len(), 1, "anonymous {anonymous}");
        assert_eq!(p.watch_view("r", POST).unwrap().jobs_capped, vec![(7, 1)]);
        assert!(!jobs_complete(&db));
        let asked = forge.asked(&jobs_url(7, 1));
        for _ in 0..3 {
            tick(&p, &db, &clock, 5 * MIN);
        }
        assert_eq!(
            forge.asked(&jobs_url(7, 1)),
            asked,
            "a capped attempt's jobs are not asked again"
        );
        assert_eq!(p.watch_view("r", POST).unwrap().jobs_capped, vec![(7, 1)]);
    }
}

/// Run 7's jobs past the cap: ten full pages of 5000, the first led by `lead` (job 1), every other
/// job passing.
fn capped_jobs(forge: &Canned, lead: &str) {
    let mut first: Vec<String> = (2..=100)
        .map(|i| job(i, &format!("j{i}"), "completed", Some("success")))
        .collect();
    first.insert(0, lead.to_owned());
    let hundred: Vec<String> = (1..=100)
        .map(|i| job(1000 + i, &format!("k{i}"), "completed", Some("success")))
        .collect();
    for k in 1..=super::JOBS_PAGES {
        let list = if k == 1 { &first } else { &hundred };
        forge.answer(
            &jobs_url(7, k),
            200,
            &format!(r#"{{"total_count":5000,"jobs":[{}]}}"#, list.join(",")),
        );
    }
}

/// A capped run whose fetched pages still hold a pending job is not final: the job may yet fail.
/// Its pages are asked again, and once the job fails it is recorded and the run is capped.
#[test]
fn a_capped_run_with_a_pending_job_is_not_final() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
    capped_jobs(&forge, &job(1, "test", "in_progress", None));
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, MIN);
    assert!(rows_of(&db).is_empty());
    assert!(p.watch_view("r", POST).unwrap().jobs_capped.is_empty());
    capped_jobs(&forge, &job(1, "test", "completed", Some("failure")));
    tick(&p, &db, &clock, MIN);
    let rows = rows_of(&db);
    assert_eq!(rows.len(), 1, "the job that failed later is recorded");
    assert_eq!(rows[0].report.command, "CI/test");
    assert_eq!(p.watch_view("r", POST).unwrap().jobs_capped, vec![(7, 1)]);
}

/// Reopening: `staging.ci.poll` on a closed watch inside its episode reopens it with the same
/// expiry and clears the settle; after the expiry it opens nothing; an explicit `ci.watch` opens a
/// new episode, at most three a day.
#[test]
fn episodes_reopen_expire_and_are_counted() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "check", "completed", Some("failure"))]),
    );
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    p.poll_now(&db, "r", BR, "coord").unwrap();
    let first = p.watch_view("r", POST).unwrap();
    settle(&p, &db, &clock);
    assert_eq!(verdict(&db, POST), CiVerdict::Red);
    assert_eq!(
        p.watch_view("r", POST).unwrap().closed.as_deref(),
        Some("settled")
    );
    assert!(ledger(&db, POST).settled_at.is_some());
    clock.advance(MIN);
    p.poll_now(&db, "r", BR, "coord").unwrap();
    let reopened = p.watch_view("r", POST).unwrap();
    assert!(reopened.open);
    assert_eq!(reopened.expires_at, first.expires_at, "nothing extends it");
    assert_eq!(ledger(&db, POST).settled_at, None, "the reopen cleared it");
    // Past the expiry.
    clock.advance(2 * 3_600_000);
    p.run_due(&db);
    assert_eq!(
        p.watch_view("r", POST).unwrap().closed.as_deref(),
        Some("expired")
    );
    let why = p.poll_now(&db, "r", BR, "coord").unwrap_err();
    assert!(why.contains("expired"), "{why}");
    assert!(!p.watch_view("r", POST).unwrap().open, "opened nothing");
    // Explicit watches: episodes two and three, then refused.
    for _ in 0..2 {
        let w = watch(&p, &db, POST, "coord").unwrap();
        assert!(w.expires_at > first.expires_at);
        clock.advance(2 * 3_600_000 + 1);
        p.run_due(&db);
    }
    let why = watch(&p, &db, POST, "coord").unwrap_err();
    assert!(why.contains("3 times in the last day"), "{why}");
}

/// A 301 closes the watch as moved and is never followed; the repository is then refused until it
/// is re-pinned.
#[test]
fn a_301_closes_the_watch_as_moved_until_re_pinned() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer_with(
        RUNS,
        Answer {
            location: Some("https://api.github.com/repositories/42/actions/runs".into()),
            ..Answer::of(301, "{}")
        },
    );
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    let view = p.watch_view("r", POST).unwrap();
    assert_eq!(view.closed.as_deref(), Some("moved: re-pin"));
    assert!(
        forge
            .asked
            .lock()
            .unwrap()
            .iter()
            .all(|(u, _)| !u.contains("repositories/42")),
        "not followed"
    );
    let why = watch(&p, &db, OTHER, "coord").unwrap_err();
    assert!(why.contains("moved"), "{why}");
    db.write_txn("t", |c, m| {
        jkb_core::repo_forge::set(
            c,
            m,
            "r",
            Some((jkb_types::forge::ForgeId::parse("github:o/r").unwrap(), 43)),
            true,
            "operator",
        )
    })
    .unwrap();
    watch(&p, &db, OTHER, "coord").unwrap();
}

/// An origin that names another repository, none, or one not on GitHub refuses the watch, with no
/// forge call.
#[test]
fn an_origin_that_does_not_confirm_the_pin_refuses_with_no_call() {
    for origin in [
        None,
        Some("https://gitlab.com/o/r.git"),
        Some("git@github.com:o/other.git"),
    ] {
        let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
        let db = landed_db(POST);
        let (p, clock) = poller(&forge, &dir, true);
        let p = p.with_origin(Box::new(move |_, _| Ok(origin.map(str::to_owned))));
        assert!(watch(&p, &db, POST, "coord").is_err(), "{origin:?}");
        assert_eq!(tick(&p, &db, &clock, MIN), None);
        assert_eq!(forge.calls(), 0, "{origin:?}");
    }
}

/// A job log's 302 is followed by hand once, without a token, only to an `https` host in
/// `LOG_HOSTS`; any other `Location` leaves the annotations as the excerpt.
#[test]
fn a_log_redirect_is_followed_only_to_an_allowed_host_and_without_a_token() {
    const LOG: &str = "https://api.github.com/repos/o/r/actions/jobs/2/logs";
    assert!(log_host_allowed(
        "https://pipelines.actions.githubusercontent.com/x/logs"
    ));
    assert!(log_host_allowed(
        "https://productionresultssa1.blob.core.windows.net/actions-results/x"
    ));
    for refused in [
        "http://pipelines.actions.githubusercontent.com/x",
        "https://evil.example/x",
        "https://actions.githubusercontent.com.evil.example/x",
        "https://evil.blob.core.windows.net/x",
        "https://user@pipelines.actions.githubusercontent.com/x",
        "https://pipelines.actions.githubusercontent.com:8443/x",
        "https://.actions.githubusercontent.com/x",
    ] {
        assert!(!log_host_allowed(refused), "{refused}");
    }
    for (to, followed) in [
        ("https://pipelines.actions.githubusercontent.com/log2", true),
        ("http://pipelines.actions.githubusercontent.com/log2", false),
        ("https://evil.example/log2", false),
    ] {
        let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
        forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
        forge.answer(
            JOBS7,
            200,
            &jobs(&[job(2, "check", "completed", Some("failure"))]),
        );
        forge.answer(
            "https://api.github.com/repos/o/r/check-runs/2/annotations?per_page=50",
            200,
            "[]",
        );
        forge.answer_with(
            LOG,
            Answer {
                location: Some(to.into()),
                ..Answer::of(302, "")
            },
        );
        forge.answer(to, 200, "error: the build broke");
        let db = landed_db(POST);
        let (p, clock) = poller(&forge, &dir, true);
        watch(&p, &db, POST, "coord").unwrap();
        tick(&p, &db, &clock, 1);
        let asked = forge.asked.lock().unwrap().clone();
        let hop: Vec<_> = asked.iter().filter(|(u, _)| u == to).collect();
        let rows = db
            .read(|c| {
                jkb_core::check_run::show(c, "r", &[jkb_core::check_run::Selector::Commit(POST)])
            })
            .unwrap();
        let excerpt = rows[0].report.excerpt.clone();
        if followed {
            assert_eq!(hop.len(), 1, "{to}");
            assert_eq!(hop[0].1, None, "no token on the hop");
            assert_eq!(excerpt.as_deref(), Some("error: the build broke"));
        } else {
            assert!(hop.is_empty(), "{to}");
            assert_eq!(excerpt, None, "{to}");
        }
    }
}

/// The fallback token refused with a 404 is retried once without a token, charged to the
/// finishing bucket; an owner's own token is never retried that way, and never sent for another
/// owner.
#[test]
fn the_fallback_s_one_retry_is_charged_to_finishing() {
    let dir = tempfile::tempdir().unwrap();
    write_fallback(&dir, TOKEN);
    let forge = Arc::new(Canned {
        refuse_tokens: true,
        ..Canned::default()
    });
    forge.answer(RUNS, 200, &runs(&[]));
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, false);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    let asked: Vec<_> = forge
        .asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(u, _)| u == RUNS)
        .cloned()
        .collect();
    assert_eq!(
        asked,
        [
            (RUNS.to_owned(), Some(TOKEN.to_owned())),
            (RUNS.to_owned(), None)
        ]
    );
    // The rulesets call is retried the same way: every retry, and only a retry, is charged.
    let retries = forge
        .asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, t)| t.is_none())
        .count();
    assert_eq!(retries, 2);
    assert_eq!(p.charged(Bucket::Finishing), retries);
    assert_eq!(
        p.charged(Bucket::Polls),
        0,
        "the token's own call is not charged"
    );
    assert_eq!(p.charged(Bucket::Housekeeping), 0);
    assert!(p.watch_view("r", POST).unwrap().poll_error.is_none());
    // An owner file: no retry.
    let dir = tempfile::tempdir().unwrap();
    let forge = Arc::new(Canned {
        refuse_tokens: true,
        ..Canned::default()
    });
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, OTHER, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    assert!(forge.asked.lock().unwrap().iter().all(|(_, t)| t.is_some()));
    assert_eq!(p.charged(Bucket::Finishing), 0);
    assert_eq!(auth_for(&runs_url(POST, 1), "b", Some(TOKEN)), None);
}

/// Four anonymous watches, polled for an hour with rulesets and failing jobs to finish, stay at or
/// under 24 + 12 + 4 calls, each in its bucket; a fifth anonymous watch is refused.
#[test]
fn anonymous_watches_stay_inside_the_hourly_buckets() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    let commits: Vec<String> = (1..=5).map(sha).collect();
    for (i, c) in commits.iter().enumerate() {
        let id = 100 + u64::try_from(i).unwrap();
        forge.answer(&runs_url(c, 1), 200, &runs(&[run(id, c, "in_progress")]));
        forge.answer(
            &jobs_url(id, 1),
            200,
            &jobs(&[
                job(id * 10, "check", "in_progress", None),
                job(id * 10 + 1, "lint", "completed", Some("failure")),
            ]),
        );
    }
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, false);
    for (i, c) in commits.iter().take(4).enumerate() {
        watch(&p, &db, c, &format!("agent{i}")).unwrap();
    }
    let why = watch(&p, &db, &commits[4], "agent9").unwrap_err();
    assert!(why.contains("without a token"), "{why}");
    for _ in 0..360 {
        tick(&p, &db, &clock, 10_000);
    }
    let asked = forge.asked.lock().unwrap().clone();
    let count = |part: &str| asked.iter().filter(|(u, _)| u.contains(part)).count();
    let polls = count("/actions/runs?head_sha=");
    let finishing = count("/jobs?") + count("/annotations");
    let housekeeping = count("/rules/branches/");
    assert!(polls <= 24, "{polls} polls");
    assert!(finishing <= 12, "{finishing} finishing calls");
    assert!(housekeeping <= 4, "{housekeeping} rulesets calls");
    assert!(
        polls >= 20,
        "each watch is polled about every 10 min: {polls}"
    );
    assert_eq!(asked.len(), polls + finishing + housekeeping);
    assert!(asked.iter().all(|(_, t)| t.is_none()));
    // A failing job is recorded only once its annotations were asked: a call the budget did not
    // afford is made at a later poll, never skipped with the row stored without its excerpt.
    let mut stored = 0;
    for c in &commits {
        let c = c.clone();
        let rows = db
            .read(move |conn| {
                jkb_core::check_run::show(conn, "r", &[jkb_core::check_run::Selector::Commit(&c)])
            })
            .unwrap();
        for row in rows {
            let url = row.report.url.clone().unwrap();
            let job = url.rsplit('/').next().unwrap().to_owned();
            assert!(
                count(&format!("check-runs/{job}/annotations")) > 0,
                "job {job} was stored without its annotations call"
            );
            stored += 1;
        }
    }
    assert!(stored > 0, "some failing jobs were recorded");
}

/// A failing job whose annotations call the budget could not afford is not recorded: the watch
/// says what it waits for, and the next poll that can afford it records the job with its excerpt.
/// Polls that waited do not count toward [`super::EXCERPT_TRIES`]: after four of them, one
/// unanswered call is still asked again rather than given up on.
#[test]
fn a_failing_job_waits_for_its_annotations_and_is_recorded_with_them() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(
        &runs_url(POST, 1),
        200,
        &runs(&[run_concluded(7, "failure")]),
    );
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "test", "completed", Some("failure"))]),
    );
    let annotations = format!("{API}/check-runs/1/annotations?per_page=50");
    forge.answer(
        &annotations,
        200,
        r#"[{"title":"boom","message":"it broke","annotation_level":"failure"}]"#,
    );
    // The first annotations call that is made is not answered.
    forge.answer_seq(&annotations, vec![Some(Answer::of(502, "bad gateway"))]);
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, false);
    // Spend the finishing budget but the one call the jobs page needs, one call every 5 min, so
    // that each poll 5 min apart affords its jobs page and not the annotations.
    for _ in 0..super::Bucket::Finishing.per_hour() - 1 {
        p.charge("o", true, super::Bucket::Finishing).unwrap();
        clock.advance(5 * MIN);
    }
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, MIN);
    let rows = |db: &Db| {
        db.read(|conn| {
            jkb_core::check_run::show(conn, "r", &[jkb_core::check_run::Selector::Commit(POST)])
        })
        .unwrap()
    };
    assert!(rows(&db).is_empty(), "not recorded without its annotations");
    let view = p.watch_view("r", POST).unwrap();
    assert!(
        view.waiting
            .as_deref()
            .is_some_and(|w| w.contains("finishing")),
        "{view:?}"
    );
    for _ in 0..3 {
        tick(&p, &db, &clock, 5 * MIN);
        assert!(rows(&db).is_empty(), "still waiting");
    }
    assert_eq!(forge.asked(&annotations), 0, "four polls waited");
    // Two calls freed: the annotations call is made, and answers 502. Asked again, not given up.
    tick(&p, &db, &clock, 10 * MIN);
    assert_eq!(forge.asked(&annotations), 1);
    assert!(rows(&db).is_empty(), "a 502 is asked again");
    // The next poll it affords records it, with its excerpt.
    tick(&p, &db, &clock, 10 * MIN);
    let stored = rows(&db);
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!(
        stored[0]
            .report
            .excerpt
            .as_deref()
            .is_some_and(|e| e.contains("it broke")),
        "{:?}",
        stored[0].report.excerpt
    );
}

/// The check-run rows recorded for `POST`.
fn rows_of(db: &Db) -> Vec<jkb_types::check::CheckRun> {
    db.read(|conn| {
        jkb_core::check_run::show(conn, "r", &[jkb_core::check_run::Selector::Commit(POST)])
    })
    .unwrap()
}

/// Run 7's ledger row on `POST`: whether its job set is complete.
fn jobs_complete(db: &Db) -> bool {
    db.read(|c| jkb_core::ci_ledger::runs(c, "r", POST))
        .unwrap()
        .iter()
        .find(|r| r.seen.run_id == 7)
        .unwrap()
        .jobs_complete
}

/// Annotations of check run `job`.
fn annotations_url(job: u64) -> String {
    format!("{API}/check-runs/{job}/annotations?per_page=50")
}

/// One failing annotation saying `message`.
fn failing_annotation(message: &str) -> String {
    format!(r#"[{{"title":"boom","message":"{message}","annotation_level":"failure"}}]"#)
}

/// `ci.watch` on `POST` through a backend over `p`: the backend, the credential and the open.
fn ci_watch(db: &Db, p: &Arc<Poller>) -> (jkb_api::LocalBackend, String, u64) {
    let b = jkb_api::LocalBackend::new(db.clone()).with_ci_poll(CiPollHook(p.clone()));
    let Response::CiWatching {
        credential,
        opened_at,
        ..
    } = b
        .call(Request::CiWatch {
            repo: "r".into(),
            commit: POST.into(),
            branch: None,
        })
        .unwrap()
    else {
        panic!("expected a watch credential")
    };
    (b, credential, opened_at)
}

/// A red run with two failing jobs, the second waiting for its annotations: `jkb ci wait` keeps
/// waiting while one is recorded, and once both are it is red naming both.
#[test]
fn ci_wait_names_every_failing_job_of_a_red_run() {
    use crate::ci_cli::Decision;
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(
        &runs_url(POST, 1),
        200,
        &runs(&[run_concluded(7, "failure")]),
    );
    forge.answer(
        JOBS7,
        200,
        &jobs(&[
            job(1, "test", "completed", Some("failure")),
            job(2, "lint", "completed", Some("failure")),
        ]),
    );
    forge.answer(&annotations_url(1), 200, &failing_annotation("tests broke"));
    forge.answer(&annotations_url(2), 200, &failing_annotation("lint broke"));
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, false);
    let p = Arc::new(p);
    // Spend the finishing bucket but the jobs page and job 1's annotations.
    for _ in 0..super::Bucket::Finishing.per_hour() - 2 {
        p.charge("o", true, super::Bucket::Finishing).unwrap();
    }
    let (b, credential, opened_at) = ci_watch(&db, &p);
    tick(&p, &db, &clock, MIN);
    let rows = rows_of(&db);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].report.command, "CI/test");
    assert!(!jobs_complete(&db));
    assert_eq!(waited(&b, &credential, opened_at), Decision::Keep);
    tick(&p, &db, &clock, 61 * MIN);
    assert_eq!(rows_of(&db).len(), 2);
    assert!(jobs_complete(&db));
    match waited(&b, &credential, opened_at) {
        Decision::Red(why) => {
            assert!(why.contains("CI/test") && why.contains("CI/lint"), "{why}");
            assert!(!why.contains("not every failing job"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

/// An annotations call the forge did not answer — a 502, or a transport error — records nothing
/// and is asked again: `ci.state` says why, the wait keeps waiting, and the next poll records the
/// job with its excerpt.
#[test]
fn an_unanswered_annotations_call_is_asked_again() {
    use crate::ci_cli::Decision;
    for (first, said) in [
        (Some(Answer::of(502, "bad gateway")), "502 from the forge"),
        (None, "could not reach api.github.com"),
    ] {
        let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
        forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
        forge.answer(
            JOBS7,
            200,
            &jobs(&[job(1, "test", "completed", Some("failure"))]),
        );
        forge.answer(&annotations_url(1), 200, &failing_annotation("it broke"));
        forge.answer_seq(&annotations_url(1), vec![first]);
        let db = landed_db(POST);
        let (p, clock) = poller(&forge, &dir, true);
        let p = Arc::new(p);
        let (b, credential, opened_at) = ci_watch(&db, &p);
        tick(&p, &db, &clock, 1);
        assert!(rows_of(&db).is_empty(), "{said}: nothing recorded");
        let why = p.watch_view("r", POST).unwrap().poll_error.unwrap();
        assert!(why.contains(said) && why.contains("annotations"), "{why}");
        assert_eq!(waited(&b, &credential, opened_at), Decision::Keep);
        tick(&p, &db, &clock, MIN);
        let rows = rows_of(&db);
        assert_eq!(rows.len(), 1, "{said}");
        assert!(
            rows[0]
                .report
                .excerpt
                .as_deref()
                .is_some_and(|e| e.contains("it broke")),
            "{said}: {:?}",
            rows[0].report.excerpt
        );
    }
}

/// A job log's hop that answers 503 is asked again — from the API, for a fresh `Location` — and
/// the job is recorded only at the good hop, with the log's excerpt. The hop's URL is never named.
#[test]
fn a_log_hop_that_does_not_answer_is_asked_again() {
    const LOG: &str = "https://api.github.com/repos/o/r/actions/jobs/1/logs";
    const HOP: &str = "https://pipelines.actions.githubusercontent.com/signed/log1";
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "test", "completed", Some("failure"))]),
    );
    forge.answer(&annotations_url(1), 200, "[]");
    forge.answer_with(
        LOG,
        Answer {
            location: Some(HOP.into()),
            ..Answer::of(302, "")
        },
    );
    forge.answer(HOP, 200, "error: the build broke");
    forge.answer_seq(HOP, vec![Some(Answer::of(503, "busy"))]);
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    assert!(rows_of(&db).is_empty());
    let why = p.watch_view("r", POST).unwrap().poll_error.unwrap();
    assert!(why.contains("503 from the log host"), "{why}");
    assert!(!why.contains("signed"), "the hop's URL is not named: {why}");
    tick(&p, &db, &clock, MIN);
    let rows = rows_of(&db);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].report.excerpt.as_deref(),
        Some("error: the build broke")
    );
    assert_eq!((forge.asked(LOG), forge.asked(HOP)), (2, 2));
    // A hop the transport could not reach is asked again the same way.
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "test", "completed", Some("failure"))]),
    );
    forge.answer(&annotations_url(1), 200, "[]");
    forge.answer_with(
        LOG,
        Answer {
            location: Some(HOP.into()),
            ..Answer::of(302, "")
        },
    );
    forge.answer(HOP, 200, "error: the build broke");
    forge.answer_seq(HOP, vec![None]);
    // And so is the API's own log call answering 502.
    forge.answer_seq(LOG, vec![Some(Answer::of(502, "bad gateway"))]);
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    assert!(rows_of(&db).is_empty());
    let why = p.watch_view("r", POST).unwrap().poll_error.unwrap();
    assert!(why.contains("502 from the forge for GET"), "{why}");
    tick(&p, &db, &clock, MIN);
    assert!(rows_of(&db).is_empty());
    let why = p.watch_view("r", POST).unwrap().poll_error.unwrap();
    assert!(why.contains("could not reach the log host"), "{why}");
    tick(&p, &db, &clock, MIN);
    assert_eq!(
        rows_of(&db)[0].report.excerpt.as_deref(),
        Some("error: the build broke")
    );
}

/// An answered refusal is final: a 404 on the annotations records the job at once, with no
/// excerpt. A 500 that persists is recorded without one at the `EXCERPT_TRIES`th poll, not before.
#[test]
fn a_refused_excerpt_is_final_and_a_persistent_500_is_given_up_on() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "test", "completed", Some("failure"))]),
    );
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, false);
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    let rows = rows_of(&db);
    assert_eq!(rows.len(), 1, "a 404 is an answer");
    assert_eq!(rows[0].report.excerpt, None);

    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[job(1, "test", "completed", Some("failure"))]),
    );
    forge.answer(&annotations_url(1), 500, "oops");
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    for n in 1..super::EXCERPT_TRIES {
        tick(&p, &db, &clock, MIN);
        assert!(rows_of(&db).is_empty(), "not given up on at poll {n}");
    }
    tick(&p, &db, &clock, MIN);
    let rows = rows_of(&db);
    assert_eq!(rows.len(), 1, "given up on at the third poll");
    assert_eq!(rows[0].report.excerpt, None);
    assert_eq!(
        forge.asked(&annotations_url(1)),
        usize::from(super::EXCERPT_TRIES)
    );
    assert!(jobs_complete(&db));
}

/// A rate limit reads as unknown until its reset: no call before then, and the watch says so.
#[test]
fn a_rate_limit_waits_for_its_reset() {
    let (forge, dir) = (green_forge(POST), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    let reset = clock.get() + 30 * MIN;
    forge.answer_with(
        RUNS,
        Answer {
            remaining: Some(0),
            reset_at: Some(reset),
            ..Answer::of(403, "{}")
        },
    );
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, 1);
    let view = p.watch_view("r", POST).unwrap();
    assert_eq!(view.rate_limited_until, Some(reset));
    assert_eq!(verdict(&db, POST), CiVerdict::Unknown);
    let calls = forge.calls();
    for _ in 0..20 {
        tick(&p, &db, &clock, MIN);
    }
    assert_eq!(forge.calls(), calls, "no call before the reset");
    forge.answer(RUNS, 200, &runs(&[run(7, POST, "completed")]));
    for _ in 0..14 {
        tick(&p, &db, &clock, MIN);
    }
    assert_eq!(verdict(&db, POST), CiVerdict::Green);
}

/// The open-watch caps are refused with a reason, never by evicting: four per principal, sixteen
/// per repository.
#[test]
fn the_open_watch_caps_refuse_and_never_evict() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    let db = landed_db(POST);
    let (p, _) = poller(&forge, &dir, true);
    for n in 1..=4 {
        watch(&p, &db, &sha(n), "coord").unwrap();
    }
    let why = watch(&p, &db, &sha(5), "coord").unwrap_err();
    assert!(why.contains("coord already has 4 open watches"), "{why}");
    watch(&p, &db, &sha(1), "coord").expect("a re-watch is idempotent");
    for n in 5..=16 {
        watch(&p, &db, &sha(n), &format!("agent{n}")).unwrap();
    }
    let why = watch(&p, &db, &sha(17), "agent17").unwrap_err();
    assert!(why.contains("16 watches are open on r"), "{why}");
    watch(&p, &db, &sha(2), "agent17").expect("joining an open watch takes no repo slot");
    for n in 1..=16 {
        assert!(p.watch_view("r", &sha(n)).unwrap().open, "none evicted");
    }
}

/// A watch with no run closes as "no CI ran" after `NO_RUN`, and closed watches are kept 30 min at
/// most, and no more than 256.
#[test]
fn no_run_closes_and_closed_watches_are_bounded() {
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[]));
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    for _ in 0..9 {
        tick(&p, &db, &clock, MIN);
    }
    assert!(p.watch_view("r", POST).unwrap().open);
    tick(&p, &db, &clock, MIN);
    assert_eq!(
        p.watch_view("r", POST).unwrap().closed.as_deref(),
        Some("no CI ran")
    );
    assert_eq!(verdict(&db, POST), CiVerdict::Unknown);
    tick(&p, &db, &clock, 31 * MIN);
    assert!(p.watch_view("r", POST).is_none(), "dropped after 30 min");
    let mut m = p.memory();
    let now = clock.get();
    let template = {
        drop(m);
        watch(&p, &db, OTHER, "coord").unwrap();
        m = p.memory();
        m.watches.values().next().unwrap().clone()
    };
    for n in 0..300 {
        let mut w = template.clone();
        w.closed = Some((now - n, "settled".into()));
        m.watches.insert(("r".into(), sha(1000 + n)), w);
    }
    m.prune(now);
    let closed = m.watches.values().filter(|w| !w.is_open()).count();
    assert_eq!(closed, super::CLOSED_MAX);
    assert!(
        m.watches.values().any(super::Watch::is_open),
        "an open watch is never dropped"
    );
}

/// A branch whose newest post settled red stays refused for fast landings while its failed jobs
/// are re-run, and while the re-run has passed but not settled; a settled green clears it.
#[test]
fn a_red_branch_stays_refused_until_a_re_run_settles_green() {
    use jkb_types::Gate;
    let refused = |db: &Db| {
        db.read(|c| {
            Ok(jkb_core::staging::refuse_unverified_if_red(c, "r", BR, Gate::Fast).is_err())
        })
        .unwrap()
    };
    let (forge, dir) = (Arc::new(Canned::default()), tempfile::tempdir().unwrap());
    forge.answer(RUNS, 200, &runs(&[run_concluded(7, "failure")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[
            job(1, "check", "completed", Some("success")),
            job(2, "static", "completed", Some("failure")),
        ]),
    );
    let db = landed_db(POST);
    let (p, clock) = poller(&forge, &dir, true);
    watch(&p, &db, POST, "coord").unwrap();
    settle(&p, &db, &clock);
    assert!(refused(&db), "settled red");
    // "Re-run failed jobs": run 7, attempt 2, in progress.
    forge.answer(RUNS, 200, &runs(&[run_attempt(7, 2, POST, "in_progress")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[
            job(1, "check", "completed", Some("success")),
            job_with(12, "static", "in_progress", None, "2026-12-20T10:00:00Z"),
        ]),
    );
    watch(&p, &db, POST, "coord").unwrap();
    tick(&p, &db, &clock, MIN);
    assert_eq!(verdict(&db, POST), CiVerdict::Unknown);
    assert!(refused(&db), "still refused while the re-run runs");
    // The re-run passes: refused until it settles, then not.
    forge.answer(RUNS, 200, &runs(&[run_attempt(7, 2, POST, "completed")]));
    forge.answer(
        JOBS7,
        200,
        &jobs(&[
            job(1, "check", "completed", Some("success")),
            job_at(12, "static", Some("success"), "2026-12-20T10:00:00Z"),
        ]),
    );
    tick(&p, &db, &clock, MIN);
    assert!(refused(&db), "passed, not yet settled");
    settle(&p, &db, &clock);
    assert_eq!(verdict(&db, POST), CiVerdict::Green);
    assert!(!refused(&db), "settled green");
}
