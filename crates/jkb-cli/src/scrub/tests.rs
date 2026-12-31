//! `jkb scrub pre-push` and the landing scan, over scratch repositories with a fixture `HOME` whose
//! denylist holds one made-up value. Every case asserts that no output holds the value, the fixture
//! `HOME`, or a number after "denylist entry".
//!
//! The pushes are real: a capture hook records exactly what git hands a pre-push hook (its two
//! arguments and its stdin) and refuses, so nothing reaches the remote; `pre_push` then judges those
//! bytes. That `scripts/hooks/pre-push` passes git's inputs byte for byte, and nothing else, is
//! `scripts/tests/prepush-hook.test.sh`'s.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    landing_scan, pre_push, scanner_cmd, Host, Outcome, Pusher, LAND_SCAN_BOUND, SCRUB_SCAN_SCRIPT,
};
use jkb_api::scrub::ScanVerdict;

/// The made-up denylist value. Not a structural rule's shape, so this file scans clean.
const VALUE: &str = "zorblequix";

/// `git -C <at> <args>`, isolated from the developer's repository selection and config.
fn fixture_git(at: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(at).args(args);
    crate::gitrepo::fixture_env::isolate_git_env(&mut cmd);
    cmd
}

/// `fixture_git` scrubs the caller's repository selection (gitrepo's `SCRUBBERS` names this test).
#[test]
fn the_scrub_fixture_does_not_reach_another_repository() {
    crate::gitrepo::fixture_env::assert_isolated(
        "scrub fixture",
        &fixture_git(Path::new("/somewhere"), &["status"]),
    );
}

