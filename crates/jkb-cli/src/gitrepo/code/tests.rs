use std::path::{Path, PathBuf};

use super::super::tests::fixture_git;
use super::{
    code_changes, code_file, code_worktrees, landed_by_head, parse_name_status_renames,
    parse_worktree_list, CodeChange, CodeWorktree, Side, MAX_DIFF_FILES,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = fixture_git(dir, args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit_all(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A repository on `main` with one commit: `keep.txt`, `edit.txt`, `gone.txt`, `move.txt`, and a
/// `.gitignore` ignoring `target/`.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("r");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    let dir = std::fs::canonicalize(&dir).unwrap();
    std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(dir.join("keep.txt"), "keep\n").unwrap();
    std::fs::write(dir.join("edit.txt"), "one\n").unwrap();
    std::fs::write(dir.join("gone.txt"), "gone\n").unwrap();
    std::fs::write(
        dir.join("move.txt"),
        "a file long enough that a rename of it is found by its content\n",
    )
    .unwrap();
    commit_all(&dir, "base");
    (t, dir)
}

fn change(status: &str, path: &str, old: Option<&str>) -> CodeChange {
    CodeChange {
        status: status.to_owned(),
        path: path.to_owned(),
        old_path: old.map(str::to_owned),
    }
}

#[test]
fn the_worktrees_are_listed_main_first_with_their_branches() {
    let (t, dir) = repo();
    let linked = t.path().join("linked");
    let detached = t.path().join("detached");
    git(
        &dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    git(
        &dir,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            detached.to_str().unwrap(),
        ],
    );
    let head = git(&dir, &["rev-parse", "HEAD"]);
    // Asked from a linked worktree, the answer is the whole repository's — held to a bound holding
    // the repository too; held to the worktree alone, its repository is outside, so there is none.
    let bound = std::fs::canonicalize(t.path()).unwrap();
    assert_eq!(code_worktrees(&linked, &linked, None, &[]).unwrap(), None);
    let list = code_worktrees(&linked, &bound, None, &[]).unwrap().unwrap();
    assert_eq!(list.len(), 3, "{list:?}");
    assert_eq!(list[0].path, dir);
    assert_eq!(list[0].branch.as_deref(), Some("main"));
    assert_eq!(list[0].head.as_deref(), Some(head.as_str()));
    let feature = list.iter().find(|w| w.branch.as_deref() == Some("feature"));
    assert!(
        feature.is_some_and(|w| !w.detached && !w.prunable),
        "{list:?}"
    );
    let det = list
        .iter()
        .find(|w| w.detached)
        .expect("the detached worktree");
    assert_eq!(det.branch, None);
    // One whose directory is gone is listed as such, not dropped.
    std::fs::remove_dir_all(&detached).unwrap();
    let list = code_worktrees(&dir, &dir, None, &[]).unwrap().unwrap();
    assert!(list.iter().any(|w| w.detached && w.prunable), "{list:?}");
    // Outside any repository there is no list.
    let outside = tempfile::tempdir().unwrap();
    assert!(code_worktrees(outside.path(), outside.path(), None, &[])
        .unwrap()
        .is_none());
}

/// `-z` records are read as bytes: a newline in a path does not start a record.
#[test]
fn a_worktree_path_with_a_newline_is_one_path() {
    let raw = b"worktree /r/a\nworktree /evil\0HEAD 0123456789012345678901234567890123456789\0branch refs/heads/x\0\0worktree /r/b\0bare\0\0";
    let list = parse_worktree_list(raw);
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0].path, PathBuf::from("/r/a\nworktree /evil"));
    assert_eq!(list[0].branch.as_deref(), Some("x"));
    assert!(list[1].bare);
}

