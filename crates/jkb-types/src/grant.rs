//! The audit of a session grant's use: what an act a session's strategy admitted records
//! (`jkb_core::workflow::store::current_for`). Here, beside the landing record that carries it
//! ([`crate::exec::land::LandTask::via`]), so the workflow log and the landing record share one type.

use serde::{Deserialize, Serialize};

/// The session grant that admitted one act: which session, which strategy (and version), which
/// scope, set when. Recorded on the workflow row of an `approve_design`/`reject_design` and a
/// landing's `landed` row, and on the landing record's task, whenever the task's own strategy would
/// have refused the act.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Via {
    /// The session whose grant it was.
    pub session: String,
    /// The strategy it ran: a preset's name, or `name@version`.
    pub source: String,
    /// The repositories it applied in.
    pub repos: Vec<String>,
    /// When the grant was set (RFC 3339, UTC).
    pub set_at: String,
}

impl Via {
    /// One line, as `jkb workflow approvals` prints it: `via session <id>: <source> (scope: jkb)`.
    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "via session {}: {} (scope: {})",
            self.session,
            self.source,
            self.repos.join(", ")
        )
    }
}
