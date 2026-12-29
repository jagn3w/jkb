//! Shared fixture helpers for jkb-cli's integration tests.
//!
//! Each `tests/*.rs` file is its own crate, so the only way `sessions.rs` and `cli.rs` can hold
//! ONE definition of the git isolation below is a module both include. They held two — or
//! rather one and a gap: `cli.rs` had none at all, and the crate-wide spawn guard could not see
//! that, because it keyed on the literal `Command::new(` while these fixtures build their
//! process with `Command::cargo_bin("jkb")`.
//!
//! THREE COMPILATIONS NOW, not two. `src/gitrepo.rs` pulls this file in with
//! `#[cfg(test)] #[path = "../tests/common/mod.rs"]`, so the library's own fixtures
//! (`gitrepo::tests::fixture_git`, `archive::tests::fixture_git`) use these functions too. That
//! replaced a second copy of the list in `gitrepo.rs` — `FIXTURE_CONFIG` and
//! `isolate_fixture_config` — plus a test that parsed both out of their source files and compared
//! them. One source text is not a thing to keep in agreement.
//!
//! (An earlier version of this paragraph asked that the module stay `std`-only "because it is
//! compiled by a crate that has no dev-dependencies in scope". That is not true: `jkb-cli`'s
//! `[dev-dependencies]` are available to the bin target compiled with `cfg(test)`, which is this
//! compilation — `src/gitrepo.rs`'s own tests call `tempfile::tempdir()`. The claim is deleted
//! rather than softened, because a false constraint is what produced the second list in the first
//! place: a maintainer wanting `tempfile` here would have believed the boundary forbade it and
//! written another copy somewhere else.)

use std::process::Command;

/// Neutralize every route by which the developer's shell reaches a `git` this fixture runs —
/// directly, or inside the `jkb` binary it spawns. Such a `git` must resolve its repository
/// from its arguments and nothing else.
///
/// ONE function, because two spawn sites each remembering the list is how one of them came to
/// remember only half of it. It is deliberately WIDER than `gitrepo::scrub_repo_selection`,
/// which strips repository selection and leaves configuration injection alone on purpose (this
/// project's dev container carries its `safe.directory` grants there). Production must not
/// discard a grant it needs; a fixture must not inherit configuration it did not choose. Two
/// rules, not drift.
pub fn isolate_git_env(cmd: &mut Command) {
    // Selection: these outrank `-C`. Measured — with `GIT_DIR`/`GIT_WORK_TREE` exported, the
    // bare-dotfiles shell recipe, `git -C <tmpdir> init` re-inits the OTHER repository and
    // creates nothing here, and the `add`/`commit` that follow land a commit in it. That is
    // `./scripts/check.sh` — the gate `jkb task land` and the merge queue trust — writing to a
    // repository the developer merely happens to have configured.
    // Configuration: the env-injected form OUTRANKS the files neutralized below, so pointing
    // those at /dev/null is not isolation on its own. `GIT_CONFIG_COUNT` gates every
    // `GIT_CONFIG_KEY_<n>`/`VALUE_<n>` pair, so dropping it disables them all without naming an
    // unbounded set. An exported `commit.gpgsign` or `core.hooksPath` would otherwise redden the
    // gate over a fact about somebody's shell.
    //
    // ITERATED, not restated. This function used to spell the same eleven variables that
    // `MUST_DROP`/`MUST_SET` spell, with a doc comment on those constants saying they existed so
    // a test could check this function "without reading the function it is checking" — which is
    // what made them a MIRROR rather than a source. Measured by the round-24 reviewer: adding
    // `.env_remove("GIT_OBJECT_DIRECTORY")` here and leaving `MUST_DROP` alone left all four
    // isolation guards green, including the cross-crate one written to close exactly that edit,
    // because `assert_isolated` is a superset check and the cross-crate test compares the two
    // CONSTANTS. Two comments agreeing is not evidence about two environments.
    //
    // The library side had this right already — its own applier iterated its own list — which is
    // precisely what hid the asymmetry. SUPERSEDED in the half that named the fix: that list and
    // applier are gone, and this file is compiled into the library's test build instead, so there
    // is no second copy for either side to be right or wrong about.
    for key in MUST_DROP {
        cmd.env_remove(key);
    }
    for (key, value) in MUST_SET {
        cmd.env(key, value);
    }
}