#[test]
fn the_changes_carry_their_status_and_renames_are_found() {
    let (_t, dir) = repo();
    let base = git(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("edit.txt"), "two\n").unwrap();
    std::fs::remove_file(dir.join("gone.txt")).unwrap();
    std::fs::rename(dir.join("move.txt"), dir.join("moved.txt")).unwrap();
    // Untracked files are changes too, as the pin reads the tree; ignored ones are not.
    std::fs::write(dir.join("new.txt"), "new\n").unwrap();
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(dir.join("target/out"), "built\n").unwrap();
    let c = code_changes(&dir, &dir, &base, false, &[])
        .unwrap()
        .unwrap();
    assert_eq!(c.base, base);
    assert_eq!(c.tip, None);
    assert!(!c.files_truncated);
    assert_eq!(
        c.files,
        vec![
            change("M", "edit.txt", None),
            change("D", "gone.txt", None),
            change("R", "moved.txt", Some("move.txt")),
            change("A", "new.txt", None),
        ]
    );
    assert_eq!(c.pin, super::super::tree_pin(&dir).unwrap().unwrap());
}

/// A tracked file the rules now ignore is outside the pin: `I`, never deleted, never a rename's
/// source — even with an added file of the same content beside it.
#[test]
fn a_tracked_file_outside_the_pin_is_ignored_not_renamed() {
    let (_t, dir) = repo();
    let base = git(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join(".gitignore"), "target/\nmove.txt\n").unwrap();
    std::fs::copy(dir.join("move.txt"), dir.join("copy.txt")).unwrap();
    let c = code_changes(&dir, &dir, &base, false, &[])
        .unwrap()
        .unwrap();
    assert_eq!(
        c.files,
        vec![
            change("M", ".gitignore", None),
            change("A", "copy.txt", None),
            change("I", "move.txt", None),
        ]
    );
}

