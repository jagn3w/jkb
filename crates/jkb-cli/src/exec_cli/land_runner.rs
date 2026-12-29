//! `jkb exec land-runner` and `jkb exec land-gate`: the binary's side of the land runner. The runner
//! itself is the `jkb-land` crate, which can reach nothing the binary does not hand it — no daemon
//! client, no database, no network, and no open, stat or spawn outside `jkb-land-trust` (its clippy
//! configuration refuses them, forbidden at its root). This module hands it what it needs and no more:
//!
//! - the container boot it runs for, from the namespace marker ([`NS_MARKER`]);
//! - the daemon, as five calls ([`ApiDaemon`]), over a client that authenticates with the container
//!   credential ([`CREDENTIAL_PATH`]) alone, with no fallback to a daemon token file
//!   ([`crate::remote::land_runner_client`]);
//! - which branch each landing it claims may move ([`Admitted`]), installed BEFORE any runner code
//!   runs, so the runner can neither replace it nor move another branch;
//! - the image's trust policy and jail launcher ([`jkb_land::Image`]), which only this module can make;
//! - whether the pinned binary was replaced, so it exits for the new one.
//!
//! **Every entry — [`cli`]'s run and `--jail-check`, and [`gate_cli`] — calls [`enter`] first**, before
//! any `jkb-land` code: it makes the [`Host`] (installing the admissions lookup: the daemon's for the
//! run, [`jkb_land_host::deny_all`] for the two that move no branch) and hardens the environment. The
//! host-only API — the `Host`, the lookup, `Policy::image`, `Launcher::bwrap`, `jail::harden_env` — is
//! in `jkb-land-host` or takes its `Host`, and `jkb-land` does not depend on it, so runner code can
//! neither install a permissive lookup nor make its own policy or launcher (`.container/README.md`,
//! "The trust base's public surface").
//!
//! **The credential, the marker, the daemon's address and every other secret or identity input are
//! read HERE, never in `jkb-land` or `jkb-land-trust`**: the runner's code is treated as hostile, and
//! anything it could name it could send out — into a landing's output, a gate's stdin, a repository.
//! It cannot read the environment either (its `clippy.toml`), where a token could sit. Both files are
//! read with `jkb_core::nofollow::read`: no link followed, never blocking, a regular file or nothing.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use jkb_land::jail::{self, Launcher};
use jkb_land::trust::Policy;
use jkb_land::Image;
use jkb_land_host::{Admissions, Host};

/// The container credential's path in the image: `jkb_daemon::CONTAINER_CREDENTIAL` under the agent's
/// home, fixed — never derived from `$HOME`. `check-config.sh` holds it to the image's bind, and to
/// the path the trust base's credential probe looks at.
pub(crate) const CREDENTIAL_PATH: &str = "/home/vscode/.jkb-container/credential";

/// The namespace marker the container's entrypoint writes: the Dockerfile's `JKB_NS_MARKER`, fixed
/// (`check-config.sh` holds the two equal).
pub(crate) const NS_MARKER: &str = "/run/jkb/ns";

/// `path`'s text, read with no link followed, never blocking, and only from a regular file.
fn read_small(path: &str) -> Option<String> {
    jkb_core::nofollow::read(Path::new(path))
        .ok()
        .flatten()
        .and_then(|b| String::from_utf8(b).ok())
}

mod daemon;
mod rehearsal;

pub(crate) use daemon::{Admitted, ApiDaemon};

/// The first thing every entry does, before any `jkb-land` code: make the [`Host`] — installing
/// `admissions`, once per process — then, before any thread or spawn, root's PATH and no global git
/// config ([`jail::harden_env`]).
///
/// # Errors
/// A lookup is installed already.
fn enter(admissions: Admissions) -> Result<Host> {
    let host = Host::new(admissions)?;
    jail::harden_env(&host);
    Ok(host)
}

/// The image's trust policy and launcher, which only the binary — holding the [`Host`] — can make.
fn image(host: &Host) -> Image {
    Image {
        policy: Policy::image(host),
        launcher: Launcher::bwrap(host),
    }
}

/// `jkb exec land-runner [--once | --rehearse] [--jail-check <what>]`.
///
/// # Errors
/// As [`jkb_land::run`] and [`jkb_land::jail_check`], or the container boot or the credential cannot
/// be read.
pub fn cli(once: bool, rehearse: bool, jail_check_of: Option<&str>) -> Result<()> {
    if let Some(what) = jail_check_of {
        let host = enter(jkb_land_host::deny_all())?;
        jkb_land::jail_check(what, image(&host))
    } else {
        let admitted = Admitted::default();
        let host = enter(admitted.lookup())?;
        let mode = if rehearse {
            jkb_land::Mode::Rehearse
        } else if once {
            jkb_land::Mode::Once
        } else {
            jkb_land::Mode::Loop
        };
        run(&host, admitted, mode)
    }
}

/// `jkb exec land-gate`, as the one sudoers rule runs it.
///
/// # Errors
/// As [`jkb_land::gate::run_cli`].
pub fn gate_cli() -> Result<()> {
    let host = enter(jkb_land_host::deny_all())?;
    jkb_land::gate::run_cli(image(&host))
}

fn run(host: &Host, admitted: Admitted, mode: jkb_land::Mode) -> Result<()> {
    // This container's boot, from the namespace marker — a file in a directory the agent can write,
    // so read with no link followed and never blocking.
    let marker = read_small(NS_MARKER);
    let instance = crate::notify::instance_from(
        &jkb_core::host::name(),
        marker.as_deref(),
        own_pid_ns().as_deref(),
    );
    let Some(boot) = super::forward::host_boot(&instance).map(str::to_owned) else {
        bail!(
            "jkb exec land-runner runs in the dev container, outside the agent's sandbox: this \
             process's instance {instance:?} names no container boot (JKB_NS_MARKER)"
        );
    };
    let Some(token) = read_small(CREDENTIAL_PATH).map(|t| t.trim().to_owned()) else {
        bail!(
            "cannot read the container credential {CREDENTIAL_PATH} (no link followed, a regular \
             file): the land runner authenticates with it and nothing else"
        );
    };
    let backend = crate::remote::land_runner_client(&crate::remote::daemon_url(), token)
        .map_err(|e| anyhow::anyhow!("building the daemon client: {}", e.message))?;
    let repin = std::env::var_os(super::forward::HOOK_BIN_VAR)
        .filter(|v| !v.is_empty())
        .map(|bin| super::forward::Repin::new(PathBuf::from(bin), Path::new("/proc/self/exe")));
    // The lookup `enter` installed reads `admitted`, which this adapter alone fills — and the
    // rehearsal's, over its own knowledge base, for its own repository only.
    let rehearse = {
        let admitted = admitted.clone();
        move |cfg: &jkb_land::Config,
              egress: &mut jkb_land::Egress,
              log: &mut dyn std::io::Write| {
            rehearsal::rehearse(
                cfg,
                Path::new(jkb_land::trust::REPOS),
                &admitted,
                egress,
                log,
            )
        }
    };
    let daemon = ApiDaemon::new(&backend, admitted);
    jkb_land::run(
        &daemon,
        boot,
        &|| repin.as_ref().is_some_and(super::forward::Repin::replaced),
        mode,
        &rehearse,
        image(host),
    )
}

/// This process's pid namespace, as `/proc/self/ns/pid` names it.
fn own_pid_ns() -> Option<String> {
    std::fs::read_link("/proc/self/ns/pid")
        .ok()
        .map(|l| l.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests;