/// The variables [`isolate_git_env`] must drop — and the list it iterates to drop them, so the
/// function cannot come to mean something the constant does not say. Asserting a fixture against
/// this list is then evidence about the environment that fixture builds, not about a second copy
/// of the list.
pub const MUST_DROP: &[&str] = &[
    // Repository SELECTION — these outrank `-C`.
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    // Repository COMPONENTS. The list named only the three selectors, and the class it was
    // supposed to cover is "every variable git reads to locate any PART of a repository" — an
    // enumeration nothing bounded. Measured on an unmodified tree: with
    // `GIT_INDEX_FILE=<victim>/.git/index` exported, `./scripts/test.sh -p jkb-cli --bin jkb
    // gitrepo::tests` leaves the victim's index listing base.txt/mergecommit.txt/rebase.txt/
    // squash.txt instead of its own file, and `git status` there fails outright with
    // `fatal: unable to read <sha>`. The `GIT_OBJECT_DIRECTORY` variant leaks loose objects into
    // the victim's store. Both `assert_isolated` guards stayed green throughout, because they
    // compare against `EXPECT_DROPPED`, which spelled the same five names.
    //
    // AND THE CLASS IS BOUNDED BY MEASUREMENT, not left as an open claim — an incomplete class
    // stated as complete is the defect this branch keeps finding. Four more discovery-adjacent
    // variables were exported one at a time over `gitrepo::tests` and NONE reaches the harm here:
    // `GIT_CEILING_DIRECTORIES`, `GIT_DISCOVERY_ACROSS_FILESYSTEM`, `GIT_NAMESPACE`,
    // `GIT_INDEX_VERSION` — 17 passed, 0 failed, victim untouched, in every case. They bound
    // discovery or choose a format rather than naming a repository part, and these fixtures pass
    // an absolute `-C <dir>` so discovery from the cwd is not the path they take. If one of them
    // ever does reach it, this list is where it goes.
    //
    // PRODUCTION SCRUBS THESE TOO, as of round 28 — this list is no longer the only place they
    // appear. The paragraph that stood here said production "must not discard a component a
    // caller legitimately handed it (git exports `GIT_INDEX_FILE` to hook processes)", which was
    // measured false: `post-merge`, the only hook jkb installs, is handed no component selector,
    // and `pre-commit` gets a RELATIVE `.git/index`. Meanwhile `jkb task work` was rewriting a
    // foreign index through `worktree add`. See `gitrepo::REPO_SELECTION_VARS`.
    //
    // What remains asymmetric is CONFIG: production keeps `GIT_CONFIG_COUNT`/`GIT_CONFIG_PARAMETERS`
    // because this container carries its `safe.directory` grants there, while a fixture must not
    // inherit configuration it did not choose. Two rules, and now only one axis of difference.
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    // A different route to the same kind of harm: `GIT_TEMPLATE_DIR` is copied into every
    // `git init`, so the developer's own hooks land inside each fixture repository and run on its
    // first commit — a `pre-commit` that exits 1 fails the `run` closure's `status.success()`
    // assertion, reddening the gate over a fact about somebody's shell, which is the exact harm
    // this list's own doc says it exists to stop. Pointing the config files at `/dev/null` cannot
    // cover it: that neutralizes `init.templateDir`, not the environment spelling.
    "GIT_TEMPLATE_DIR",
    // Configuration injection.
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

/// ...and the settings it must APPLY. Dropping the injected forms is only half the isolation:
/// the files stay in play until they are pointed somewhere empty, and until this list existed
/// nothing observed that half at all — measured, deleting the two `GIT_CONFIG_*` lines from
/// `isolate_git_env` left all 137 tests in the two integration crates green, the three written
/// to pin this very function included, because they checked only the removals.
///
/// SUPERSEDED, and kept because the reasoning was confident and wrong twice running. This
/// paragraph used to argue that `src/gitrepo.rs` should hold a SECOND copy of the list, on the
/// ground that an integration test is a separate crate compiled with `cfg(test)` off and cannot
/// see a `#[cfg(test)]` const — and that a test comparing the two at their source kept them
/// honest. Round 24 showed the two copies could agree while a function drifted from both; round
/// 26's fix removed the copy altogether by compiling THIS file into the library's test build
/// (`#[path]`), which the crate boundary never actually prevented. The parity test went with it:
/// it compared two pieces of text, and its failure message read as an instruction to sync them,
/// which is the edit round 25 measured as reopening the scrub hole.
///
/// What keeps this honest now is [`EXPECT_DROPPED`]/[`EXPECT_SET`] — written down, not computed —
/// and equality rather than a superset.
pub const MUST_SET: &[(&str, &str)] = &[
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@t"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@t"),
];

