//! [`super::containment`] and `jkb staging ready` over real repositories: a staging branch that
//! contains main, one behind it by commits that touch nothing it touched, one behind it by commits
//! that touch files it changed too, a base that cannot be verified, a local branch that differs
//! from the forge's, and a replace ref or a graft planted to fake containment.

use std::path::{Path, PathBuf};

use super::super::tests::fixture_git;
use super::super::{BaseSource, TrustedBase};
use super::{containment, Containment, NoAnswer};
use crate::staging_ready::{self, BaseArgs, Refusal};

const URL: &str = "https://127.0.0.1:9/jkb.git";
const STAGING: &str = "fleet/next";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = fixture_git(dir, args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit(dir: &Path, file: &str, text: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A repository on `main` (`a.txt`, `b.txt`) whose `origin` is [`URL`], and a staging branch
/// [`STAGING`] cut from it with one commit of its own, to `s.txt` — checked out on `main`.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("r");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    let dir = std::fs::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("b.txt"), "b\n").unwrap();
    commit(&dir, "a.txt", "a\n", "base");
    git(&dir, &["remote", "add", "origin", URL]);
    git(&dir, &["checkout", "-q", "-b", STAGING]);
    commit(&dir, "s.txt", "s\n", "staging work");
    git(&dir, &["checkout", "-q", "main"]);
    (t, dir)
}

fn base(sha: &str) -> TrustedBase {
    TrustedBase {
        sha: sha.to_owned(),
        ref_name: "refs/heads/main".to_owned(),
        source: BaseSource::LsRemote,
        url: URL.to_owned(),
        fetched_at_ms: None,
        remote_error: None,
    }
}

/// [`STAGING`] at `sha`, as the forge has it.
fn forge(sha: &str) -> TrustedBase {
    TrustedBase {
        ref_name: format!("refs/heads/{STAGING}"),
        ..base(sha)
    }
}

fn tip(dir: &Path, r: &str) -> String {
    git(dir, &["rev-parse", r])
}

/// The answer for [`STAGING`], whose forge tip is the local one.
fn ready(dir: &Path, main: &str) -> staging_ready::Ready {
    staging_ready::check_against(dir, STAGING, base(main), forge(&tip(dir, STAGING)))
        .unwrap()
        .unwrap()
}

#[test]
fn a_branch_that_has_main_in_its_history_contains_it() {
    let (_t, dir) = repo();
    let main = tip(&dir, "main");
    assert_eq!(
        containment(&dir, &tip(&dir, STAGING), &main).unwrap(),
        Ok(Containment::Contains)
    );
    let r = ready(&dir, &main);
    let staging = tip(&dir, STAGING);
    assert_eq!(r.local.as_deref(), Some(staging.as_str()));
    let text = staging_ready::ready_text(&r);
    assert_eq!(
        text,
        format!(
            "{STAGING} at {staging} (ls-remote) contains main at {main} (from {URL}, ls-remote)\n"
        )
    );
    let j = staging_ready::ready_json(&r);
    assert_eq!(j["contains"], true);
    assert_eq!(j["base"]["sha"], main.as_str());
    assert_eq!(j["tip"], staging.as_str());
    assert_eq!(j["forge"]["ref"], format!("refs/heads/{STAGING}"));
    assert_eq!(j["local"], staging.as_str());
    assert!(j.get("remedy").is_none(), "{j}");
}

/// Main moved on in files the staging branch never touched: behind, named commit by commit, and
/// nothing changed on both sides.
#[test]
fn a_branch_behind_main_where_the_merge_is_clean_names_what_it_lacks() {
    let (_t, dir) = repo();
    let m1 = commit(&dir, "m.txt", "m\n", "main moves");
    let m2 = commit(&dir, "n.txt", "n\n", "main moves again");
    let Containment::Behind {
        merge_base,
        count,
        commits,
        files,
        both_changed,
    } = containment(&dir, &tip(&dir, STAGING), &m2)
        .unwrap()
        .unwrap()
    else {
        panic!("behind")
    };
    assert_eq!(merge_base, tip(&dir, "main~2"));
    assert_eq!(count, 2);
    let listed: Vec<(&str, &str, bool, Vec<String>)> = commits
        .iter()
        .map(|c| (c.sha.as_str(), c.subject.as_str(), c.merge, c.files.clone()))
        .collect();
    assert_eq!(
        listed,
        [
            (
                m2.as_str(),
                "main moves again",
                false,
                vec!["n.txt".to_owned()]
            ),
            (m1.as_str(), "main moves", false, vec!["m.txt".to_owned()]),
        ]
    );
    assert_eq!(files, ["m.txt", "n.txt"]);
    assert!(both_changed.is_empty(), "{both_changed:?}");

    let r = ready(&dir, &m2);
    let text = staging_ready::ready_text(&r);
    assert!(
        text.starts_with(&format!(
            "{STAGING} at {} (ls-remote) does not contain main at {m2} (from {URL}, ls-remote): \
             main has 2 commits {STAGING} lacks\n",
            tip(&dir, STAGING)
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("  {} main moves\n      m.txt\n", &m1[..12])),
        "{text}"
    );
    assert!(
        text.contains(&format!("{STAGING} changed none of them\n")),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "remedy: merge main into {STAGING} (main at {m2}), run the fast tier"
        )),
        "{text}"
    );
    let j = staging_ready::ready_json(&r);
    assert_eq!(j["contains"], false);
    assert_eq!(j["behind"], 2);
    assert_eq!(j["commits"][1]["files"][0], "m.txt");
    assert_eq!(j["commits_truncated"], false);
    assert_eq!(j["both_changed"], serde_json::json!([]));
    assert!(j["remedy"].as_str().unwrap().contains("fast tier"), "{j}");
}

