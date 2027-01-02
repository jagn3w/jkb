//! A jail's argv and environment, the gate's sudo line, and where the runner looks for programs.

use std::path::PathBuf;

#[test]
fn a_jail_s_argv_hides_first_binds_by_descriptor_and_never_disables_user_namespaces() {
    use std::os::fd::AsRawFd as _;
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    std::fs::create_dir_all(root.join("repos/t/.git")).unwrap();
    let dir = root.join("repos/t").display().to_string();
    let repo = crate::trust::RepoFd::open(&crate::trust::Repos::at(root.join("repos")), "t", &dir)
        .unwrap();
    assert!(repo.is_main_root());
    let spec = super::plan(super::Plan::Repo {
        repo: &repo,
        worktree: None,
        dir: repo.path().to_owned(),
        args: vec!["status".to_owned()],
        runs: super::RepoRuns::Git,
    })
    .unwrap();
    let (argv, keep) = spec.argv().unwrap();
    let joined = argv.join(" ");
    assert!(!argv.iter().any(|a| a == "--disable-userns"), "{joined}");
    assert!(
        !argv.iter().any(|a| a == "--share-net"),
        "the REPO jail has no network: {joined}"
    );
    let fd = keep[0].as_raw_fd();
    assert!(
        joined.contains(&format!("--bind-fd {fd} {}", repo.path().display())),
        "{joined}"
    );
    // The home directory is covered before the repository is bound back over it.
    let home = argv.iter().position(|a| a == "/home").unwrap();
    let bind = argv.iter().position(|a| a == "--bind-fd").unwrap();
    assert!(home < bind, "{joined}");
    // The program runs under `env -i` with the built environment only.
    let env_at = argv.iter().position(|a| a == "/usr/bin/env").unwrap();
    assert_eq!(argv[env_at + 1], "-i");
    assert!(argv.iter().any(|a| a == "GIT_CONFIG_GLOBAL=/dev/null"));
    assert!(argv.iter().any(|a| a == "HOME=/nonexistent"));
    // A repository path that resolves through a symlink is refused.
    std::os::unix::fs::symlink(root.join("repos/t"), root.join("repos/u")).unwrap();
    let e = crate::trust::RepoFd::open(
        &crate::trust::Repos::at(root.join("repos")),
        "u",
        &root.join("repos/u").display().to_string(),
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("symlink"), "{e:#}");
    // ...and a directory outside the repository the key names.
    let e = crate::trust::RepoFd::open(
        &crate::trust::Repos::at(root.join("repos")),
        "t",
        "/elsewhere/t",
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("not in"), "{e:#}");
}

