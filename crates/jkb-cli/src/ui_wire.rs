//! The ui's copies of Rust's wire values, generated from the Rust items themselves into
//! `ui/core/src/generated/wire.ts` and held there byte for byte by
//! [`the_ui_wire_module_is_rusts`]. jkb-cli is the one crate that can name every source (it depends
//! on jkb-api, jkb-daemon, jkb-core and jkb-types, and owns its own exit codes and lists), and its
//! tests run whenever any of those crates change: so a Rust-only change to a mirrored value fails
//! the fast tier here, and the rewrite it asks for changes ui/, which runs the ui step too.
//!
//! Values come from the real constants and from serde, never from the Rust source text: a code's
//! wire spelling is what `serde_json` writes for it. Strings are written as JSON strings, which are
//! valid TypeScript, so no escaping is done by hand.

use std::fmt::Write as _;

/// The file this renders, from the repository root.
const MODULE: &str = "ui/core/src/generated/wire.ts";

/// Set it to rewrite the module instead of comparing with it.
const WRITE_VAR: &str = "JKB_WRITE_UI_WIRE";

/// A TypeScript string literal for `s`.
fn ts_str(s: &str) -> String {
    serde_json::to_string(s).expect("a string serializes")
}

/// `export const <name> = <value>;` under a one-line doc comment naming its Rust source. `source`
/// is the Rust path, its closing backtick, and what it is: the opening backtick is written here.
fn constant(out: &mut String, source: &str, name: &str, value: &str) {
    writeln!(out, "/** `{source}. */").unwrap();
    writeln!(out, "export const {name} = {value};").unwrap();
}

/// A readonly tuple of string literals, one per line, under a doc comment naming its Rust source
/// (written as [`constant`]'s is).
fn list<'a>(out: &mut String, source: &str, name: &str, items: impl IntoIterator<Item = &'a str>) {
    writeln!(out, "/** `{source}, in declaration order. */").unwrap();
    writeln!(out, "export const {name} = [").unwrap();
    for item in items {
        writeln!(out, "  {},", ts_str(item)).unwrap();
    }
    writeln!(out, "] as const;").unwrap();
}

/// The module's text, from the Rust items it mirrors.
fn render() -> String {
    let mut out = String::new();
    out.push_str(
        "// GENERATED from the Rust items each value names, by crates/jkb-cli/src/ui_wire.rs. Do not \
         edit:\n// rewrite it with `JKB_WRITE_UI_WIRE=1 ./scripts/test.sh -p jkb-cli ui_wire`.\n\n",
    );
    let codes: Vec<String> = jkb_api::ErrorCode::ALL
        .iter()
        .map(|code| match serde_json::to_value(code) {
            Ok(serde_json::Value::String(s)) => s,
            other => panic!("{code:?} serializes as {other:?}, not a string"),
        })
        .collect();
    list(
        &mut out,
        "jkb_api::ErrorCode::ALL`: every code as serde writes it (`unknown` is one from a newer peer)",
        "WIRE_ERROR_CODES",
        codes.iter().map(String::as_str),
    );
    out.push_str("/** One `jkb_api::ErrorCode` as serialized. */\n");
    out.push_str("export type WireErrorCode = (typeof WIRE_ERROR_CODES)[number];\n");
    scalars(&mut out);
    lists(&mut out);
    out
}