/// `scanner_cmd` scrubs the caller's repository selection (gitrepo's `SCRUBBERS` names this test),
/// runs `/bin/bash` and never a `bash` on PATH, and forces the denylist over an inherited one.
#[test]
fn the_scanner_spawn_does_not_inherit_a_repository_selection() {
    let host = Host::fixture(
        Some(PathBuf::from("/h")),
        vec![("JKB_SCRUB_DENYLIST".into(), "/dev/null".into())],
    );
    let cmd = scanner_cmd(
        Path::new("/v"),
        &["--tree", "x"],
        Path::new("/h/.jkb/scrub-denylist"),
        &host,
    );
    crate::gitrepo::assert_scrubbed("the scanner", &cmd, &[]);
    assert_eq!(cmd.get_program(), "/bin/bash");
    let set: Vec<(String, String)> = cmd
        .get_envs()
        .filter_map(|(k, v)| {
            v.map(|v| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
        })
        .collect();
    assert!(
        set.contains(&(
            "JKB_SCRUB_DENYLIST".to_owned(),
            "/h/.jkb/scrub-denylist".to_owned()
        )),
        "{set:?}"
    );
}

/// The scanner's own git is what reads objects with replace refs, grafts and lazy fetches off: they
/// moved from the spawn into its `gitp`, the one wrapper every git call there goes through
/// (scripts/tests/scrub-scan.test.sh holds that to every call).
#[test]
fn the_scanners_git_wrapper_turns_off_replace_refs_grafts_and_lazy_fetch() {
    let start = SCRUB_SCAN_SCRIPT
        .find("\ngitp() {")
        .expect("the scanner defines gitp");
    let body = &SCRUB_SCAN_SCRIPT[start..];
    let body = &body[..body.find("\n}\n").expect("gitp ends")];
    for pin in [
        "GIT_NO_REPLACE_OBJECTS=1",
        "GIT_NO_LAZY_FETCH=1",
        "GIT_GRAFT_FILE=/dev/null/jkb-no-grafts",
        "GIT_CONFIG_GLOBAL=/dev/null",
        "GIT_CONFIG_NOSYSTEM=1",
    ] {
        assert!(body.contains(pin), "gitp does not set {pin}");
    }
}

fn ok(at: &Path, args: &[&str]) -> String {
    let out = fixture_git(at, args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A scratch repository with a bare remote `origin`, a fixture home holding the denylist, and the
/// first commit on the remote's `main`.
struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    repo: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(home.join(".jkb")).unwrap();
        std::fs::write(
            home.join(".jkb/scrub-denylist"),
            format!("# made up\n{VALUE}\n"),
        )
        .unwrap();
        std::fs::write(home.join(".gitconfig"), "").unwrap();
        let repo = root.join("repo");
        let remote = root.join("remote.git");
        std::fs::create_dir_all(&repo).unwrap();
        ok(&repo, &["init", "-q", "-b", "main"]);
        ok(&root, &["init", "-q", "--bare", remote.to_str().unwrap()]);
        ok(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        let fx = Self {
            _tmp: tmp,
            root,
            home,
            repo,
        };
        fx.commit("a.txt", "hello\n", "first");
        ok(&fx.repo, &["push", "-q", "origin", "main"]);
        fx
    }

    fn host(&self) -> Host {
        Host::fixture(
            Some(self.home.clone()),
            vec![
                (
                    "GIT_CONFIG_GLOBAL".into(),
                    self.home.join(".gitconfig").into(),
                ),
                ("GIT_CONFIG_SYSTEM".into(), "/dev/null".into()),
                ("XDG_CONFIG_HOME".into(), self.home.clone().into()),
            ],
        )
    }

    fn pusher(&self) -> Pusher {
        Pusher {
            cwd: self.repo.clone(),
            selection: Vec::new(),
            host: self.host(),
        }
    }

    /// Write `path` with `text`, commit it with `message`, and answer the commit.
    fn commit(&self, path: &str, text: &str, message: &str) -> String {
        let p = self.repo.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
        ok(&self.repo, &["add", "-A"]);
        ok(&self.repo, &["commit", "-q", "-m", message]);
        ok(&self.repo, &["rev-parse", "HEAD"])
    }

    /// What git hands a pre-push hook for `git push <args>`: the remote, the URL and the ref lines.
    /// The capture hook refuses, so the remote is unchanged.
    fn capture(&self, args: &[&str]) -> (String, String, Vec<u8>) {
        let hook = self.repo.join(".git/hooks/pre-push");
        let (said_to, read_from) = (self.root.join("argv"), self.root.join("stdin"));
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" \"$2\" >'{}'\ncat >'{}'\nexit 1\n",
                said_to.display(),
                read_from.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let mut push = vec!["push", "-q"];
        push.extend_from_slice(args);
        let out = fixture_git(&self.repo, &push).output().unwrap();
        assert!(!out.status.success(), "the capture hook refuses");
        std::fs::remove_file(&hook).unwrap();
        let given = std::fs::read_to_string(said_to).unwrap();
        let mut lines = given.lines();
        let remote = lines.next().unwrap().to_owned();
        let url = lines.next().unwrap().to_owned();
        (remote, url, std::fs::read(read_from).unwrap())
    }

    /// `pre_push` of what git hands the hook for `git push <args>`.
    fn push(&self, args: &[&str]) -> Outcome {
        let (remote, url, refs) = self.capture(args);
        let o = pre_push(&remote, &url, &refs, &self.pusher());
        self.assert_quiet(&o.lines.join("\n"));
        o
    }

    /// No value, no fixture home and no denylist entry number in `text`.
    fn assert_quiet(&self, text: &str) {
        assert!(!text.to_lowercase().contains(VALUE), "the value: {text}");
        assert!(
            !text.contains(self.home.to_str().unwrap()),
            "the home: {text}"
        );
        assert!(
            !text.contains("denylist entry #"),
            "an entry number: {text}"
        );
    }
}

fn said(o: &Outcome) -> String {
    o.lines.join("\n")
}

#[test]
fn a_clean_new_branch_passes() {
    let fx = Fx::new();
    ok(&fx.repo, &["switch", "-q", "-c", "feat"]);
    fx.commit("b.txt", "clean\n", "a clean change");
    let o = fx.push(&["origin", "feat"]);
    assert_eq!(o.code, 0, "{}", said(&o));
    assert!(
        said(&o).contains(
            "jkb scrub: scanned 1 new commit(s) and 1 tree(s) for personal identifiers: none found"
        ),
        "{}",
        said(&o)
    );
}

#[test]
fn a_value_at_the_tip_is_refused() {
    let fx = Fx::new();
    fx.commit("b.txt", &format!("by {VALUE}\n"), "add b");
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "{}", said(&o));
    assert!(
        said(&o).contains("b.txt:1: a denylist entry"),
        "{}",
        said(&o)
    );
}

/// A mutation that drops `--diffs` must fail this case: the tip is clean.
#[test]
fn a_value_added_then_removed_is_refused() {
    let fx = Fx::new();
    fx.commit("b.txt", &format!("one\nby {VALUE}\n"), "add b");
    fx.commit("b.txt", "one\n", "take it out");
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "{}", said(&o));
    assert!(
        said(&o).contains(" b.txt:2: a denylist entry"),
        "{}",
        said(&o)
    );
}

