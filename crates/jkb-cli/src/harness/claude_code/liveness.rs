//! Whether a Claude Code session is gone: one `claude` process per session, so its holder is a
//! process, probed by pid where that pid means it.

use jkb_fsm::Fact;
use jkb_types::harness::{Holder, SessionLiveness};

/// Claude Code's liveness: the process probe the notification sweep uses ([`crate::notify::verdict`]).
pub struct ProcessProbe;

impl SessionLiveness for ProcessProbe {
    /// A process holder is judged as the sweep judges a registry row: probed by pid in the same pid
    /// space, proven gone when it belonged to another boot of this container, else `Unknown`. A
    /// Claude Code session is never held by a server, so a server holder is `Unknown`.
    fn probe(&self, holder: &Holder, here: &str) -> Fact {
        match holder {
            Holder::Process { pid, instance } => {
                crate::notify::verdict(&pid.to_string(), instance, here, crate::owner::pid_alive)
            }
            Holder::Server { .. } => Fact::Unknown,
        }
    }
}
