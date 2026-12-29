//! `queue.*`: the work queue (one per repo, and the global queue that interleaves them) over
//! [`jkb_core::queue`]. Claude proposes an order (`queue.propose`, the design permission); the
//! operator accepts or rejects it, and pins, unpins and moves entries (admin); `queue.show` and
//! `queue.prompt` are reads. No op here starts anything: Execute is a click in the app, or
//! `jkb design prompt play` / `jkb task work` on the command line.

pub use jkb_core::queue::{
    EntryKind, Facts, ProposalRow, ProposalView, ProposedEntry, QueueView, Queues, Scope,
    StaleReason, StaleWhy, ViewEntry,
};

use crate::ApiError;

/// The queue a request names: a repo's (`repo`) or the global one (`global`), exactly one.
///
/// # Errors
/// [`crate::ErrorCode::Invalid`] for both, neither, or a malformed repo name.
pub fn scope(repo: Option<&str>, global: bool) -> Result<Scope, ApiError> {
    Ok(Scope::of(repo, global)?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Response;
    use jkb_core::work_state::{Holder, HolderSession, PlanWork, WorkState, Worker};

    /// Rewrite the fixture instead of comparing with it.
    const WRITE_FIXTURE: &str = "JKB_WRITE_QUEUE_FIXTURE";

    /// A plan's work in the fixture: one task being worked on, two waiting.
    fn plan_work() -> PlanWork {
        PlanWork {
            active: 1,
            claimed: 0,
            waiting: 2,
            who: vec![Worker {
                session: "11111111-aaaa-4bbb-8ccc-000000000001".into(),
                session_name: "fleet coordinator".into(),
                agent_id: Some("agent-1".into()),
                role: Some("implementer".into()),
                agent_type: Some("jkb-implementer".into()),
                since_ms: Some(1_765_000_000_000),
                in_tool_call: true,
            }],
            sessions: vec![launched()],
        }
    }

    /// The live session launched on the fixture's plan, holding nothing.
    fn launched() -> Worker {
        Worker {
            session: "11111111-aaaa-4bbb-8ccc-000000000002".into(),
            session_name: "plan coordinator".into(),
            agent_id: None,
            role: None,
            agent_type: None,
            since_ms: Some(1_765_000_000_000),
            in_tool_call: false,
        }
    }

    /// A task's work in the fixture: claimed by a live session nobody is working in now.
    fn claimed() -> WorkState {
        WorkState::Claimed {
            holder: Holder {
                claimant: "claude-session:11111111-aaaa-4bbb-8ccc-000000000001".into(),
                session: Some("11111111-aaaa-4bbb-8ccc-000000000001".into()),
                session_name: Some("fleet coordinator".into()),
                session_state: HolderSession::Live,
            },
            idle_since_ms: Some(1_765_000_000_000),
            holder_ended: false,
            sent: None,
        }
    }

    /// Execute's refusal as the daemon sends it: one task being worked on, one held by an ended
    /// session, one waiting. The api-wire fixture's `in_flight` too (`crate::tests`).
    pub(crate) fn in_flight() -> ApiError {
        let mut e = ApiError::with_code(crate::ErrorCode::InFlight, "already in flight");
        let WorkState::Claimed { mut holder, .. } = claimed() else {
            unreachable!("claimed() is a claim")
        };
        holder.session_state = HolderSession::Ended;
        e.in_flight = Some(Box::new(crate::designs::InFlight {
            active: vec![("task:a-1".into(), plan_work().who.remove(0))],
            claimed: vec![("task:b-2".into(), holder)],
            waiting: vec!["task:c-3".into()],
            sessions: vec![("plan:p-1".into(), launched())],
        }));
        e
    }

    fn view(global: bool) -> QueueView {
        let facts = Facts {
            steps_total: 3,
            steps_done: 1,
            open: 2,
            in_progress: 1,
            needs_review: 0,
            must_fix: 1,
            unblocks: 2,
            unblocks_entries: vec!["plan:b-2".into()],
            best_priority: Some(1),
            created_at: "2026-12-01T10:00:00.000Z".into(),
            changed_since_staged: true,
            finished: 4,
            tasks_total: 5,
            tasks_done: 3,
        };
        QueueView {
            repo: (!global).then(|| "jkb".to_owned()),
            global,
            remote: (!global).then(|| "https://example.com/org/jkb.git".to_owned()),
            seq: 4,
            stale: true,
            stale_because: vec![StaleReason {
                uid: "task:c-3".into(),
                title: "Fix the thing".into(),
                why: StaleWhy::Added,
            }],
            entries: vec![
                ViewEntry {
                    uid: "plan:a-1".into(),
                    kind: EntryKind::Plan,
                    title: "Ship the queue".into(),
                    design: Some("design:cf-1".into()),
                    repo: "jkb".into(),
                    remote: Some("https://example.com/org/jkb.git".into()),
                    position: 0,
                    pinned: true,
                    unranked: false,
                    here: true,
                    reason: "unblocks two plans".into(),
                    moved_from: Some(2),
                    state: "1 of 3 sprints done".into(),
                    facts: Some(facts),
                    work: None,
                    plan_work: Some(plan_work()),
                },
                ViewEntry {
                    uid: "plan:z-9".into(),
                    kind: EntryKind::Plan,
                    title: "Their plan".into(),
                    design: None,
                    repo: "jkb".into(),
                    remote: None,
                    position: 1,
                    pinned: false,
                    unranked: false,
                    here: false,
                    reason: String::new(),
                    moved_from: None,
                    state: "2 of 3 sprints done".into(),
                    facts: None,
                    work: None,
                    plan_work: None,
                },
                ViewEntry {
                    uid: "task:c-3".into(),
                    kind: EntryKind::Task,
                    title: "Fix the thing".into(),
                    design: Some("design:open-work@jkb".into()),
                    repo: "jkb".into(),
                    position: 2,
                    unranked: true,
                    here: true,
                    state: "open".into(),
                    facts: Some(Facts::default()),
                    work: Some(claimed()),
                    ..ViewEntry::default()
                },
            ],
            proposal: Some(ProposalView {
                seq: 4,
                at: "2026-12-02T10:00:00.000Z".into(),
                by: "claude".into(),
                against: 3,
                entries: vec![ProposalRow {
                    uid: "plan:a-1".into(),
                    title: "Ship the queue".into(),
                    reason: "unblocks two plans".into(),
                    proposed: true,
                    pinned: true,
                    position_now: 0,
                    position_proposed: 0,
                }],
            }),
            accepted_at: Some("2026-12-01T12:00:00.000Z".into()),
        }
    }

    /// The `queue.*` answers, held to `ui/core/test/fixtures/queue-wire.json` — what `@jkb/core`'s
    /// decoders are tested against (`queue.test.mjs`), so neither side renames a field alone.
    #[test]
    fn the_answers_are_the_wire_the_app_decodes() {
        let answers = serde_json::json!({
            "queue": Response::Queue { queue: Box::new(view(false)) },
            "queues": Response::Queues {
                queues: Box::new(Queues { global: view(true), queues: vec![view(false)] }),
            },
            "prompt": Response::QueuePrompt { prompt: "Rank the work queue.".into() },
            "in_flight": in_flight(),
            "session_sent": Response::SessionSent {
                sent: crate::send::SendAnswer {
                    request: "send-7".into(),
                    tasks: vec!["task:a-1".into()],
                    text: "[jkb operator request send-7] Operator request from Code Factory: take these tasks".into(),
                },
            },
        });
        let file = crate::manifest_dir().join("../../ui/core/test/fixtures/queue-wire.json");
        if std::env::var_os(WRITE_FIXTURE).is_some() {
            let text = serde_json::to_string_pretty(&answers).unwrap() + "\n";
            std::fs::write(&file, text).unwrap();
            return;
        }
        let held: serde_json::Value = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        assert!(
            held == answers,
            "{} is not what the queue ops answer; rewrite it with\n  \
             {WRITE_FIXTURE}=1 ./scripts/test.sh -p jkb-api the_answers_are_the_wire",
            file.display()
        );
    }
}