/// The rehearsal's import writes its repository and pack under `/tmp` ([`crate::git::IMPORT_SH`]),
/// which is private only because the REPO jail mounts an empty tmpfs there before it binds anything.
/// Read from the bwrap argv itself, which needs no bwrap to build: the container's own `/tmp` is
/// agent-writable, so an argv that lost the tmpfs, or bound something under it, would put the
/// import where an agent could plant into it.
#[test]
fn the_private_import_runs_on_the_jail_s_own_tmp_with_the_rehearsal_s_repository_alone() {
    use std::os::fd::AsRawFd as _;
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap();
    let dir = root.join("repos").join(crate::trust::REHEARSAL_KEY);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    let repo =
        crate::trust::RepoFd::rehearsal(&crate::trust::Repos::at(root.join("repos"))).unwrap();
    let hardening: Vec<String> = crate::git::HARDENING
        .iter()
        .map(|a| (*a).to_owned())
        .collect();
    let spec = super::plan(super::Plan::Repo {
        repo: &repo,
        worktree: None,
        dir: repo.path().to_owned(),
        args: hardening.clone(),
        runs: super::RepoRuns::PrivateImport,
    })
    .unwrap();
    let (argv, keep) = spec.argv().unwrap();
    let joined = argv.join(" ");
    let end = argv.iter().position(|a| a == "--").unwrap();
    let mounts = &argv[..end];
    // `/tmp` is an empty tmpfs, mounted before the repository is bound and before the program.
    let tmpfs = mounts
        .windows(2)
        .position(|w| w[0] == "--tmpfs" && w[1] == "/tmp")
        .unwrap_or_else(|| panic!("no --tmpfs /tmp: {joined}"));
    let bind_fds: Vec<usize> = mounts
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--bind-fd")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        bind_fds.len(),
        1,
        "one --bind-fd, the rehearsal's: {joined}"
    );
    let bind = bind_fds[0];
    assert!(tmpfs < bind && bind < end, "{joined}");
    assert_eq!(keep.len(), 1, "{joined}");
    assert_eq!(
        mounts[bind + 1..bind + 3],
        [
            keep[0].as_raw_fd().to_string(),
            repo.path().display().to_string()
        ],
        "{joined}"
    );
    // No network, and nothing else mounted under `/tmp`: no bind, directory or tmpfs there but the
    // rehearsal's repository (which in the image is under the repositories root, not `/tmp`; a test's
    // lies wherever its temporary directory does).
    assert!(!argv.iter().any(|a| a == "--share-net"), "{joined}");
    let mut i = 0;
    while i < end {
        let (dest, width) = match mounts[i].as_str() {
            "--tmpfs" | "--dir" | "--dev" | "--proc" => (mounts[i + 1].as_str(), 2),
            "--bind" | "--ro-bind" | "--bind-fd" | "--ro-bind-fd" => (mounts[i + 2].as_str(), 3),
            "--cap-drop" | "--chdir" => ("", 2),
            _ => ("", 1),
        };
        if i != tmpfs && i != bind && !dest.is_empty() {
            assert!(
                !std::path::Path::new(dest).starts_with("/tmp"),
                "{} {dest} is under /tmp: {joined}",
                mounts[i]
            );
        }
        i += width;
    }
    // After `env -i` and the environment, the program is exactly the import script over the
    // rehearsal's repository, then the hardening flags.
    assert_eq!(argv[end + 1..end + 3], ["/usr/bin/env", "-i"], "{joined}");
    let env: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let program_at = end + 3 + env.len();
    assert_eq!(argv[end + 3..program_at], env[..], "{joined}");
    let mut want = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        crate::git::IMPORT_SH.to_owned(),
        "jkb-rehearsal-import".to_owned(),
        dir.display().to_string(),
    ];
    want.extend(hardening);
    assert_eq!(argv[program_at..], want[..], "{joined}");
}

#[test]
fn the_gate_is_started_as_its_own_user_with_exactly_the_sudoers_arguments() {
    let c = super::gate_command();
    assert_eq!(
        c.argv(),
        [
            "/usr/bin/sudo",
            "-n",
            "-u",
            "jkb-land",
            "/usr/local/lib/jkb-hook/jkb",
            "exec",
            "land-gate"
        ]
    );
    // Its environment is cleared: nothing of the runner's reaches sudo but root's PATH.
    let envs: Vec<_> = c.envs().into_iter().map(|(k, _)| k).collect();
    assert_eq!(envs, ["PATH"]);
}

#[test]
fn the_runner_s_path_is_root_s_directories_only() {
    use std::os::unix::fs::MetadataExt as _;
    let path = super::system_path();
    assert!(!path.is_empty());
    let me = rustix::process::geteuid().as_raw();
    for d in path.split(':') {
        assert!(super::SYSTEM_PATH.contains(&d), "{d}");
        let m = std::fs::metadata(d).unwrap();
        assert_ne!(m.uid(), me, "{d} is this user's");
        assert_eq!(m.mode() & 0o022, 0, "{d}");
    }
}

#[test]
fn bwrap_is_looked_for_at_fixed_paths_only() {
    assert_eq!(super::find_bwrap(&["/nonexistent/bwrap"]), None);
    assert_eq!(
        super::find_bwrap(&["/etc/hostname-nope", "/bin/sh"]),
        Some(PathBuf::from("/bin/sh"))
    );
    assert!(super::BWRAP.iter().all(|b| b.starts_with("/usr/")));
}