/// With `fork`, a branch's changes are against where it left main — main's later commits are not
/// shown as the branch deleting them — and that point is computed over commits held to their own
/// hashes: a replace ref in the request repository that grafts the tip onto the branch (which would
/// make git's own merge base the branch itself, and its commits vanish) changes nothing.
#[test]
fn the_fork_point_is_where_the_branch_left_the_verified_tip() {
    let (_t, dir) = repo();
    let left = git(&dir, &["rev-parse", "HEAD"]);
    git(&dir, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(dir.join("feature.txt"), "mine\n").unwrap();
    let head = commit_all(&dir, "feature");
    git(&dir, &["checkout", "-q", "main"]);
    std::fs::write(dir.join("later.txt"), "main moved on\n").unwrap();
    let tip = commit_all(&dir, "later");
    git(&dir, &["checkout", "-q", "feature"]);

    let against_tip = code_changes(&dir, &dir, &tip, false, &[]).unwrap().unwrap();
    assert!(
        against_tip.files.contains(&change("D", "later.txt", None)),
        "{against_tip:?}"
    );
    let c = code_changes(&dir, &dir, &tip, true, &[]).unwrap().unwrap();
    assert_eq!(c.tip.as_deref(), Some(tip.as_str()));
    assert_eq!(c.base, left);
    assert_eq!(c.files, vec![change("A", "feature.txt", None)]);

    // The forgery: `tip` replaced by a commit whose parent is the branch's head.
    let tree = git(&dir, &["rev-parse", &format!("{tip}^{{tree}}")]);
    let fake = git(&dir, &["commit-tree", &tree, "-p", &head, "-m", "forged"]);
    git(&dir, &["replace", &tip, &fake]);
    assert_eq!(
        git(&dir, &["merge-base", &tip, "HEAD"]),
        head,
        "the forgery does fool git's own merge base"
    );
    let forged = code_changes(&dir, &dir, &tip, true, &[]).unwrap().unwrap();
    assert_eq!(forged.base, left, "the fork point followed a replace ref");
    assert_eq!(forged.files, vec![change("A", "feature.txt", None)]);
}

#[test]
fn a_head_that_shares_no_history_with_the_tip_has_no_fork_point() {
    let (_t, dir) = repo();
    let tip = git(&dir, &["rev-parse", "HEAD"]);
    git(&dir, &["checkout", "-q", "--orphan", "alone"]);
    commit_all(&dir, "unrelated");
    let e = format!(
        "{:#}",
        code_changes(&dir, &dir, &tip, true, &[]).unwrap_err()
    );
    assert!(e.contains("shares no history"), "{e}");
}

#[test]
fn a_base_must_be_a_full_object_id() {
    let (_t, dir) = repo();
    for bad in ["HEAD", "main", "abc123", "--output=/tmp/x"] {
        assert!(code_changes(&dir, &dir, bad, false, &[]).is_err(), "{bad}");
        assert!(
            code_file(&dir, &dir, "keep.txt", None, Some(bad), &[], 1024).is_err(),
            "{bad}"
        );
    }
}

fn text(s: &str) -> Side {
    Side::Text {
        text: s.to_owned(),
        size: s.len() as u64,
    }
}

#[test]
fn a_file_s_two_sides_are_the_base_s_and_the_work_tree_s() {
    let (_t, dir) = repo();
    let base = git(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("edit.txt"), "two\n").unwrap();
    std::fs::remove_file(dir.join("gone.txt")).unwrap();
    std::fs::rename(dir.join("move.txt"), dir.join("moved.txt")).unwrap();
    std::fs::write(dir.join("moved.txt"), "renamed and edited\n").unwrap();

    let f = code_file(&dir, &dir, "edit.txt", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(text("one\n")));
    assert_eq!(f.new, text("two\n"));
    assert_eq!(f.base.as_deref(), Some(base.as_str()));

    let f = code_file(&dir, &dir, "gone.txt", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(text("gone\n")));
    assert_eq!(f.new, Side::Absent);

    let f = code_file(
        &dir,
        &dir,
        "moved.txt",
        Some("move.txt"),
        Some(&base),
        &[],
        1024,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        f.old,
        Some(text(
            "a file long enough that a rename of it is found by its content\n"
        ))
    );
    assert_eq!(f.new, text("renamed and edited\n"));

    // Added: the base has no such entry.
    std::fs::write(dir.join("new.txt"), "new\n").unwrap();
    let f = code_file(&dir, &dir, "new.txt", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(Side::Absent));

    // Without a base, only the work tree is read.
    let f = code_file(&dir, &dir, "keep.txt", None, None, &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, None);
    assert_eq!(f.new, text("keep\n"));
}

#[test]
fn a_side_too_large_or_not_text_is_named_not_drawn() {
    let (_t, dir) = repo();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/big.txt"), "x".repeat(100)).unwrap();
    std::fs::write(dir.join("sub/nul.bin"), b"a\0b").unwrap();
    std::fs::write(dir.join("sub/latin1.txt"), [0xe9_u8, b'\n']).unwrap();
    let base = commit_all(&dir, "more");
    let f = code_file(&dir, &dir, "sub/big.txt", None, Some(&base), &[], 10)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(Side::TooLarge { size: 100 }));
    assert_eq!(f.new, Side::TooLarge { size: 100 });
    for (p, size) in [("sub/nul.bin", 3), ("sub/latin1.txt", 2)] {
        let f = code_file(&dir, &dir, p, None, Some(&base), &[], 1024)
            .unwrap()
            .unwrap();
        assert_eq!(f.old, Some(Side::Binary { size }), "{p}");
        assert_eq!(f.new, Side::Binary { size }, "{p}");
    }
    // A directory is not a file, on either side.
    let f = code_file(&dir, &dir, "sub", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(Side::Other));
    assert_eq!(f.new, Side::Other);
}

/// No link is followed out of the checkout: a link at the end is shown as its target, and a path
/// through a linked directory — to a secret outside — reads nothing.
#[test]
fn no_link_leads_a_read_out_of_the_checkout() {
    let (t, dir) = repo();
    let outside = t.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), "SECRET\n").unwrap();
    std::os::unix::fs::symlink(outside.join("secret"), dir.join("leak")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("dirlink")).unwrap();
    let base = commit_all(&dir, "links");
    let f = code_file(&dir, &dir, "leak", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    let target = outside.join("secret").display().to_string();
    assert_eq!(
        f.new,
        Side::Link {
            target: target.clone()
        }
    );
    assert_eq!(f.old, Some(Side::Link { target }));
    let f = code_file(&dir, &dir, "dirlink/secret", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.new, Side::Other);
    assert_eq!(f.old, Some(Side::Absent));
}

#[test]
fn a_path_must_stay_inside_the_checkout() {
    let (_t, dir) = repo();
    for bad in [
        "",
        "/etc/passwd",
        "../r/keep.txt",
        "a/../keep.txt",
        "./keep.txt",
        "a//b",
        "keep.txt/",
    ] {
        assert!(
            code_file(&dir, &dir, bad, None, None, &[], 1024).is_err(),
            "{bad:?}"
        );
        assert!(
            code_file(&dir, &dir, "keep.txt", Some(bad), None, &[], 1024).is_err(),
            "old {bad:?}"
        );
    }
}