/// The oracle for [`isolate_git_env`], written down rather than computed.
///
/// LITERALS, and never `MUST_DROP`/`MUST_SET`, which the function iterates. An assertion that read
/// the same lists would shrink with them — measured in round 25 on the sibling rule in
/// `gitrepo.rs`: deleting one name from the production list left 260 tests passing while every
/// spawn inherited the variable. Production iterates a list; a test's expected value is written
/// down; the two are never the same source.
const EXPECT_DROPPED: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_TEMPLATE_DIR",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

const EXPECT_SET: &[(&str, &str)] = &[
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@t"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@t"),
];

/// Assert `cmd` carries the whole isolation — both halves of it.
#[allow(dead_code)] // compiled into three crates (see the module doc); not every one uses this
pub fn assert_isolated(what: &str, cmd: &Command) {
    assert_isolated_dropping(what, cmd, &[]);
}

/// Remote mode is switched on by the environment alone, so a test run from a shell that has it set —
/// the dev container sets it — would send every fixture `jkb` to a live daemon instead of the test's
/// own database, or refuse the command outright — and a fixture's `notify hook` must not post to a real
/// daemon. A `jkb` fixture drops these; a bare `git` one has no reason to.
#[allow(dead_code)] // compiled into three crates (see the module doc); not every one uses this
pub const REMOTE_MUST_DROP: &[&str] = &[
    "JKB_REMOTE",
    "JKB_REMOTE_TOKEN_FILE",
    // A role token or harness ticket sends the command to a daemon as that principal (D52.3).
    "JKB_AGENT_TOKEN",
    "JKB_ATTEST",
];

/// Drop [`REMOTE_MUST_DROP`] from a command that runs the `jkb` binary.
#[allow(dead_code)] // compiled into three crates (see the module doc); not every one uses this
pub fn isolate_remote_env(cmd: &mut Command) {
    for key in REMOTE_MUST_DROP {
        cmd.env_remove(key);
    }
}

/// The dev container a `jkb` under test may NEVER reach.
///
/// `task reap --watch` sweeps the dev container's transcripts on every tick, and this crate spawns
/// that loop as a real child with the developer's own environment — so without this, `cargo test`
/// `docker exec`'d into the running `jkb-dev` and archived real transcripts out of
/// `~/.claude-state`. A name nothing can create makes the probe list no such container, which the
/// sweep classifies as "nothing here to sweep".
///
/// **Here rather than in each fixture.** It was added to one of this crate's two `jkb` builders and
/// the shared oracle did not check it, so half the surface was unguarded while the guard test read
/// green — the rule-every-call-site-must-remember shape. Both builders call this; so does
/// [`assert_jkb_isolated`], which asserts it.
#[allow(dead_code)] // compiled into three crates (see the module doc); not every one uses this
pub const NO_REAL_CONTAINER: (&str, &str) = ("JKB_CONTAINER_NAME", "jkb-test-no-such-container");

/// Point a `jkb` under test at a container that cannot exist. Call from every fixture that builds
/// one; [`assert_jkb_isolated`] is what makes forgetting visible.
#[allow(dead_code)] // compiled into three crates (see the module doc); not every one uses this
pub fn isolate_container_env(cmd: &mut Command) {
    cmd.env(NO_REAL_CONTAINER.0, NO_REAL_CONTAINER.1);
    // A check run's result that could not be posted is dropped for `jkb serve` under
    // `~/.jkb/logs/check-results`, or kept under `~/.cache/jkb/check-results`, and a `jkb serve`
    // creates its port's drop directory at start: one directory of this test process's own for
    // both, so no test writes the developer's, and a test's client and daemon agree on it.
    let dir = std::env::temp_dir().join(format!("jkb-test-check-results-{}", std::process::id()));
    cmd.env("JKB_CHECK_RESULTS_DIR", dir.join("drops"))
        .env("JKB_CHECK_SAVED_DIR", dir.join("saved"));
}

