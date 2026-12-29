//! The container's `PreToolUse` hook on `Edit`, `MultiEdit`, `Write` and `NotebookEdit` (the
//! strategy-held design
//! edits design, "The Edit/Write hook"): it makes "implementers build" a fact jkb enforces.
//!
//! - **Outside the container** — no container credential — it stays out, as `jkb attest hook` does
//!   for Bash: nothing here can vouch for who is asking.
//! - **The allowlist**: a target under the memory store (`~/.jkb/claude-memory/`), the harness's
//!   scratch space (`/tmp/claude-<uid>/`, where the scratchpad and the sandbox's `TMPDIR` live) or
//!   plan mode's files (`~/.claude/plans/`) is allowed without asking anything. The target is
//!   resolved first — the longest prefix that exists through its symlinks, the rest with `..` taken
//!   lexically — so neither a `..` nor a symlink escapes a root.
//! - **Everything else** is the daemon's question, `attest.may_edit`: the principal the call would
//!   have, exactly as its ticket would resolve (a session's registered role included), and whether it
//!   holds the `edit_files` op class — which only the operator and the implementer do. A refusal
//!   tells the caller to spawn an implementer.
//! - **Fail closed**: with the daemon unreachable, a target outside the allowlist is denied, and the
//!   reason says so. The other jkb-backed checks deny in the same case, because every jkb call fails
//!   then too. A question that failed for a reason that may pass — jkb serve busy, or slow to answer
//!   — is asked again first, on the mint's bounded schedule ([`crate::hook_retry`]); one the daemon
//!   refused, or asked of a daemon that is down, is not.
//!
//! An allowed edit emits nothing, so the session's own permission rules judge it as before.

use std::path::{Component, Path, PathBuf};

use jkb_api::{Backend, Request, Response};
use serde_json::{json, Value};

/// The tools this hook holds.
/// Every harness tool that writes a file: one missing here edits any file unchecked, however the
/// managed matcher routes it to this hook.
pub const TOOLS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// Where an edit is allowed without asking: the roots, resolved.
#[derive(Debug, Clone)]
pub struct Roots {
    allowed: Vec<PathBuf>,
}

impl Roots {
    /// The allowlist for `home` and the harness's scratch root (`/tmp/claude-<uid>`).
    #[must_use]
    pub fn new(home: &Path, scratch: &Path) -> Self {
        Self {
            // A root that does not resolve allows nothing.
            allowed: [
                home.join(".jkb/claude-memory"),
                scratch.to_path_buf(),
                home.join(".claude/plans"),
            ]
            .iter()
            .filter_map(|r| resolve(r))
            .collect(),
        }
    }

    /// This process's: `$HOME`, and `/tmp/claude-<uid>` for the uid this hook runs as.
    #[must_use]
    pub fn here() -> Self {
        let home =
            std::env::var_os("HOME").map_or_else(|| PathBuf::from("/nonexistent"), PathBuf::from);
        Self::new(&home, &scratch_root())
    }

    fn allows(&self, target: &Path) -> bool {
        self.allowed.iter().any(|r| target.starts_with(r))
    }
}

/// `/tmp/claude-<uid>`, the uid read from `/proc/self`'s owner (no `unsafe` `getuid`). A uid that
/// cannot be read leaves a root no path is under.
fn scratch_root() -> PathBuf {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata("/proc/self").map_or_else(
        |_| PathBuf::from("/nonexistent/claude-scratch"),
        |m| PathBuf::from(format!("/tmp/claude-{}", m.uid())),
    )
}

/// `path` resolved: its longest existing prefix canonicalized (symlinks and `..` followed), the
/// rest appended with `.` dropped and `..` taken lexically. Relative paths should be joined to the
/// call's working directory first.
///
/// `None` when a component exists but does not canonicalize — a **dangling symlink** (or a loop):
/// writing through it would create a file wherever it points, which nothing here can see, so such
/// a path is under no allowed root.
#[must_use]
pub fn resolve(path: &Path) -> Option<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let base = loop {
        if let Ok(c) = existing.canonicalize() {
            break c;
        }
        if existing.symlink_metadata().is_ok() {
            return None;
        }
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name.to_owned());
                existing = parent.to_path_buf();
            }
            // `..` as the last component, or the root itself: resolve lexically from here.
            _ => break lexical(&existing),
        }
    };
    let mut out = base;
    for part in rest.iter().rev() {
        match Path::new(part).components().next() {
            Some(Component::ParentDir) => {
                out.pop();
            }
            Some(Component::CurDir) | None => {}
            _ => out.push(part),
        }
    }
    Some(lexical(&out))
}