/// The base's objects are copied from `objects_from` when the checkout's repository lacks them.
#[test]
fn a_base_only_the_clean_clone_holds_is_read_from_it() {
    let (t, dir) = repo();
    let clone = t.path().join("clone");
    git(
        t.path(),
        &[
            "clone",
            "-q",
            dir.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    std::fs::write(clone.join("keep.txt"), "upstream\n").unwrap();
    let upstream = commit_all(&clone, "upstream");
    assert!(code_file(&dir, &dir, "keep.txt", None, Some(&upstream), &[], 1024).is_err());
    let f = code_file(
        &dir,
        &dir,
        "keep.txt",
        None,
        Some(&upstream),
        std::slice::from_ref(&clone),
        1024,
    )
    .unwrap()
    .unwrap();
    assert_eq!(f.old, Some(text("upstream\n")));
    let c = code_changes(&dir, &dir, &upstream, true, std::slice::from_ref(&clone))
        .unwrap()
        .unwrap();
    assert_eq!(c.base, git(&dir, &["rev-parse", "HEAD"]));
}

#[test]
fn renames_are_read_whole_and_a_cut_list_drops_its_last_record() {
    let raw = b"M\0a\0R087\0old\0new\0A\0b\0";
    let (records, cut) = parse_name_status_renames(raw, false);
    assert!(!cut);
    let shown: Vec<(&[u8], Vec<&[u8]>)> = records;
    assert_eq!(
        shown,
        vec![
            (&b"M"[..], vec![&b"a"[..]]),
            (&b"R087"[..], vec![&b"old"[..], &b"new"[..]]),
            (&b"A"[..], vec![&b"b"[..]]),
        ]
    );
    // Cut inside the rename's second path: the rename is dropped, never read as two records.
    let (records, cut) = parse_name_status_renames(&raw[..13], true);
    assert!(cut);
    assert_eq!(records, vec![(&b"M"[..], vec![&b"a"[..]])]);
}

/// A home directory that is itself a repository (a dotfiles repository at `~`), holding a secret,
/// and a repos directory under it: `(tempdir, home, repos)`, every path real.
fn home_repo() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(t.path()).unwrap().join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    git(&home, &["init", "-q", "-b", "main"]);
    std::fs::write(home.join(".ssh/id_ed25519"), "SECRET\n").unwrap();
    commit_all(&home, "dotfiles");
    let repos = home.join("repos");
    std::fs::create_dir_all(&repos).unwrap();
    (t, home, repos)
}

/// A plain directory under the bound is in no repository, even when one sits above the bound: git
/// does not climb past it, and nothing of the repository above is read.
#[test]
fn a_plain_directory_under_the_bound_is_in_no_repository_whatever_lies_above() {
    let (_t, home, repos) = home_repo();
    let plain = repos.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let base = git(&home, &["rev-parse", "HEAD"]);
    // The hazard is real: held only to `~`, the read reaches the secret.
    let leak = code_file(&plain, &home, ".ssh/id_ed25519", None, None, &[], 1024)
        .unwrap()
        .expect("held only to `~`, the dotfiles repository is the top");
    assert_eq!(leak.top, home);
    assert_eq!(leak.new, text("SECRET\n"));
    // Held to the repos directory, or to the directory itself, there is no repository.
    for within in [&repos, &plain] {
        let read = code_file(&plain, within, ".ssh/id_ed25519", None, None, &[], 1024);
        assert_eq!(read.unwrap(), None, "{within:?}");
        let read = code_file(
            &plain,
            within,
            ".ssh/id_ed25519",
            None,
            Some(&base),
            &[],
            1024,
        );
        assert_eq!(read.unwrap(), None, "{within:?}");
        let listed = code_changes(&plain, within, &base, false, &[]);
        assert_eq!(listed.unwrap(), None, "{within:?}");
        assert_eq!(
            code_worktrees(&plain, within, None, &[]).unwrap(),
            None,
            "{within:?}"
        );
    }
}

/// Git is not let climb past the bound at all: a repository above it whose `core.worktree` names
/// the bound itself would otherwise answer a top inside the bound, and its history — the secret
/// included — would be the base side's. With the ceiling it is never found, so the answer is no
/// repository (without it, the audit would refuse its `core.worktree` instead).
#[test]
fn a_repository_above_the_bound_is_never_found_even_naming_a_work_tree_inside_it() {
    let (_t, home, repos) = home_repo();
    let plain = repos.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let base = git(&home, &["rev-parse", "HEAD"]);
    git(&home, &["config", "core.worktree", repos.to_str().unwrap()]);
    let read = code_file(
        &plain,
        &repos,
        ".ssh/id_ed25519",
        None,
        Some(&base),
        &[],
        1024,
    );
    assert_eq!(read.unwrap(), None);
    assert_eq!(
        code_changes(&plain, &repos, &base, false, &[]).unwrap(),
        None
    );
}

/// A `.git` file under the bound naming a repository whose `core.worktree` is outside it makes git
/// answer a top outside the bound, which is no repository.
#[test]
fn a_work_tree_named_outside_the_bound_is_no_repository() {
    let (t, _home, repos) = home_repo();
    let elsewhere = std::fs::canonicalize(t.path()).unwrap().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    git(&elsewhere, &["init", "-q", "-b", "main"]);
    std::fs::write(elsewhere.join("secret"), "SECRET\n").unwrap();
    commit_all(&elsewhere, "secret");
    git(
        &elsewhere,
        &["config", "core.worktree", elsewhere.to_str().unwrap()],
    );
    let fake = repos.join("fake");
    std::fs::create_dir_all(&fake).unwrap();
    std::fs::write(
        fake.join(".git"),
        format!("gitdir: {}\n", elsewhere.join(".git").display()),
    )
    .unwrap();
    // Git itself answers the work tree outside.
    assert_eq!(
        git(&fake, &["rev-parse", "--show-toplevel"]),
        elsewhere.display().to_string()
    );
    let read = code_file(&fake, &repos, "secret", None, None, &[], 1024);
    assert_eq!(read.unwrap(), None);
    assert_eq!(code_worktrees(&fake, &repos, None, &[]).unwrap(), None);
}

/// A `.git` file under the bound naming a repository outside it, with no `core.worktree`: git's top
/// is the directory holding the file, inside the bound, but every read would use the outside
/// repository's objects, index and config. Its git directory is held to the bound too, so it is no
/// repository — and the outside repository's config is never audited.
#[test]
fn a_git_directory_named_outside_the_bound_is_no_repository() {
    let (_t, home, repos) = home_repo();
    let base = git(&home, &["rev-parse", "HEAD"]);
    let evil = repos.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    std::fs::write(
        evil.join(".git"),
        format!("gitdir: {}\n", home.join(".git").display()),
    )
    .unwrap();
    // Git itself answers a top inside the bound, over the dotfiles repository.
    assert_eq!(
        git(&evil, &["rev-parse", "--show-toplevel"]),
        evil.display().to_string()
    );
    let read = code_file(
        &evil,
        &repos,
        ".ssh/id_ed25519",
        None,
        Some(&base),
        &[],
        1024,
    );
    assert_eq!(read.unwrap(), None);
    let read = code_file(
        &evil,
        &evil,
        ".ssh/id_ed25519",
        None,
        Some(&base),
        &[],
        1024,
    );
    assert_eq!(read.unwrap(), None);
    assert_eq!(
        code_changes(&evil, &repos, &base, false, &[]).unwrap(),
        None
    );
    assert_eq!(code_worktrees(&evil, &repos, None, &[]).unwrap(), None);
    // Its config would be refused by the audit (a `core.pager`); it is never read, so the answer
    // is no repository, not that refusal.
    git(&home, &["config", "core.pager", "cat"]);
    assert_eq!(code_worktrees(&evil, &repos, None, &[]).unwrap(), None);
}

/// A linked worktree under the bound of a repository also under it — a `.claude/worktrees/*`
/// checkout — is read as its own checkout, and lists the repository's worktrees.
#[test]
fn a_linked_worktree_of_a_repository_inside_the_bound_is_read() {
    let (_t, _home, repos) = home_repo();
    let proj = repos.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    git(&proj, &["init", "-q", "-b", "main"]);
    std::fs::write(proj.join("keep.txt"), "keep\n").unwrap();
    let base = commit_all(&proj, "base");
    let wt = proj.join(".claude/worktrees/wt");
    git(
        &proj,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            wt.to_str().unwrap(),
        ],
    );
    std::fs::write(wt.join("keep.txt"), "changed\n").unwrap();
    let f = code_file(&wt, &repos, "keep.txt", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.top, wt);
    assert_eq!(f.old, Some(text("keep\n")));
    assert_eq!(f.new, text("changed\n"));
    let c = code_changes(&wt, &repos, &base, false, &[])
        .unwrap()
        .unwrap();
    assert_eq!(c.top, wt);
    assert_eq!(c.files, vec![change("M", "keep.txt", None)]);
    let list = code_worktrees(&wt, &repos, None, &[]).unwrap().unwrap();
    assert_eq!(list.len(), 2, "{list:?}");
    // Held to the worktree alone, its repository is outside the bound: the strict answer.
    assert_eq!(code_worktrees(&wt, &wt, None, &[]).unwrap(), None);
}