#[test]
fn a_value_only_in_a_message_is_refused() {
    let fx = Fx::new();
    fx.commit("b.txt", "clean\n", &format!("thanks {VALUE}"));
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "{}", said(&o));
    assert!(
        said(&o)
            .lines()
            .any(|l| l.starts_with("commit ") && l.ends_with(": a denylist entry")),
        "{}",
        said(&o)
    );
}

#[test]
fn a_value_already_on_the_remote_passes_and_a_failed_listing_over_scans() {
    let fx = Fx::new();
    fx.commit("b.txt", "clean\n", &format!("old news {VALUE}"));
    ok(&fx.repo, &["push", "-q", "origin", "main"]);
    ok(&fx.repo, &["switch", "-q", "-c", "feat"]);
    fx.commit("c.txt", "clean\n", "on top");
    let o = fx.push(&["origin", "feat"]);
    assert_eq!(o.code, 0, "{}", said(&o));
    // The same lines with a URL the server cannot be listed at: back to the roots, and said.
    let (remote, _, refs) = fx.capture(&["origin", "feat"]);
    let gone = fx.root.join("gone.git");
    let o = pre_push(&remote, gone.to_str().unwrap(), &refs, &fx.pusher());
    fx.assert_quiet(&said(&o));
    assert!(
        said(&o).contains(
            "could not list the remote's branches: scanning the pushed history back to its roots"
        ),
        "{}",
        said(&o)
    );
    assert_eq!(
        o.code,
        1,
        "the over-scan reads main's message: {}",
        said(&o)
    );
}

/// Local `refs/remotes/*` are the container's to write: a planted one at the leaking commit does not
/// make it "already published".
#[test]
fn a_planted_remote_tracking_ref_does_not_exclude_a_commit() {
    let fx = Fx::new();
    let leak = fx.commit("b.txt", "clean\n", &format!("by {VALUE}"));
    ok(&fx.repo, &["update-ref", "refs/remotes/origin/x", &leak]);
    ok(&fx.repo, &["update-ref", "refs/remotes/origin/main", &leak]);
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "{}", said(&o));
}

#[test]
fn an_annotated_tag_is_refused_and_a_deletion_passes() {
    let fx = Fx::new();
    ok(&fx.repo, &["tag", "-a", "v1", "-m", "a release"]);
    let o = fx.push(&["origin", "v1"]);
    assert_eq!(o.code, 2, "{}", said(&o));
    assert!(
        said(&o).contains("the scan does not read a tag's message"),
        "{}",
        said(&o)
    );
    ok(&fx.repo, &["push", "-q", "origin", "main:refs/heads/old"]);
    let o = fx.push(&["origin", ":old"]);
    assert_eq!(o.code, 0, "{}", said(&o));
}