/// [`assert_isolated`] for a fixture that runs `jkb`: the git isolation, remote mode's variables
/// (spelled out here as the oracle rather than read from [`REMOTE_MUST_DROP`]), and that it cannot
/// reach a real dev container.
#[allow(dead_code)] // compiled into three crates (see the module doc); not every one uses this
pub fn assert_jkb_isolated(what: &str, cmd: &Command) {
    assert_isolated_dropping(
        what,
        cmd,
        &[
            "JKB_REMOTE",
            "JKB_REMOTE_TOKEN_FILE",
            "JKB_AGENT_TOKEN",
            "JKB_ATTEST",
        ],
    );
    // ...AND THAT IT CANNOT REACH A REAL CONTAINER. Asserted in the oracle both fixtures already
    // run, so a third fixture cannot arrive without it.
    let got = cmd
        .get_envs()
        .find(|(k, _)| k.to_string_lossy() == NO_REAL_CONTAINER.0)
        .and_then(|(_, v)| v)
        .map(|v| v.to_string_lossy().into_owned());
    assert_eq!(
        got.as_deref(),
        Some(NO_REAL_CONTAINER.1),
        "{what} must point the transcript sweep at a container nothing can create, \
         or `cargo test` archives the developer's own transcripts"
    );
}

fn assert_isolated_dropping(what: &str, cmd: &Command, also: &[&str]) {
    let envs: Vec<(String, Option<String>)> = cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    // EQUALITY on the removed set. A superset check cannot see a list that GREW, and a fixture
    // that quietly removes more than it says is how a variable a test depends on disappears.
    let mut removed: Vec<String> = envs
        .iter()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| k.clone())
        .collect();
    let mut want: Vec<String> = EXPECT_DROPPED
        .iter()
        .chain(also)
        .map(|s| (*s).to_owned())
        .collect();
    removed.sort();
    want.sort();
    assert_eq!(
        removed, want,
        "{what}: the removed set must be exactly the variables a fixture must not inherit. Do \
         not reconcile this by editing MUST_DROP — that is the edit measured to reopen the hole."
    );
    // ...and a SUPERSET on the set ones, deliberately: `Fixture::jkb` legitimately adds its own
    // variables (HOSTNAME and friends), so equality here would fail on something harmless.
    for (key, want) in EXPECT_SET {
        assert!(
            envs.iter()
                .any(|(k, v)| k == key && v.as_deref() == Some(*want)),
            "{what}: {key} is not set to {want}; the developer's global git configuration \
             reaches this fixture. envs: {envs:?}"
        );
    }
}

/// A `jkb serve` child, killed when dropped — so a failed assertion does not leave a daemon running
/// past the test.
///
/// Here rather than in `cli.rs` because `sessions.rs` needs one too: a caller the RBAC refuses can
/// only be served through `jkb serve` (a direct `--db` invocation is the operator), and the landing
/// fixtures live in `sessions.rs`. Each file keeps its own `start`, built from its own isolated `jkb`
/// command; the process lifecycle is the part worth having once.
#[allow(dead_code)] // compiled into three crates (see the module doc); not every one uses this
pub struct Daemon(pub std::process::Child);

#[allow(dead_code)] // compiled into three crates (see the module doc); not every one uses this
impl Daemon {
    /// Start `jkb serve` from `cmd` (already carrying its arguments); the daemon and its address.
    pub fn spawn(mut cmd: Command) -> (Self, String) {
        use std::io::BufRead as _;
        let mut child = cmd
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let daemon = Self(child);
        let banner = std::io::BufReader::new(stdout)
            .lines()
            .next()
            .unwrap()
            .unwrap();
        let url = banner
            .split_whitespace()
            .find(|w| w.starts_with("http://"))
            .unwrap_or_else(|| panic!("no address in {banner}"))
            .to_owned();
        (daemon, url)
    }

    /// Kill it and reap it.
    pub fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
    }
}
