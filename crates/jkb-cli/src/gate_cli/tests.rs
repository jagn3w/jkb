use jkb_core::staging::{CiState, LandingRow};
use jkb_types::Gate;

use jkb_api::Request;

use super::ci_lines;
use crate::ops_cli::Ops;

const POST: &str = "1111111111111111111111111111111111111111";

fn state(verified: bool) -> CiState {
    CiState {
        repo: "r".into(),
        branch: "fleet/x".into(),
        landings: vec![LandingRow {
            seq: 1,
            head: Some("2".repeat(40)),
            post: Some(POST.into()),
            gate: Gate::Fast,
            gate_secs: Some(90),
            at: "2026-12-20T08:00:00.000Z".into(),
            branch: Some("w".into()),
            tasks: vec!["task:a".into()],
            verified,
        }],
        verified_through: verified.then_some(1),
        main_requires_ci: Some(true),
        ..CiState::default()
    }
}

#[test]
fn the_ls_lines_say_unverified_red_and_checked() {
    let mut st = state(false);
    assert!(ci_lines(&st)[0].contains("1 landing(s) not yet checked by CI"));
    st = state(true);
    assert_eq!(ci_lines(&st), ["  checked by CI through 111111111111"]);
}

/// The warning that main does not require CI is shown when the forge says so or could not confirm
/// it, and not when it requires CI; a poll error is said first.
#[test]
fn the_ls_lines_warn_when_main_does_not_require_ci() {
    let warns = |st: &CiState| ci_lines(st).iter().any(|l| l.contains("warning: "));
    let mut st = state(true);
    assert!(!warns(&st));
    st.main_requires_ci = Some(false);
    assert!(ci_lines(&st)
        .iter()
        .any(|l| l.contains("main on the forge does not require CI checks")));
    st.main_requires_ci = None;
    assert!(ci_lines(&st)
        .iter()
        .any(|l| l.contains("could not confirm that main requires CI")));
    st.poll_error = Some("404 from the forge for GET /repos/o/r/actions/runs".into());
    assert!(ci_lines(&st)[0].starts_with("  CI not read: 404"));
}

/// A refused token file is said even when the poll read CI unauthenticated.
#[test]
fn the_ls_lines_say_a_refused_token_file() {
    let mut st = state(true);
    assert!(!ci_lines(&st).iter().any(|l| l.contains("CI token")));
    st.token_warning = Some("the token at ~/.jkb/github-token was not used".into());
    assert!(ci_lines(&st)
        .iter()
        .any(|l| l == "  CI token: the token at ~/.jkb/github-token was not used"));
}

/// One canned answer for every request, and each request with the token it carried.
struct OneAnswer {
    answer: crate::ci_poll::Answer,
    asked: std::sync::Mutex<Vec<(String, Option<String>)>>,
}

impl crate::ci_poll::Forge for OneAnswer {
    fn get(
        &self,
        url: &str,
        owner: &str,
        token: Option<&str>,
    ) -> anyhow::Result<crate::ci_poll::Answer> {
        let sent = crate::ci_poll::auth_for(url, owner, token);
        self.asked.lock().unwrap().push((url.to_owned(), sent));
        Ok(self.answer.clone())
    }
}

fn answering(answer: crate::ci_poll::Answer) -> OneAnswer {
    OneAnswer {
        answer,
        asked: std::sync::Mutex::default(),
    }
}

/// The pin's `gh` login when a test has none: `gh` is never run by a test.
fn no_gh() -> crate::ci_poll::GhLogin {
    crate::ci_poll::GhLogin::NotInstalled
}

/// A fake forge answering 200 for `GET /repos/O/private` only when the bearer is `token`, 404
/// otherwise; every request with the token it carried.
struct PrivateRepo {
    token: &'static str,
    asked: std::sync::Mutex<Vec<(String, Option<String>)>>,
}

