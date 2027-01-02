//! The runner's and the gate's pieces: the queue's exit contract, the lines they parse, the toolchain
//! pin and the header the gate checks as untrusted input. Whole landings over a real daemon are
//! `jkb-cli`'s (`exec_cli::land_runner`), which owns the daemon client this crate may not depend on.

#![allow(clippy::disallowed_methods, clippy::disallowed_types)] // A test's fixtures, not the runner.

use std::path::PathBuf;

use jkb_land::gate;
use jkb_land::{exit_of, gate_time, holder_of, RUNNER_REFUSED};
use jkb_types::exec::land::{self, Verdict};

#[test]
fn the_exit_status_follows_the_queue_s_contract() {
    assert_eq!(exit_of(Verdict::Landed, Some(0)), 0);
    assert_eq!(exit_of(Verdict::Eject, Some(2)), 2);
    assert_eq!(exit_of(Verdict::Eject, None), 2);
    assert_eq!(exit_of(Verdict::Stall, Some(6)), 6);
    // A queue that exited 0 and a move-in that then stalled or failed is never a 0.
    assert_eq!(exit_of(Verdict::Stall, Some(0)), 4);
    assert_eq!(exit_of(Verdict::Error, Some(0)), 3);
    assert_eq!(exit_of(Verdict::Requeue, Some(0)), 7);
    assert_eq!(exit_of(Verdict::Refused, None), RUNNER_REFUSED);
    for (code, v) in [
        (0, Verdict::Landed),
        (1, Verdict::Eject),
        (2, Verdict::Eject),
        (3, Verdict::Error),
        (4, Verdict::Stall),
        (5, Verdict::Stall),
        (6, Verdict::Stall),
        (7, Verdict::Requeue),
        (10, Verdict::Refused),
        (143, Verdict::Stall),
    ] {
        assert_eq!(gate::verdict_of(code), v, "{code}");
    }
}

#[test]
fn a_queue_that_could_not_reach_crates_io_is_a_refusal_in_the_gate_s_words() {
    assert_eq!(gate::QUEUE_NO_NETWORK, 10);
    assert_eq!(gate::verdict_of(gate::QUEUE_NO_NETWORK), Verdict::Refused);
    assert_eq!(
        exit_of(Verdict::Refused, Some(gate::QUEUE_NO_NETWORK)),
        RUNNER_REFUSED
    );
    assert_eq!(RUNNER_REFUSED, 125);
    // The detail is the gate's, whatever the queue printed: it never takes the queue's text.
    let d = gate::exited_detail(gate::QUEUE_NO_NETWORK);
    assert_eq!(d, gate::NO_NETWORK_DETAIL);
    assert!(d.contains("could not fetch crates"), "{d}");
    assert!(d.contains("not blamed"), "{d}");
    assert!(!d.contains("stall"), "{d}");
    assert_eq!(gate::exited_detail(2), "the queue ended eject (exit 2)");
}

#[test]
fn the_graft_line_and_the_holder_are_read_exactly() {
    let (a, b) = ("1".repeat(40), "2".repeat(40));
    assert_eq!(
        gate::graft_line(&format!("merge-queue: graft {a} {b}\n")),
        Some((a.clone(), b.clone()))
    );
    assert_eq!(
        gate::graft_line(&format!("merge-queue: graft {a} {b} x")),
        None
    );
    assert_eq!(gate::graft_line(&format!("merge-queue: graft {a}")), None);
    assert_eq!(gate::graft_line("merge-queue: graft nope nope"), None);
    let list = "worktree /r\nHEAD 1\nbranch refs/heads/main\n\nworktree /r/.w/s\nHEAD 2\n\
                branch refs/heads/staging\n\nworktree /x\nHEAD 3\ndetached\n";
    assert_eq!(holder_of(list, "staging"), Some(PathBuf::from("/r/.w/s")));
    assert_eq!(holder_of(list, "main"), Some(PathBuf::from("/r")));
    assert_eq!(holder_of(list, "stag"), None);
}

#[test]
fn the_toolchain_pin_is_read_and_only_an_exact_release_is_one() {
    let text = "# pin\n[toolchain]\nchannel = \"1.96.1\" # the one\ncomponents = [\"clippy\"]\n";
    assert_eq!(gate::rust_channel(text).as_deref(), Some("1.96.1"));
    assert_eq!(gate::rust_channel("[other]\nchannel = \"1.0.0\"\n"), None);
    assert!(gate::exact_version("1.96.1"));
    for bad in [
        "nightly",
        "1.96",
        "../x",
        "1.96.1; rm -rf /",
        "1.96.1-beta",
        "",
        "1..1",
    ] {
        assert!(!gate::exact_version(bad), "{bad}");
    }
}