/// A directory under the bound that is a link out of it is refused: the bound is compared by real
/// path, and nothing is read.
#[test]
fn a_linked_directory_leading_out_of_the_bound_is_refused() {
    let (t, dir) = repo();
    let repos = std::fs::canonicalize(t.path()).unwrap().join("repos");
    std::fs::create_dir_all(&repos).unwrap();
    let link = repos.join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let base = git(&dir, &["rev-parse", "HEAD"]);
    let e = code_file(&link, &repos, "keep.txt", None, None, &[], 1024).unwrap_err();
    assert!(format!("{e:#}").contains("is not inside"), "{e:#}");
    assert!(code_changes(&link, &repos, &base, false, &[]).is_err());
    assert!(code_worktrees(&link, &repos, None, &[]).is_err());
}

/// A repository under the bound is read from its top level or from a directory below it, its top
/// the repository's own; a bound below the top is no repository.
#[test]
fn a_repository_under_the_bound_is_read_from_any_directory_in_it() {
    let (t, dir) = repo();
    let repos = std::fs::canonicalize(t.path()).unwrap();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/x.txt"), "x\n").unwrap();
    let base = commit_all(&dir, "sub");
    let sub = dir.join("sub");
    let f = code_file(&sub, &repos, "keep.txt", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.top, dir);
    assert_eq!(f.new, text("keep\n"));
    let c = code_changes(&sub, &repos, &base, false, &[])
        .unwrap()
        .unwrap();
    assert_eq!(c.top, dir);
    assert!(code_worktrees(&sub, &repos, None, &[]).unwrap().is_some());
    // Held to `sub` alone, the top above it is outside the bound.
    let read = code_file(&sub, &sub, "keep.txt", None, None, &[], 1024);
    assert_eq!(read.unwrap(), None);
}