/// Main changed a file the staging branch changed too — where the pull request would conflict —
/// and brought it in by a merge commit, whose own files are its parents' and so not listed.
#[test]
fn a_branch_behind_main_names_the_files_both_sides_changed() {
    let (_t, dir) = repo();
    git(&dir, &["checkout", "-q", STAGING]);
    commit(&dir, "a.txt", "a from staging\n", "staging edits a");
    git(&dir, &["checkout", "-q", "-b", "feature", "main"]);
    let side = commit(&dir, "a.txt", "a from main\n", "main edits a");
    git(&dir, &["checkout", "-q", "main"]);
    git(
        &dir,
        &["merge", "-q", "--no-ff", "-m", "Merge feature", "feature"],
    );
    let merge = tip(&dir, "main");
    let Containment::Behind {
        count,
        commits,
        files,
        both_changed,
        ..
    } = containment(&dir, &tip(&dir, STAGING), &merge)
        .unwrap()
        .unwrap()
    else {
        panic!("behind")
    };
    assert_eq!(count, 2);
    assert_eq!(
        (
            commits[0].sha.as_str(),
            commits[0].merge,
            commits[0].files.len()
        ),
        (merge.as_str(), true, 0)
    );
    assert_eq!(
        (
            commits[1].sha.as_str(),
            commits[1].merge,
            commits[1].files.clone()
        ),
        (side.as_str(), false, vec!["a.txt".to_owned()])
    );
    assert_eq!(files, ["a.txt"]);
    assert_eq!(both_changed, ["a.txt"]);
    let text = staging_ready::ready_text(&ready(&dir, &merge));
    assert!(text.contains(" Merge feature (merge)\n"), "{text}");
    assert!(
        text.contains(&format!(
            "changed on {STAGING} too, where the merge can conflict: 1\n  a.txt\n"
        )),
        "{text}"
    );
}