impl crate::ci_poll::Forge for PrivateRepo {
    fn get(
        &self,
        url: &str,
        owner: &str,
        token: Option<&str>,
    ) -> anyhow::Result<crate::ci_poll::Answer> {
        let sent = crate::ci_poll::auth_for(url, owner, token);
        self.asked.lock().unwrap().push((url.to_owned(), sent));
        Ok(if token == Some(self.token) {
            crate::ci_poll::Answer::of(200, r#"{"id": 77, "full_name": "O/private"}"#)
        } else {
            crate::ci_poll::Answer::of(404, "{}")
        })
    }
}

/// With no token file, a private repository pins with the host's `gh` login, sent only to its
/// `repos/<owner>/` URL; with `gh` unable to answer, the 404 says to log it in.
#[test]
fn set_pins_a_private_repo_with_gh_s_login_when_there_is_no_token_file() {
    const GH: &str = "gho_fake_gh_login_token";
    let dir = tempfile::tempdir().unwrap();
    // Canonical: a token file is read only on a path with no link in it (macOS's `/var`).
    let home = std::fs::canonicalize(dir.path()).unwrap();
    let forge = PrivateRepo {
        token: GH,
        asked: std::sync::Mutex::default(),
    };
    let asked_gh = std::sync::atomic::AtomicUsize::new(0);
    let login = || {
        asked_gh.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        crate::ci_poll::GhLogin::Token(GH.to_owned())
    };
    let ask = super::pin_ask(&forge, &home, "github:O/private", &login).unwrap();
    assert_eq!(ask.repo_id, 77);
    assert_eq!(asked_gh.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        *forge.asked.lock().unwrap(),
        [(
            "https://api.github.com/repos/O/private".to_owned(),
            Some(format!("Bearer {GH}"))
        )]
    );
    let failed = || crate::ci_poll::GhLogin::Failed;
    let e = super::pin_ask(&forge, &home, "github:O/private", &failed)
        .unwrap_err()
        .to_string();
    assert!(e.contains("`gh auth login`"), "{e}");
    let wrong = || crate::ci_poll::GhLogin::Token("gho_another_login".to_owned());
    let e = super::pin_ask(&forge, &home, "github:O/private", &wrong)
        .unwrap_err()
        .to_string();
    assert!(e.contains("not visible to gh's login"), "{e}");
    assert!(!e.contains("gho_another_login"), "{e}");
}

/// `--set` makes one `GET /repos/<o>/<n>`, with the owner's token, and stores GitHub's numeric id;
/// a rate-limited, a 404 and a 301 answer each refuse, naming no token, and nothing is pinned.
#[test]
fn set_stores_the_repo_id_and_a_refused_lookup_stores_nothing() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(home.path()).unwrap();
    let tokens = home.join(crate::ci_poll::OWNER_TOKENS_DIR);
    std::fs::create_dir(&tokens).unwrap();
    std::fs::write(tokens.join("o"), "ghp_owner_secret\n").unwrap();
    std::fs::set_permissions(tokens.join("o"), std::fs::Permissions::from_mode(0o600)).unwrap();
    let forge = answering(crate::ci_poll::Answer::of(
        200,
        r#"{"id": 4242, "full_name": "O/r"}"#,
    ));
    let ask = super::pin_ask(&forge, &home, "github:O/r", &no_gh).unwrap();
    assert_eq!((ask.forge.as_str(), ask.repo_id), ("github:O/r", 4242));
    assert_eq!(
        *forge.asked.lock().unwrap(),
        [(
            "https://api.github.com/repos/O/r".to_owned(),
            Some("Bearer ghp_owner_secret".to_owned())
        )],
        "one call, with the owner's token"
    );
    // Through the op, the pin is stored with that id.
    let db = jkb_core::Db::open_in_memory().unwrap();
    let backend = jkb_api::LocalBackend::new(db.clone());
    let ops = Ops::new(&backend, false, true, false);
    ops.call(Request::RepoForge {
        repo: "r".into(),
        set: Some(ask),
    })
    .unwrap();
    let pin = db
        .read(|c| jkb_core::repo_forge::get(c, "r"))
        .unwrap()
        .unwrap();
    assert_eq!(pin.repo_id(), 4242);