// ---- landed worktrees -----------------------------------------------------------------------------

/// `repo()` with a second commit on `main` (the base), and a worktree named `name` beside it,
/// detached at the first commit (`old`) or, with `own`, on a branch holding a commit of its own.
fn base_and_worktree(name: &str, own: bool) -> (tempfile::TempDir, PathBuf, String, String) {
    let (t, dir) = repo();
    let old = git(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("later.txt"), "main moved on\n").unwrap();
    let base = commit_all(&dir, "later");
    let wt = t.path().join(name);
    let wt_s = wt.to_str().unwrap();
    if own {
        git(&dir, &["worktree", "add", "-q", "-b", name, wt_s, &old]);
        std::fs::write(wt.join("own.txt"), "mine\n").unwrap();
        commit_all(&wt, "own");
    } else {
        git(&dir, &["worktree", "add", "-q", "--detach", wt_s, &old]);
    }
    (t, dir, old, base)
}

fn named<'a>(list: &'a [CodeWorktree], name: &str) -> &'a CodeWorktree {
    list.iter()
        .find(|w| w.path.file_name().is_some_and(|n| n == name))
        .unwrap_or_else(|| panic!("no worktree {name}: {list:?}"))
}

/// A worktree is landed when its HEAD is in the base's history, and not when it holds a commit of
/// its own; with no base asked, or for one the host cannot find, nothing is said.
#[test]
fn a_worktree_is_landed_when_its_head_is_in_the_base_s_history() {
    let (t, dir, old, base) = base_and_worktree("mine", true);
    let at_old = t.path().join("at-old");
    let shared = t.path().join("shared");
    let gone = t.path().join("gone");
    for wt in [&at_old, &shared, &gone] {
        git(
            &dir,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                wt.to_str().unwrap(),
                &old,
            ],
        );
    }
    std::fs::remove_dir_all(&gone).unwrap();
    let bound = std::fs::canonicalize(t.path()).unwrap();

    let list = code_worktrees(&dir, &bound, Some(&base), &[])
        .unwrap()
        .unwrap();
    assert_eq!(list[0].landed, Some(true), "the main checkout is the base");
    assert_eq!(named(&list, "at-old").landed, Some(true));
    assert_eq!(named(&list, "shared").landed, Some(true));
    assert_eq!(
        named(&list, "mine").landed,
        Some(false),
        "it has a commit of its own"
    );
    let g = named(&list, "gone");
    assert!(g.prunable, "{g:?}");
    assert_eq!(
        g.landed, None,
        "the host cannot find it, so nothing is said"
    );

    let unasked = code_worktrees(&dir, &bound, None, &[]).unwrap().unwrap();
    assert!(unasked.iter().all(|w| w.landed.is_none()), "{unasked:?}");
    // The base must be an object id, never a name.
    assert!(code_worktrees(&dir, &bound, Some("main"), &[]).is_err());
    // A base no source holds says nothing of any worktree.
    let absent = "f".repeat(40);
    let list = code_worktrees(&dir, &bound, Some(&absent), &[])
        .unwrap()
        .unwrap();
    assert!(list.iter().all(|w| w.landed.is_none()), "{list:?}");
}

