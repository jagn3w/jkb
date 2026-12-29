//! `jkb exec chain --stdin`: a session asks the operator to run several commands in order, as one
//! chain ([`jkb_core::exec::chain`]). The chain is read as JSON on stdin — each argv a list, no shell
//! anywhere — every `filed` step's tree is pinned here as `jkb exec request` pins one, and the
//! command waits by default, following each step in turn.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context as _, Result};
use jkb_api::exec::chain::{ChainAskWire, ChainView, StepWire};
use jkb_api::exec::Pin;
use jkb_api::{Backend, Request, Response};
use serde::Deserialize;

use super::{
    call, check_visible, dir_side, parse_timeout, wait, TargetArg, EXIT_DECLINED, EXIT_EXPIRED,
};

/// How a step's tree is pinned, as the chain file names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PinArg {
    /// Pinned now, when the chain is filed.
    #[default]
    Filed,
    /// Pinned at Run, to the verified base commit.
    Base,
}

/// One step of the chain file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepFile {
    /// `host` or `container`.
    pub target: String,
    /// The directory it runs in.
    pub dir: PathBuf,
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// `90s`, `15m`, `2h` (default 15m).
    #[serde(default)]
    pub timeout: Option<String>,
    /// `filed` (default) or `base`.
    #[serde(default)]
    pub pin: PinArg,
}

/// The chain file: `{"steps": [...]}`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChainFile {
    steps: Vec<StepFile>,
}

/// The steps `text` names.
///
/// # Errors
/// Text that is not the chain object, an unknown field, an unknown target or a malformed timeout.
pub fn parse_chain(text: &str) -> Result<Vec<StepFile>> {
    let file: ChainFile = serde_json::from_str(text).context(
        "the chain on stdin is not {\"steps\": [{\"target\", \"dir\", \"argv\", \"timeout\", \"pin\"}, \
         …]}",
    )?;
    for (i, s) in file.steps.iter().enumerate() {
        target_of(&s.target).with_context(|| format!("step {}", i + 1))?;
        if let Some(t) = &s.timeout {
            parse_timeout(t).map_err(|e| anyhow::anyhow!("step {}: {e}", i + 1))?;
        }
    }
    Ok(file.steps)
}

fn target_of(s: &str) -> Result<TargetArg> {
    match s {
        "host" => Ok(TargetArg::Host),
        "container" => Ok(TargetArg::Container),
        other => bail!("target {other:?} is not `host` or `container`"),
    }
}

/// Each step resolved, checked and — for a `filed` step — pinned.
fn steps_wire(steps: Vec<StepFile>) -> Result<Vec<StepWire>> {
    let side = dir_side();
    steps
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            let n = i + 1;
            let target = target_of(&s.target)?;
            let dir = std::fs::canonicalize(&s.dir)
                .with_context(|| format!("step {n}: resolving {}", s.dir.display()))?;
            let dir_text = dir
                .to_str()
                .with_context(|| format!("step {n}: {} is not valid UTF-8", dir.display()))?
                .to_owned();
            check_visible(&dir_text, side, target).with_context(|| format!("step {n}"))?;
            let pin = match s.pin {
                PinArg::Filed => crate::gitrepo::tree_pin(&dir)
                    .with_context(|| format!("step {n}: pinning {}", dir.display()))?
                    .map(Pin::from),
                PinArg::Base => {
                    if crate::gitrepo::root(&dir)?.is_none() {
                        bail!(
                            "step {n} is `base`, but {} is in no repository: a `base` step runs on a \
                             clean checkout of a repository's verified base",
                            dir.display()
                        );
                    }
                    None
                }
            };
            let timeout_ms = s
                .timeout
                .as_deref()
                .map(parse_timeout)
                .transpose()
                .map_err(|e| anyhow::anyhow!("step {n}: {e}"))?;
            Ok(StepWire {
                target: target.as_str().to_owned(),
                dir: dir_text,
                dir_side: side.as_str().to_owned(),
                argv: s.argv,
                pin,
                timeout_ms,
                pin_mode: match s.pin {
                    PinArg::Filed => "filed",
                    PinArg::Base => "base",
                }
                .to_owned(),
            })
        })
        .collect()
}

pub(super) fn expect_chain(r: Response) -> Result<ChainView> {
    match r {
        Response::ExecChain { chain } | Response::ExecChainRequested { chain, .. } => Ok(chain),
        other => bail!("unexpected response: {other:?}"),
    }
}

/// `jkb exec chain --stdin`: file the chain `text` names and, unless `no_wait`, follow it to its end.
/// Returns the exit status: the stopping step's, or 0.
///
/// # Errors
/// A malformed chain, a directory that cannot be resolved or pinned, a refused op, or the waiter's
/// deadline.
pub fn chain(
    backend: &dyn Backend,
    text: &str,
    reason: String,
    no_wait: bool,
    json: bool,
) -> Result<i32> {
    let steps = steps_wire(parse_chain(text)?)?;
    let (view, folded) = match call(
        backend,
        Request::ExecChainRequest(ChainAskWire { reason, steps }),
    )? {
        Response::ExecChainRequested { chain, folded } => (chain, folded),
        other => bail!("unexpected response: {other:?}"),
    };
    if no_wait {
        if json {
            println!("{}", serde_json::json!({ "chain": view, "folded": folded }));
        } else {
            println!("{}{}", view.id, if folded { " (folded)" } else { "" });
        }
        eprintln!("jkb exec: you will be told when {} ends", view.id);
        return Ok(0);
    }
    eprintln!(
        "jkb exec: asked the operator to run this chain of {} steps ({}{}); waiting for the answer",
        view.steps.len(),
        view.id,
        if folded {
            ", folded into an identical pending chain"
        } else {
            ""
        }
    );
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    chain_wait(
        backend,
        &view,
        &mut stdout.lock(),
        &mut stderr.lock(),
        Duration::from_millis(500),
    )
    .with_context(|| {
        format!(
            "stopped waiting for {id}; it is still recorded — read its outcome with `jkb exec \
             status {id}`",
            id = view.id
        )
    })
}

