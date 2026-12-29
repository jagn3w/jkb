//! `onboard.status`: a repo's onboarding state, the store half (the repo-onboarding design).
//!
//! A read every role holds. The checkout half — whether recorded sources moved on, the repo's jkb
//! pointer and generated docs — is added client side by `jkb onboard status --dir`, which reads the
//! files. Setting a repo up is not an op: it binds host directories, which the op set never does.

use jkb_core::onboard::{self, OnboardStatus};

use crate::ApiError;

/// `onboard.status`: [`onboard::status`] for `repo`.
///
/// # Errors
/// A repo key that is not one namespace segment, or a failed read.
pub fn status(conn: &jkb_core::Conn<'_>, repo: &str) -> Result<OnboardStatus, ApiError> {
    Ok(onboard::status(conn, repo)?)
}

#[cfg(test)]
mod tests {
    use jkb_core::roles::Role;
    use jkb_core::Db;
    use jkb_rbac::Grants as _;
    use serde_json::json;

    use crate::rbac::{OpPermission, OP_GRANTS};
    use crate::{Backend, LocalBackend, Request, Response};

    /// The answer's JSON shape, which the app and `jkb onboard status --json` read.
    #[test]
    fn onboard_status_answers_its_pinned_shape() {
        let b = LocalBackend::new(Db::open_in_memory().unwrap());
        let request: Request =
            serde_json::from_value(json!({ "op": "onboard.status", "repo": "x" })).unwrap();
        let answer = b.call(request).unwrap();
        assert!(matches!(answer, Response::Onboarding { .. }), "{answer:?}");
        let wire = serde_json::to_value(&answer).unwrap();
        assert_eq!(wire["result"], "onboarding");
        let status = wire["status"].as_object().unwrap();
        let mut keys: Vec<&str> = status.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "checks",
                "designs",
                "filed",
                "gate",
                "inbox_open",
                "legacy",
                "mounts",
                "namespace",
                "namespace_exists",
                "overview",
                "repo",
                "root_mount",
                "strategy",
                "triage_exists",
                "triage_step",
                "unplanned",
            ]
        );
        assert_eq!(wire["status"]["triage_step"], "step:inbox@x");
        let check = &wire["status"]["checks"][0];
        assert_eq!(check["name"], "repo");
        assert_eq!(check["state"], "missing");
        assert!(check["detail"].is_string());
        // Whether each task list is migrated is read from the checkout, which the op never reads.
        let task_files = wire["status"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "task_files")
            .unwrap();
        assert_eq!(task_files["state"], "unknown");
        // A key that is no one segment is refused, not read.
        let bad: Request =
            serde_json::from_value(json!({ "op": "onboard.status", "repo": "a/b" })).unwrap();
        assert!(b.call(bad).is_err());
    }

    /// A read every role holds.
    #[test]
    fn onboard_status_is_a_read_every_role_may_make() {
        let request = Request::OnboardStatus { repo: "x".into() };
        assert_eq!(request.permission(), OpPermission::Read);
        assert!(request.is_agent_read());
        for role in [
            Role::Coordinator,
            Role::Designer,
            Role::Implementer,
            Role::Reviewer,
            Role::SystemicReviewer,
            Role::Investigator,
            Role::Advocate,
            Role::Judge,
        ] {
            assert!(OP_GRANTS.permits(role, OpPermission::Read), "{role:?}");
        }
    }
}