/// `path` with `.` dropped and `..` taken lexically.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The target of an `Edit`, `MultiEdit`, `Write` or `NotebookEdit` call (`notebook_path` for the
/// last, `file_path` for the rest), joined to the call's `cwd` when relative.
fn target(p: &Value) -> Option<PathBuf> {
    let input = &p["tool_input"];
    let raw = input["file_path"]
        .as_str()
        .or_else(|| input["notebook_path"].as_str())?;
    let path = PathBuf::from(raw);
    Some(if path.is_absolute() {
        path
    } else {
        PathBuf::from(p["cwd"].as_str().unwrap_or("/")).join(path)
    })
}

fn deny(reason: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
}

/// The hook's answer for a `PreToolUse` payload `p`: `None` to stay out (not one of [`TOOLS`], not in
/// the container, an allowed root, or a caller that may edit), or the denial to print. `container`
/// is whether this is the dev container (its credential exists); `pause` waits between the attempts
/// of a question that failed transiently ([`crate::hook_retry::call`]); `failures` collects what to
/// log.
pub fn decide(
    backend: &dyn Backend,
    p: &Value,
    container: bool,
    roots: &Roots,
    pause: crate::hook_retry::Pause,
    failures: &mut Vec<String>,
) -> Option<Value> {
    let tool = p["tool_name"].as_str()?;
    if !TOOLS.contains(&tool) || !container {
        return None;
    }
    let Some(path) = target(p) else {
        return Some(deny(
            "this edit names no file path the jkb edit hook can check, so it is refused",
        ));
    };
    // A path through a dangling symlink is under no allowed root: only the daemon's answer admits it.
    if resolve(&path).is_some_and(|r| roots.allows(&r)) {
        return None;
    }
    let Some(session) = p["session_id"].as_str().filter(|s| !s.is_empty()) else {
        return Some(deny(
            "this edit names no session, so the jkb edit hook cannot ask who is making it, and it \
             is refused",
        ));
    };
    let s = |k: &str| p[k].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    let ask = || {
        backend.call(Request::AttestMayEdit {
            session: session.to_owned(),
            agent_id: s("agent_id"),
            agent_type: s("agent_type"),
        })
    };
    // Asking again is safe: the question changes nothing. After the last attempt the edit is still
    // refused below — an edit no one answered for is never let through.
    match crate::hook_retry::call("attest.may_edit", pause, failures, ask) {
        Ok(Response::MayEdit { may }) if may.allowed => None,
        Ok(Response::MayEdit { may }) => Some(deny(&may.reason.unwrap_or_else(|| {
            format!(
                "{} may not edit files: building is an implementer's — spawn an implementer \
                 subagent for the change",
                may.principal
            )
        }))),
        Ok(other) => {
            failures.push(format!("attest.may_edit: unexpected {other:?}"));
            Some(deny(
                "the jkb daemon gave an unexpected answer to whether this agent may edit files, \
                 so the edit is refused",
            ))
        }
        Err(e) => {
            failures.push(format!("attest.may_edit: {}", e.message));
            Some(deny(&format!(
                "the jkb daemon could not be asked whether this agent may edit files ({}), so \
                 the edit is refused — outside the memory store and scratch space, edits are held \
                 to the implementer role and checked by the daemon",
                e.message
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve, Roots};
    use jkb_api::rbac::MayEdit;
    use jkb_api::{ApiError, Backend, ErrorCode, Request, Response};
    use serde_json::{json, Value};
    use std::cell::RefCell;
    use std::path::Path;

    /// [`super::decide`] with a pause that records instead of sleeping
    /// ([`crate::hook_retry::tests::paused`]).
    fn decide(
        backend: &dyn Backend,
        p: &Value,
        container: bool,
        roots: &Roots,
        failures: &mut Vec<String>,
    ) -> Option<Value> {
        let pause = crate::hook_retry::tests::recording();
        super::decide(backend, p, container, roots, pause, failures)
    }

    /// A daemon that answers `attest.may_edit` as `allowed` says (`None`: down — the connection
    /// refused), recording what it was asked.
    struct Daemon {
        allowed: Option<bool>,
        asked: RefCell<Vec<Request>>,
    }

    impl Backend for Daemon {
        fn call(&self, request: Request) -> Result<Response, ApiError> {
            self.asked.borrow_mut().push(request);
            match self.allowed {
                Some(allowed) => Ok(Response::MayEdit {
                    may: MayEdit {
                        allowed,
                        principal: "session:s1".into(),
                        reason: (!allowed).then(|| "session:s1 may not edit files".to_owned()),
                    },
                }),
                None => Err(ApiError::daemon_down("connection refused")),
            }
        }
    }

    fn daemon(allowed: Option<bool>) -> Daemon {
        Daemon {
            allowed,
            asked: RefCell::new(Vec::new()),
        }
    }

    fn payload(tool: &str, path: &str, agent: Option<(&str, &str)>) -> Value {
        let mut p = json!({
            "hook_event_name": "PreToolUse", "session_id": "s1", "tool_name": tool,
            "cwd": "/home/u/repos/jkb",
            "tool_input": { "file_path": path },
        });
        if tool == "NotebookEdit" {
            p["tool_input"] = json!({ "notebook_path": path });
        }
        if tool == "MultiEdit" {
            p["tool_input"] = json!({
                "file_path": path,
                "edits": [{ "old_string": "a", "new_string": "b" }],
            });
        }
        if let Some((id, ty)) = agent {
            p["agent_id"] = json!(id);
            p["agent_type"] = json!(ty);
        }
        p
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        home: std::path::PathBuf,
        roots: Roots,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let scratch = dir.path().join("tmp/claude-1000");
        for d in [
            home.join(".jkb/claude-memory/jkb"),
            home.join(".claude/plans"),
            home.join("repos/jkb/src"),
            scratch.join("p/s/scratchpad"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let roots = Roots::new(&home, &scratch);
        Fixture {
            home,
            roots,
            _dir: dir,
        }
    }

    fn denied(out: Option<&Value>) -> bool {
        out.is_some_and(|v| v["hookSpecificOutput"]["permissionDecision"] == "deny")
    }

    #[test]
    fn the_main_session_is_denied_a_repo_path_and_allowed_the_memory_scratch_and_plans() {
        let f = fixture();
        let d = daemon(Some(false));
        let mut failures = Vec::new();
        let repo = f.home.join("repos/jkb/src/lib.rs");
        let out = decide(
            &d,
            &payload("Edit", repo.to_str().unwrap(), None),
            true,
            &f.roots,
            &mut failures,
        );
        assert!(denied(out.as_ref()), "{out:?}");
        assert!(
            out.unwrap()["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("may not edit files")
        );
        let scratch = f.roots.allowed[1].join("p/s/scratchpad/notes.md");
        for allowed in [
            f.home.join(".jkb/claude-memory/jkb/MEMORY.md"),
            scratch,
            f.home.join(".claude/plans/plan.md"),
            // A file not yet there, under an allowed root.
            f.home.join(".jkb/claude-memory/jkb/new/deeper.md"),
        ] {
            for tool in ["Edit", "MultiEdit", "Write", "NotebookEdit"] {
                let out = decide(
                    &d,
                    &payload(tool, allowed.to_str().unwrap(), None),
                    true,
                    &f.roots,
                    &mut failures,
                );
                assert_eq!(out, None, "{tool} {allowed:?}");
            }
        }
        assert_eq!(
            d.asked.borrow().len(),
            1,
            "an allowed root asks the daemon nothing"
        );
    }

    #[test]
    fn a_dotdot_or_symlink_escape_from_an_allowed_root_is_denied() {
        let f = fixture();
        let d = daemon(Some(false));
        let mut failures = Vec::new();
        let escape = f.home.join(".jkb/claude-memory/../../repos/jkb/src/lib.rs");
        assert!(denied(
            decide(
                &d,
                &payload("Write", escape.to_str().unwrap(), None),
                true,
                &f.roots,
                &mut failures
            )
            .as_ref()
        ));
        let escape = f
            .home
            .join(".jkb/claude-memory/jkb/missing/../../../../repos/x.rs");
        assert!(denied(
            decide(
                &d,
                &payload("Write", escape.to_str().unwrap(), None),
                true,
                &f.roots,
                &mut failures
            )
            .as_ref()
        ));
        let link = f.home.join(".jkb/claude-memory/jkb/repo-link");
        std::os::unix::fs::symlink(f.home.join("repos/jkb"), &link).unwrap();
        let through = link.join("src/lib.rs");
        assert!(denied(
            decide(
                &d,
                &payload("Edit", through.to_str().unwrap(), None),
                true,
                &f.roots,
                &mut failures
            )
            .as_ref()
        ));
        assert_eq!(
            resolve(&through),
            resolve(&f.home.join("repos/jkb/src/lib.rs"))
        );
    }

    /// A dangling symlink under an allowed root points anywhere — a Write through it would create
    /// the file at its target — so the path is under no root, and only the daemon admits it.
    #[test]
    fn a_write_through_a_dangling_symlink_is_not_under_an_allowed_root() {
        let f = fixture();
        let link = f.home.join(".jkb/claude-memory/jkb/escape");
        std::os::unix::fs::symlink(f.home.join("repos/jkb/src/not-yet.rs"), &link).unwrap();
        assert_eq!(resolve(&link), None);
        assert_eq!(resolve(&link.join("deeper.rs")), None);
        let mut failures = Vec::new();
        let no = daemon(Some(false));
        assert!(denied(
            decide(
                &no,
                &payload("Write", link.to_str().unwrap(), None),
                true,
                &f.roots,
                &mut failures
            )
            .as_ref()
        ));
        assert_eq!(no.asked.borrow().len(), 1, "the daemon was asked");
        // An implementer may still write it, as anywhere else.
        let yes = daemon(Some(true));
        let out = decide(
            &yes,
            &payload(
                "Write",
                link.to_str().unwrap(),
                Some(("a1", "jkb-implementer")),
            ),
            true,
            &f.roots,
            &mut failures,
        );
        assert_eq!(out, None);
    }

    #[test]
    fn an_edit_naming_no_session_is_refused_in_the_container() {
        let f = fixture();
        let d = daemon(Some(true));
        let mut p = payload(
            "Edit",
            f.home.join("repos/jkb/src/lib.rs").to_str().unwrap(),
            None,
        );
        p.as_object_mut().unwrap().remove("session_id");
        let mut failures = Vec::new();
        assert!(denied(
            decide(&d, &p, true, &f.roots, &mut failures).as_ref()
        ));
        assert!(d.asked.borrow().is_empty());
    }

    #[test]
    fn who_may_edit_is_the_daemon_s_answer_for_the_calling_agent() {
        let f = fixture();
        let repo = f.home.join("repos/jkb/src/lib.rs");
        let mut failures = Vec::new();
        let yes = daemon(Some(true));
        let out = decide(
            &yes,
            &payload(
                "Edit",
                repo.to_str().unwrap(),
                Some(("a1", "jkb-implementer")),
            ),
            true,
            &f.roots,
            &mut failures,
        );
        assert_eq!(out, None, "an implementer is allowed");
        let Request::AttestMayEdit {
            session,
            agent_id,
            agent_type,
        } = &yes.asked.borrow()[0]
        else {
            panic!("asked {:?}", yes.asked.borrow());
        };
        assert_eq!(
            (session.as_str(), agent_id.as_deref(), agent_type.as_deref()),
            ("s1", Some("a1"), Some("jkb-implementer"))
        );
        for ty in ["general-purpose", "jkb-designer", "jkb-reviewer"] {
            let no = daemon(Some(false));
            assert!(denied(
                decide(
                    &no,
                    &payload("Edit", repo.to_str().unwrap(), Some(("a2", ty))),
                    true,
                    &f.roots,
                    &mut failures
                )
                .as_ref()
            ));
        }
    }

    /// `MultiEdit` writes a file as `Edit` does: a coordinator's outside the allowed roots is denied,
    /// an implementer's allowed, each on the daemon's answer for that agent.
    #[test]
    fn a_multiedit_is_held_to_the_implementer_like_an_edit() {
        let f = fixture();
        let repo = f.home.join("repos/jkb/src/lib.rs");
        let mut failures = Vec::new();
        let no = daemon(Some(false));
        let out = decide(
            &no,
            &payload("MultiEdit", repo.to_str().unwrap(), None),
            true,
            &f.roots,
            &mut failures,
        );
        assert!(denied(out.as_ref()), "a coordinator's MultiEdit: {out:?}");
        assert_eq!(no.asked.borrow().len(), 1, "the daemon was asked");
        let yes = daemon(Some(true));
        let out = decide(
            &yes,
            &payload(
                "MultiEdit",
                repo.to_str().unwrap(),
                Some(("a1", "jkb-implementer")),
            ),
            true,
            &f.roots,
            &mut failures,
        );
        assert_eq!(out, None, "an implementer's MultiEdit is allowed");
        assert!(matches!(
            &yes.asked.borrow()[0],
            Request::AttestMayEdit { agent_type: Some(t), .. } if t == "jkb-implementer"
        ));
    }

    #[test]
    fn an_unreachable_daemon_denies_saying_so_and_outside_the_container_the_hook_stays_out() {
        let f = fixture();
        let repo = f.home.join("repos/jkb/src/lib.rs");
        let down = daemon(None);
        let mut failures = Vec::new();
        let out = decide(
            &down,
            &payload("Edit", repo.to_str().unwrap(), None),
            true,
            &f.roots,
            &mut failures,
        );
        assert!(denied(out.as_ref()));
        assert!(
            out.unwrap()["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("could not be asked")
        );
        assert_eq!(failures.len(), 1);
        let out = decide(
            &down,
            &payload("Edit", repo.to_str().unwrap(), None),
            false,
            &f.roots,
            &mut failures,
        );
        assert_eq!(out, None, "outside the container the hook stays out");
        let out = decide(
            &down,
            &payload("Read", repo.to_str().unwrap(), None),
            true,
            &f.roots,
            &mut failures,
        );
        assert_eq!(out, None, "another tool is not this hook's");
    }

    /// A daemon whose `attest.may_edit` answers are `answers`, in order, counting the questions.
    struct Stalling {
        answers: RefCell<Vec<Result<Response, ApiError>>>,
        asked: RefCell<usize>,
    }

    impl Backend for Stalling {
        fn call(&self, request: Request) -> Result<Response, ApiError> {
            assert_eq!(request.op(), "attest.may_edit", "{request:?}");
            *self.asked.borrow_mut() += 1;
            self.answers.borrow_mut().remove(0)
        }
    }

    /// What the hook made of an implementer's edit to a repo file whose questions `answers`
    /// answered: whether it was denied, how many questions it asked, what it logged, the pauses.
    fn edit_through(
        answers: Vec<Result<Response, ApiError>>,
    ) -> (bool, usize, Vec<String>, Vec<std::time::Duration>) {
        let f = fixture();
        let repo = f.home.join("repos/jkb/src/lib.rs");
        let d = Stalling {
            answers: RefCell::new(answers),
            asked: RefCell::new(0),
        };
        let mut failures = Vec::new();
        let out = decide(
            &d,
            &payload(
                "Edit",
                repo.to_str().unwrap(),
                Some(("a1", "jkb-implementer")),
            ),
            true,
            &f.roots,
            &mut failures,
        );
        let asked = *d.asked.borrow();
        (
            denied(out.as_ref()),
            asked,
            failures,
            crate::hook_retry::tests::paused(),
        )
    }

    /// The same stall that drops a mint refused an implementer's edit when the question had one
    /// attempt: a question that failed transiently is asked again on the mint's schedule, and the
    /// edit is allowed on the answer a retry got. When every attempt fails, the edit is still
    /// refused — no pause after the last — and a refusal, or a daemon that is down, is not retried.
    #[test]
    fn a_stalled_question_is_asked_again_and_still_fails_closed() {
        let schedule = crate::hook_retry::PAUSES;
        let attempts = schedule.len() + 1;
        let yes = || {
            Ok(Response::MayEdit {
                may: MayEdit {
                    allowed: true,
                    principal: "agent:a1".into(),
                    reason: None,
                },
            })
        };
        let stall = || {
            Err(ApiError::with_code(
                ErrorCode::Unavailable,
                "operation timed out",
            ))
        };
        let busy = || Err(ApiError::with_code(ErrorCode::Busy, "busy"));

        let (refused, asked, failures, paused) = edit_through(vec![stall(), busy(), yes()]);
        assert!(!refused, "{failures:?}");
        assert_eq!((asked, paused.as_slice()), (3, &schedule[..2]));
        assert_eq!(failures.len(), 3, "{failures:?}");
        assert!(
            failures[2].starts_with("attest.may_edit: answered on attempt 3"),
            "{failures:?}"
        );

        let (refused, asked, failures, paused) =
            edit_through((0..attempts).map(|_| stall()).collect());
        assert!(refused, "an edit no one answered for is refused");
        assert_eq!(asked, attempts, "no more than the pauses allow");
        assert_eq!(paused, schedule, "no pause after the last attempt");
        assert!(
            failures
                .last()
                .unwrap()
                .starts_with("attest.may_edit: operation timed out"),
            "{failures:?}"
        );

        let unauthorized = Err(ApiError::with_code(ErrorCode::Unauthorized, "no"));
        let (refused, asked, _, paused) = edit_through(vec![unauthorized, yes()]);
        assert!(refused);
        assert_eq!(asked, 1, "a refusal is not retried");
        assert!(paused.is_empty(), "{paused:?}");

        let down = Err(ApiError::daemon_down("unreachable less than 5s ago"));
        let (refused, asked, _, paused) = edit_through(vec![down, yes()]);
        assert!(refused);
        assert_eq!(asked, 1, "a daemon that is down is not retried");
        assert!(paused.is_empty(), "{paused:?}");
    }

    #[test]
    fn resolve_takes_dotdot_lexically_past_the_existing_prefix() {
        assert_eq!(
            resolve(Path::new("/nonexistent-root-x/a/../b/./c")).as_deref(),
            Some(Path::new("/nonexistent-root-x/b/c"))
        );
    }
}