/// A well-formed header for a fast landing of `swarm-task/x` onto `staging`.
fn good_header() -> gate::Header {
    gate::Header {
        id: "exec-12".to_owned(),
        repo: "jkb".to_owned(),
        branch: "swarm-task/x".to_owned(),
        onto: "staging".to_owned(),
        head: "ab".repeat(20),
        pre: "cd".repeat(20),
        script_blake3: land::script_blake3(),
        gate: jkb_types::Gate::Fast,
        timeout_ms: 60_000,
        profile: None,
        command: None,
        check_run: None,
    }
}

#[test]
fn the_gate_s_header_is_checked_as_untrusted_input() {
    let ok = good_header();
    assert!(ok.check().is_ok());
    let bad = |f: &dyn Fn(&mut gate::Header)| {
        let mut h = ok.clone();
        f(&mut h);
        assert!(h.check().is_err(), "{h:?}");
    };
    bad(&|h| h.id = "12".to_owned());
    bad(&|h| h.id = "exec-1; x".to_owned());
    bad(&|h| h.repo = "../etc".to_owned());
    bad(&|h| h.repo = "a/b".to_owned());
    bad(&|h| h.branch = "-x".to_owned());
    bad(&|h| h.onto = "refs/heads/main".to_owned());
    bad(&|h| h.onto = h.branch.clone());
    bad(&|h| h.head = "ab".to_owned());
    bad(&|h| h.pre = "AB".repeat(20));
    bad(&|h| h.script_blake3 = "0".repeat(64));
    // The land profile and the stored gate, as untrusted as the rest.
    let profile =
        |v: serde_json::Value| -> land::LandProfile { serde_json::from_value(v).unwrap() };
    let command = gate::Header {
        profile: Some(profile(serde_json::json!({
            "kind": "command",
            "fetch": [{ "with": "bundler", "dir": "backend" }],
            "pins": [{ "tool": "ruby", "file": "backend/.ruby-version" }],
            "needs": ["postgres"]
        }))),
        command: Some("bin/check".to_owned()),
        ..ok.clone()
    };
    assert!(command.check().is_ok());
    assert_eq!(command.kind(), land::ProfileKind::Command);
    assert_eq!(
        ok.kind(),
        land::ProfileKind::Jkb,
        "no profile is jkb's own queue"
    );
    let bad = |f: &dyn Fn(&mut gate::Header)| {
        let mut h = command.clone();
        f(&mut h);
        assert!(h.check().is_err(), "{h:?}");
    };
    bad(&|h| h.command = None);
    bad(&|h| h.command = Some("a\nb".to_owned()));
    bad(&|h| h.command = Some("x\0".to_owned()));
    bad(&|h| h.command = Some("x".repeat(1025)));
    bad(&|h| {
        h.profile = Some(profile(serde_json::json!({ "kind": "none" })));
    });
    bad(&|h| {
        h.profile = Some(profile(serde_json::json!({
            "kind": "command", "fetch": [{ "with": "pnpm", "dir": "../x" }]
        })));
    });
    bad(&|h| {
        h.profile = Some(profile(serde_json::json!({
            "kind": "command", "pins": [{ "tool": "ruby", "file": "/etc/ruby-version" }]
        })));
    });
    let many: Vec<serde_json::Value> = (0..9)
        .map(|i| serde_json::json!({ "with": "pnpm", "dir": format!("d{i}") }))
        .collect();
    bad(&|h| {
        h.profile = Some(profile(serde_json::json!({
            "kind": "command", "fetch": many,
            "pins": [{ "tool": "node", "file": "mise.toml" }, { "tool": "pnpm", "file": "package.json" }]
        })));
    });
    // A header with neither field is an older runner's: it still reads, as jkb's own.
    let old = r#"{"id":"exec-1","repo":"jkb","branch":"b","onto":"staging","head":"HEAD","pre":"PRE","script_blake3":"S","gate":"full","timeout_ms":1}"#;
    let h: gate::Header = serde_json::from_str(old).unwrap();
    assert_eq!((h.profile, h.command), (None, None));
}

/// A check run rides only a recorded gate, and names a full commit id as its base. A recorded
/// header naming none is well formed: the gate refuses it (125) once it runs.
#[test]
fn a_recorded_header_carries_its_check_run_and_no_other_tier_does() {
    let ok = good_header();
    let run = |base: &str| {
        Some(land::LandCheckRun {
            id: 3,
            base: base.to_owned(),
        })
    };
    let recorded = gate::Header {
        gate: jkb_types::Gate::Recorded,
        check_run: run(&"ef".repeat(20)),
        ..ok.clone()
    };
    assert!(recorded.check().is_ok());
    assert!(gate::Header {
        check_run: None,
        ..recorded.clone()
    }
    .check()
    .is_ok());
    for (gate, base) in [
        (jkb_types::Gate::Fast, "ef".repeat(20)),
        (jkb_types::Gate::Full, "ef".repeat(20)),
        (jkb_types::Gate::Recorded, "ef".to_owned()),
        (jkb_types::Gate::Recorded, "EF".repeat(20)),
    ] {
        let h = gate::Header {
            gate,
            check_run: run(&base),
            ..ok.clone()
        };
        assert!(h.check().is_err(), "{h:?}");
    }
}