    let limited = crate::ci_poll::Answer {
        remaining: Some(0),
        reset_at: Some(1_900_000_000_000),
        ..crate::ci_poll::Answer::of(403, "{}")
    };
    let moved = crate::ci_poll::Answer {
        location: Some("https://api.github.com/repositories/4242".into()),
        ..crate::ci_poll::Answer::of(301, "{}")
    };
    for (answer, says) in [
        (limited, "rate limit"),
        (
            crate::ci_poll::Answer {
                retry_after: Some(30_000),
                ..crate::ci_poll::Answer::of(429, "{}")
            },
            "rate limit",
        ),
        (
            crate::ci_poll::Answer::of(404, "{}"),
            "not covered by O's token",
        ),
        (
            moved,
            "moved to https://api.github.com/repositories/4242: pin the new name",
        ),
    ] {
        let e = super::pin_ask(&answering(answer), &home, "github:O/other", &no_gh)
            .unwrap_err()
            .to_string();
        assert!(e.contains(says), "{e}");
        assert!(!e.contains("ghp_owner_secret"), "{e}");
    }
    // Without a token the 404 says to log gh in, or install one.
    let bare = tempfile::tempdir().unwrap();
    let e = super::pin_ask(
        &answering(crate::ci_poll::Answer::of(404, "{}")),
        bare.path(),
        "github:O/other",
        &no_gh,
    )
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("private or missing: log gh in on the host (`gh auth login`) or install ~/.jkb/github-tokens/o"),
        "{e}"
    );
    assert!(super::pin_ask(&forge, &home, "github:o/r.git", &no_gh).is_err());
    // Nothing more was pinned.
    let pin = db.read(|c| jkb_core::repo_forge::get(c, "other")).unwrap();
    assert_eq!(pin, None);
}

/// `--set` never runs in the container: its lookup is the host CLI's.
#[test]
fn set_is_refused_through_the_daemon() {
    let db = jkb_core::Db::open_in_memory().unwrap();
    let backend = jkb_api::LocalBackend::new(db);
    let ops = Ops::new(&backend, false, true, true);
    let e = super::repo_forge(&ops, Some("r".into()), Some("github:o/r"), false, false)
        .unwrap_err()
        .to_string();
    assert!(e.contains("the operator's, on the host"), "{e}");
}

/// `--moved` rides on `--set`: alone, or with `--clear`, it is refused before anything runs.
#[test]
fn moved_needs_a_pin() {
    let parse = |args: &[&str]| {
        <crate::Cli as clap::Parser>::try_parse_from(
            ["jkb", "repo", "forge"].iter().chain(args).copied(),
        )
    };
    assert!(parse(&["jkb", "--moved"]).is_err());
    assert!(parse(&["jkb", "--clear", "--moved"]).is_err());
    assert!(parse(&["jkb", "--set", "github:o/jkb", "--moved"]).is_ok());
}

/// Each forge move is one line naming the earlier repository; a malformed one says every number is
/// retired.
#[test]
fn the_epoch_lines_name_the_earlier_repository() {
    let e = jkb_api::ci_poll::ForgeEpochView {
        transitions_hwm: 812,
        from: Some("github:o/jkb".into()),
        from_repo_id: Some(1),
        to: "github:o/jkb".into(),
        to_repo_id: 2,
        moved_at: "2026-12-27T00:00:00Z".into(),
        moved_by: "operator".into(),
    };
    let lines = super::epoch_lines(&[e], false);
    assert_eq!(
        lines,
        [
            "  PR numbers recorded at or before transition 812 are github:o/jkb's (moved \
             2026-12-27T00:00:00Z by operator)"
        ]
    );
    let lines = super::epoch_lines(&[], true);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("every recorded PR number"), "{lines:?}");
}