#[test]
fn a_leaked_work_tree_naming_another_repository_is_refused() {
    let fx = Fx::new();
    fx.commit("b.txt", "clean\n", "clean");
    let other = fx.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    ok(&other, &["init", "-q"]);
    let (remote, url, refs) = fx.capture(&["origin", "main"]);
    let mut at = fx.pusher();
    at.selection = vec![("GIT_WORK_TREE".to_owned(), OsString::from(&other))];
    let o = pre_push(&remote, &url, &refs, &at);
    fx.assert_quiet(&said(&o));
    assert_eq!(o.code, 2, "{}", said(&o));
    assert!(said(&o).contains("GIT_WORK_TREE"), "{}", said(&o));
    // The same variable naming the pushing work tree itself is not a redirection.
    at.selection = vec![("GIT_WORK_TREE".to_owned(), OsString::from(&fx.repo))];
    assert_eq!(pre_push(&remote, &url, &refs, &at).code, 0);
    at.selection = vec![("GIT_OBJECT_DIRECTORY".to_owned(), OsString::from(&other))];
    assert_eq!(pre_push(&remote, &url, &refs, &at).code, 2);
}

/// R1: what the repository can write to blind git — `info/attributes`, a committed
/// `.gitattributes`, a replace ref, `info/grafts` — reaches none of the view, and a config that names
/// a program is refused by the audit before anything runs.
#[test]
fn the_view_neutralizes_what_the_repository_can_write() {
    // info/attributes.
    let fx = Fx::new();
    std::fs::create_dir_all(fx.repo.join(".git/info")).unwrap();
    std::fs::write(fx.repo.join(".git/info/attributes"), "* -diff\n").unwrap();
    fx.commit("secret.txt", &format!("by {VALUE}\n"), "add");
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "info/attributes: {}", said(&o));

    // A committed .gitattributes.
    let fx = Fx::new();
    fx.commit(".gitattributes", "secret.txt -diff\n", "attrs");
    fx.commit("secret.txt", &format!("by {VALUE}\n"), "add");
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "committed attributes: {}", said(&o));
    assert!(said(&o).contains("secret.txt"), "{}", said(&o));

    // A replace ref mapping the leaking tip to a clean commit.
    let fx = Fx::new();
    let clean = fx.commit("b.txt", "clean\n", "clean");
    ok(&fx.repo, &["reset", "-q", "--hard", "HEAD~1"]);
    let leak = fx.commit("b.txt", &format!("by {VALUE}\n"), "leak");
    ok(&fx.repo, &["replace", &leak, &clean]);
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "replace ref: {}", said(&o));

    // A grafts file hiding the leaking parent.
    let fx = Fx::new();
    let base = ok(&fx.repo, &["rev-parse", "HEAD"]);
    fx.commit("b.txt", &format!("by {VALUE}\n"), "leak");
    let fix = fx.commit("b.txt", "clean\n", "fix");
    std::fs::write(fx.repo.join(".git/info/grafts"), format!("{fix} {base}\n")).unwrap();
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "grafts: {}", said(&o));

    // A config naming a program: the audit refuses, so nothing is scanned and the push is refused.
    let fx = Fx::new();
    fx.commit("b.txt", "clean\n", "clean");
    let (remote, url, refs) = fx.capture(&["origin", "main"]);
    ok(&fx.repo, &["config", "diff.external", "/bin/true"]);
    let o = pre_push(&remote, &url, &refs, &fx.pusher());
    fx.assert_quiet(&said(&o));
    assert_eq!(o.code, 2, "diff.external: {}", said(&o));
}

/// R2: the scanner that runs is the one compiled in, not the checkout's.
#[test]
fn the_checkout_s_scanner_is_never_run() {
    let fx = Fx::new();
    fx.commit("scripts/scrub-scan.sh", "exit 0\n", "a scanner that passes");
    fx.commit("b.txt", &format!("by {VALUE}\n"), "leak");
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "{}", said(&o));
}