/// Worktrees sharing a head are one question: the answers are by distinct head.
#[test]
fn worktrees_sharing_a_head_are_answered_once() {
    let (t, dir, old, base) = base_and_worktree("a", false);
    git(
        &dir,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            t.path().join("b").to_str().unwrap(),
            &old,
        ],
    );
    let bound = std::fs::canonicalize(t.path()).unwrap();
    let list = code_worktrees(&dir, &bound, Some(&base), &[])
        .unwrap()
        .unwrap();
    let heads: std::collections::BTreeSet<String> =
        list.iter().filter_map(|w| w.head.clone()).collect();
    assert_eq!(list.len(), 3);
    assert_eq!(heads.len(), 2, "two worktrees share `old`");
    let answers = landed_by_head(&dir, &heads, &base, &[]).unwrap();
    let want: std::collections::BTreeMap<String, Option<bool>> =
        [(base, Some(true)), (old, Some(true))]
            .into_iter()
            .collect();
    assert_eq!(answers, want);
}

/// The reason ancestry is asked over copied commits: a replace ref or a graft in the request
/// repository that makes the base a child of the worktree's own commit fools git's own `merge-base`
/// there, and changes nothing here; nor does swapping the worktree's commit for an ancestor of the
/// base.
#[test]
fn neither_a_replace_ref_nor_a_graft_makes_an_unlanded_worktree_landed() {
    let (t, dir, old, base) = base_and_worktree("mine", true);
    let bound = std::fs::canonicalize(t.path()).unwrap();
    let mine = git(&t.path().join("mine"), &["rev-parse", "HEAD"]);
    let fooled = |what: &str| {
        let st = fixture_git(&dir, &["merge-base", "--is-ancestor", &mine, &base])
            .status()
            .unwrap();
        assert!(st.success(), "{what} fools git's own ancestry");
    };
    let landed = || {
        let list = code_worktrees(&dir, &bound, Some(&base), &[])
            .unwrap()
            .unwrap();
        named(&list, "mine").landed
    };
    assert_eq!(landed(), Some(false));

    // Its own commit replaced by an ancestor of the base.
    git(&dir, &["replace", &mine, &old]);
    assert_eq!(landed(), Some(false), "a replace ref made it landed");
    git(&dir, &["replace", "-d", &mine]);

    // The base replaced by a commit whose parent is the worktree's own.
    let tree = git(&dir, &["rev-parse", &format!("{base}^{{tree}}")]);
    let fake = git(&dir, &["commit-tree", &tree, "-p", &mine, "-m", "forged"]);
    git(&dir, &["replace", &base, &fake]);
    fooled("the replace ref");
    assert_eq!(landed(), Some(false), "a replace ref made it landed");
    git(&dir, &["replace", "-d", &base]);

    let parent = git(&dir, &["rev-parse", &format!("{base}^")]);
    std::fs::create_dir_all(dir.join(".git/info")).unwrap();
    std::fs::write(
        dir.join(".git/info/grafts"),
        format!("{base} {parent} {mine}\n"),
    )
    .unwrap();
    fooled("the graft");
    assert_ne!(landed(), Some(true), "a graft made it landed");
}