/// The pin files of the repositories the design measured, and the refusals' wording.
#[test]
fn a_pin_file_is_read_by_its_own_format() {
    use land::Tool;
    let v = |tool, name, text| gate::pin_version(tool, name, text);
    assert_eq!(
        v(Tool::Ruby, ".ruby-version", "ruby-3.4.13\n"),
        Ok("3.4.13".into())
    );
    assert_eq!(
        v(Tool::Ruby, ".ruby-version", "3.4.10"),
        Ok("3.4.10".into())
    );
    assert_eq!(
        v(
            Tool::Node,
            "mise.toml",
            "[env]\nnode = \"99\"\n[tools]\nruby = \"3.4.10\"\nnode = \"20\"\n"
        ),
        Ok("20".into())
    );
    assert_eq!(
        v(Tool::Ruby, "mise.toml", "[tools]\nruby = \"3.4.10\"\n"),
        Ok("3.4.10".into())
    );
    assert_eq!(
        v(
            Tool::Pnpm,
            "package.json",
            r#"{"name":"f","packageManager":"pnpm@10.33.2"}"#
        ),
        Ok("10.33.2".into())
    );
    assert_eq!(
        v(
            Tool::Pnpm,
            "package.json",
            r#"{"packageManager":"pnpm@10.33.2+sha512.abc123"}"#
        ),
        Ok("10.33.2".into()),
        "a +sha512 suffix is the integrity, not the version"
    );
    assert_eq!(v(Tool::Node, ".nvmrc", "v22.23.4\n"), Ok("22.23.4".into()));
    assert_eq!(v(Tool::Node, ".node-version", "22"), Ok("22".into()));
    assert_eq!(
        v(
            Tool::Node,
            ".tool-versions",
            "ruby 3.4.10\nnodejs 1\nnode 20.19.0\n"
        ),
        Ok("20.19.0".into())
    );
    // Refusals name what is wrong.
    assert_eq!(
        v(Tool::Node, "mise.toml", "[tools]\nruby = \"3.4.10\"\n"),
        Err("names no node version".into()),
        "a missing key"
    );
    assert!(v(
        Tool::Pnpm,
        "package.json",
        r#"{"packageManager":"yarn@4.0.0"}"#
    )
    .unwrap_err()
    .contains("names no pnpm version"));
    assert!(v(Tool::Ruby, ".ruby-version", "3.4")
        .unwrap_err()
        .contains("an exact release (x.y.z)"));
    assert!(v(
        Tool::Pnpm,
        "package.json",
        r#"{"packageManager":"pnpm@10"}"#
    )
    .unwrap_err()
    .contains("an exact release"));
    assert!(v(Tool::Node, ".nvmrc", "lts/iron")
        .unwrap_err()
        .contains("x or x.y.z"));
    assert!(v(Tool::Ruby, ".ruby-version", "3.4.13; rm -rf /").is_err());
}

#[test]
fn a_node_major_resolves_to_the_highest_baked_release() {
    let carries: Vec<String> = ["20.18.0", "20.19.2", "20.9.9", "22.23.4", "latest", "20.20"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    assert_eq!(
        gate::pick_version(&carries, "20").as_deref(),
        Some("20.19.2")
    );
    assert_eq!(
        gate::pick_version(&carries, "22").as_deref(),
        Some("22.23.4")
    );
    assert_eq!(gate::pick_version(&carries, "18"), None);
    assert_eq!(
        gate::pick_version(&carries, "20.18.0").as_deref(),
        Some("20.18.0")
    );
    assert_eq!(gate::pick_version(&carries, "20.18.1"), None);
    assert_eq!(
        gate::pick_version(&carries, "latest"),
        None,
        "only digits and dots"
    );
}

#[test]
fn the_carried_caches_are_one_list() {
    assert_eq!(
        gate::CARRIED,
        ["target", "cargo", "pnpm-store", "gems", "bundle"]
    );
}

#[test]
fn the_time_before_the_gate_comes_out_of_the_gate_s_timeout() {
    use std::time::Duration;
    let min = Duration::from_mins(1);
    // A raise of up to three timeouts and their pauses is deducted, never added past the row's time.
    assert_eq!(gate_time(45 * min, 7 * min), Some(38 * min));
    assert_eq!(gate_time(45 * min, Duration::ZERO), Some(45 * min));
    // Nothing left: refused, never a gate with no time.
    assert_eq!(gate_time(min, min), None);
    assert_eq!(gate_time(min, 2 * min), None);
}