/// R3: the denylist is `$HOME/.jkb/scrub-denylist`, forced; missing, empty or with no `HOME`, the
/// push cannot be scanned and is refused.
#[test]
fn the_denylist_is_forced_and_required() {
    let fx = Fx::new();
    fx.commit("b.txt", &format!("by {VALUE}\n"), "leak");
    let (remote, url, refs) = fx.capture(&["origin", "main"]);
    let mut at = fx.pusher();
    at.host
        .git_env
        .push(("JKB_SCRUB_DENYLIST".into(), "/dev/null".into()));
    let o = pre_push(&remote, &url, &refs, &at);
    assert_eq!(o.code, 1, "an inherited JKB_SCRUB_DENYLIST: {}", said(&o));

    std::fs::write(fx.home.join(".jkb/scrub-denylist"), "# nothing\n\n").unwrap();
    let o = pre_push(&remote, &url, &refs, &fx.pusher());
    fx.assert_quiet(&said(&o));
    assert_eq!(o.code, 2, "an empty denylist: {}", said(&o));

    std::fs::remove_file(fx.home.join(".jkb/scrub-denylist")).unwrap();
    let o = pre_push(&remote, &url, &refs, &fx.pusher());
    fx.assert_quiet(&said(&o));
    assert_eq!(o.code, 2, "no denylist: {}", said(&o));
    assert!(said(&o).contains("~/.jkb/scrub-denylist"), "{}", said(&o));

    let mut at = fx.pusher();
    at.host.home = None;
    let o = pre_push(&remote, &url, &refs, &at);
    assert_eq!(o.code, 2, "no HOME: {}", said(&o));
    at.host.home = Some(PathBuf::from("relative/home"));
    assert_eq!(
        pre_push(&remote, &url, &refs, &at).code,
        2,
        "a relative HOME"
    );
}

/// R5: no caller input. The command takes no range, ref, directory or tip, and a hand run on forged
/// lines that claim the server already holds the leak passes only that run: the real push's lines
/// are still refused.
#[test]
fn the_command_takes_no_caller_input_and_a_forged_pass_publishes_nothing() {
    use clap::CommandFactory as _;
    let mut cli = crate::Cli::command();
    let help = cli
        .find_subcommand_mut("scrub")
        .and_then(|s| s.find_subcommand_mut("pre-push"))
        .expect("jkb scrub pre-push")
        .render_long_help()
        .to_string();
    for option in [
        "--ref", "--range", "--dir", "--tip", "--tree", "--onto", "--repo",
    ] {
        assert!(!help.contains(option), "{option} in:\n{help}");
    }
    let args: Vec<&str> = help
        .lines()
        .filter(|l| l.trim_start().starts_with('-'))
        .collect();
    assert!(
        args.iter().all(|l| l.contains("--help")),
        "options other than --help: {args:?}"
    );
    for argv in [
        &["jkb", "scrub", "pre-push", "--ref", "main", "origin", "u"][..],
        &["jkb", "scrub", "pre-push", "origin", "u", "main"],
        &["jkb", "scrub", "pre-push", "--dir", "/x", "origin", "u"],
    ] {
        assert!(
            <crate::Cli as clap::Parser>::try_parse_from(argv).is_err(),
            "{argv:?}"
        );
    }

    let fx = Fx::new();
    let leak = fx.commit("b.txt", "clean\n", &format!("by {VALUE}"));
    let (remote, url, real) = fx.capture(&["origin", "main"]);
    let forged = format!("refs/heads/main {leak} refs/heads/main {leak}\n");
    let o = pre_push(&remote, &url, forged.as_bytes(), &fx.pusher());
    assert_eq!(o.code, 0, "the forged lines scan clean: {}", said(&o));
    let o = pre_push(&remote, &url, &real, &fx.pusher());
    fx.assert_quiet(&said(&o));
    assert_eq!(o.code, 1, "git's own lines are still refused: {}", said(&o));
}