/// Follow chain `view` step by step: each step's output to `out` under a line naming its position and
/// id, and the chain's result message last, on `err`. Returns the exit status of the step that
/// stopped the chain — as `jkb exec request` exits for a request; [`EXIT_DECLINED`] when the operator
/// stopped it, [`EXIT_EXPIRED`] when a step did not begin in time — or 0 when every step exited 0.
///
/// # Errors
/// A refusal that is not transient, or a step's deadline.
pub fn chain_wait(
    backend: &dyn Backend,
    view: &ChainView,
    out: &mut dyn Write,
    err: &mut dyn Write,
    interval: Duration,
) -> Result<i32> {
    let n = view.steps.len();
    let mut code = 0;
    for (i, step) in view.steps.iter().enumerate() {
        let now = expect_chain(call(
            backend,
            Request::ExecChainStatus {
                id: view.id.clone(),
            },
        )?)?;
        let current = now
            .steps
            .get(i)
            .with_context(|| format!("{} lost its step {}", view.id, i + 1))?;
        if current.state == "not_run" {
            code = stop_code(&now);
            break;
        }
        writeln!(out, "== {} step {}/{n}: {} ==", view.id, i + 1, step.id)?;
        let c = wait(backend, current, out, err, interval)?;
        let after = expect_chain(call(
            backend,
            Request::ExecChainStatus {
                id: view.id.clone(),
            },
        )?)?;
        if after.steps.get(i).is_some_and(|s| s.state == "not_run") {
            code = stop_code(&after);
            break;
        }
        if c != 0 {
            code = c;
            break;
        }
    }
    let last = expect_chain(call(
        backend,
        Request::ExecChainStatus {
            id: view.id.clone(),
        },
    )?)?;
    if let Some(text) = &last.delivery_text {
        writeln!(err, "\n{text}")?;
    }
    Ok(code)
}

/// The exit status a chain that stopped before a step makes the waiter exit with.
fn stop_code(chain: &ChainView) -> i32 {
    match chain.stop_reason.as_deref() {
        Some("operator_stopped") => EXIT_DECLINED,
        _ => EXIT_EXPIRED,
    }
}

/// A chain, for a person: its state, then each step as `jkb exec status` prints a request, every
/// argument on its own line.
///
/// # Errors
/// A write error.
pub fn print_chain(v: &ChainView, out: &mut dyn Write) -> Result<()> {
    writeln!(out, "{}  {}", v.id, v.state)?;
    if !v.reason.is_empty() {
        writeln!(out, "reason   {:?}", v.reason)?;
    }
    writeln!(
        out,
        "asked by {} ({}{})",
        v.session,
        v.role,
        v.agent_type
            .as_deref()
            .map(|t| format!(", {t}"))
            .unwrap_or_default()
    )?;
    if let Some(b) = &v.base_sha {
        writeln!(out, "base     {b}")?;
    }
    if let (Some(at), Some(why)) = (v.stopped_at_pos, &v.stop_reason) {
        writeln!(out, "stopped  at step {at}: {}", why.replace('_', " "))?;
    }
    if let Some(n) = &v.note {
        writeln!(out, "note     {n}")?;
    }
    for (i, s) in v.steps.iter().enumerate() {
        writeln!(
            out,
            "\nstep {} ({})",
            i + 1,
            s.pin_mode.as_deref().unwrap_or("filed")
        )?;
        super::print_view(s, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_chain, PinArg};

    #[test]
    fn a_chain_file_parses_and_refuses_what_it_does_not_know() {
        let steps = parse_chain(
            r#"{"steps": [
                {"target": "host", "dir": "/w", "argv": ["git", "pull"]},
                {"target": "container", "dir": "/w", "argv": ["make"], "timeout": "30m",
                 "pin": "base"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].pin, PinArg::Filed);
        assert_eq!(steps[1].pin, PinArg::Base);
        assert_eq!(steps[1].argv, vec!["make".to_owned()]);
        for bad in [
            r#"{"steps": [{"target": "host", "dir": "/w", "argv": ["a"], "shell": "sh -c"}]}"#,
            r#"{"steps": [], "then": 3}"#,
            r#"{"steps": [{"target": "moon", "dir": "/w", "argv": ["a"]}]}"#,
            r#"{"steps": [{"target": "host", "dir": "/w", "argv": ["a"], "pin": "later"}]}"#,
            r#"{"steps": [{"target": "host", "dir": "/w", "argv": ["a"], "timeout": "3d"}]}"#,
            r#"{"steps": [{"target": "host", "dir": "/w", "argv": "a b"}]}"#,
            "not json",
        ] {
            assert!(parse_chain(bad).is_err(), "{bad}");
        }
    }
}