#[test]
fn the_firewall_is_raised_with_exactly_the_sudoers_no_argument_form() {
    let c = super::firewall_command();
    assert_eq!(
        c.argv(),
        ["/usr/bin/sudo", "-n", "/usr/local/bin/init-firewall.sh"],
        "no fourth element: the sudoers rule matches only the no-argument form"
    );
    let envs: Vec<_> = c.envs().into_iter().map(|(k, _)| k).collect();
    assert_eq!(envs, ["PATH"]);
}

#[test]
fn the_firewall_path_and_its_no_argument_form_match_the_image_s_sudoers_rule() {
    // check-config.sh's argument guard scans only shell callers, so this is the guard for the Rust
    // caller: the path and the `""` (no arguments) form cannot drift from the Dockerfile's rule.
    // The run-time CARGO_MANIFEST_DIR `cargo test` sets, never one baked in at build time: the
    // build directory is shared across checkouts.
    let dockerfile = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo test sets CARGO_MANIFEST_DIR"),
    )
    .join("../../.container/Dockerfile");
    let text = std::fs::read_to_string(&dockerfile).unwrap();
    let rule = format!("NOPASSWD: {} \"\"", super::INIT_FIREWALL);
    assert!(
        text.lines()
            .any(|l| l.contains("/etc/sudoers.d/init-firewall") && l.contains(&rule)),
        "{} holds no sudoers line `{rule}`",
        dockerfile.display()
    );
}

// ---- the ui probe ------------------------------------------------------------------------------

/// A stub directory holding `programs` (name, shell body), each executable.
fn stubs(root: &std::path::Path, programs: &[(&str, &str)]) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = root.join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, body) in programs {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir
}