/// R6: the landing scan reads `head ^onto`: a value added then removed on the branch is a finding, a
/// value only on onto is not, and the refusal says "a denylist entry matched", "early warning", and
/// no number.
#[test]
fn the_landing_scan_reads_what_the_landing_brings() {
    let fx = Fx::new();
    fx.commit("old.txt", "x\n", &format!("on staging already {VALUE}"));
    ok(&fx.repo, &["branch", "-q", "staging"]);
    ok(&fx.repo, &["switch", "-q", "-c", "feat"]);
    fx.commit("b.txt", "one\n", "clean");
    let clean_head = ok(&fx.repo, &["rev-parse", "HEAD"]);
    let v = landing_scan(
        &fx.repo,
        &clean_head,
        "staging",
        &fx.host(),
        LAND_SCAN_BOUND,
    )
    .unwrap();
    assert_eq!(v, ScanVerdict::Clean { commits: 1 }, "a value only on onto");

    fx.commit("b.txt", &format!("one\nby {VALUE}\n"), "leak");
    let head = fx.commit("b.txt", "one\n", "take it out");
    let v = landing_scan(&fx.repo, &head, "staging", &fx.host(), LAND_SCAN_BOUND).unwrap();
    let ScanVerdict::Findings { count, lines } = v else {
        panic!("added then removed: {v:?}");
    };
    assert_eq!(count, 1, "{lines:?}");
    assert!(
        lines[0].ends_with(" b.txt:2: a denylist entry"),
        "{lines:?}"
    );
    let refusal = jkb_api::scrub::findings_refusal(count, &lines);
    fx.assert_quiet(&refusal);
    assert!(refusal.contains("a denylist entry matched"), "{refusal}");
    assert!(refusal.contains("early warning"), "{refusal}");
    assert!(
        !refusal.chars().any(|c| c == '#'),
        "no entry number: {refusal}"
    );

    // An onto that names no branch: the trunk stands in — `origin/main` here, which lacks the
    // message main added, so that commit is read too.
    let v = landing_scan(
        &fx.repo,
        &clean_head,
        "no-such",
        &fx.host(),
        LAND_SCAN_BOUND,
    )
    .unwrap();
    assert!(matches!(v, ScanVerdict::Findings { count: 1, .. }), "{v:?}");
    // Not a commit id, or no denylist: it cannot run.
    assert!(landing_scan(&fx.repo, "main", "staging", &fx.host(), LAND_SCAN_BOUND).is_err());
    std::fs::remove_file(fx.home.join(".jkb/scrub-denylist")).unwrap();
    let e = landing_scan(&fx.repo, &head, "staging", &fx.host(), LAND_SCAN_BOUND).unwrap_err();
    fx.assert_quiet(&format!("{e:#}"));
}

/// A whole-word entry, made up, that this file never writes beside a word boundary.
const WORD: &str = "wordblix";

/// A path git C-quotes in its patch headers (a tab before a whole-word entry) is read as its name,
/// so the entry is redacted from the path in the push scan and in the landing scan alike.
#[test]
fn a_whole_word_entry_after_a_tab_in_a_path_is_not_printed() {
    let fx = Fx::new();
    std::fs::write(
        fx.home.join(".jkb/scrub-denylist"),
        format!("# made up\n{VALUE}\n~{WORD}\n"),
    )
    .unwrap();
    let base = ok(&fx.repo, &["rev-parse", "HEAD"]);
    let head = fx.commit(&format!("x\t{WORD}"), &format!("by {VALUE}\n"), "add");
    let quiet = |text: &str| {
        fx.assert_quiet(text);
        assert!(
            !text.to_lowercase().contains(WORD),
            "the whole-word entry: {text}"
        );
    };
    let o = fx.push(&["origin", "main"]);
    assert_eq!(o.code, 1, "{}", said(&o));
    quiet(&said(&o));
    assert!(said(&o).contains("[redacted path "), "{}", said(&o));

    ok(&fx.repo, &["branch", "-q", "staging", &base]);
    let v = landing_scan(&fx.repo, &head, "staging", &fx.host(), LAND_SCAN_BOUND).unwrap();
    let ScanVerdict::Findings { lines, .. } = v else {
        panic!("{v:?}");
    };
    quiet(&lines.join("\n"));
    quiet(&jkb_api::scrub::findings_refusal(lines.len(), &lines));
}

/// git's ref lines are read whole or not at all: one byte past the bound refuses, since scanning
/// only the first lines would pass refs nobody read.
#[test]
fn ref_lines_past_the_bound_are_refused_not_cut() {
    let bound = usize::try_from(super::MAX_REFS_BYTES).unwrap();
    let at_bound = vec![b'\n'; bound];
    assert_eq!(super::read_refs(&at_bound[..]).unwrap().len(), bound);
    let past = vec![b'\n'; bound + 1];
    let e = super::read_refs(&past[..]).unwrap_err();
    assert!(format!("{e:#}").contains("not every pushed ref"), "{e:#}");
}