/// The branch compared is the forge's, which a pull request is opened from. A local branch at the
/// same commit is fine, and so is none; one that differs — main merged in but not pushed, the
/// incident this check exists for — is refused, naming both tips, even though the local branch
/// contains main. A forge tip this repository has not fetched is refused naming the fetch.
#[test]
fn the_branch_is_the_forge_s_and_a_local_one_that_differs_is_refused() {
    let (_t, dir) = repo();
    let pushed = tip(&dir, STAGING);
    let m = commit(&dir, "m.txt", "m\n", "main moves");
    git(&dir, &["checkout", "-q", STAGING]);
    git(
        &dir,
        &["merge", "-q", "--no-ff", "-m", "Merge main", "main"],
    );
    let merged = tip(&dir, STAGING);
    assert_eq!(
        containment(&dir, &merged, &m).unwrap(),
        Ok(Containment::Contains),
        "the local branch has main"
    );
    let Refusal { reason, message } =
        staging_ready::check_against(&dir, STAGING, base(&m), forge(&pushed))
            .unwrap()
            .unwrap_err();
    assert_eq!(reason, "local_differs");
    assert!(message.contains(&merged), "{message}");
    assert!(message.contains(&pushed), "{message}");
    assert!(message.contains(&format!("push {STAGING}")), "{message}");

    // Pushed: the forge's tip is the local one, and it contains main.
    let r = staging_ready::check_against(&dir, STAGING, base(&m), forge(&merged))
        .unwrap()
        .unwrap();
    assert_eq!(r.containment, Containment::Contains);

    // No local branch at all: the forge's tip answers alone — here, behind.
    git(&dir, &["checkout", "-q", "main"]);
    git(&dir, &["tag", "keep", &merged]);
    git(&dir, &["branch", "-q", "-D", STAGING]);
    let r = staging_ready::check_against(&dir, STAGING, base(&m), forge(&pushed))
        .unwrap()
        .unwrap();
    assert_eq!(r.local, None);
    assert!(
        matches!(r.containment, Containment::Behind { count: 1, .. }),
        "{:?}",
        r.containment
    );

    let absent = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(
        containment(&dir, absent, &m).unwrap(),
        Err(NoAnswer::TipAbsent(absent.to_owned()))
    );
    let Refusal { reason, message } =
        staging_ready::check_against(&dir, STAGING, base(&m), forge(absent))
            .unwrap()
            .unwrap_err();
    assert_eq!(reason, "tip_absent");
    assert!(
        message.contains(&format!("git fetch origin {STAGING}")),
        "{message}"
    );
}

/// `ls-remote` of `refs/heads/<branch>` also lists any ref that merely ends in it: only the exact
/// ref is the branch's tip, and an answer naming none is the forge saying it has no such branch.
#[test]
fn the_forge_s_branch_tip_is_the_exact_ref_ls_remote_names() {
    let a = "1111111111111111111111111111111111111111";
    let b = "2222222222222222222222222222222222222222";
    let listing = format!("{a}\trefs/remotes/x/refs/heads/{STAGING}\n{b}\trefs/heads/{STAGING}\n");
    assert_eq!(
        super::super::branch_tip_in(&listing, STAGING, URL).unwrap(),
        b
    );
    let e =
        super::super::branch_tip_in(&format!("{a}\trefs/heads/other\n"), STAGING, URL).unwrap_err();
    assert!(e.is::<super::super::BranchAbsent>(), "{e:#}");
    let e = super::super::branch_tip_in("", STAGING, URL).unwrap_err();
    assert!(e.is::<super::super::BranchAbsent>(), "{e:#}");
    let e = super::super::branch_tip_in(&format!("nope\trefs/heads/{STAGING}\n"), STAGING, URL)
        .unwrap_err();
    assert!(e.is::<super::super::BaseUnverified>(), "{e:#}");
}