/// The single values, in the module's order.
fn scalars(out: &mut String) {
    constant(
        out,
        "jkb_daemon::DEFAULT_ADDR`: where `jkb serve` binds unless told otherwise",
        "DEFAULT_DAEMON_ADDR",
        &ts_str(jkb_daemon::DEFAULT_ADDR),
    );
    constant(
        out,
        "jkb_daemon::PROTOCOL_VERSION`: the HTTP protocol this client speaks",
        "PROTOCOL_VERSION",
        &jkb_daemon::PROTOCOL_VERSION.to_string(),
    );
    constant(
        out,
        "jkb_daemon::MAX_BODY_BYTES`: the largest request body `jkb serve` accepts",
        "MAX_BODY_BYTES",
        &jkb_daemon::MAX_BODY_BYTES.to_string(),
    );
    constant(
        out,
        "jkb_core::timeline::PROCESSES_EVENT`: the event a folded run of process starts and ends is",
        "PROCESSES_EVENT",
        &ts_str(jkb_core::timeline::PROCESSES_EVENT),
    );
    constant(
        out,
        "jkb_core::timeline::ROLE_FROM_CONTAINER_DEFAULT`: a main agent's role assumed, not observed",
        "ROLE_FROM_CONTAINER_DEFAULT",
        &ts_str(jkb_core::timeline::ROLE_FROM_CONTAINER_DEFAULT),
    );
    // Through jkb_core's re-export of jkb_types::exec's limits: dropping it fails to compile here.
    constant(
        out,
        "jkb_core::exec::MAX_CHUNK_BYTES`: the most bytes one `exec.output` carries",
        "EXEC_MAX_CHUNK_BYTES",
        &jkb_core::exec::MAX_CHUNK_BYTES.to_string(),
    );
    constant(
        out,
        "jkb_core::exec::MAX_TAIL_BYTES`: the most output a finished request's row keeps",
        "EXEC_MAX_TAIL_BYTES",
        &jkb_core::exec::MAX_TAIL_BYTES.to_string(),
    );
    constant(
        out,
        "jkb_core::exec::DEFAULT_TIMEOUT_MS`: a run's timeout when the request names none",
        "EXEC_DEFAULT_TIMEOUT_MS",
        &jkb_core::exec::DEFAULT_TIMEOUT_MS.to_string(),
    );
    constant(
        out,
        "jkb_core::exec::MAX_TIMEOUT_MS`: the longest timeout a request may ask for",
        "EXEC_MAX_TIMEOUT_MS",
        &jkb_core::exec::MAX_TIMEOUT_MS.to_string(),
    );
    constant(
        out,
        "jkb_core::exec::chain::CHAIN_STEP_GAP_MS`: how long an approved chain's next step may take \
         to begin before the chain is stopped",
        "EXEC_CHAIN_STEP_GAP_MS",
        &jkb_core::exec::chain::CHAIN_STEP_GAP_MS.to_string(),
    );
    constant(
        out,
        "jkb_core::exec::INDEX_TOPIC`: where jkb announces each request made and each move",
        "EXEC_INDEX_TOPIC",
        &ts_str(jkb_core::exec::INDEX_TOPIC),
    );
    constant(
        out,
        "jkb_core::mq::MAX_BATCH`: the most messages one `exec.follow` returns",
        "EXEC_FOLLOW_MAX",
        &jkb_core::mq::MAX_BATCH.to_string(),
    );
    constant(
        out,
        "jkb_cli::exec_cli::EXIT_*`: the exit statuses of a request that did not run to an exit of \
         its own",
        "EXEC_EXIT",
        &format!(
            "{{ declined: {}, refused: {}, expired: {}, timedOut: {} }} as const",
            crate::exec_cli::EXIT_DECLINED,
            crate::exec_cli::EXIT_REFUSED,
            crate::exec_cli::EXIT_EXPIRED,
            crate::exec_cli::EXIT_TIMED_OUT,
        ),
    );
    constant(
        out,
        "jkb_cli::exec_cli::DIFF_MAX_BYTES`: the most patch `jkb exec diff` prints for the queue",
        "EXEC_DIFF_MAX_BYTES",
        &crate::exec_cli::DIFF_MAX_BYTES.to_string(),
    );
}

/// The op and variable lists, in the module's order.
fn lists(out: &mut String) {
    list(
        out,
        "jkb_api::Request::OPS`: every op `jkb serve` serves",
        "SERVED_OPS",
        jkb_api::Request::OPS.iter().copied(),
    );
    list(
        out,
        "jkb_cli::gitrepo::REPO_SELECTION_VARS`: what picks the repository a git command reads",
        "GIT_SELECTION_VARS",
        crate::gitrepo::REPO_SELECTION_VARS.iter().copied(),
    );
    list(
        out,
        "jkb_cli::pr::GH_SELECTION_VARS`: what picks the repository a `gh` command reads",
        "GH_SELECTION_VARS",
        crate::pr::GH_SELECTION_VARS.iter().copied(),
    );
    list(
        out,
        "jkb_types::DEFAULT_TRUNKS`: the names a repository's default branch goes by, never a land target",
        "DEFAULT_TRUNKS",
        jkb_types::DEFAULT_TRUNKS.iter().copied(),
    );
}

/// `ui/core/src/generated/wire.ts` is [`render`]'s text, byte for byte. With `JKB_WRITE_UI_WIRE=1`
/// set it is rewritten instead, the way the wire fixtures are.
#[test]
fn the_ui_wire_module_is_rusts() {
    let file = crate::repo_file("ui/core/src/generated/wire.ts");
    assert!(
        file.ends_with(MODULE),
        "read {MODULE}, the module this file renders"
    );
    let text = render();
    if std::env::var_os(WRITE_VAR).is_some() {
        std::fs::create_dir_all(file.parent().expect("the module has a directory")).unwrap();
        std::fs::write(&file, text).unwrap();
        return;
    }
    let held = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(
        held == text,
        "{MODULE} is not what Rust's wire values render to; rewrite it with\n  \
         {WRITE_VAR}=1 ./scripts/test.sh -p jkb-cli ui_wire"
    );
}

/// Each value is written once, under its own name, and the error codes as serde spells them.
#[test]
fn the_module_declares_each_value_once() {
    let text = render();
    for name in [
        "WIRE_ERROR_CODES",
        "DEFAULT_DAEMON_ADDR",
        "PROTOCOL_VERSION",
        "MAX_BODY_BYTES",
        "PROCESSES_EVENT",
        "ROLE_FROM_CONTAINER_DEFAULT",
        "EXEC_MAX_CHUNK_BYTES",
        "EXEC_MAX_TAIL_BYTES",
        "EXEC_DEFAULT_TIMEOUT_MS",
        "EXEC_MAX_TIMEOUT_MS",
        "EXEC_INDEX_TOPIC",
        "EXEC_FOLLOW_MAX",
        "EXEC_EXIT",
        "EXEC_DIFF_MAX_BYTES",
        "SERVED_OPS",
        "GIT_SELECTION_VARS",
        "GH_SELECTION_VARS",
        "DEFAULT_TRUNKS",
    ] {
        assert_eq!(
            text.matches(&format!("export const {name} = ")).count(),
            1,
            "{name}"
        );
    }
    assert!(text.contains("  \"in_flight\",\n"), "{text}");
    assert!(text.contains("  \"step_full\",\n"), "{text}");
    assert!(text.contains("  \"unknown\",\n] as const;"), "{text}");
}