/// [`super::UI_CHECK_SH`] run by `shell` outside any jail, over the stubs in `bin` (then root's
/// directories), with its scratch in a directory of its own: the line it answers.
fn ui_check(shell: &str, bin: &std::path::Path, electron: &std::path::Path) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(shell)
        .args(["-c", super::UI_CHECK_SH])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("JKB_ELECTRON_BINARY", electron)
        .env("UI_MAIN", super::UI_CHECK_MAIN)
        .env("TMPDIR", tmp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{shell}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// The ui probe runs its script with the gate's own shell, in the gate's own jail shape: with a display
/// that comes up and a window that opens, it answers `ok`. The control: the same script under dash —
/// the image's `/bin/sh`, which the probe used to run it with — answers `no-display` though the
/// display came up, because dash's `read` has no `-t`.
#[test]
fn the_ui_probe_runs_the_gate_s_shell_and_answers_ok_for_a_display_that_comes_up() {
    let t = tempfile::tempdir().unwrap();
    let bin = stubs(
        t.path(),
        &[
            ("Xvfb", "echo 7 >&9\nexec sleep 30"),
            ("electron", "echo JKB-UI-OK"),
        ],
    );
    let electron = bin.join("electron");
    assert_eq!(ui_check(super::GATE_SHELL, &bin, &electron), "ok\n");
    let spec = super::probe(&super::Probe::Ui);
    assert_eq!(spec.program[0], super::GATE_SHELL);
    assert_eq!(spec.program[2], super::UI_CHECK_SH);
    assert_eq!(
        format!("{:?}", spec.binds),
        format!("{:?}", super::gate_shaped()),
        "the probe jail is the gate jail's shape"
    );
    let dash = std::fs::read_link("/bin/sh").is_ok_and(|l| l.to_string_lossy().contains("dash"));
    if dash {
        assert!(
            ui_check("/bin/sh", &bin, &electron).starts_with("no-display"),
            "the control did not bite: dash read the display number"
        );
    }
}

/// When no display comes up the probe says why, on one line: the step, and the tail of Xvfb's stderr
/// flattened to printable text.
#[test]
fn a_display_that_does_not_come_up_is_reported_with_the_tail_of_xvfb_s_stderr() {
    let t = tempfile::tempdir().unwrap();
    let bin = stubs(
        t.path(),
        &[
            (
                "Xvfb",
                "printf 'transport open failed\\n(EE) Fatal server error:\\n(EE) Failed to find a socket to listen on\\n' >&2\nexit 1",
            ),
            ("electron", "echo JKB-UI-OK"),
        ],
    );
    let got = ui_check(super::GATE_SHELL, &bin, &bin.join("electron"));
    assert_eq!(got.lines().count(), 1, "{got:?}");
    assert!(
        got.starts_with("no-display: Xvfb reported no display within 10 s; its stderr ends: ")
            && got.contains("(EE) Fatal server error: (EE) Failed to find a socket to listen on"),
        "{got:?}"
    );
    // No Xvfb at all is named as such.
    let t2 = tempfile::tempdir().unwrap();
    let only = stubs(t2.path(), &[("electron", "echo JKB-UI-OK")]);
    for tool in ["tr", "cut"] {
        let real = ["/usr/bin", "/bin"]
            .iter()
            .map(|d| std::path::Path::new(d).join(tool))
            .find(|p| p.is_file())
            .unwrap();
        std::os::unix::fs::symlink(real, only.join(tool)).unwrap();
    }
    let none = std::process::Command::new(super::GATE_SHELL)
        .args(["-c", super::UI_CHECK_SH])
        .env_clear()
        .env("PATH", only.display().to_string())
        .env("JKB_ELECTRON_BINARY", only.join("electron"))
        .env("TMPDIR", t2.path())
        .output()
        .unwrap();
    let none = String::from_utf8(none.stdout).unwrap();
    assert!(none.starts_with("no-display: no Xvfb on PATH"), "{none:?}");
}

/// A filesystem where every path is a root-owned `0755` directory: every path is trusted, so a test
/// can build a gate run without an image.
struct AllRoots;

impl crate::trust::testing::Sealed for AllRoots {}

impl crate::trust::testing::Meta for AllRoots {
    fn lstat(&self, _: &std::path::Path) -> std::io::Result<crate::trust::Stat> {
        Ok(crate::trust::Stat {
            uid: 0,
            mode: 0o755,
            kind: crate::trust::Kind::Dir,
        })
    }

    fn acl(&self, _: &std::path::Path) -> std::io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// A recorded gate runs only git plumbing and a file count, so its jail has no network; jkb's fast
/// and full gates keep the container's.
#[test]
fn a_recorded_gate_jail_has_no_network_and_the_others_keep_theirs() {
    let policy = crate::trust::Policy::custom(
        1000,
        vec![PathBuf::from("/")],
        std::sync::Arc::new(AllRoots),
    );
    let t = |p: &str| crate::trust::Trusted::check(std::path::Path::new(p), &policy).unwrap();
    let at = |s: &str| t(&format!("/var/lib/jkb-land/jkb/{s}"));
    let area = super::RepoArea {
        dir: t("/var/lib/jkb-land/jkb"),
        objects: at("objects.git"),
        work: at("work"),
        target: at("target"),
        cargo: at("cargo"),
        pnpm_store: at("pnpm-store"),
        gems: at("gems"),
        bundle: at("bundle"),
        fetch: at("fetch/exec-1"),
        cache: at("cache"),
        pnpm_cache: at("cache/pnpm"),
    };
    let run = |gate: jkb_types::Gate| super::GateRun {
        script: at("run/exec-1.sh"),
        branch: crate::git::Branch::new("b").unwrap(),
        onto: crate::git::Branch::new("staging").unwrap(),
        head: crate::git::Oid::new(&"ab".repeat(20)).unwrap(),
        gate,
        toolchain: t("/opt/jkb-land"),
        profile: super::GateProfile::Jkb,
    };
    for (gate, net) in [
        (jkb_types::Gate::Recorded, super::Net::Isolated),
        (jkb_types::Gate::Fast, super::Net::Shared),
        (jkb_types::Gate::Full, super::Net::Shared),
    ] {
        let r = run(gate);
        let spec = super::gate(&area, &r).unwrap();
        assert_eq!(spec.net, net, "{gate:?}");
        assert_eq!(spec.program[3], gate.as_str());
    }
}