// ---- the sandbox's mask placeholders ------------------------------------------------------------

/// An empty file at `path` under `dir`, read-only as the sandbox leaves it.
fn placeholder(dir: &Path, path: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let at = dir.join(path);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(&at, "").unwrap();
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o444)).unwrap();
}

/// The empty, untracked, plain files the sandbox mounts over — at the top, `.idea` (a directory
/// when real) and under `.claude/` — are not changes, in either mode; they are listed apart.
#[test]
fn the_sandbox_s_mask_placeholders_are_not_changes() {
    for fork in [false, true] {
        let (_t, dir) = repo();
        let base = git(&dir, &["rev-parse", "HEAD"]);
        for p in [".bashrc", ".idea", ".claude/settings.json"] {
            placeholder(&dir, p);
        }
        std::fs::write(dir.join("new.txt"), "new\n").unwrap();
        let c = code_changes(&dir, &dir, &base, fork, &[]).unwrap().unwrap();
        assert_eq!(c.files, vec![change("A", "new.txt", None)], "fork={fork}");
        assert_eq!(
            c.masks,
            [".bashrc", ".claude/settings.json", ".idea"],
            "fork={fork}"
        );
    }
}

/// A placeholder is told apart by all four at once: anything with a byte, committed, executable,
/// a link, below the top, or at another path, is a change.
#[test]
fn anything_but_an_empty_untracked_plain_file_at_a_mask_path_is_a_change() {
    use std::os::unix::fs::PermissionsExt as _;
    for fork in [false, true] {
        let (_t, dir) = repo();
        let base = git(&dir, &["rev-parse", "HEAD"]);
        // Committed on HEAD, absent from the base: it would land on main.
        placeholder(&dir, ".zshrc");
        placeholder(&dir, ".claude/settings.json");
        commit_all(&dir, "empty dotfiles");
        std::fs::write(dir.join(".bashrc"), "x").unwrap();
        std::fs::write(dir.join(".profile"), "").unwrap();
        std::fs::set_permissions(dir.join(".profile"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink("keep.txt", dir.join(".gitconfig")).unwrap();
        placeholder(&dir, "sub/.bashrc");
        placeholder(&dir, "notes.txt");
        let c = code_changes(&dir, &dir, &base, fork, &[]).unwrap().unwrap();
        let mut paths: Vec<&str> = c.files.iter().map(|f| f.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                ".bashrc",
                ".claude/settings.json",
                ".gitconfig",
                ".profile",
                ".zshrc",
                "notes.txt",
                "sub/.bashrc"
            ],
            "fork={fork}: {c:?}"
        );
        assert!(c.files.iter().all(|f| f.status == "A"), "{c:?}");
        assert!(c.masks.is_empty(), "fork={fork}: {:?}", c.masks);
    }
}

/// The cap on listed files counts real changes only: a placeholder does not push one out.
#[test]
fn the_file_cap_counts_no_placeholder() {
    let (_t, dir) = repo();
    let base = git(&dir, &["rev-parse", "HEAD"]);
    let many = dir.join("many");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..MAX_DIFF_FILES {
        std::fs::write(many.join(format!("{i:05}")), "x").unwrap();
    }
    placeholder(&dir, ".bashrc");
    let c = code_changes(&dir, &dir, &base, false, &[])
        .unwrap()
        .unwrap();
    assert_eq!(c.files.len(), MAX_DIFF_FILES);
    assert!(!c.files_truncated, "the placeholder was counted");
    assert_eq!(c.masks, [".bashrc"]);
}