/// A replace ref the dev container planted cannot fake containment. Staging's tip T is replaced by
/// a commit F with T's tree and main's tip as its parent: git honouring replace refs then reads M as
/// the merge base of T and M (measured here with the fixture's own git, which does), while
/// `rev-parse` still prints T. Containment reads history with replace refs off, so T is behind.
#[test]
fn a_replace_ref_does_not_make_a_branch_contain_main() {
    let (_t, dir) = repo();
    let m = commit(&dir, "m.txt", "m\n", "main moves");
    let t = tip(&dir, STAGING);
    let tree = tip(&dir, &format!("{t}^{{tree}}"));
    let fake = git(
        &dir,
        &["commit-tree", &tree, "-p", &m, "-m", "staging work"],
    );
    git(&dir, &["update-ref", &format!("refs/replace/{t}"), &fake]);
    assert_eq!(tip(&dir, STAGING), t, "rev-parse prints the real tip");
    assert_eq!(
        git(&dir, &["merge-base", &t, &m]),
        m,
        "the replace ref fools a git that honours it"
    );
    let Containment::Behind {
        merge_base,
        count,
        files,
        ..
    } = containment(&dir, &t, &m).unwrap().unwrap()
    else {
        panic!("a replace ref made {STAGING} contain main");
    };
    assert_eq!(merge_base, tip(&dir, "main~1"));
    assert_eq!(count, 1);
    assert_eq!(files, ["m.txt"]);
    let refused = staging_ready::check_against(&dir, STAGING, base(&m), forge(&t))
        .unwrap()
        .unwrap();
    assert!(
        matches!(refused.containment, Containment::Behind { count: 1, .. }),
        "{:?}",
        refused.containment
    );
}

/// A graft the dev container planted cannot fake containment either: `GIT_NO_REPLACE_OBJECTS` does
/// not turn grafts off. The line `<T> <M>` in `.git/info/grafts` gives staging's tip T main's tip M
/// as its only parent, so git honouring grafts reads M as the merge base of T and M and counts
/// nothing in `T..M` (measured here with the fixture's own git, which does), while `rev-parse`
/// still prints T. Containment reads history with grafts off, so T is behind.
#[test]
fn a_graft_does_not_make_a_branch_contain_main() {
    let (_t, dir) = repo();
    let m = commit(&dir, "m.txt", "m\n", "main moves");
    let t = tip(&dir, STAGING);
    std::fs::create_dir_all(dir.join(".git/info")).unwrap();
    std::fs::write(dir.join(".git/info/grafts"), format!("{t} {m}\n")).unwrap();
    assert_eq!(tip(&dir, STAGING), t, "rev-parse prints the real tip");
    assert_eq!(
        git(&dir, &["merge-base", &t, &m]),
        m,
        "the graft fools a git that honours it"
    );
    assert_eq!(
        git(&dir, &["rev-list", "--count", &format!("{t}..{m}")]),
        "0",
        "the graft fools a git that honours it"
    );
    let Containment::Behind {
        merge_base,
        count,
        files,
        ..
    } = containment(&dir, &t, &m).unwrap().unwrap()
    else {
        panic!("a graft made {STAGING} contain main");
    };
    assert_eq!(merge_base, tip(&dir, "main~1"));
    assert_eq!(count, 1);
    assert_eq!(files, ["m.txt"]);
    let refused = staging_ready::check_against(&dir, STAGING, base(&m), forge(&t))
        .unwrap()
        .unwrap();
    assert!(
        matches!(refused.containment, Containment::Behind { count: 1, .. }),
        "{:?}",
        refused.containment
    );
}

/// A verified main this repository has not fetched cannot be compared: refused, naming the fetch.
#[test]
fn a_base_this_repository_does_not_have_is_refused() {
    let (_t, dir) = repo();
    let absent = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(
        containment(&dir, &tip(&dir, STAGING), absent).unwrap(),
        Err(NoAnswer::BaseAbsent(absent.to_owned()))
    );
    let Refusal { reason, message } =
        staging_ready::check_against(&dir, STAGING, base(absent), forge(&tip(&dir, STAGING)))
            .unwrap()
            .unwrap_err();
    assert_eq!(reason, "base_absent");
    assert!(message.contains("git fetch origin main"), "{message}");
}

/// The base is `jkb exec base`'s: a remote nobody trusts is never asked, and the check says it
/// cannot tell rather than comparing against this repository's own `origin/main`, which it does
/// have — and which the container could have pointed anywhere.
#[test]
fn an_unverifiable_base_is_refused_with_the_reason() {
    let (_t, dir) = repo();
    let main = tip(&dir, "main");
    git(&dir, &["update-ref", "refs/remotes/origin/main", &main]);
    for offline in [true, false] {
        let args = BaseArgs {
            offline,
            ..BaseArgs::default()
        };
        let Refusal { reason, message } = staging_ready::check(&dir, STAGING, &args)
            .unwrap()
            .unwrap_err();
        assert_eq!(reason, "unverified");
        assert!(
            message.contains("remote chosen by the repository"),
            "{message}"
        );
        assert!(
            message.contains(&format!("whether {STAGING} contains it")),
            "{message}"
        );
    }
    let outside = tempfile::tempdir().unwrap();
    let refused = staging_ready::check(outside.path(), STAGING, &BaseArgs::default())
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.reason, "no_repo");
}

/// End to end through the verification `jkb exec base` uses: main read from the clean clone (offline,
/// so nothing is asked of the network), and the answer follows that clone, not the repository's own
/// refs.
#[test]
fn the_base_comes_from_the_clean_clone_as_exec_base_reads_it() {
    let (t, dir) = repo();
    let clone = t.path().join("clone");
    let out = fixture_git(t.path(), &["clone", "-q", dir.to_str().unwrap(), "clone"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    git(&clone, &["remote", "set-url", "origin", URL]);
    let args = BaseArgs {
        clone: Some(clone.clone()),
        trust: Vec::new(),
        offline: true,
    };
    let r = staging_ready::check(&dir, STAGING, &args).unwrap().unwrap();
    assert_eq!(r.base.source, BaseSource::Clone);
    assert_eq!(r.base.sha, tip(&dir, "main"));
    assert_eq!(r.containment, Containment::Contains);

    assert_eq!(r.forge.source, BaseSource::Clone);
    assert_eq!(r.forge.sha, tip(&dir, STAGING));
    assert_eq!(r.forge.ref_name, format!("refs/heads/{STAGING}"));

    let moved = commit(&dir, "m.txt", "m\n", "main moves");
    // The host's clone fetches main's new tip; the request repository's own refs say nothing.
    git(&clone, &["fetch", "-q", dir.to_str().unwrap(), "main"]);
    git(&clone, &["update-ref", "refs/remotes/origin/main", &moved]);
    let r = staging_ready::check(&dir, STAGING, &args).unwrap().unwrap();
    assert!(
        matches!(r.containment, Containment::Behind { count: 1, .. }),
        "{:?}",
        r.containment
    );

    // Main merged into the local staging branch, not pushed: the forge's branch (the clone's
    // `origin/<branch>`) still lacks it, so the check refuses, asked live (the remote does not
    // answer, so the clone does) or offline alike.
    git(&dir, &["checkout", "-q", STAGING]);
    git(
        &dir,
        &["merge", "-q", "--no-ff", "-m", "Merge main", "main"],
    );
    let merged = tip(&dir, STAGING);
    for offline in [true, false] {
        let args = BaseArgs {
            offline,
            ..args.clone()
        };
        let refused = staging_ready::check(&dir, STAGING, &args)
            .unwrap()
            .unwrap_err();
        assert_eq!(refused.reason, "local_differs", "offline {offline}");
    }
    // Pushed, and the clone has fetched it: contains.
    git(&clone, &["fetch", "-q", dir.to_str().unwrap(), STAGING]);
    git(
        &clone,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{STAGING}"),
            &merged,
        ],
    );
    for offline in [true, false] {
        let args = BaseArgs {
            offline,
            ..args.clone()
        };
        let r = staging_ready::check(&dir, STAGING, &args).unwrap().unwrap();
        assert_eq!(r.containment, Containment::Contains, "offline {offline}");
        assert_eq!(r.forge.sha, merged);
        assert_eq!(
            r.forge.remote_error.is_some(),
            !offline,
            "{:?}",
            r.forge.remote_error
        );
    }

    // A branch the clone has never seen cannot be read from the forge.
    let refused = staging_ready::check(&dir, "fleet/unpushed", &args)
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.reason, "unverified");
    assert!(
        refused
            .message
            .contains("fleet/unpushed could not be read from the forge"),
        "{}",
        refused.message
    );
}
