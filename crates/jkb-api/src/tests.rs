use jkb_core::task::Under;
use serde_json::json;

use super::{ApiError, Backend, ErrorCode, LocalBackend, Request, Response, SpecInput};
use jkb_core::Db;

fn backend() -> LocalBackend {
    LocalBackend::new(Db::open_in_memory().unwrap())
}

fn call(b: &LocalBackend, r: serde_json::Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

#[test]
fn a_request_is_an_op_tagged_object_and_round_trips() {
    let r = Request::MqSend {
        topic: "claude/notify".to_owned(),
        key: "host/mac/session/1".to_owned(),
        kind: "notify.post".to_owned(),
        payload: json!({ "title": "t" }),
        ttl_ms: Some(1000),
        producer: "hook".to_owned(),
    };
    let wire = serde_json::to_value(&r).unwrap();
    assert_eq!(wire["op"], "mq.send");
    assert_eq!(serde_json::from_value::<Request>(wire).unwrap(), r);
    assert_eq!(
        serde_json::to_value(Request::MqInspect {}).unwrap(),
        json!({ "op": "mq.inspect" })
    );
}

#[test]
fn an_unknown_op_or_field_is_refused_rather_than_ignored() {
    // Version skew is normal between a container's jkb and the host's: a field this binary does not
    // know must not be silently dropped, or a request would be served as something it did not say.
    assert!(serde_json::from_value::<Request>(json!({ "op": "mq.drop_everything" })).is_err());
    assert!(serde_json::from_value::<Request>(json!({
        "op": "mq.poll", "topic": "t", "group": "g", "max": 1, "filter": "repo/jkb"
    }))
    .is_err());
    assert!(serde_json::from_value::<Request>(json!({
        "op": "mq.topic_create", "topic": "t", "spec": { "max_bytes": 5, "retention": "7d" }
    }))
    .is_err());
    // A field-less op too: as a unit variant this parsed and answered for every topic.
    assert!(
        serde_json::from_value::<Request>(json!({ "op": "mq.inspect", "topic": "x" })).is_err()
    );
    assert!(serde_json::from_value::<Request>(json!({ "op": "mq.inspect" })).is_ok());
}

#[allow(clippy::too_many_lines)] // one sample per op
/// One request per op.
pub(crate) fn samples() -> Vec<Request> {
    vec![
        Request::MqTopicCreate {
            topic: "t".into(),
            spec: SpecInput::default(),
        },
        Request::MqSend {
            topic: "t".into(),
            key: "k".into(),
            kind: "k".into(),
            payload: json!(1),
            ttl_ms: None,
            producer: "p".into(),
        },
        Request::MqGroupCreate {
            topic: "t".into(),
            group: "g".into(),
            from_start: false,
        },
        Request::MqPoll {
            topic: "t".into(),
            group: "g".into(),
            max: 1,
            after: None,
        },
        Request::MqAck {
            topic: "t".into(),
            group: "g".into(),
            seq: 1,
        },
        Request::MqGroupDelete {
            topic: "t".into(),
            group: "g".into(),
        },
        Request::MqCompact { force: false },
        Request::MqInspect {},
        Request::MqTail {
            topic: "t".into(),
            limit: 1,
        },
        Request::NotifyEvent {
            session: "s".into(),
            event: super::HookEvent::Needed,
            tool: String::new(),
            message: String::new(),
            cwd: String::new(),
            owner: String::new(),
            instance: String::new(),
            inbox: None,
        },
        Request::NotifyOpenSessions {},
        Request::NotifyGone {
            session: "s".into(),
            owner: "1".into(),
            instance: "h".into(),
        },
        Request::SessionStarted {
            session: "s".into(),
            source: "startup".into(),
            pid: "1".into(),
            instance: "h".into(),
            cwd: String::new(),
            inbox: None,
        },
        Request::SessionEnded {
            session: "s".into(),
            reason: "other".into(),
            pid: "1".into(),
            instance: "h".into(),
        },
        Request::SessionGone {
            session: "s".into(),
            pid: "1".into(),
            instance: "h".into(),
        },
        Request::SessionGoneMany {
            rows: vec![super::GoneRow {
                session: "s".into(),
                pid: "1".into(),
                instance: "h".into(),
            }],
        },
        Request::SessionList {
            all: false,
            after: None,
        },
        Request::SessionObserve {
            session: "s".into(),
            first_message: Some("hello".into()),
            claude_title: None,
        },
        Request::SessionRename {
            session: "s".into(),
            name: "Mine".into(),
        },
        Request::SessionSend(super::send::SendAsk {
            session: "s".into(),
            targets: vec!["u".into()],
            note: None,
        }),
        Request::SessionRole {
            session: "s".into(),
            role: "designer".into(),
            design: None,
            repo: Some("jkb".into()),
        },
        Request::SessionStrategy {
            session: "s".into(),
            strategy: Some("autonomous".into()),
            repos: vec!["jkb".into()],
            preview: true,
        },
        Request::SessionAutonomy {
            session: "s".into(),
            on: Some(true),
            idle_after_min: Some(20),
            repo: Some("jkb".into()),
        },
        Request::SessionGateGet { session: None },
        Request::SessionGateSet {
            session: "s".into(),
            gate: jkb_types::SessionGate::Ci,
        },
        Request::StagingCiState {
            repo: "r".into(),
            branch: "fleet/x".into(),
        },
        Request::StagingCiPoll {
            repo: "r".into(),
            branch: "fleet/x".into(),
        },
        Request::CiWatch {
            repo: "r".into(),
            commit: "ab".repeat(20),
            branch: Some("fleet/x".into()),
        },
        Request::CiState {
            repo: "r".into(),
            commit: "ab".repeat(20),
        },
        Request::KbAmbient {
            cwd: "/".into(),
            home: String::new(),
        },
        Request::KbQuery {
            dsl: String::new(),
            default_scope: None,
            limit: None,
            count: false,
            order: super::kb::QueryOrder::Id,
        },
        Request::KbLs {
            path: None,
            all: false,
            recursive: false,
        },
        Request::KbTree {
            path: None,
            all: false,
            depth: None,
        },
        Request::KbCat { uid: "u".into() },
        Request::KbGrep {
            pattern: "p".into(),
            scope: None,
            ignore_case: false,
            mode: super::kb::GrepMode::Lines,
        },
        Request::KbSearch {
            dsl: "x".into(),
            default_scope: None,
            route: super::kb::SearchRoute::Fts,
            limit: 1,
            context: None,
        },
        Request::TaskReady {
            dsl: String::new(),
            default_scope: None,
            limit: None,
        },
        Request::TaskShow { uid: "u".into() },
        Request::TaskSubtasks {
            uid: "u".into(),
            all: false,
        },
        Request::TaskWhy { uid: "u".into() },
        Request::TaskAdd(super::tasks::AddAsk {
            text: "t".into(),
            home: None,
            under: None,
            backlog: false,
            global_backlog: false,
            sync: false,
            managed: false,
            cwd: String::new(),
            client_home: String::new(),
            ..super::tasks::AddAsk::default()
        }),
        Request::TaskSet {
            uid: "u".into(),
            status: None,
            priority: Some(1),
            due: None,
        },
        Request::TaskEdit {
            uid: "u".into(),
            text: "t".into(),
            append: false,
            expected: Some("t0".into()),
        },
        Request::TaskTag {
            uid: "u".into(),
            facet_value: "a=b".into(),
            mode: super::tasks::TagMode::Add,
        },
        Request::TaskDepend {
            uid: "u".into(),
            dep: "d".into(),
        },
        Request::TaskUndepend {
            uid: "u".into(),
            dep: "d".into(),
        },
        Request::TaskPlace {
            uid: "u".into(),
            ns: "n".into(),
            home: false,
        },
        Request::TaskMove {
            uid: "u".into(),
            under: "p".into(),
            over_cap_reason: None,
        },
        Request::TaskMoveMany {
            uids: vec!["u".into()],
            under: "p".into(),
            over_cap_reason: None,
            dry_run: false,
        },
        Request::TaskSuggestStep {
            text: "t".into(),
            body: None,
            uid: None,
            repo: None,
            limit: None,
        },
        Request::TaskUnplace {
            uid: "u".into(),
            ns: "n".into(),
        },
        Request::TaskBind {
            uid: "u".into(),
            sync: None,
        },
        Request::TaskClaim {
            uid: "u".into(),
            owner: "agent:x".into(),
        },
        Request::TaskDecline {
            uid: "u".into(),
            reason: "not mine".into(),
        },
        Request::TaskRelease {
            uid: "u".into(),
            owner: "agent:x".into(),
        },
        Request::IngestText(super::ingest::IngestAsk {
            text: "t".into(),
            mime: "text/plain".into(),
            namespace: "inbox".into(),
            raw: None,
        }),
        Request::TaskFacts { uid: "u".into() },
        Request::TaskByBranch { repo: "r".into() },
        Request::TaskStart(super::sessions::StartAsk {
            uid: "u".into(),
            take: None,
            keep: Some("agent:x".into()),
            place: super::sessions::Place {
                branch: "b".into(),
                repo: "r".into(),
                onto: None,
            },
        }),
        Request::TaskLandTarget {
            uid: "u".into(),
            onto: "fleet/next".into(),
        },
        Request::TaskTake(super::sessions::TakeAsk {
            uid: "u".into(),
            take: super::sessions::Take {
                owner: "agent:x".into(),
                displace: None,
            },
            place: super::sessions::Place {
                branch: "b".into(),
                repo: "r".into(),
                onto: Some("o".into()),
            },
        }),
        Request::TaskLocate {
            uid: "u".into(),
            owner: "agent:x".into(),
            place: super::sessions::Place {
                branch: "b".into(),
                repo: "r".into(),
                onto: None,
            },
        },
        Request::TaskAbandon {
            uid: "u".into(),
            observed: None,
        },
        Request::RepoGate { repo: "r".into() },
        Request::SessionState {
            session: "s".into(),
        },
        Request::RemovalAdd {
            removal: super::removals::Removal {
                worktree: "~/repos/p/.jkb/work/s".into(),
                repo_root: "~/repos/p".into(),
                branch: String::new(),
                uid: String::new(),
                delete_branch: false,
                accept_dirty: false,
                recorded_at: 0,
                head: None,
                archive: None,
                archived_at: None,
            },
        },
        Request::RemovalList { after: None },
        Request::RemovalArchived {
            id: 1,
            archive: "~/repos/p/.jkb/archive/s".into(),
            at: 0,
        },
        Request::RemovalCancel { ids: vec![1] },
        Request::RemovalCancelTask {
            uid: "u".into(),
            ids: vec![1],
        },
        Request::RemovalDrop { id: 1 },
        Request::LeaseGet {
            name: "removal-sweep".into(),
        },
        Request::LeaseTake {
            name: "removal-sweep".into(),
            holder: "host:1 n".into(),
            displace: None,
        },
        Request::LeaseRelease {
            name: "removal-sweep".into(),
            holder: "host:1 n".into(),
        },
        Request::LeaseBreak {
            name: "removal-sweep".into(),
        },
        Request::TaskLand {
            uid: "u".into(),
            landed: super::sessions::Landed::new("b", "o", None),
        },
        Request::TaskLandCheck {
            uid: "u".into(),
            landed: super::sessions::Landed::new("b", "o", None),
        },
        Request::TaskLanded {
            uid: "u".into(),
            landed: super::sessions::Landed::new("b", "o", None),
        },
        Request::TaskReviewFindings {
            namespaces: vec!["reviews/x".into()],
        },
        Request::TaskReviewFile(super::review::FileAsk {
            ns: "reviews/sample".into(),
            run: super::review::ReviewRun {
                reviewers: 1,
                returned: 1,
                error: None,
            },
            findings: Vec::new(),
            task: None,
        }),
        Request::TaskReviewRecord(super::review::RecordAsk {
            repo: "r".into(),
            branch: "b".into(),
            sha: None,
            findings: "reviews/x".into(),
        }),
        Request::TaskReviewWaive {
            uid: "task:x".into(),
            sha: "ab".repeat(20),
        },
        Request::TaskRanOnHost {
            uid: "task:x".into(),
            sha: "ab".repeat(20),
        },
        Request::RoleGrant {
            role: "reviewer".into(),
            task: None,
            agent: "a".into(),
        },
        Request::RoleRevoke { id: 1 },
        Request::RoleList {
            task: None,
            all: false,
        },
        Request::RoleWhoami {},
        Request::RoleBind {
            uid: "task:x".into(),
            channel: None,
            option: None,
        },
        Request::BoardPost {
            topic: "task:x".into(),
            channel: None,
            body: "b".into(),
            option: None,
            stance: None,
            to: None,
            reads: Vec::new(),
            options: None,
            max_rounds: None,
            kind: None,
        },
        Request::BoardRead {
            topic: "task:x".into(),
            channel: None,
            kind: None,
            round: None,
            after: None,
        },
        Request::BoardTopics { subject: None },
        Request::BoardCheck {
            topic: "task:x".into(),
            channel: "p".into(),
            until: None,
            count: None,
            after: None,
        },
        Request::RoleMap {
            agent_type: "reviewer".into(),
            role: None,
        },
        Request::RoleRotateContainer { keep: None },
        Request::WorkflowShow {
            uid: "task:x".into(),
        },
        Request::WorkflowFire {
            uid: "task:x".into(),
            event: "submit_work".into(),
            reason: None,
            to: None,
            from: None,
            decisions: None,
            design_digest: None,
        },
        Request::WorkflowObserve {
            uid: "task:x".into(),
        },
        Request::WorkflowDeclare {
            uid: "task:x".into(),
            decisions: vec!["security".into()],
        },
        Request::WorkflowApprovals {
            session: None,
            task: None,
            after_row: None,
            limit: None,
        },
        Request::WorkflowWaiting {},
        Request::WorkflowRevisit {
            uid: "task:x".into(),
            approval: 1,
            note: None,
        },
        Request::WorkflowSet {
            uid: "task:x".into(),
            strategy: "autonomous".into(),
        },
        Request::WorkflowDefine {
            name: "mine".into(),
            describe: "Mine.".into(),
            spec: json!({ "graph": "direct" }),
        },
        Request::WorkflowStrategies {},
        Request::WorkflowGraph {
            uid: None,
            strategy: Some("autonomous".into()),
        },
        Request::WorkflowRoles {
            strategy: Some("coordinated".into()),
        },
        Request::WorkflowAgents {},
        Request::WorkflowAgent {
            name: "swarm-implementer".into(),
            packaged: false,
            version: None,
            vars: None,
        },
        Request::WorkflowAgentCopy {
            from: "swarm-implementer".into(),
            packaged: false,
            as_name: None,
            edit: None,
        },
        Request::WorkflowAgentSet {
            name: "swarm-implementer".into(),
            edit: crate::workflows::AgentEdit {
                describe: Some("d".into()),
                ..crate::workflows::AgentEdit::default()
            },
        },
        Request::DesignList {
            repo: None,
            review: true,
            retired: true,
        },
        Request::DesignRetire {
            uid: "design:x".into(),
        },
        Request::DesignRestore {
            uid: "design:x".into(),
        },
        Request::DesignCreate {
            task: None,
            repo: "jkb".into(),
            title: "t".into(),
            body: "b".into(),
            under: Some("design:y".into()),
        },
        Request::DesignMove {
            task: None,
            uid: "design:x".into(),
            under: "design:y".into(),
        },
        Request::DesignSplit {
            task: None,
            uid: "design:x".into(),
            base: "1.AA".into(),
            level: 2,
        },
        Request::DesignCat {
            uid: "design:x".into(),
        },
        Request::DesignExport {
            uid: Some("design:x".into()),
            repo: None,
        },
        Request::DesignTarget {
            uid: "design:x".into(),
            path: "docs/x.md".into(),
        },
        Request::DesignHistory {
            uid: "design:x".into(),
            history: true,
        },
        Request::DesignGrantRecord {
            design: "design:x".into(),
            task: "task:x".into(),
        },
        Request::DesignSources {
            uid: "design:x".into(),
            sources: vec![],
        },
        Request::DesignState {
            uid: "design:x".into(),
            since: None,
        },
        Request::DesignThreads {
            uid: "design:x".into(),
        },
        Request::DesignThreadStart {
            uid: "design:x".into(),
            base: "1.AA".into(),
            find: Some("w".into()),
            occurrence: None,
            start: None,
            end: None,
            text: "t".into(),
        },
        Request::DesignThreadReply {
            thread: "thread:x".into(),
            text: "t".into(),
        },
        Request::DesignThreadResolve {
            thread: "thread:x".into(),
        },
        Request::DesignApproveSelection {
            uid: "design:x".into(),
            base: "1.AA".into(),
            find: None,
            occurrence: None,
            start: Some(0),
            end: Some(1),
        },
        Request::DesignSpans {
            uid: "design:x".into(),
        },
        Request::DesignApply {
            task: None,
            uid: "design:x".into(),
            update: String::new(),
        },
        Request::DesignEdit {
            task: None,
            uid: "design:x".into(),
            base: "0.".into(),
            edit: crate::designs::EditAsk::InsertAfter {
                find: "a".into(),
                occurrence: None,
                text: "b".into(),
            },
        },
        Request::DesignSpan {
            task: None,
            uid: "design:x".into(),
            base: "0.".into(),
            find: "a".into(),
            occurrence: None,
            reviewer: None,
        },
        Request::DesignApprove {
            span: "span:x".into(),
            base: "0.".into(),
        },
        Request::DesignApproveChange {
            span: "span:x".into(),
            change: "1.0".into(),
            base: "0.".into(),
        },
        Request::DesignApproveChanges {
            uid: "design:x".into(),
            base: "0.".into(),
            change: None,
        },
        Request::DesignSendBack {
            span: "span:x".into(),
            change: "1.0".into(),
            base: "0.".into(),
            task: None,
        },
        Request::DesignRequestChanges {
            uid: "design:x".into(),
            base: "0.".into(),
            change: None,
            start: None,
            end: None,
            note: None,
        },
        Request::DesignUndoChange {
            task: None,
            uid: "design:x".into(),
            base: "0.".into(),
            change: None,
            start: Some(0),
            end: Some(1),
            note: None,
        },
        Request::DesignStage {
            span: "span:x".into(),
            step: "step:x".into(),
        },
        Request::DesignPlanCreate {
            uid: "design:x".into(),
            title: "t".into(),
            steps: vec!["s".into()],
        },
        Request::DesignPlanStep {
            plan: "plan:x".into(),
            text: "s".into(),
        },
        Request::DesignPlanSplitStep {
            step: "step:x".into(),
            text: "s".into(),
            uids: vec!["task:x".into()],
            dry_run: false,
        },
        Request::DesignPlan {
            plan: "plan:x".into(),
        },
        Request::DesignPlans {
            uid: "design:x".into(),
            all: false,
        },
        Request::DesignPrompt {
            ask: crate::designs::PromptAsk::Discuss {
                uid: "design:x".into(),
                base: None,
                start: 0,
                end: 1,
            },
        },
        Request::DesignPromptRecord {
            uid: "design:x".into(),
            session: "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
            cwd: "/r".into(),
            launch: "new".into(),
            subject: None,
            quote: None,
            title: "t".into(),
        },
        Request::DesignPrompts {
            uid: Some("design:x".into()),
            repo: None,
        },
        Request::DesignPromptOf {
            session: "s".into(),
        },
        Request::TimelineSessions {},
        Request::TimelineSession {
            session: "s".into(),
            after: None,
            before: None,
            newest: false,
            limit: None,
        },
        Request::TimelineTask {
            uid: "task:x".into(),
            after: None,
        },
        Request::TimelinePlan {
            uid: "plan:x".into(),
        },
        Request::TraceTask {
            uid: "task:x".into(),
        },
        Request::TraceSession {
            session: "s".into(),
        },
        Request::TraceReport { since_ms: 0 },
        Request::TraceStatus {},
        Request::SessionSummary {
            sessions: Vec::new(),
        },
        Request::WorkFloor(jkb_core::work_floor::FloorAsk::default()),
        Request::SessionPulse { pulses: Vec::new() },
        Request::StagingRetire(crate::staging::RetireAsk {
            repo: "r".into(),
            branch: "fleet/old".into(),
            apply: false,
            unrelated: vec!["fleet/old".into()],
        }),
        Request::StagingHistory(crate::staging::HistoryAsk {
            repo: "r".into(),
            trunk: "main".into(),
            branches: Vec::new(),
        }),
        Request::DesignCompact {
            uid: "design:x".into(),
        },
        Request::AttestMint {
            session: "s".into(),
            agent_id: None,
            agent_type: None,
            tool_use_id: "t".into(),
            command_digest: None,
        },
        Request::AttestPark {
            session: "s".into(),
            tool_use_id: "t".into(),
        },
        Request::AttestRelease {
            session: "s".into(),
            agent_id: None,
            tool_use_id: None,
        },
        Request::AttestMayEdit {
            session: "s".into(),
            agent_id: None,
            agent_type: None,
        },
        Request::AttestActive {
            session: "s".into(),
            agent_id: "a".into(),
            agent_type: None,
        },
        Request::TaskClaims { after: None },
        Request::TaskReclaim {
            dead: vec!["box:1".into()],
        },
        Request::KbHealth {},
        Request::TaskStaging {
            repo: "r".into(),
            all: false,
        },
        Request::TaskUnplanned {
            repo: None,
            limit: None,
            of: vec!["u".into()],
        },
        Request::TaskBoard {
            repo: Some("r".into()),
            plan: None,
            no_plan: true,
            step: None,
            strategy: Some("team".into()),
            claimed: Some(crate::tasks::BoardClaimed::Unclaimed),
            settled: true,
            limit: Some(5),
            lane: Some(jkb_core::board::Lane::NoPlan),
            state: Some("waiting".into()),
            offset: 500,
        },
        Request::QueueShow {
            repo: Some("r".into()),
            global: false,
        },
        Request::QueuePrompt {
            repo: None,
            global: true,
        },
        Request::QueuePropose {
            repo: Some("r".into()),
            global: false,
            against: 3,
            entries: vec![crate::queue::ProposedEntry {
                uid: "plan:p".into(),
                reason: "unblocks two plans".into(),
            }],
        },
        Request::QueueAccept {
            repo: Some("r".into()),
            global: false,
            proposal: 4,
        },
        Request::QueueReject {
            repo: None,
            global: true,
            proposal: 4,
        },
        Request::QueuePin {
            repo: Some("r".into()),
            global: false,
            uid: "plan:p".into(),
            expected: 4,
        },
        Request::QueueUnpin {
            repo: Some("r".into()),
            global: false,
            uid: "plan:p".into(),
            expected: 5,
        },
        Request::QueueMove {
            repo: None,
            global: true,
            uid: "plan:p".into(),
            to: 0,
            expected: 6,
        },
        Request::OnboardStatus { repo: "r".into() },
        Request::ItemShow {
            uid: "u".into(),
            preview: None,
        },
        Request::ItemRm {
            uid: "u".into(),
            force: false,
        },
        Request::KbRelated {
            uid: "u".into(),
            edges: Vec::new(),
            depth: 1,
            direction: super::items::Direction::Out,
        },
        Request::KbBlobs {
            contains: None,
            limit: 10,
        },
        Request::KbBlob {
            prefix: "abcd".into(),
        },
        Request::InvRead(super::inv::InvRead::Ls {}),
        Request::InvWrite(super::inv::InvWrite::Promise {
            uid: "u".into(),
            value: 0.5,
        }),
        Request::KbHistory {
            path: "/tmp/x".into(),
            home: String::new(),
        },
        Request::TaskPrFacts { uid: "u".into() },
        Request::NsList { scope: None },
        Request::KbContext { item: 1, n: 1 },
        Request::ViewList {},
        Request::ViewRun {
            name: "v".into(),
            limit: None,
        },
        Request::NsMv {
            from: "a".into(),
            to: "b".into(),
        },
        Request::NsStep {
            path: "a".into(),
            step: Some("step:s".into()),
        },
        Request::TaskOpenInRepo { repo: "r".into() },
        Request::TaskPrRecord {
            uid: "u".into(),
            number: 7,
        },
        Request::TaskPrAbsent {
            uid: "u".into(),
            branch: "b".into(),
            remote_head: None,
        },
        Request::TaskCloseMerged {
            uid: "u".into(),
            merged: super::prs::Merged::Unknown,
            observed: super::prs::Observed {
                live_landing: false,
                resumed_at: None,
                pr: None,
            },
            pr: None,
            head: None,
            dry_run: true,
        },
        Request::ExecRequest(super::exec::ExecAsk {
            target: "host".into(),
            dir: "/w".into(),
            dir_side: "host".into(),
            argv: vec!["ls".into()],
            reason: String::new(),
            pin: None,
            timeout_ms: None,
        }),
        Request::ExecStatus {
            id: "exec-1".into(),
        },
        Request::ExecList {
            state: None,
            session: None,
            after: None,
            newest_first: false,
        },
        Request::ExecDescribe {
            id: "exec-1".into(),
        },
        Request::ExecFollow {
            id: "exec-1".into(),
            after: None,
            max: 10,
        },
        Request::ExecInboxTake {
            session: "s".into(),
            agent_id: None,
            open: false,
            ends_run: false,
        },
        Request::ExecInboxAck {
            session: "s".into(),
            ids: vec!["exec-1".into()],
        },
        Request::ExecInboxDue {
            instance: "h#b".into(),
            max: 10,
        },
        Request::ExecInboxClaim {
            id: "exec-1".into(),
            instance: "h#b".into(),
            lease_ms: 30_000,
        },
        Request::ExecInboxReport {
            id: "exec-1".into(),
            ok: true,
            error: None,
        },
        Request::ExecBegin {
            id: "exec-1".into(),
            recomputed_pin: None,
            repin_base: None,
            runner: "r".into(),
        },
        Request::ExecDecline {
            id: "exec-1".into(),
            note: "n".into(),
        },
        Request::ExecWithdraw {
            id: "exec-1".into(),
        },
        Request::ExecChainRequest(crate::exec::chain::ChainAskWire {
            reason: String::new(),
            steps: Vec::new(),
        }),
        Request::ExecChainStatus {
            id: "exec-chain-1".into(),
        },
        Request::ExecChainList {
            state: None,
            session: None,
            after: None,
            newest_first: false,
        },
        Request::ExecChainApprove {
            id: "exec-chain-1".into(),
            base_sha: None,
            base_pins: Vec::new(),
        },
        Request::ExecChainDecline {
            id: "exec-chain-1".into(),
            note: "n".into(),
        },
        Request::ExecChainWithdraw {
            id: "exec-chain-1".into(),
        },
        Request::ExecChainStop {
            id: "exec-chain-1".into(),
        },
        Request::ExecRefuse {
            id: "exec-1".into(),
            reason: "dir_gone".into(),
        },
        Request::ExecFinish {
            id: "exec-1".into(),
            runner: "r".into(),
            outcome: "exited".into(),
            exit_status: Some(0),
            tail_b64: String::new(),
            total_bytes: 0,
            log_path: None,
            land_result: None,
        },
        Request::ExecOutput {
            id: "exec-1".into(),
            runner: "r".into(),
            chunk_b64: "eA==".into(),
        },
        Request::StagingLand(crate::land::LandAsk {
            repo: "r".into(),
            branch: "b".into(),
            onto: "staging".into(),
            repo_dir: "/home/vscode/repos/r".into(),
            head: "ab".repeat(20),
            timeout_ms: None,
            gate: None,
        }),
        Request::ExecLandDue {
            instance: "box#b1".into(),
            max: 8,
            starting: false,
        },
        Request::ExecLandClaim {
            id: "exec-1".into(),
            instance: "box#b1".into(),
        },
        Request::RepoProtect {
            repo: "r".into(),
            branch: Some("release".into()),
            unprotect: false,
        },
        Request::RepoScrub {
            repo: "r".into(),
            on: Some(true),
        },
        Request::RepoForge {
            repo: "r".into(),
            set: Some(crate::ci_poll::ForgePinAsk {
                forge: "github:o/r".into(),
                repo_id: 1,
                moved: false,
            }),
        },
        Request::RepoLandProfile {
            repo: "r".into(),
            set: Some(serde_json::json!({ "kind": "none" })),
            clear: false,
        },
        Request::RepoForgeShow { repo: "r".into() },
        Request::CheckRecord(jkb_types::check::CheckRunReport {
            repo: "r".into(),
            source: jkb_types::check::CheckSource::Local,
            command: "true".into(),
            cwd: String::new(),
            commit_sha: "ab".repeat(20),
            tree: Some("cd".repeat(20)),
            base: None,
            clean: true,
            outcome: jkb_types::check::CheckOutcome::Pass,
            exit_code: Some(0),
            duration_ms: Some(1),
            steps: None,
            scope: None,
            excerpt: None,
            url: None,
            forge: None,
            artifacts: None,
            run_id: None,
            run_attempt: None,
            task: None,
            started_at: "2026-12-20T09:33:29.789Z".into(),
        }),
        Request::CheckBegin(jkb_types::check::CheckRunHead {
            repo: "r".into(),
            command: "true".into(),
            cwd: String::new(),
            commit_sha: "ab".repeat(20),
            tree: "cd".repeat(20),
            base: None,
            task: None,
            started_at: "2026-12-20T09:33:29.789Z".into(),
            clean_before: true,
        }),
        Request::CheckFinish(jkb_types::check::CheckRunTail {
            outcome: jkb_types::check::CheckOutcome::Pass,
            exit_code: Some(0),
            duration_ms: Some(1),
            steps: None,
            scope: None,
            excerpt: None,
            clean_after: true,
            from_file: false,
        }),
        Request::CheckShow {
            repo: "r".into(),
            commit: Some("ab".repeat(20)),
            tree: None,
        },
        Request::CheckReuse {
            repo: "r".into(),
            tree: "cd".repeat(20),
            command: "true".into(),
            cwd: String::new(),
            base: None,
        },
        Request::CheckWaive {
            id: 1,
            clear: false,
        },
    ]
}

#[test]
fn every_op_names_its_own_wire_tag_and_is_advertised() {
    let samples = samples();
    // OPS against the tags serde actually accepts — read from its unknown-variant error, which lists
    // them all. Without this, a new variant named in `op()` but in neither OPS nor the samples below
    // left every assertion here green: the counts still matched.
    let err = serde_json::from_value::<Request>(json!({ "op": "no.such_op" }))
        .unwrap_err()
        .to_string();
    let accepted: Vec<&str> = err
        .split_once("expected one of ")
        .unwrap_or_else(|| panic!("serde's message changed shape: {err}"))
        .1
        .split(", ")
        .map(|s| s.trim_matches('`'))
        .collect();
    assert_eq!(
        accepted,
        Request::OPS,
        "OPS is every op the wire accepts, in order"
    );
    assert_eq!(
        samples.len(),
        Request::OPS.len(),
        "one sample per advertised op"
    );
    for r in &samples {
        assert_eq!(serde_json::to_value(r).unwrap()["op"], r.op());
        assert!(
            Request::OPS.contains(&r.op()),
            "{} is not advertised",
            r.op()
        );
    }
}

#[test]
fn an_error_code_from_a_newer_peer_decodes_as_unknown() {
    let e: ApiError =
        serde_json::from_value(json!({ "code": "rate_limited", "message": "slow down" })).unwrap();
    assert_eq!(e.code, ErrorCode::Unknown);
}

#[test]
fn a_corrupt_payload_is_reported_with_its_seq() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    call(&b, json!({ "op": "mq.topic_create", "topic": "t" })).unwrap();
    call(
        &b,
        json!({ "op": "mq.group_create", "topic": "t", "group": "g", "from_start": true }),
    )
    .unwrap();
    let Response::Sent { seq } = call(
        &b,
        json!({ "op": "mq.send", "topic": "t", "key": "k", "kind": "a", "payload": 1, "producer": "p" }),
    )
    .unwrap() else {
        panic!("expected Sent")
    };
    db.write_txn("t", move |c, _| {
        c.execute("UPDATE mq_messages SET payload = 'x' WHERE seq = ?1", [seq])?;
        Ok(())
    })
    .unwrap();
    let err = call(
        &b,
        json!({ "op": "mq.poll", "topic": "t", "group": "g", "max": 5 }),
    )
    .unwrap_err();
    assert_eq!((err.code, err.seq), (ErrorCode::CorruptPayload, Some(seq)));
    assert_eq!(serde_json::to_value(&err).unwrap()["seq"], seq);
}

#[test]
fn a_locked_database_is_busy_not_internal() {
    let err = ApiError::from(jkb_core::Error::Sqlite(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(5), // SQLITE_BUSY
        Some("database is locked".to_owned()),
    )));
    assert_eq!(err.code, ErrorCode::Busy);
}

#[test]
fn the_local_backend_serves_the_queue_end_to_end() {
    let b = backend();
    assert_eq!(
        call(
            &b,
            json!({ "op": "mq.topic_create", "topic": "t", "spec": { "max_messages": 50 } })
        )
        .unwrap(),
        Response::Created { created: true }
    );
    assert_eq!(
        call(
            &b,
            json!({ "op": "mq.group_create", "topic": "t", "group": "g", "from_start": true })
        )
        .unwrap(),
        Response::Created { created: true }
    );
    let Response::Sent { seq } = call(
        &b,
        json!({ "op": "mq.send", "topic": "t", "key": "k", "kind": "a.b", "payload": [1, 2], "producer": "p" }),
    )
    .unwrap() else {
        panic!("expected Sent")
    };
    let Response::Messages { messages } = call(
        &b,
        json!({ "op": "mq.poll", "topic": "t", "group": "g", "max": 10 }),
    )
    .unwrap() else {
        panic!("expected Messages")
    };
    assert_eq!(messages.len(), 1);
    assert_eq!(
        (messages[0].seq, &messages[0].payload),
        (seq, &json!([1, 2]))
    );
    assert_eq!(
        call(
            &b,
            json!({ "op": "mq.ack", "topic": "t", "group": "g", "seq": seq })
        )
        .unwrap(),
        Response::Position { position: seq }
    );
    let Response::Topics { topics } = call(&b, json!({ "op": "mq.inspect" })).unwrap() else {
        panic!("expected Topics")
    };
    assert_eq!(
        (topics[0].max_messages, topics[0].groups[0].backlog),
        (50, 0)
    );
    let Response::Messages { messages } =
        call(&b, json!({ "op": "mq.tail", "topic": "t", "limit": 5 })).unwrap()
    else {
        panic!("expected Messages")
    };
    assert_eq!(messages.len(), 1);
    assert!(matches!(
        call(&b, json!({ "op": "mq.compact", "force": true })).unwrap(),
        Response::Compacted {
            topics_compacted: 1,
            ..
        }
    ));
}

#[test]
fn queue_refusals_carry_a_stable_code() {
    let b = backend();
    let err = call(
        &b,
        json!({ "op": "mq.send", "topic": "nope", "key": "k", "kind": "a", "payload": null, "producer": "p" }),
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::NoSuchTopic);
    call(
        &b,
        json!({ "op": "mq.topic_create", "topic": "t", "spec": { "max_messages": 1 } }),
    )
    .unwrap();
    call(&b, json!({ "op": "mq.send", "topic": "t", "key": "k", "kind": "a", "payload": 1, "producer": "p" }))
        .unwrap();
    let full = call(
        &b,
        json!({ "op": "mq.send", "topic": "t", "key": "k", "kind": "a", "payload": 2, "producer": "p" }),
    )
    .unwrap_err();
    assert_eq!(full.code, ErrorCode::QueueFull);
    let err = call(
        &b,
        json!({ "op": "mq.poll", "topic": "t", "group": "ghost", "max": 1 }),
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::NoSuchGroup);
    // The wire form of an error is stable too.
    assert_eq!(serde_json::to_value(&full).unwrap()["code"], "queue_full");
}

#[test]
fn an_omitted_spec_field_takes_the_default() {
    let spec = SpecInput {
        max_messages: Some(3),
        ..SpecInput::default()
    }
    .resolve();
    assert_eq!(spec.max_messages, 3);
    assert_eq!(spec.max_bytes, jkb_core::mq::DEFAULT_MAX_BYTES);
    assert_eq!(spec.group_idle_ms, jkb_core::mq::DEFAULT_GROUP_IDLE_MS);
}

#[test]
fn an_idle_poll_is_answered_without_a_write() {
    // Observed through last_poll_at: the (writing) core poll refreshes it every time, so an unchanged
    // value proves the backend answered the second poll from a read.
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    call(&b, json!({ "op": "mq.topic_create", "topic": "t" })).unwrap();
    call(
        &b,
        json!({ "op": "mq.group_create", "topic": "t", "group": "g" }),
    )
    .unwrap();
    let last_poll = || {
        db.read(|c| {
            Ok(c.query_row("SELECT last_poll_at FROM mq_groups", [], |r| {
                r.get::<_, Option<i64>>(0)
            })?)
        })
        .unwrap()
    };
    call(
        &b,
        json!({ "op": "mq.poll", "topic": "t", "group": "g", "max": 5 }),
    )
    .unwrap();
    let first = last_poll();
    assert!(first.is_some(), "the first poll records itself");
    std::thread::sleep(std::time::Duration::from_millis(5));
    call(
        &b,
        json!({ "op": "mq.poll", "topic": "t", "group": "g", "max": 5 }),
    )
    .unwrap();
    assert_eq!(last_poll(), first, "an idle poll took the write lock");
}

/// The notification ops, served in-process: the wire names of events and effects, the record the
/// sweep reads, and the refusals a container's hook can meet.
#[test]
fn notify_ops_run_the_machine_and_report_what_it_did() {
    let b = backend();
    call(
        &b,
        json!({ "op": "mq.topic_create", "topic": "claude/notify" }),
    )
    .unwrap();
    call(
        &b,
        json!({ "op": "mq.group_create", "topic": "claude/notify", "group": "g" }),
    )
    .unwrap();

    let posted = call(
        &b,
        json!({
            "op": "notify.event", "session": "s1", "event": "needed",
            "message": "Claude needs your permission to use Bash", "cwd": "/w/wt",
            "owner": "4242", "instance": "host"
        }),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&posted).unwrap(),
        json!({
            "result": "notified", "state": "awaiting_tool", "moved": true,
            "effects": ["post", "remember"], "sent": 1
        })
    );

    let Response::Sessions { sessions } =
        call(&b, json!({ "op": "notify.open_sessions" })).unwrap()
    else {
        panic!("expected sessions")
    };
    assert_eq!((sessions.len(), sessions[0].owner.as_str()), (1, "4242"));
    // The derived state crosses the wire: what Code Factory's needs-input dot reads (D53.9).
    assert_eq!(sessions[0].state, "awaiting_tool", "a prompt naming a tool");
    call(
        &b,
        json!({
            "op": "notify.event", "session": "s2", "event": "needed",
            "message": "Claude is waiting for your input"
        }),
    )
    .unwrap();
    let Response::Sessions { sessions } =
        call(&b, json!({ "op": "notify.open_sessions" })).unwrap()
    else {
        panic!("expected sessions")
    };
    let idle = sessions.iter().find(|s| s.session == "s2").unwrap();
    assert_eq!(
        serde_json::to_value(idle).unwrap()["state"],
        "awaiting_user",
        "the idle prompt, as the wire spells it"
    );

    // A mismatched tool does not move it; the refusal says why.
    let Response::Notified { moved, refusal, .. } = call(
        &b,
        json!({ "op": "notify.event", "session": "s1", "event": "tool_finished", "tool": "Read" }),
    )
    .unwrap() else {
        panic!("expected notified")
    };
    assert!(!moved);
    assert!(refusal.is_some());

    let Response::Notified { effects, .. } = call(
        &b,
        json!({ "op": "notify.gone", "session": "s1", "owner": "4242", "instance": "host" }),
    )
    .unwrap() else {
        panic!("expected notified")
    };
    assert_eq!(effects, ["withdraw", "forget"]);

    // `session_gone` is not a hook event on the wire, and a malformed session is `invalid`.
    assert!(serde_json::from_value::<Request>(
        json!({ "op": "notify.event", "session": "s1", "event": "session_gone" })
    )
    .is_err());
    let err = call(
        &b,
        json!({ "op": "notify.event", "session": "../x", "event": "needed" }),
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Invalid);
}

/// The main agent's prompt and its turn's end are recorded as the session's turn — what keeps an
/// autonomy nudge out of a turn in progress — and nothing else is: a tool call, a notification and
/// a subagent's run write no turn.
#[test]
fn a_prompt_and_a_turn_s_end_record_the_turn_and_nothing_else_does() {
    let b = backend();
    let turn = |b: &LocalBackend| {
        b.db.read(|c| {
            Ok(c.query_row(
                "SELECT prompt_at, stop_at FROM claude_session_turns WHERE session = 's1'",
                [],
                |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?)),
            )
            .ok())
        })
        .unwrap()
    };
    call(
        &b,
        json!({ "op": "mq.topic_create", "topic": "claude/notify" }),
    )
    .unwrap();
    for event in [
        json!({ "op": "notify.event", "session": "s1", "event": "tool_finished", "tool": "Bash" }),
        json!({ "op": "notify.event", "session": "s1", "event": "needed",
                "message": "Claude needs your permission to use Bash" }),
        json!({ "op": "exec.inbox.take", "session": "s1", "agent_id": "ag1", "open": false }),
        json!({ "op": "exec.inbox.take", "session": "s1", "agent_id": "ag1", "ends_run": true }),
    ] {
        call(&b, event).unwrap();
    }
    assert_eq!(turn(&b), None, "no turn from a tool call or a subagent");
    call(
        &b,
        json!({ "op": "notify.event", "session": "s1", "event": "user_acted" }),
    )
    .unwrap();
    let (prompt, stop) = turn(&b).unwrap();
    assert!(prompt.is_some() && stop.is_none(), "the turn is open");
    // A tool-less notification that can come mid-turn says nothing of the turn.
    call(
        &b,
        json!({ "op": "notify.event", "session": "s1", "event": "needed",
                "message": "An MCP server is asking for input" }),
    )
    .unwrap();
    assert_eq!(turn(&b).unwrap().1, None, "still open");
    // An interrupted turn fires no `Stop`: the idle prompt that follows closes it.
    call(
        &b,
        json!({ "op": "notify.event", "session": "s1", "event": "needed",
                "message": "Claude is waiting for your input" }),
    )
    .unwrap();
    let (prompt, stop) = turn(&b).unwrap();
    assert!(
        stop >= prompt && stop.is_some(),
        "the idle prompt closed it"
    );
    call(
        &b,
        json!({ "op": "notify.event", "session": "s1", "event": "user_acted" }),
    )
    .unwrap();
    call(
        &b,
        json!({ "op": "notify.event", "session": "s1", "event": "turn_ended" }),
    )
    .unwrap();
    let (prompt, stop) = turn(&b).unwrap();
    assert!(stop >= prompt && stop.is_some(), "the turn ended");
}

/// A consumer leaving for good (Code Factory on quit, D53.9) removes its group, so what it never
/// read stops holding the topic; leaving twice is not an error.
#[test]
fn a_group_delete_removes_the_group_and_is_idempotent() {
    let b = backend();
    call(&b, json!({ "op": "mq.topic_create", "topic": "t" })).unwrap();
    call(
        &b,
        json!({ "op": "mq.group_create", "topic": "t", "group": "code-factory" }),
    )
    .unwrap();
    let deleted = call(
        &b,
        json!({ "op": "mq.group_delete", "topic": "t", "group": "code-factory" }),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&deleted).unwrap(),
        json!({ "result": "group_deleted", "deleted": true })
    );
    assert!(!deleted.announces_a_send());
    assert_eq!(
        call(
            &b,
            json!({ "op": "mq.group_delete", "topic": "t", "group": "code-factory" }),
        )
        .unwrap(),
        Response::GroupDeleted { deleted: false }
    );
    let err = call(
        &b,
        json!({ "op": "mq.poll", "topic": "t", "group": "code-factory", "max": 1 }),
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::NoSuchGroup);
}

#[test]
fn only_an_answer_that_sent_something_wakes_subscribers() {
    let b = backend();
    call(
        &b,
        json!({ "op": "mq.topic_create", "topic": "claude/notify" }),
    )
    .unwrap();
    let absent = call(
        &b,
        json!({ "op": "notify.event", "session": "s", "event": "tool_finished", "tool": "Bash" }),
    )
    .unwrap();
    assert!(
        !absent.announces_a_send(),
        "the commonest event there is — a tool finishing with nothing on screen — sends nothing: {absent:?}"
    );
    call(
        &b,
        json!({ "op": "mq.group_create", "topic": "claude/notify", "group": "g" }),
    )
    .unwrap();
    let swept = call(
        &b,
        json!({ "op": "notify.event", "session": "s", "event": "turn_ended" }),
    )
    .unwrap();
    assert!(swept.announces_a_send(), "{swept:?}");
    let sent = call(
        &b,
        json!({ "op": "mq.send", "topic": "claude/notify", "key": "k", "kind": "k", "payload": 1, "producer": "p" }),
    )
    .unwrap();
    assert!(sent.announces_a_send());
    assert!(!call(&b, json!({ "op": "notify.open_sessions" }))
        .unwrap()
        .announces_a_send());
    assert!(!call(&b, json!({ "op": "mq.inspect" }))
        .unwrap()
        .announces_a_send());
}

// ---- the agent read set (tasks S6.1) ----

/// A database with a mount at `/Users/u/repos/jkb` → `repos/jkb`, a document under it holding two
/// lines that say "needle", and a task `task:parent` under `tasks/repos/jkb` with one open subtask.
fn read_fixture() -> LocalBackend {
    use jkb_core::{item, mount, ns, placement, task};
    use jkb_types::{ConflictPolicy, PlacementRole, SyncMode};
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        let repo = ns::ensure(c, m, "repos/jkb")?;
        mount::create(
            c,
            m,
            repo,
            "file:///Users/u/repos/jkb",
            SyncMode::Bidirectional,
            "document",
            None,
            None,
            ConflictPolicy::Manual,
        )?;
        let doc = item::upsert(
            c,
            m,
            &item::NewItem {
                uid: "doc:a".into(),
                kind: "document".into(),
                content: Some("title\nthe needle here\nnothing\nNEEDLE again".into()),
                content_hash: None,
                mime: None,
            },
        )?;
        placement::place(c, m, doc, repo, PlacementRole::Primary, 0)?;
        let mut parent =
            task::NewTask::new("task:parent", "Parent task\nbody", Under::inbox_of("t"));
        parent.home = "tasks/repos/jkb".into();
        let parent = task::create(c, m, &parent)?;
        let mut child = task::NewTask::new("task:child", "Child task", Under::inbox_of("t"));
        child.home = "tasks/repos/jkb".into();
        let child = task::create(c, m, &child)?;
        task::add_subtask(c, m, parent, child)
    })
    .unwrap();
    LocalBackend::new(db)
}

#[test]
fn a_container_directory_finds_the_mount_the_host_recorded() {
    let b = read_fixture();
    let found =
        b.db.read(|c| {
            super::kb::ambient(
                c,
                "/home/vscode/repos/jkb/crates",
                "/home/vscode",
                Some(std::path::Path::new("/Users/u")),
            )
        })
        .unwrap();
    assert_eq!(found.as_deref(), Some("repos/jkb"));
    // Through the op, in one process: the client's home is this process's, so nothing is re-rooted
    // and the host's own path is what matches.
    let home = std::env::var("HOME").unwrap_or_default();
    let r = call(
        &b,
        json!({ "op": "kb.ambient", "cwd": "/Users/u/repos/jkb", "home": home }),
    )
    .unwrap();
    assert_eq!(
        r,
        Response::Ambient {
            namespace: Some("repos/jkb".into())
        }
    );
}

#[test]
fn a_search_that_would_embed_is_refused_by_a_backend_with_no_embedder() {
    let b = read_fixture();
    for route in ["vector", "hybrid"] {
        let e = call(
            &b,
            json!({ "op": "kb.search", "dsl": "needle", "route": route, "limit": 5 }),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unsupported, "{route}: {e:?}");
    }
    let e = call(
        &b,
        json!({ "op": "kb.search", "dsl": "needle", "route": "hybrid", "limit": usize::MAX }),
    )
    .unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Invalid,
        "a limit the fusion would overflow on: {e:?}"
    );
    let Response::SearchHits { hits, .. } = call(
        &b,
        json!({ "op": "kb.search", "dsl": "needle", "route": "fts", "limit": 5 }),
    )
    .unwrap() else {
        panic!("a search answers with hits")
    };
    assert_eq!(
        hits.iter()
            .filter_map(|h| h.row.as_ref().map(|r| r.uid.as_str()))
            .collect::<Vec<_>>(),
        ["doc:a"],
        "FTS needs no embedder"
    );
}

#[test]
fn grep_answers_with_the_matching_lines_and_cat_with_the_body() {
    let b = read_fixture();
    let grep = |q: serde_json::Value| match call(&b, q).unwrap() {
        Response::GrepHits { answer } => answer,
        other => panic!("grep answers with hits: {other:?}"),
    };
    let answer = grep(
        json!({ "op": "kb.grep", "pattern": "needle", "scope": "repos/jkb", "ignore_case": true }),
    );
    let hits = &answer.hits;
    assert_eq!((hits.len(), answer.count, answer.truncated), (1, 1, false));
    assert_eq!(
        hits[0]
            .lines
            .iter()
            .map(|l| (l.line, l.text.as_str()))
            .collect::<Vec<_>>(),
        [(2, "the needle here"), (4, "NEEDLE again")]
    );
    let answer = grep(json!({ "op": "kb.grep", "pattern": "needle", "scope": "tasks" }));
    assert!(
        answer.hits.is_empty() && answer.count == 0,
        "the scope is honoured"
    );
    let names = grep(json!({ "op": "kb.grep", "pattern": "needle", "mode": "names" }));
    assert_eq!(names.count, 1);
    assert!(names.hits[0].lines.is_empty(), "names carry no lines");
    let count = grep(json!({ "op": "kb.grep", "pattern": "needle", "mode": "count" }));
    assert_eq!(
        (count.count, count.hits.len()),
        (1, 0),
        "a count carries no hits"
    );
    let e = call(&b, json!({ "op": "kb.grep", "pattern": "" })).unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Invalid,
        "an empty pattern matches every line: {e:?}"
    );

    assert_eq!(
        call(&b, json!({ "op": "kb.cat", "uid": "doc:a" })).unwrap(),
        Response::Content {
            content: "title\nthe needle here\nnothing\nNEEDLE again".into()
        }
    );
    let e = call(&b, json!({ "op": "kb.cat", "uid": "doc:nope" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(e.message.contains("no item with uid `doc:nope`"), "{e:?}");
}

#[test]
fn a_query_scopes_by_default_only_when_it_names_no_scope_and_counts_past_its_limit() {
    let b = read_fixture();
    let uids = |r: Response| match r {
        Response::Items { items, .. } => items.into_iter().map(|i| i.uid).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        uids(
            call(
                &b,
                json!({ "op": "kb.query", "dsl": "", "default_scope": "repos/jkb" })
            )
            .unwrap()
        ),
        ["doc:a"]
    );
    let mut named = uids(
        call(
            &b,
            json!({ "op": "kb.query", "dsl": "ns:tasks/**", "default_scope": "repos/jkb" }),
        )
        .unwrap(),
    );
    named.sort();
    assert_eq!(named, ["task:child", "task:parent"], "a named scope wins");
    assert_eq!(
        call(
            &b,
            json!({ "op": "kb.query", "dsl": "kind:task", "limit": 1, "count": true }),
        )
        .unwrap(),
        Response::Count { count: 2 }
    );
    let e = call(&b, json!({ "op": "kb.query", "dsl": "ns:" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "a malformed query: {e:?}");
}

#[test]
fn a_task_shows_with_its_subtasks_and_holds_the_parent_off_the_frontier() {
    let b = read_fixture();
    let Response::Task { task, .. } =
        call(&b, json!({ "op": "task.show", "uid": "parent" })).unwrap()
    else {
        panic!("task.show answers with a task")
    };
    assert_eq!(task.item.uid, "task:parent", "a bare slug resolves");
    assert_eq!(task.item.namespace.as_deref(), Some("tasks/repos/jkb"));
    assert_eq!(
        task.subtasks
            .iter()
            .map(|s| s.uid.as_str())
            .collect::<Vec<_>>(),
        ["task:child"]
    );
    let e = call(&b, json!({ "op": "task.show", "uid": "nope" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);

    let Response::Items { items, .. } = call(
        &b,
        json!({ "op": "task.ready", "dsl": "", "default_scope": "tasks/repos/jkb" }),
    )
    .unwrap() else {
        panic!("task.ready answers with items")
    };
    assert_eq!(
        items.iter().map(|i| i.uid.as_str()).collect::<Vec<_>>(),
        ["task:child"]
    );

    let Response::Children { children, .. } =
        call(&b, json!({ "op": "task.subtasks", "uid": "parent" })).unwrap()
    else {
        panic!("task.subtasks answers with children")
    };
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].reference, "task:child");
}

/// A listed item whose content is only whitespace is labelled by its uid, not served as a blank row.
#[test]
fn a_whitespace_only_item_is_listed_under_its_uid() {
    use jkb_core::{item, ns, placement};
    use jkb_types::PlacementRole;
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        let at = ns::ensure(c, m, "notes")?;
        let id = item::upsert(
            c,
            m,
            &item::NewItem {
                uid: "note:blank".into(),
                kind: "note".into(),
                content: Some("  \n\t\n ".into()),
                content_hash: None,
                mime: None,
            },
        )?;
        placement::place(c, m, id, at, PlacementRole::Primary, 0)
    })
    .unwrap();
    let b = LocalBackend::new(db);
    let Response::Listing { rows, .. } =
        call(&b, json!({ "op": "kb.ls", "path": "notes" })).unwrap()
    else {
        panic!("kb.ls answers with a listing")
    };
    assert_eq!(
        rows.iter()
            .map(|r| (r.child.reference.as_str(), r.child.label.as_str()))
            .collect::<Vec<_>>(),
        [("note:blank", "note:blank")]
    );
}

#[test]
fn ls_and_tree_list_the_same_children() {
    let b = read_fixture();
    let Response::Listing { rows, .. } = call(
        &b,
        json!({ "op": "kb.ls", "path": "repos", "recursive": true }),
    )
    .unwrap() else {
        panic!("kb.ls answers with a listing")
    };
    assert_eq!(
        rows.iter()
            .map(|r| (r.parent.as_deref(), r.child.reference.as_str()))
            .collect::<Vec<_>>(),
        [(Some("repos"), "repos/jkb"), (Some("repos/jkb"), "doc:a")]
    );
    let Response::Tree { nodes, .. } = call(
        &b,
        json!({ "op": "kb.tree", "path": "tasks/repos", "depth": 4 }),
    )
    .unwrap() else {
        panic!("kb.tree answers with nodes")
    };
    let jkb = &nodes[0];
    assert_eq!(jkb.child.reference, "tasks/repos/jkb");
    let parent = &jkb.children[0];
    assert_eq!(
        (parent.child.subtask_count, parent.child.open_subtask_count),
        (Some(1), Some(1))
    );
    assert_eq!(
        parent.children[0].child.reference, "task:child",
        "a tree descends into a container, not only a namespace"
    );
    assert!(
        serde_json::from_value::<Request>(json!({ "op": "kb.ls", "path": "x", "depth": 1 }))
            .is_err(),
        "an unknown field on a read is refused like any other"
    );
}

#[test]
fn a_search_score_crosses_the_wire_exactly() {
    // Measured: without serde_json's `float_roundtrip`, 59,200 of 400,000 random finite f64s parsed
    // back one ulp off — this one among them — so a score the daemon sent printed differently from
    // the host's. The workspace enables the feature; this pins that it stays enabled.
    let score = 1.071_566_039_146_582_6e-75_f64;
    let hit = super::kb::SearchHit {
        item: 1,
        row: None,
        route: "fts".to_owned(),
        score,
        distance: Some(0.123_456_79),
        namespace: None,
        source_document: None,
        context: Vec::new(),
    };
    let wire = serde_json::to_string(&Response::SearchHits {
        hits: vec![hit.clone()],
        truncated: false,
        orphan_vectors: super::kb::OrphanVectors::default(),
    })
    .unwrap();
    let Response::SearchHits { hits, .. } = serde_json::from_str(&wire).unwrap() else {
        panic!("round-trips as search hits")
    };
    assert_eq!(hits[0].score.to_bits(), score.to_bits(), "{wire}");
    assert_eq!(hits[0], hit);
}

/// A constant dim-16 embedder, so a vector search runs without a model.
struct Dim16;

impl jkb_types::Embedder for Dim16 {
    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "fake"
    }
    fn dim(&self) -> usize {
        16
    }
    fn embed(&self, _text: &str) -> jkb_types::Result<Vec<f32>> {
        Ok(vec![0.25; 16])
    }
    fn health_check(&self) -> jkb_types::Result<()> {
        Ok(())
    }
    fn resolved_version(&self) -> jkb_types::Result<Option<String>> {
        Ok(Some("fake:v1".to_owned()))
    }
}

/// `kb.search` carries the orphan vector rows its scan dropped out to the client — the only way a
/// caller can learn the table needs `jkb index --sweep`, since the dropped rows never reach the
/// hits — and sends nothing for them on a clean table, so a client older than the field and a
/// newer one read the same answer there.
#[test]
fn a_search_reports_the_orphan_vectors_it_dropped() {
    use jkb_index::VectorIndexer;
    let embedder: std::sync::Arc<dyn jkb_types::Embedder + Send + Sync> =
        std::sync::Arc::new(Dim16);
    let db = Db::open_in_memory_with(&[jkb_index::register], jkb_core::EXTENSIONS).unwrap();
    let vector = VectorIndexer::new(embedder.clone());
    db.write_txn("test", move |c, m| {
        vector.ensure_ready(c).unwrap();
        for n in 0..3 {
            let id = jkb_core::item::upsert(
                c,
                m,
                &jkb_core::item::NewItem {
                    uid: format!("note:{n}"),
                    kind: "note".into(),
                    content: Some(format!("live note {n}")),
                    content_hash: None,
                    mime: None,
                },
            )?;
            // Opposite the query, so the orphans planted below rank ahead of every live row.
            vector.upsert_vector(c, id, 0, &[-0.25; 16]).unwrap();
        }
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db.clone()).with_embedder(embedder);
    let search = |b: &LocalBackend| {
        let wire = serde_json::to_value(
            call(
                b,
                json!({ "op": "kb.search", "dsl": "~\"note\"", "route": "vector", "limit": 3 }),
            )
            .unwrap(),
        )
        .unwrap();
        let Response::SearchHits {
            hits,
            orphan_vectors,
            ..
        } = serde_json::from_value(wire.clone()).unwrap()
        else {
            panic!("a search answers with hits: {wire}")
        };
        (hits.len(), orphan_vectors, wire)
    };

    let (found, clean, wire) = search(&b);
    assert_eq!(found, 3);
    assert_eq!(clean.dropped, 0, "{wire}");
    assert!(!clean.needs_sweep());
    assert!(
        wire.get("orphan_vectors").is_none(),
        "nothing on the wire for a clean table: {wire}"
    );

    // What a store ingested before the vector GC trigger and then undone carries.
    db.write_txn("test", |c, _m| {
        let bytes: Vec<u8> = [0.25f32; 16].iter().flat_map(|f| f.to_le_bytes()).collect();
        let mut insert =
            c.prepare_cached("INSERT INTO vec_items_16(item_id, embedding) VALUES (?1, ?2)")?;
        for orphan in 900_000..900_030_i64 {
            insert.execute(rusqlite::params![orphan, bytes])?;
        }
        Ok(())
    })
    .unwrap();
    let (found, dirty, wire) = search(&b);
    assert_eq!(found, 3, "the live notes are still found");
    assert_eq!(dirty.dropped, 30, "{wire}");
    assert_eq!(dirty.scanned, 33, "{wire}");
    assert!(dirty.needs_sweep());
    assert_eq!(wire["orphan_vectors"]["dropped"], 30, "{wire}");
}

/// The sweep hint's threshold: at least one scanned row in four an orphan, and never on none.
#[test]
fn the_sweep_hint_fires_from_a_quarter_of_the_scan() {
    use super::kb::OrphanVectors;
    let o = |dropped, scanned| OrphanVectors { dropped, scanned };
    assert!(!o(0, 0).needs_sweep());
    assert!(!o(0, 100).needs_sweep());
    assert!(!o(24, 100).needs_sweep());
    assert!(o(25, 100).needs_sweep());
    assert!(o(100, 100).needs_sweep());
    // An answer from a server that predates the field reads as clean.
    let old: Response =
        serde_json::from_value(json!({ "result": "search_hits", "hits": [] })).unwrap();
    assert_eq!(
        old,
        Response::SearchHits {
            hits: Vec::new(),
            truncated: false,
            orphan_vectors: OrphanVectors::default(),
        }
    );
}

/// Items and namespaces for the tree guards: `new(uid)` is a document with one chunk, so it expands.
fn expanding_document(
    c: &rusqlite::Connection,
    m: &jkb_core::WriteMeta,
    uid: &str,
) -> jkb_core::Result<jkb_types::ItemId> {
    use jkb_core::item;
    let new = |uid: String, kind: &str| item::NewItem {
        content: Some(uid.clone()),
        uid,
        kind: kind.into(),
        content_hash: None,
        mime: None,
    };
    let doc = item::upsert(c, m, &new(uid.to_owned(), "document"))?;
    let chunk = item::upsert(c, m, &new(format!("{uid}#0"), "chunk"))?;
    jkb_core::edge::link(c, m, chunk, doc, jkb_types::EdgeType::DerivedFrom, None)?;
    Ok(doc)
}

fn count(nodes: &[super::kb::TreeNode]) -> usize {
    nodes.iter().map(|n| 1 + count(&n.children)).sum()
}

fn tree_of(b: &LocalBackend, path: &str) -> Vec<super::kb::TreeNode> {
    match call(b, json!({ "op": "kb.tree", "path": path })).unwrap() {
        Response::Tree { nodes, .. } => nodes,
        other => panic!("kb.tree answers with nodes: {other:?}"),
    }
}

#[test]
fn a_tree_does_not_descend_into_a_node_that_lists_its_own_ancestor() {
    use jkb_core::{ns, placement};
    use jkb_types::PlacementRole;
    // Namespaces `a` and `b`, and documents with those uids placed in both: listing either document by
    // its reference lists a namespace holding both again. Measured before the fix: without the ancestor
    // check this walked to the depth cap with a fan-out of two at every level.
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        let spaces = [ns::ensure(c, m, "a")?, ns::ensure(c, m, "b")?];
        for uid in ["a", "b"] {
            let doc = expanding_document(c, m, uid)?;
            for (i, space) in spaces.iter().enumerate() {
                placement::place(
                    c,
                    m,
                    doc,
                    *space,
                    PlacementRole::Reference,
                    i64::try_from(i).unwrap(),
                )?;
            }
        }
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db);
    // Counted, not timed: the walk runs on the `Db`'s own thread, and the count is read there. A 5 s
    // bound here would fail on a loaded machine rather than on the walk.
    b.db.read(|_| {
        super::kb::LEVELS_LISTED.set(0);
        Ok(())
    })
    .unwrap();
    let nodes = tree_of(&b, "a");
    let listed = b.db.read(|_| Ok(super::kb::LEVELS_LISTED.get())).unwrap();
    // One level for `a`, and one for document `b` under it (which lists namespace `b`); every other
    // node names an ancestor and is not descended into. Two, where the walk without the check
    // listed a level per node to the node cap.
    assert_eq!(
        listed,
        2,
        "levels listed; {} nodes: {nodes:#?}",
        count(&nodes)
    );
    assert!(count(&nodes) <= 6, "{} nodes: {nodes:#?}", count(&nodes));
}

#[test]
fn a_tree_stops_at_its_node_cap_and_says_so() {
    use jkb_core::ns;
    // More child namespaces than the cap, each with a namespace of its own under it.
    let db = Db::open_in_memory().unwrap();
    let width = super::kb::MAX_TREE_NODES + 50;
    db.write_txn("t", move |c, m| {
        for i in 0..width {
            ns::ensure(c, m, &format!("w/{i:05}/x"))?;
        }
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db);
    let Response::Tree {
        nodes,
        truncated,
        at_node_cap,
    } = call(&b, json!({ "op": "kb.tree", "path": "w" })).unwrap()
    else {
        panic!("kb.tree answers with nodes")
    };
    assert!(
        truncated && at_node_cap,
        "cut, and by the cap rather than the budget"
    );
    assert_eq!(
        count(&nodes),
        super::kb::MAX_TREE_NODES,
        "the cap counts every node listed, siblings included"
    );
}

#[test]
fn a_tree_at_the_depth_cap_decodes_through_the_wire() {
    use jkb_core::ns;
    // Each tree level is two levels of JSON nesting and serde_json refuses past 128; a cap above it
    // printed on the host and failed to decode through the daemon.
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        ns::ensure(c, m, &vec!["d"; super::kb::MAX_TREE_DEPTH + 10].join("/"))?;
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db);
    let response = call(&b, json!({ "op": "kb.tree", "path": "d" })).unwrap();
    let Response::Tree { nodes, .. } = &response else {
        panic!("kb.tree answers with nodes")
    };
    let mut depth = 0;
    let mut level = nodes;
    while let Some(first) = level.first() {
        depth += 1;
        level = &first.children;
    }
    assert_eq!(depth, super::kb::MAX_TREE_DEPTH + 1, "the cap ends it");
    let wire = serde_json::to_string(&response).unwrap();
    let back: Response = serde_json::from_str(&wire).expect("a capped tree decodes");
    assert_eq!(back, response);
}

#[test]
fn a_search_asking_for_a_whole_document_of_context_is_refused() {
    let b = read_fixture();
    let e = call(
        &b,
        json!({ "op": "kb.search", "dsl": "needle", "route": "fts", "limit": 5,
                "context": super::kb::MAX_SEARCH_CONTEXT + 1 }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(call(
        &b,
        json!({ "op": "kb.search", "dsl": "needle", "route": "fts", "limit": 5,
                "context": super::kb::MAX_SEARCH_CONTEXT }),
    )
    .is_ok());
}

#[test]
#[allow(clippy::too_many_lines)] // one fixture and one loop over every listing read
fn every_listing_read_stays_within_its_budget_and_says_when_it_was_cut() {
    const BUDGET: usize = 4096;
    use jkb_core::{item, ns, placement, task};
    use jkb_types::PlacementRole;
    // Enough of everything that each read's full answer is well over the budget: many items, a
    // document of many short matching lines (the grep answer whose per-line JSON outweighs its text),
    // documents with bodies large enough that one search hit's context is over it on its own, and a
    // task with many subtasks.
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        let space = ns::ensure(c, m, "big")?;
        for i in 0..200 {
            let doc = item::upsert(
                c,
                m,
                &item::NewItem {
                    uid: format!("doc:{i:03}"),
                    kind: "document".into(),
                    content: Some(format!("needle {i}\n{}", "x\n".repeat(3000))),
                    content_hash: None,
                    mime: None,
                },
            )?;
            placement::place(c, m, doc, space, PlacementRole::Primary, i)?;
        }
        let mut parent = task::NewTask::new("task:big", "Big", Under::inbox_of("t"));
        parent.home = "big".into();
        let parent = task::create(c, m, &parent)?;
        for i in 0..200 {
            let mut child = task::NewTask::new(
                format!("task:sub-{i:03}"),
                format!("sub {i}"),
                Under::inbox_of("t"),
            );
            child.home = "big".into();
            let child = task::create(c, m, &child)?;
            task::add_subtask(c, m, parent, child)?;
        }
        Ok(())
    })
    .unwrap();
    // A history long enough to cut: each claim and release is a transition.
    let host = LocalBackend::new(db.clone());
    for round in 0..40 {
        let owner = format!("agent:{round}");
        call(
            &host,
            json!({ "op": "task.claim", "uid": "big", "owner": owner }),
        )
        .unwrap();
        call(
            &host,
            json!({ "op": "task.set", "uid": "big", "status": "open" }),
        )
        .unwrap();
        call(
            &host,
            json!({ "op": "task.release", "uid": "big", "owner": owner }),
        )
        .unwrap();
    }
    let b = LocalBackend::new(db).with_read_budget(BUDGET);
    for request in [
        json!({ "op": "kb.query", "dsl": "" }),
        json!({ "op": "kb.query", "dsl": "", "order": "updated_desc" }),
        json!({ "op": "task.ready", "dsl": "" }),
        json!({ "op": "kb.ls", "path": "big", "recursive": true, "all": true }),
        json!({ "op": "kb.tree", "path": "big", "all": true }),
        json!({ "op": "kb.grep", "pattern": "x" }),
        json!({ "op": "kb.grep", "pattern": "needle", "mode": "names" }),
        json!({ "op": "kb.search", "dsl": "needle", "route": "fts", "limit": 100, "context": 0 }),
        json!({ "op": "task.show", "uid": "big" }),
        json!({ "op": "task.subtasks", "uid": "big" }),
        json!({ "op": "task.why", "uid": "big" }),
    ] {
        let response = call(&b, request.clone()).unwrap();
        let wire = serde_json::to_string(&response).unwrap();
        // A task's place in its plan is part of the task itself, which `task.show` does not charge.
        let place = match &response {
            Response::Task { task, .. } => json!({ "place": task.place }).to_string().len(),
            _ => 0,
        };
        // The budget counts what the rows serialize to; the envelope around them is not charged.
        assert!(
            wire.len() <= BUDGET + 256 + place,
            "{request}: {} bytes over a {BUDGET}-byte budget",
            wire.len()
        );
        let v: serde_json::Value = serde_json::from_str(&wire).unwrap();
        assert_eq!(
            v["truncated"], true,
            "{request}: cut, and says so: {wire:.300}"
        );
        // A budget cut is not the node cap's: the CLI tells them apart, and only the budget's is
        // lifted on the host.
        assert!(
            v.get("at_node_cap").is_none(),
            "{request}: a budget cut named as the node cap: {wire:.300}"
        );
    }
    let Response::GrepHits { answer } =
        call(&b, json!({ "op": "kb.grep", "pattern": "needle" })).unwrap()
    else {
        panic!("grep answers with hits")
    };
    assert_eq!(answer.count, 200, "counting goes on past the budget");
    // Unbounded, the same reads are whole.
    let whole = LocalBackend::new(b.db.clone());
    let Response::Items { items, truncated } =
        call(&whole, json!({ "op": "kb.query", "dsl": "kind:document" })).unwrap()
    else {
        panic!("kb.query answers with items")
    };
    assert_eq!((items.len(), truncated), (200, false));
}

#[test]
fn recent_orders_and_limits_on_the_server() {
    let b = read_fixture();
    // Touch the task created last, so the newest is not also the lowest id — by id, `doc:a` is first.
    std::thread::sleep(std::time::Duration::from_millis(5));
    b.db.write_txn("t", |c, m| {
        let id = jkb_core::item::id_for_uid(c, "task:child")?.unwrap();
        jkb_core::item::set_content(c, m, id, "fresh", None)
    })
    .unwrap();
    let Response::Items { items, .. } = call(
        &b,
        json!({ "op": "kb.query", "dsl": "", "limit": 1, "order": "updated_desc" }),
    )
    .unwrap() else {
        panic!("kb.query answers with items")
    };
    assert_eq!(
        items.iter().map(|i| i.uid.as_str()).collect::<Vec<_>>(),
        ["task:child"]
    );
}

#[test]
fn a_task_s_subtasks_carry_their_titles_not_their_bodies() {
    let b = read_fixture();
    b.db.write_txn("t", |c, m| {
        let id = jkb_core::item::id_for_uid(c, "task:child")?.unwrap();
        jkb_core::item::set_content(c, m, id, "\n\nChild title\nand a long body", None)
    })
    .unwrap();
    let Response::Task { task, .. } =
        call(&b, json!({ "op": "task.show", "uid": "parent" })).unwrap()
    else {
        panic!("task.show answers with a task")
    };
    assert_eq!(task.subtasks[0].title, "Child title");
}

/// A `Db`'s thread held inside a read until [`Held::release`]: what proves an op does not wait on that
/// connection is the op answering while it is still held — an ordering, not a duration.
struct Held(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<bool>);

/// How long a hold waits for its release before letting go by itself. Only a hang guard: an op that
/// wrongly waits on the held connection runs once it lets go, and [`Held::release`] reports that it
/// was not released — the assertion is that, never the time an op took.
const HANG_GUARD: std::time::Duration = std::time::Duration::from_mins(1);

impl Held {
    /// Hold `db`'s thread, returning once the hold is in place.
    fn hold(db: &Db) -> Self {
        let db = db.clone();
        let (held, holding) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            db.read(move |_| {
                held.send(()).unwrap();
                Ok(released.recv_timeout(HANG_GUARD).is_ok())
            })
            .unwrap()
        });
        holding.recv().unwrap();
        Self(release, thread)
    }

    /// Let go: whether the hold was still in place, i.e. had not let go by itself because whatever ran
    /// in the meantime was waiting on it.
    fn release(self) -> bool {
        // Fails only when the hold already let go and dropped its end — which the join reports.
        let _ = self.0.send(());
        self.1.join().unwrap()
    }
}

#[test]
fn a_long_read_on_the_reader_does_not_hold_up_a_write() {
    // `Db` runs every call on one thread. Measured before `with_reader`: a read holding it made a
    // `notify.event` wait for the whole read — past the notification hook's 1 s budget.
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    let b = LocalBackend::new(db.clone()).with_reader(db.reader().unwrap());
    call(
        &b,
        json!({ "op": "mq.topic_create", "topic": "claude/notify" }),
    )
    .unwrap();
    // The write is issued while the reader is held and must answer before the hold is let go.
    let read = Held::hold(&b.reads);
    call(
        &b,
        json!({ "op": "notify.event", "session": "s", "event": "needed" }),
    )
    .unwrap();
    assert!(read.release(), "a write waited behind a read");

    // And the reader cannot write.
    let e = b
        .reads
        .write_txn("t", |c, _| {
            c.execute("DELETE FROM notify_sessions", [])?;
            Ok(())
        })
        .unwrap_err();
    assert!(e.to_string().contains("readonly"), "{e}");
}

// Which ops read is stated here, apart from the classification under test: filtering on
// `is_agent_read` itself dropped a read misclassed as a write from the very loop meant to catch it.
const READS: &[&str] = &[
    "board.read",
    "board.topics",
    "board.check",
    "kb.ambient",
    "kb.query",
    "kb.ls",
    "kb.tree",
    "kb.cat",
    "kb.grep",
    "kb.search",
    "task.ready",
    "task.show",
    "task.subtasks",
    "task.why",
    "task.facts",
    "task.by_branch",
    "repo.gate",
    "task.review_findings",
    "task.claims",
    "task.staging",
    "task.unplanned",
    "task.suggest_step",
    "task.board",
    "queue.show",
    "queue.prompt",
    "onboard.status",
    "item.show",
    "kb.related",
    "kb.blobs",
    "kb.blob",
    "kb.history",
    "inv.read",
    "task.pr_facts",
    "task.open_in_repo",
    "ns.list",
    "kb.context",
    "view.list",
    "view.run",
    "role.list",
    "role.whoami",
    "workflow.show",
    "workflow.strategies",
    "workflow.graph",
    "workflow.roles",
    "workflow.agents",
    "workflow.agent",
    "design.list",
    "design.cat",
    "design.export",
    "design.state",
    "design.spans",
    "design.threads",
    "design.plan",
    "design.plans",
    "design.prompt",
    "design.prompts",
    "design.prompt_of",
    "timeline.sessions",
    "timeline.session",
    "timeline.task",
    "timeline.plan",
    "trace.task",
    "trace.session",
    "trace.report",
    "trace.status",
    "session.summary",
    "work.floor",
    "workflow.approvals",
    "workflow.waiting",
    "exec.describe",
    "exec.follow",
    "check.show",
    "check.reuse",
    "session.gate.get",
    "staging.ci.state",
    "ci.state",
    "repo.forge.show",
];

/// The reads served on each heavy lane, stated here apart from the classification under test, as
/// [`READS`] is: the polling clients' whole-picture reads, one lane per kind. Their union is what the
/// one batch lane served before they were split.
const SUMMARY: &[&str] = &["session.summary"];
const BOARD: &[&str] = &["task.board"];
const HISTORY: &[&str] = &[
    "timeline.sessions",
    "timeline.session",
    "timeline.task",
    "timeline.plan",
    "trace.task",
    "trace.session",
    "trace.report",
    "trace.status",
];

/// Each heavy lane and the ops stated to be served on it.
const HEAVY: [(crate::ReadLane, &[&str]); 3] = [
    (crate::ReadLane::Summary, SUMMARY),
    (crate::ReadLane::Board, BOARD),
    (crate::ReadLane::History, HISTORY),
];

/// The lane `request` is stated to be served on: [`crate::ReadLane::Designs`] for `design.list`
/// with `review` (classed by its flag, not its name), else its op's [`HEAVY`] lane, else the agent
/// lane for the read set.
fn stated_lane(request: &Request) -> Option<crate::ReadLane> {
    if matches!(request, Request::DesignList { review: true, .. }) {
        return Some(crate::ReadLane::Designs);
    }
    let op = request.op();
    HEAVY
        .iter()
        .find(|(_, ops)| ops.contains(&op))
        .map(|(lane, _)| *lane)
        .or_else(|| READS.contains(&op).then_some(crate::ReadLane::Agent))
}

/// A backend with every read lane on a connection of its own.
fn laned(db: &Db) -> LocalBackend {
    let mut b = LocalBackend::new(db.clone()).with_reader(db.reader().unwrap());
    for lane in crate::ReadLane::ALL.into_iter().filter(|l| l.is_heavy()) {
        b = b.with_lane(lane, db.reader().unwrap());
    }
    b.with_control(db.reader().unwrap())
}

#[test]
fn every_op_is_served_on_the_connection_its_class_names() {
    // `Request::read_lane` alone chooses. A read left on the writer waits behind whatever holds it; a
    // write classed as a read fails on the `query_only` reader. So: no op is refused as a write to a
    // read-only database, and with the writer's thread held every read still answers at once.
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    let b = laned(&db);
    let heavy = |r: &Request| stated_lane(r).is_some_and(crate::ReadLane::is_heavy);
    for (lane, ops) in HEAVY {
        assert!(
            ops.iter().all(|op| READS.contains(op)),
            "a {} read is a read",
            lane.name()
        );
        assert!(lane.is_heavy(), "{}", lane.name());
    }
    assert!(!crate::ReadLane::Agent.is_heavy());
    // Every op, not only those classed as writes: a write misclassed as a read is exactly the one that
    // would be missed by filtering on the class under test.
    for request in samples() {
        if let Err(e) = b.call(request.clone()) {
            assert!(
                !e.message.contains("readonly"),
                "{}: a write served on the reader: {e:?}",
                request.op()
            );
        }
    }
    for request in samples() {
        let op = request.op();
        assert_eq!(
            request.is_agent_read(),
            READS.contains(&op),
            "{op} is classed wrongly"
        );
        assert_eq!(
            request.read_lane(),
            stated_lane(&request),
            "{op} is in the wrong read lane"
        );
    }
    // With the writer's thread held, every read answers before the hold is let go.
    for request in samples().into_iter().filter(|r| READS.contains(&r.op())) {
        let op = request.op();
        let writer = Held::hold(&b.db);
        let _ = b.call(request);
        assert!(writer.release(), "{op} waited behind the writer");
    }

    // And the other way: with the reader held — a container's long grep — every op outside the read
    // set still answers before it is let go. The hook's `notify.open_sessions` sweep has 1 s.
    // So does every heavy read: the agent reader is not its lane.
    for request in samples()
        .into_iter()
        .filter(|r| !READS.contains(&r.op()) || heavy(r))
    {
        let op = request.op();
        let reader = Held::hold(&b.reads);
        let _ = b.call(request);
        assert!(reader.release(), "{op} waited behind the reader");
    }

    // And with each heavy lane held — a summary under load — every op outside that lane, on the
    // writer, the agent reader or another heavy lane, still answers before it is let go.
    for lane in crate::ReadLane::ALL.into_iter().filter(|l| l.is_heavy()) {
        for request in samples()
            .into_iter()
            .filter(|r| stated_lane(r) != Some(lane))
        {
            let op = request.op();
            let held = Held::hold(b.lane(lane));
            let _ = b.call(request);
            assert!(
                held.release(),
                "{op} waited behind the {} lane",
                lane.name()
            );
        }
    }
}

/// A backend with budgets stops a read past its lane's budget with `read_timeout`, and only that
/// lane's: with the summary's budget spent before it begins, `session.summary` is refused while a
/// board read on the same backend answers.
#[test]
fn a_budgeted_backend_answers_read_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    let b = laned(&db).with_time_budgets(crate::TimeBudgets {
        summary: std::time::Duration::ZERO,
        ..crate::TimeBudgets::SERVE
    });
    let summary = call(&b, json!({ "op": "session.summary" })).unwrap_err();
    assert_eq!(summary.code, ErrorCode::ReadTimeout, "{summary:?}");
    call(&b, json!({ "op": "task.board" })).unwrap();
    // The lane's connection is free again, and unbudgeted, the same read answers.
    assert_eq!(
        b.lane(crate::ReadLane::Summary)
            .activity()
            .snapshot()
            .busy_for,
        None
    );
    let unbudgeted = laned(&db);
    call(&unbudgeted, json!({ "op": "session.summary" })).unwrap();
}

/// `jkb_core`'s stopped read reaches the wire as `read_timeout`, its message kept.
#[test]
fn a_stopped_read_maps_to_read_timeout() {
    let e: crate::ApiError = jkb_core::Error::ReadTimeout {
        op: "task.board",
        budget: std::time::Duration::from_secs(15),
    }
    .into();
    assert_eq!(e.code, ErrorCode::ReadTimeout);
    assert!(
        e.message
            .contains("task.board ran past its 15 s read budget"),
        "{e:?}"
    );
    assert_eq!(
        serde_json::to_value(ErrorCode::ReadTimeout).unwrap(),
        json!("read_timeout")
    );
}

/// `design.list` is classed by its `review` flag: the review bars read every design's document, so
/// they go on a lane of their own, and the plain listing stays an agent read. Every lane's name
/// round-trips through `ReadLane::ALL`.
#[test]
fn design_list_with_review_is_served_on_the_designs_lane() {
    let list = |review: bool| Request::DesignList {
        repo: None,
        review,
        retired: false,
    };
    assert_eq!(list(true).read_lane(), Some(crate::ReadLane::Designs));
    assert_eq!(list(false).read_lane(), Some(crate::ReadLane::Agent));
    assert!(crate::ReadLane::Designs.is_heavy());
    let names: Vec<&str> = crate::ReadLane::ALL.iter().map(|l| l.name()).collect();
    assert_eq!(names, ["agent", "summary", "board", "history", "designs"]);
}

/// Each lane's serve budget sits under the clients' own 30 s, so a client hears the typed error
/// rather than its own timeout.
#[test]
fn every_serve_budget_is_under_the_clients_timeout() {
    for lane in crate::ReadLane::ALL {
        let budget = crate::TimeBudgets::SERVE.for_lane(lane);
        assert_eq!(budget, lane.time_budget());
        assert!(
            budget < std::time::Duration::from_secs(30),
            "{}",
            lane.name()
        );
    }
}

/// A whole-picture read holding its lane does not hold up an agent's read, nor a token caller's
/// admission: before the lanes, a `session.summary` held the one reader 9-28 s under a land run's
/// load, and every agent read — and every token's admission — queued behind it.
#[test]
fn a_long_heavy_read_does_not_hold_up_an_agent_read() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    let b = laned(&db);
    call(
        &b,
        json!({ "op": "task.add", "text": "a task", "home": "tasks/t" }),
    )
    .unwrap();
    let summary = Held::hold(b.lane(crate::ReadLane::Summary));
    let _ = call(&b, json!({ "op": "workflow.strategies" }));
    let _ = call(&b, json!({ "op": "kb.ls", "path": "tasks" }));
    assert!(
        summary.release(),
        "an agent read waited behind the summary lane"
    );

    // A token caller is admitted on the control connection, not behind the agent reader: an op on
    // the writer, by a fresh role token, answers (admitted or refused) with the reader held.
    let (_, token) = db
        .write_txn("t", |c, m| {
            jkb_core::roles::mint(
                c,
                m,
                jkb_core::roles::Minter::Operator,
                jkb_core::roles::Role::Coordinator,
                "test-coordinator",
                None,
            )
        })
        .unwrap();
    let reader = Held::hold(&b.reads);
    let _ = b
        .clone()
        .with_caller(crate::rbac::Caller::Token(token))
        .call(Request::NotifyOpenSessions {});
    assert!(
        reader.release(),
        "a token's admission waited behind the agent reader"
    );
}

#[test]
fn the_ready_frontier_is_in_priority_order_and_honours_its_limit() {
    use jkb_core::task;
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        for (uid, priority) in [
            ("task:low", Some(3)),
            ("task:none", None),
            ("task:high", Some(1)),
        ] {
            let mut t = task::NewTask::new(uid, uid, Under::inbox_of("t"));
            t.priority = priority;
            t.home = "tasks/f".into();
            task::create(c, m, &t)?;
        }
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db);
    let uids = |limit: Option<usize>| match call(
        &b,
        json!({ "op": "task.ready", "dsl": "", "default_scope": "tasks/f", "limit": limit }),
    )
    .unwrap()
    {
        Response::Items { items, .. } => items.into_iter().map(|i| i.uid).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(uids(None), ["task:high", "task:low", "task:none"]);
    assert_eq!(uids(Some(2)), ["task:high", "task:low"]);
}

/// Every predicate of the frontier's query narrows it, not only its scope and tags: a negated tag
/// used to be dropped without a word, so the swarm coordinator's `-tag:swarm-settled=<owner>` excluded
/// nothing and a given-up group was ready again the moment its claim was released.
#[test]
fn the_ready_frontier_honours_every_predicate_it_is_given() {
    use jkb_core::task;
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        for (uid, priority) in [("task:settled", Some(1)), ("task:fresh", Some(3))] {
            let mut t = task::NewTask::new(uid, uid, Under::inbox_of("t"));
            t.priority = priority;
            t.home = "tasks/f".into();
            task::create(c, m, &t)?;
        }
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db);
    call(
        &b,
        json!({ "op": "task.tag", "uid": "task:settled", "facet_value": "swarm-settled=host:42",
                "mode": "set" }),
    )
    .unwrap();
    let uids = |dsl: &str| match call(
        &b,
        json!({ "op": "task.ready", "dsl": dsl, "default_scope": "tasks/f" }),
    )
    .unwrap()
    {
        Response::Items { items, .. } => items.into_iter().map(|i| i.uid).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(uids(""), ["task:settled", "task:fresh"]);
    assert_eq!(uids("-tag:swarm-settled=host:42"), ["task:fresh"]);
    assert_eq!(uids("priority>2"), ["task:fresh"]);
}

/// The swarm coordinator counts a group's attempts as `swarm-attempt=<run owner>/<n>` and relies on
/// `tag set` leaving the facet one value: an earlier run's count is replaced by this run's first
/// attempt, and each attempt replaces the last, so no stale count survives beside the live one.
#[test]
fn an_attempt_tag_set_replaces_an_earlier_runs_count() {
    use jkb_core::task;
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        let mut t = task::NewTask::new("task:tried", "tried", Under::inbox_of("t"));
        t.home = "tasks/f".into();
        task::create(c, m, &t)?;
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db);
    let attempts = || match call(&b, json!({ "op": "task.show", "uid": "task:tried" })).unwrap() {
        Response::Task { task, .. } => task
            .item
            .tags
            .into_iter()
            .filter(|t| t.facet == "swarm-attempt")
            .map(|t| t.value)
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    for value in ["host:9/3", "host:42/1", "host:42/2"] {
        call(
            &b,
            json!({ "op": "task.tag", "uid": "task:tried",
                    "facet_value": format!("swarm-attempt={value}"), "mode": "set" }),
        )
        .unwrap();
        assert_eq!(attempts(), [value]);
    }
}

#[test]
fn a_task_larger_than_the_budget_is_shown_whole_and_not_called_cut() {
    use jkb_core::task;
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        task::create(
            c,
            m,
            &task::NewTask {
                body: Some("x".repeat(10_000 - "huge\n\n".len())),
                ..task::NewTask::new("task:huge", "huge", Under::inbox_of("t"))
            },
        )?;
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db).with_read_budget(256);
    let Response::Task { task, truncated } =
        call(&b, json!({ "op": "task.show", "uid": "huge" })).unwrap()
    else {
        panic!("task.show answers with a task")
    };
    assert_eq!(task.item.content.map(|c| c.len()), Some(10_000));
    assert!(!truncated, "no subtask was dropped, so nothing was cut");
}

// ---- the task-mutate set (tasks S6.2) ----

/// Two `tasks` mounts, one under the client's file root and one outside it, with a file-backed task in
/// each (added through an unrooted backend, as the host would) and a managed task.
pub(crate) fn mutate_fixture() -> (Db, String, String, String) {
    use jkb_core::{mount, ns};
    use jkb_types::{ConflictPolicy, SyncMode};
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        for (path, dir) in [
            ("repos/in", "file:///Users/u/repos/in"),
            ("docs/out", "file:///Users/u/Documents/out"),
        ] {
            let id = ns::ensure(c, m, path)?;
            mount::create(
                c,
                m,
                id,
                dir,
                SyncMode::Bidirectional,
                "tasks",
                None,
                None,
                ConflictPolicy::Manual,
            )?;
        }
        Ok(())
    })
    .unwrap();
    let host = LocalBackend::new(db.clone());
    let add = |text: &str, managed: bool| match call(
        &host,
        json!({ "op": "task.add", "text": text, "managed": managed }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let inside = add("inside +repos/in", false);
    let outside = add("outside +docs/out", false);
    let managed = add("managed +docs/out", true);
    // Bound to a line of each mount's tasks.md, as the retired `tasks` serializer filed them: a task
    // is added managed now, and these bindings are what the roots are judged on.
    for (uid, dir) in [
        (&inside, "file:///Users/u/repos/in"),
        (&outside, "file:///Users/u/Documents/out"),
    ] {
        let (uid, local) = (uid.clone(), uid.trim_start_matches("task:").to_owned());
        let uri = format!("{dir}/tasks.md#{local}");
        db.write_txn("t", move |c, m| {
            let id = jkb_core::item::id_for_uid(c, &uid)?.expect("the task");
            jkb_core::binding::set(c, m, id, &uri, Some(SyncMode::Bidirectional), None)
        })
        .unwrap();
    }
    (db, inside, outside, managed)
}

/// A backend confined as `jkb serve` confines one: the roots, and the host's home they resolve
/// `~/` paths against.
pub(crate) fn rooted(db: &Db) -> LocalBackend {
    LocalBackend::new(db.clone()).with_file_roots(
        super::tasks::FileRoots::new(vec![std::path::PathBuf::from("/Users/u/repos")])
            .with_home(std::path::PathBuf::from("/Users/u")),
    )
}

#[test]
fn a_rooted_backend_refuses_every_write_to_a_task_filed_outside_its_roots() {
    let (db, inside, outside, managed) = mutate_fixture();
    let b = rooted(&db);
    let writes = |uid: &str| {
        vec![
            json!({ "op": "task.set", "uid": uid, "priority": 1 }),
            json!({ "op": "task.edit", "uid": uid, "text": "x", "append": true }),
            json!({ "op": "task.tag", "uid": uid, "facet_value": "size=s", "mode": "add" }),
            json!({ "op": "task.depend", "uid": uid, "dep": inside }),
            json!({ "op": "task.undepend", "uid": uid, "dep": inside }),
            json!({ "op": "task.place", "uid": uid, "ns": "elsewhere" }),
            json!({ "op": "task.unplace", "uid": uid, "ns": "elsewhere" }),
            json!({ "op": "task.bind", "uid": uid }),
            json!({ "op": "task.claim", "uid": uid, "owner": "agent:a" }),
            json!({ "op": "task.release", "uid": uid, "owner": "agent:a" }),
        ]
    };
    for request in writes(&outside) {
        let e = call(&b, request.clone()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{request}: {e:?}");
        assert!(
            e.message.contains("file:///Users/u/Documents/out/tasks.md"),
            "{e:?}"
        );
    }
    // The same writes to a task filed under the root, and to a managed one, are served.
    for uid in [&inside, &managed] {
        for request in writes(uid) {
            if request["op"] == "task.depend" && *uid == inside {
                continue; // a task cannot depend on itself
            }
            call(&b, request.clone()).unwrap_or_else(|e| panic!("{request}: {e:?}"));
        }
    }
    // And the unrooted host backend is refused nothing.
    let host = LocalBackend::new(db.clone());
    call(
        &host,
        json!({ "op": "task.set", "uid": outside, "priority": 2 }),
    )
    .unwrap();
}

#[test]
fn a_rooted_backend_neither_files_a_new_task_nor_binds_one_outside_its_roots() {
    let (db, inside, _outside, managed) = mutate_fixture();
    let b = rooted(&db);
    // A new task is managed wherever it is homed, so it files nothing and is served.
    for text in ["new +docs/out", "new +repos/in"] {
        let Response::Added { added } =
            call(&b, json!({ "op": "task.add", "text": text })).unwrap()
        else {
            panic!("added")
        };
        assert_eq!(added.binding, None, "{text}: {added:?}");
    }
    // A file binding is refused whatever the file and whichever backend, the unrooted host's too:
    // binding a task to a file was the retired `tasks` serializer's, so the refusal names the
    // retirement — never a command to run instead (it once named `jkb task bind --sync`, which no
    // longer exists).
    let host = LocalBackend::new(db.clone());
    for backend in [&b, &host] {
        for uri in [
            "file:///Users/u/repos/in/tasks.md#x",
            "file:///Users/u/.ssh/tasks.md#x",
            "file:///Users/u/repos/in/notes.md",
        ] {
            let e = call(
                backend,
                json!({ "op": "task.bind", "uid": managed, "sync": uri }),
            )
            .unwrap_err();
            assert_eq!(e.code, ErrorCode::Invalid, "{uri}: {e:?}");
            assert!(
                e.message
                    .starts_with("task.bind's sync: the tasks serializer was retired 2026-12-24 (")
                    && e.message.ends_with("; a task is always managed in jkb")
                    && !e.message.contains("--sync"),
                "{uri}: {e:?}"
            );
        }
    }
    // Nothing was bound: the task is still `managed:`.
    let uid = managed.clone();
    let bound = db
        .read(move |c| {
            let id = jkb_core::task::resolve_ref(c, &uid)?.unwrap();
            jkb_core::binding::get(c, id)
        })
        .unwrap();
    assert_eq!(bound.map(|b| b.uri).as_deref(), Some("managed:"));
    // Binding to `managed:` is still served by both.
    for backend in [&b, &host] {
        call(backend, json!({ "op": "task.bind", "uid": managed })).unwrap();
    }
    let _ = inside;
}

#[test]
#[allow(clippy::too_many_lines)] // one walk through every write
fn the_task_writes_do_what_their_commands_did() {
    let (db, inside, _outside, managed) = mutate_fixture();
    let b = rooted(&db);
    call(
        &b,
        json!({ "op": "task.set", "uid": managed, "status": "needs_review", "priority": 2, "due": "2026-10-01" }),
    )
    .unwrap();
    call(
        &b,
        json!({ "op": "task.edit", "uid": managed, "text": "more", "append": true }),
    )
    .unwrap();
    call(
        &b,
        json!({ "op": "task.tag", "uid": managed, "facet_value": "branch=work", "mode": "add" }),
    )
    .unwrap();
    let e = call(
        &b,
        json!({ "op": "task.tag", "uid": managed, "facet_value": "branch=--upload-pack=x", "mode": "add" }),
    )
    .unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Invalid,
        "a ref git reads as an option: {e:?}"
    );
    let e = call(
        &b,
        json!({ "op": "task.tag", "uid": managed, "facet_value": "onto=main", "mode": "set" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    call(
        &b,
        json!({ "op": "task.depend", "uid": managed, "dep": inside }),
    )
    .unwrap();
    let Response::Task { task, .. } =
        call(&b, json!({ "op": "task.show", "uid": managed })).unwrap()
    else {
        panic!("task")
    };
    assert_eq!(task.item.status.as_deref(), Some("needs_review"));
    assert_eq!(task.item.priority, Some(2));
    assert!(task
        .item
        .content
        .as_deref()
        .is_some_and(|c| c.ends_with("\n\nmore")));
    assert!(task
        .item
        .tags
        .iter()
        .any(|t| t.facet == "branch" && t.value == "work"));

    let Response::Claimed { claimed } = call(
        &b,
        json!({ "op": "task.claim", "uid": inside, "owner": "agent:one" }),
    )
    .unwrap() else {
        panic!("claimed")
    };
    assert!(claimed.acquired, "{claimed:?}");
    let Response::Claimed { claimed } = call(
        &b,
        json!({ "op": "task.claim", "uid": inside, "owner": "agent:two" }),
    )
    .unwrap() else {
        panic!("claimed")
    };
    assert!(
        !claimed.acquired && claimed.refusal.is_some(),
        "a held task is refused, with the reason: {claimed:?}"
    );
    assert_eq!(
        call(
            &b,
            json!({ "op": "task.release", "uid": inside, "owner": "agent:two" })
        )
        .unwrap(),
        Response::Released { released: false },
        "one owner cannot drop another's claim"
    );
    assert_eq!(
        call(
            &b,
            json!({ "op": "task.release", "uid": inside, "owner": "agent:one" })
        )
        .unwrap(),
        Response::Released { released: true }
    );
    let Response::History { entries, .. } =
        call(&b, json!({ "op": "task.why", "uid": inside })).unwrap()
    else {
        panic!("history")
    };
    assert!(
        entries.iter().any(|e| e.event == "start"),
        "the claim went through the lifecycle: {entries:?}"
    );
    assert!(
        serde_json::from_value::<Request>(
            json!({ "op": "task.add", "text": "t", "owner": "sneaky" })
        )
        .is_err(),
        "task.add refuses a field it does not know, like every op"
    );
}

#[test]
fn every_task_write_a_client_can_send_is_refused_for_a_task_filed_outside_the_roots() {
    // Driven by the one-sample-per-op list, not a list of its own: an op added later without the file
    // guard fails here, because `every_op_names_its_own_wire_tag_and_is_advertised` makes it add a
    // sample first. Chosen by what a write names — a `task.*` op, or any write carrying a `uid`
    // (`item.rm`, `inv.write`) — not by its prefix alone, which let a port under another name slip by.
    let (db, inside, outside, _managed) = mutate_fixture();
    let b = rooted(&db);
    let mut checked = 0;
    for request in samples() {
        let mut wire = serde_json::to_value(&request).unwrap();
        let names_an_item = request.op().starts_with("task.") || wire.get("uid").is_some();
        // A design write names a design (`uid`) but writes only its update log and its spans' items,
        // none of which is placed anywhere a sync exports from — and it refuses any other item kind.
        let design_write = request.op().starts_with("design.");
        // A queue write names an entry (`uid`) but writes only its queue's item, in `_sys/queues`.
        let queue_write = request.op().starts_with("queue.");
        if !names_an_item
            || design_write
            || queue_write
            || request.is_agent_read()
            || MANY_TASK_WRITES.contains(&request.op())
        {
            continue;
        }
        if wire.get("uid").is_some() {
            wire["uid"] = json!(outside);
        }
        // `task.move_many` names its tasks as a list: each is held to the roots.
        if wire.get("uids").is_some() {
            wire["uids"] = json!([outside]);
        }
        if wire.get("dep").is_some() {
            wire["dep"] = json!(inside);
        }
        // A new task is managed wherever it is homed, so it names no file to be refused.
        if request.op() == "task.add" {
            continue;
        }
        let e = call(&b, wire.clone()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{wire}: {e:?}");
        checked += 1;
    }
    assert_eq!(checked, 35, "every write naming an item was asked");
    many_task_writes_leave_a_task_outside_the_roots_alone(&db, &inside, &outside);
    // And a verb that does git work first can ask, before it does any.
    for (uid, writable) in [(&outside, false), (&inside, true)] {
        match call(&b, json!({ "op": "task.facts", "uid": uid })).unwrap() {
            Response::TaskState { state } => assert_eq!(state.writable, writable, "{uid}"),
            other => panic!("{other:?}"),
        }
        match call(&b, json!({ "op": "task.pr_facts", "uid": uid })).unwrap() {
            Response::PrFacts { facts } => assert_eq!(facts.writable, writable, "{uid}"),
            other => panic!("{other:?}"),
        }
    }
}

/// The task writes that act on every task matching a rule rather than on one named task: each names a
/// task its client may not write. `task.review_file` and `task.reclaim` leave it alone and do the rest;
/// `task.review_record` refuses whole, because a review recorded on half a group is one the operator
/// records again.
const MANY_TASK_WRITES: &[&str] = &["task.review_file", "task.review_record", "task.reclaim"];

fn many_task_writes_leave_a_task_outside_the_roots_alone(db: &Db, inside: &str, outside: &str) {
    let host = LocalBackend::new(db.clone());
    let b = rooted(db);
    for uid in [inside, outside] {
        call(
            &host,
            json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:3" },
                    "place": { "branch": "many", "repo": "r" } }),
        )
        .unwrap();
    }
    // `task.review_file` files only `managed:` tasks, so it has no task of anyone's to leave alone.
    let Response::ReviewFiled { filed } = call(
        &b,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 }, "ns": "repos/t/codereviews/many",
                "findings": [{ "severity": "nit", "summary": "x" }] }),
    )
    .unwrap() else {
        panic!("filed")
    };
    let Response::Task { task, .. } =
        call(&b, json!({ "op": "task.show", "uid": filed.uids[0] })).unwrap()
    else {
        panic!("task")
    };
    assert_eq!(
        task.item.namespace.as_deref(),
        Some("repos/t/codereviews/many/nit")
    );
    let e = call(
        &b,
        json!({ "op": "task.review_record", "repo": "r", "branch": "many",
                "findings": "repos/t/codereviews/many" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    assert!(e.message.contains(outside), "{e:?}");
    assert!(e.message.contains("nothing was recorded"), "{e:?}");
    for uid in [inside, outside] {
        match call(&host, json!({ "op": "task.facts", "uid": uid })).unwrap() {
            Response::TaskState { state } => assert_eq!(state.review.reviewed, None, "{uid}"),
            other => panic!("{other:?}"),
        }
    }
    let Response::Reclaimed { reclaimed } =
        call(&b, json!({ "op": "task.reclaim", "dead": ["box:3"] })).unwrap()
    else {
        panic!("reclaimed")
    };
    assert_eq!(reclaimed.unwritable.len(), 1);
    assert_eq!(reclaimed.unwritable[0].uid, outside);
    assert_eq!(reclaimed.cleared.len(), 1);
}

#[test]
fn a_task_whose_uid_names_a_file_outside_the_roots_is_refused_though_rebound_managed() {
    // What sync leaves when a line is taken out of its file: rebound `managed:`, its `file://` uid kept,
    // and re-attached by that uid if the line comes back.
    let (db, _inside, _outside, _managed) = mutate_fixture();
    let uid = "file:///Users/u/Documents/out/tasks.md#detached";
    db.write_txn("t", move |c, m| {
        let id = jkb_core::task::create(
            c,
            m,
            &jkb_core::task::NewTask::new(uid, "detached", Under::inbox_of("t")),
        )?;
        jkb_core::binding::set(c, m, id, jkb_core::task::MANAGED_BINDING, None, None)
    })
    .unwrap();
    let e = call(
        &rooted(&db),
        json!({ "op": "task.place", "uid": uid, "ns": "anything" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
}

#[test]
fn an_edit_is_judged_file_backed_by_the_task_s_binding_not_its_uid() {
    let (db, inside, _outside, managed) = mutate_fixture();
    let b = rooted(&db);
    assert!(
        inside.starts_with("task:"),
        "added by task add, so a task: uid"
    );
    assert_eq!(
        call(
            &b,
            json!({ "op": "task.edit", "uid": inside, "text": "more", "append": true })
        )
        .unwrap(),
        Response::Edited { file_backed: true }
    );
    let Response::Task { task, .. } =
        call(&b, json!({ "op": "task.show", "uid": inside })).unwrap()
    else {
        panic!("task")
    };
    assert!(
        task.item
            .content
            .as_deref()
            .is_some_and(|c| c.ends_with("inside\n\nmore")),
        "an append goes after a blank line, file-bound or not: {:?}",
        task.item.content
    );
    assert_eq!(
        call(
            &b,
            json!({ "op": "task.edit", "uid": managed, "text": "a\n\nb" })
        )
        .unwrap(),
        Response::Edited { file_backed: false }
    );
}

#[test]
fn a_namespace_path_too_long_or_too_deep_is_refused_before_any_row_is_written() {
    let (db, _inside, _outside, managed) = mutate_fixture();
    let b = rooted(&db);
    for ns in [
        vec!["a"; jkb_core::ns::MAX_DEPTH + 1].join("/"),
        "x".repeat(jkb_core::ns::MAX_PATH_BYTES + 1),
        vec!["a"; 500_000].join("/"),
    ] {
        // Rows written, counted on the writer's own connection: SQLite's total never goes back down,
        // so it sees a row written and then rolled back with the refusal — the half-million-row
        // transaction this guards — where a look at the tables afterwards would not. Counted rather
        // than timed, so a loaded machine cannot fail it.
        let written = || b.db.read(|c| Ok(c.total_changes())).unwrap();
        let before = written();
        let e = call(&b, json!({ "op": "task.place", "uid": managed, "ns": ns })).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
        let e = call(&b, json!({ "op": "task.add", "text": "t", "home": ns })).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
        assert_eq!(written(), before, "a refused path wrote rows");
    }
    let deepest = vec!["a"; jkb_core::ns::MAX_DEPTH].join("/");
    call(
        &b,
        json!({ "op": "task.place", "uid": managed, "ns": deepest }),
    )
    .expect("the deepest allowed path is served");
}

#[test]
fn a_claim_owner_is_bounded() {
    let (db, inside, _outside, _managed) = mutate_fixture();
    let b = rooted(&db);
    for owner in [String::new(), "x".repeat(super::tasks::MAX_OWNER_BYTES + 1)] {
        for op in ["task.claim", "task.release"] {
            let e = call(&b, json!({ "op": op, "uid": inside, "owner": owner })).unwrap_err();
            assert_eq!(e.code, ErrorCode::Invalid, "{op}: {e:?}");
        }
    }
}

/// A plan step in repo `x`, by uid.
fn a_step(db: &Db) -> String {
    db.write_txn("t", |c, m| {
        let d =
            jkb_core::design::create(c, m, "x", "Work", "", &jkb_core::design::Author::operator())?
                .uid;
        let p = jkb_core::plan::create(c, m, &d, "Plan", &["one".to_owned()])?;
        Ok(p.steps[0].uid.clone())
    })
    .unwrap()
}

/// A plan step whose design is placed nowhere, so it names no repository: a task under it is homed
/// by the ambient mount, or — outside every repo — in the global backlog, once the user agrees.
fn a_step_in_no_repo(db: &Db) -> String {
    let step = a_step(db);
    db.write_txn("t", |c, _| {
        c.execute(
            "DELETE FROM placements WHERE item_id IN (SELECT id FROM items WHERE kind = 'design')",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    step
}

/// Test 12: outside every repo, a task naming no step is refused with the words that say how to
/// name one — before the global-backlog question, which only a request that would succeed is asked.
#[test]
fn outside_a_repo_a_task_with_no_step_is_refused_before_the_backlog_question() {
    let (db, _inside, _outside, _managed) = mutate_fixture();
    let b = rooted(&db);
    for ask in [
        json!({ "op": "task.add", "text": "later", "cwd": "/nowhere" }),
        json!({ "op": "task.add", "text": "later", "backlog": true, "cwd": "/nowhere" }),
    ] {
        let e = call(&b, ask).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
        assert!(e.message.contains("outside a mounted repo"), "{e:?}");
        assert!(e.message.contains("jkb design milestone ls"), "{e:?}");
    }
}

#[test]
fn the_global_backlog_is_asked_about_only_once_everything_else_is_valid() {
    let (db, _inside, _outside, _managed) = mutate_fixture();
    let b = rooted(&db);
    // Outside every repo a new task names its step, and only then is the backlog asked about.
    let step = a_step_in_no_repo(&db);
    let before = |b: &LocalBackend| match call(
        b,
        json!({ "op": "kb.query", "dsl": "kind:task", "count": true }),
    )
    .unwrap()
    {
        Response::Count { count } => count,
        other => panic!("{other:?}"),
    };
    let n = before(&b);
    assert_eq!(
        call(
            &b,
            json!({ "op": "task.add", "text": "later", "backlog": true, "cwd": "/nowhere", "under": step })
        )
        .unwrap(),
        Response::NeedsGlobalBacklogAssent {}
    );
    assert_eq!(before(&b), n, "nothing created before the user agreed");
    let e = call(
        &b,
        json!({ "op": "task.add", "text": "later #onto=main", "backlog": true, "cwd": "/nowhere", "under": step }),
    )
    .unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Invalid,
        "a request that would fail anyway is refused, not asked about: {e:?}"
    );
    let e = call(
        &b,
        json!({ "op": "task.add", "text": "later", "backlog": true, "sync": true, "cwd": "/nowhere", "under": step }),
    )
    .unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Invalid,
        "--sync with no mount is judged before the question: {e:?}"
    );
    let Response::Added { added } = call(
        &b,
        json!({ "op": "task.add", "text": "later", "backlog": true, "global_backlog": true, "cwd": "/nowhere", "under": step }),
    )
    .unwrap() else {
        panic!("added")
    };
    assert_eq!(added.home, "tasks/.backlog");
}

#[test]
fn an_edit_is_judged_by_the_body_it_leaves_and_bounded() {
    let (db, inside, _outside, managed) = mutate_fixture();
    let b = rooted(&db);
    // A task's content is free-form, whether or not it is still bound to a file.
    for uid in [&inside, &managed] {
        call(
            &b,
            json!({ "op": "task.edit", "uid": uid, "text": "a\n  \nb" }),
        )
        .unwrap();
    }
    // Growth is bounded: an append loop stops at the cap.
    let chunk = "x".repeat(64 * 1024);
    let mut refused = None;
    for _ in 0..8 {
        if let Err(e) = call(
            &b,
            json!({ "op": "task.edit", "uid": managed, "text": chunk, "append": true }),
        ) {
            refused = Some(e);
            break;
        }
    }
    assert_eq!(
        refused.map(|e| e.code),
        Some(ErrorCode::Invalid),
        "an append past MAX_CONTENT_BYTES is refused"
    );
    let e = call(
        &b,
        json!({ "op": "task.set", "uid": managed, "due": "9".repeat(jkb_core::task::MAX_DUE_BYTES + 1) }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    let e = call(
        &b,
        json!({ "op": "task.tag", "uid": managed, "facet_value": format!("f={}", "v".repeat(jkb_core::tag::MAX_TAG_BYTES)), "mode": "add" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
}

/// An edit is held to its size inside the writer's transaction, and one just under it is written.
#[test]
fn an_edit_to_a_task_is_held_to_its_size() {
    let (db, inside, _outside, _managed) = mutate_fixture();
    let b = rooted(&db);
    let over = format!(
        "t{}",
        "\n- [ ] x".repeat(super::tasks::MAX_CONTENT_BYTES / 8 + 1)
    );
    let e = call(
        &b,
        json!({ "op": "task.edit", "uid": inside, "text": over }),
    )
    .unwrap_err();
    assert!(e.message.contains("bytes"), "refused on its size: {e:?}");
    let under = format!(
        "t{}",
        "\n- [ ] x".repeat(super::tasks::MAX_CONTENT_BYTES / 8 - 1)
    );
    call(
        &b,
        json!({ "op": "task.edit", "uid": inside, "text": under }),
    )
    .expect("an edit within the size is written");
}

/// `task.add` keeps `sync` and `managed` on the wire for a client one build older: `managed` is
/// ignored, as every task is managed, and `sync`, which asked for the retired `tasks` serializer's
/// file, is refused naming the retirement.
#[test]
fn task_add_ignores_managed_and_refuses_sync() {
    let (db, ..) = mutate_fixture();
    let host = LocalBackend::new(db);
    let Response::Added { added } = call(
        &host,
        json!({ "op": "task.add", "text": "still managed +repos/in", "managed": true }),
    )
    .unwrap() else {
        panic!("added")
    };
    assert_eq!(added.binding, None, "{added:?}");
    let e = call(
        &host,
        json!({ "op": "task.add", "text": "wants a file +repos/in", "sync": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("retired"), "{e:?}");
}

/// `task.landed` keeps accepting the retired `forge` slug for a client one build older, so its
/// landing is not refused by `deny_unknown_fields`; the slug is dropped and never sent again.
#[test]
fn a_landing_from_an_older_client_naming_a_forge_is_accepted_and_the_forge_ignored() {
    let landed: crate::sessions::Landed = serde_json::from_value(json!({
        "branch": "w", "onto": "fleet/x", "forge": "github:o/r"
    }))
    .expect("an older client's landing parses");
    assert_eq!(landed, crate::sessions::Landed::new("w", "fleet/x", None));
    let sent = serde_json::to_value(&landed).unwrap();
    assert!(sent.get("forge").is_none(), "{sent}");
    // Any other unknown field is still refused.
    assert!(serde_json::from_value::<crate::sessions::Landed>(
        json!({ "branch": "w", "onto": "fleet/x", "fork": 1 })
    )
    .is_err());
}

#[test]
fn a_due_date_is_bounded_on_add_and_a_tag_over_the_limit_can_still_be_removed() {
    let (db, _inside, _outside, managed) = mutate_fixture();
    let b = rooted(&db);
    let items = || {
        db.read(|c| Ok(c.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))?))
            .unwrap()
    };
    let before = items();
    let due = "9".repeat(jkb_core::task::MAX_DUE_BYTES + 1);
    let e = call(
        &b,
        json!({ "op": "task.add", "text": format!("t @{due}"), "managed": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert_eq!(items(), before, "nothing written");

    // A tag stored before the limit existed is removed like any other.
    let over = "v".repeat(jkb_core::tag::MAX_TAG_BYTES);
    let uid = managed.clone();
    let value = over.clone();
    db.write_txn("t", move |c, _| {
        let id = jkb_core::task::resolve_ref(c, &uid)?.expect("task");
        c.execute(
            "INSERT INTO tag_applications (item_id, facet, value) VALUES (?1, 'f', ?2)",
            rusqlite::params![id.get(), value],
        )?;
        Ok(())
    })
    .unwrap();
    call(
        &b,
        json!({ "op": "task.tag", "uid": managed, "facet_value": format!("f={over}"), "mode": "rm" }),
    )
    .expect("an over-limit tag is removable");
    let Response::Task { task, .. } =
        call(&b, json!({ "op": "task.show", "uid": managed })).unwrap()
    else {
        panic!("task")
    };
    assert!(!format!("{task:?}").contains(&over), "the tag is gone");
}

#[test]
fn a_quick_add_line_is_bounded_in_what_it_fans_out_to() {
    let (db, _inside, _outside, _managed) = mutate_fixture();
    let b = rooted(&db);
    let line = (0..=super::tasks::MAX_QUICK_ADD_MODIFIERS)
        .map(|i| format!("#f{i}=v"))
        .collect::<Vec<_>>()
        .join(" ");
    let e = call(
        &b,
        json!({ "op": "task.add", "text": format!("t {line}"), "managed": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
}

#[test]
fn a_task_homed_at_the_namespace_limit_is_refused_naming_its_mirror() {
    let (db, _inside, _outside, _managed) = mutate_fixture();
    let b = rooted(&db);
    let home = vec!["d"; jkb_core::ns::MAX_DEPTH].join("/");
    let e = call(
        &b,
        json!({ "op": "task.add", "text": "t", "home": home, "managed": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("needs the mirror"), "{e:?}");
}

#[test]
fn the_global_backlog_question_follows_every_other_refusal_and_writes_nothing() {
    let (db, _inside, _outside, _managed) = mutate_fixture();
    let b = rooted(&db);
    // Outside every repo a new task names its step, and only then is the backlog asked about.
    let step = a_step_in_no_repo(&db);
    let count =
        |b: &LocalBackend| match call(b, json!({ "op": "kb.query", "dsl": "", "count": true }))
            .unwrap()
        {
            Response::Count { count } => count,
            other => panic!("{other:?}"),
        };
    let before = count(&b);
    let e = call(
        &b,
        json!({ "op": "task.add", "text": "later ^task:does-not-exist", "backlog": true, "cwd": "/nowhere", "under": step }),
    )
    .unwrap_err();
    assert_ne!(
        e.code,
        ErrorCode::Unknown,
        "a missing dependency is the answer: {e:?}"
    );
    assert_eq!(
        call(
            &b,
            json!({ "op": "task.add", "text": "later", "backlog": true, "cwd": "/nowhere", "under": step })
        )
        .unwrap(),
        Response::NeedsGlobalBacklogAssent {}
    );
    assert_eq!(count(&b), before, "the create ran and was rolled back");
}

/// A client's text is captured without a model: the daemon's backend has no embedder, so the document
/// is keyword-searchable at once and left for the host's `jkb index`. Addressed by its text,
/// with no blob, and the same text again is the same document.
#[test]
fn ingest_text_captures_a_client_s_text_without_calling_a_model() {
    let db = Db::open_in_memory().unwrap();
    let daemon = LocalBackend::new(db.clone()).with_actor("serve");
    let text = "Ingested from the container. ".repeat(80);
    let ask = json!({ "op": "ingest.text", "text": text, "mime": "text/markdown", "namespace": "references/notes" });
    let Response::Ingested { ingested } = call(&daemon, ask.clone()).unwrap() else {
        panic!("ingested")
    };
    assert!(!ingested.embedded);
    assert!(ingested.chunk_count > 1, "{ingested:?}");
    assert!(
        ingested.warnings.iter().any(|w| w.contains("`jkb index`")),
        "{ingested:?}"
    );
    let Response::Ingested { ingested: again } = call(&daemon, ask).unwrap() else {
        panic!("ingested")
    };
    assert_eq!(
        again.document, ingested.document,
        "the same text is the same document"
    );
    assert!(again.already_ingested && !again.embedded, "{again:?}");
    // Asked under another namespace, it answers where the document is.
    let Response::Ingested {
        ingested: elsewhere,
    } = call(
        &daemon,
        json!({ "op": "ingest.text", "text": text, "mime": "text/markdown", "namespace": "inbox" }),
    )
    .unwrap()
    else {
        panic!("ingested")
    };
    assert_eq!(elsewhere.namespace, "references/notes");
    let (uid, blobs, actor) = db
        .read(move |c| {
            let uid: String = c.query_row(
                "SELECT uid FROM items WHERE id = ?1",
                [ingested.document],
                |r| r.get(0),
            )?;
            let blobs: i64 = c.query_row("SELECT count(*) FROM blobs", [], |r| r.get(0))?;
            let actor: String = c.query_row(
                "SELECT actor FROM changelog WHERE entity_type = 'items' ORDER BY id LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            Ok((uid, blobs, actor))
        })
        .unwrap();
    assert_eq!(uid, format!("b3:{}", jkb_ingest::text_address(&text)));
    assert_ne!(
        jkb_ingest::text_address(&text),
        jkb_ingest::blob::hash_bytes(text.as_bytes()),
        "never the address of a file whose bytes are this text"
    );
    assert_eq!(blobs, 0, "no source bytes, so no blob");
    assert_eq!(actor, "serve");
    let Response::SearchHits { hits, .. } = call(
        &daemon,
        json!({ "op": "kb.search", "dsl": "container", "route": "fts", "limit": 5 }),
    )
    .unwrap() else {
        panic!("hits")
    };
    assert!(!hits.is_empty(), "keyword-searchable at once");
}

/// The source bytes address a document only from the host's own process: they are not a field of the
/// wire, so a client cannot name the hash its text is filed under.
#[test]
fn ingest_text_takes_source_bytes_only_in_process() {
    let e = serde_json::from_value::<Request>(json!({
        "op": "ingest.text", "text": "t", "mime": "text/plain", "namespace": "inbox", "raw": [1, 2]
    }))
    .unwrap_err();
    assert!(e.to_string().contains("raw"), "{e}");
    let db = Db::open_in_memory().unwrap();
    let host = LocalBackend::new(db.clone());
    let raw = b"# Title\n\nthe markdown source".to_vec();
    let Response::Ingested { ingested } = host
        .call(Request::IngestText(super::ingest::IngestAsk {
            text: "Title the markdown source".into(),
            mime: "text/markdown".into(),
            namespace: "inbox".into(),
            raw: Some(raw.clone()),
        }))
        .unwrap()
    else {
        panic!("ingested")
    };
    let (uid, blob) = db
        .read(move |c| {
            let uid: String = c.query_row(
                "SELECT uid FROM items WHERE id = ?1",
                [ingested.document],
                |r| r.get(0),
            )?;
            let blob = jkb_core::blob::load(c, &uid[3..])?;
            Ok((uid, blob))
        })
        .unwrap();
    assert_eq!(uid, format!("b3:{}", jkb_ingest::blob::hash_bytes(&raw)));
    assert_eq!(
        blob.as_deref(),
        Some(&raw[..]),
        "stored as the document's blob"
    );
    let e = call(
        &host,
        json!({ "op": "ingest.text", "text": "t", "mime": "x".repeat(super::ingest::MAX_MIME_BYTES + 1), "namespace": "inbox" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
}

/// The session registry through its ops, as the hook drives it: two processes on one id, the end of
/// one leaving the session live, a sweep verdict ending the other, a revival — with the wire shapes a
/// client in another version parses.
#[test]
fn the_session_ops_drive_the_registry() {
    let b = backend();
    let rows = |all: bool| -> Vec<super::ClaudeSession> {
        match b.call(Request::SessionList { all, after: None }).unwrap() {
            Response::ClaudeSessions {
                sessions,
                next: None,
            } => sessions,
            other => panic!("unexpected {other:?}"),
        }
    };
    let started = call(
        &b,
        json!({ "op": "session.started", "session": "s1", "source": "startup",
                "pid": "10", "instance": "h", "cwd": "/w" }),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&started).unwrap(),
        json!({ "result": "session_start", "was": "unknown" })
    );
    assert_eq!(
        call(
            &b,
            json!({ "op": "session.started", "session": "s1", "source": "resume",
                    "pid": "11", "instance": "h" }),
        )
        .unwrap(),
        Response::SessionStart { was: "live".into() },
        "a second process joins a running session"
    );
    let ended = call(
        &b,
        json!({ "op": "session.ended", "session": "s1", "reason": "other",
                "pid": "11", "instance": "h" }),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&ended).unwrap(),
        json!({ "result": "session_end", "outcome": "recorded" })
    );

    let mut live = serde_json::to_value(rows(false)).unwrap();
    let row = live[0].as_object_mut().unwrap();
    for stamp in ["started_at", "seen_at"] {
        let t = row.remove(stamp).unwrap();
        assert!(t.as_i64().is_some_and(|t| t > 0), "{stamp}: {t}");
    }
    assert_eq!(
        live,
        json!([{ "session": "s1", "pid": "10", "instance": "h", "cwd": "/w",
                 "start_source": "startup" }]),
        "the first process still holds it; a live row carries no end fields"
    );

    assert_eq!(
        call(
            &b,
            json!({ "op": "session.gone", "session": "s1", "pid": "10", "instance": "h" })
        )
        .unwrap(),
        Response::SessionGone { ended: true }
    );
    assert!(rows(false).is_empty(), "no live rows left");
    let reasons: Vec<Option<String>> = rows(true).into_iter().map(|r| r.end_reason).collect();
    assert_eq!(reasons.len(), 2);
    assert!(reasons.contains(&Some("gone".into())), "{reasons:?}");
    assert_eq!(
        call(
            &b,
            json!({ "op": "session.started", "session": "s1", "source": "resume",
                    "pid": "12", "instance": "h" }),
        )
        .unwrap(),
        Response::SessionStart {
            was: "ended".into()
        }
    );

    let err = call(
        &b,
        json!({ "op": "session.started", "session": "a b", "source": "startup" }),
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Invalid, "{err:?}");
}

/// **`session.gone_many` is many `session.gone`**, in one round trip: each row is the same
/// compare-and-set — a live row ends, a row already ended or never recorded does not — answered in the
/// order sent, and a request over the page size is refused whole.
#[test]
fn session_gone_many_ends_each_live_row_it_names() {
    let b = backend();
    for (session, pid) in [("s1", "10"), ("s2", "11"), ("s3", "12")] {
        call(
            &b,
            json!({ "op": "session.started", "session": session, "source": "startup",
                    "pid": pid, "instance": "h" }),
        )
        .unwrap();
    }
    call(
        &b,
        json!({ "op": "session.ended", "session": "s2", "reason": "other",
                "pid": "11", "instance": "h" }),
    )
    .unwrap();
    let row = |s: &str, p: &str| json!({ "session": s, "pid": p, "instance": "h" });
    let answer = call(
        &b,
        json!({ "op": "session.gone_many", "rows": [
            row("s1", "10"), row("s2", "11"), row("s9", "99"), row("s3", "12"),
        ] }),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&answer).unwrap(),
        json!({ "result": "session_gone_many", "ended": [true, false, false, true] })
    );
    let live = match b
        .call(Request::SessionList {
            all: false,
            after: None,
        })
        .unwrap()
    {
        Response::ClaudeSessions { sessions, .. } => sessions,
        other => panic!("unexpected {other:?}"),
    };
    assert!(live.is_empty(), "{live:?}");

    let too_many: Vec<_> = (0..=jkb_core::claude_session::LIST_CAP)
        .map(|i| row(&format!("s{i}"), "1"))
        .collect();
    let err = call(&b, json!({ "op": "session.gone_many", "rows": too_many })).unwrap_err();
    assert_eq!(err.code, ErrorCode::TooLarge, "{err:?}");
    // A row is held to its fields like a request: one from a newer peer is refused, not ignored.
    let unknown = serde_json::from_value::<Request>(json!({
        "op": "session.gone_many",
        "rows": [{ "session": "s1", "pid": "1", "instance": "h", "x": 1 }],
    }));
    assert!(unknown.is_err(), "an unknown row field: {unknown:?}");
}

/// **A lost start is repaired by the next hook event**: a `notify.event` from a process marks it
/// running in the registry — reviving a row that had ended — except the `session_ended` event, which
/// the hook follows with `session.ended` and which must not revive what it is ending.
#[test]
fn a_notify_event_marks_its_process_running_except_at_the_end() {
    let b = backend();
    // An end withdraws whatever is on screen, so the topic must exist.
    b.call(Request::MqTopicCreate {
        topic: jkb_core::notify::TOPIC.into(),
        spec: SpecInput::default(),
    })
    .unwrap();
    let event = |event: &str| {
        call(
            &b,
            json!({ "op": "notify.event", "session": "s1", "event": event,
                    "owner": "10", "instance": "h", "cwd": "/w" }),
        )
        .unwrap();
    };
    let live = || match b
        .call(Request::SessionList {
            all: false,
            after: None,
        })
        .unwrap()
    {
        Response::ClaudeSessions { sessions, .. } => sessions.len(),
        other => panic!("unexpected {other:?}"),
    };
    event("tool_finished");
    assert_eq!(live(), 1, "a session nobody saw start is known live");
    call(
        &b,
        json!({ "op": "session.ended", "session": "s1", "reason": "other",
                "pid": "10", "instance": "h" }),
    )
    .unwrap();
    assert_eq!(live(), 0);
    event("session_ended");
    assert_eq!(live(), 0, "the end's own notify.event revives nothing");
    event("user_acted");
    assert_eq!(live(), 1, "a later event from the process revives it");
}

/// A `session.list` page's cursor is an opaque string: sent back as it came it continues the listing,
/// and anything else is refused rather than read as some other position.
#[test]
fn a_session_list_cursor_is_opaque() {
    let b = backend();
    for i in 0..=jkb_core::claude_session::LIST_CAP {
        b.call(Request::SessionStarted {
            session: format!("s{i:04}"),
            source: "startup".into(),
            pid: "1".into(),
            instance: "h".into(),
            cwd: String::new(),
            inbox: None,
        })
        .unwrap();
    }
    let page = b
        .call(Request::SessionList {
            all: false,
            after: None,
        })
        .unwrap();
    let wire = serde_json::to_value(&page).unwrap();
    assert!(wire["next"].is_string(), "{}", wire["next"]);
    let Response::ClaudeSessions { next, .. } = page else {
        panic!("expected sessions")
    };
    let Response::ClaudeSessions { sessions, next } = b
        .call(Request::SessionList {
            all: false,
            after: next,
        })
        .unwrap()
    else {
        panic!("expected sessions")
    };
    assert_eq!((sessions.len(), next), (1, None));
    for bad in [
        "",
        "{}",
        r#"{"seen_at":1,"session":"s","pid":"1","instance":"h","x":1}"#,
    ] {
        let err = b
            .call(Request::SessionList {
                all: false,
                after: Some(bad.into()),
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Invalid, "{bad}: {err:?}");
    }
}

/// The ops `jkb mcp` needed: a hit's context bounded, saved views listed and run, and `task.add`'s
/// literal title, priority, due and extra placement — with the new fields left off the wire unset.
#[test]
fn the_mcp_ops_are_bounded_and_the_add_fields_optional() {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        jkb_core::view::save(c, m, "open-work", "kind:task")?;
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db.clone());
    for i in 0..3 {
        call(
            &b,
            json!({ "op": "task.add", "text": format!("w{i} !p1 #x=y"), "literal": true,
                    "priority": 2, "due": "2026-07-15", "also": "projects/p" }),
        )
        .unwrap();
    }
    match call(&b, json!({ "op": "view.list" })).unwrap() {
        Response::Views { views, .. } => assert!(views[0].name.ends_with("open-work"), "{views:?}"),
        other => panic!("{other:?}"),
    }
    match call(
        &b,
        json!({ "op": "view.run", "name": "open-work", "limit": 2 }),
    )
    .unwrap()
    {
        Response::Items { items, .. } => {
            assert_eq!(items.len(), 2);
            assert_eq!(
                items[0].snippet.as_deref(),
                Some("w0 !p1 #x=y"),
                "the title word for word"
            );
            assert_eq!(
                (items[0].priority, items[0].due.as_deref()),
                (Some(2), Some("2026-07-15"))
            );
        }
        other => panic!("{other:?}"),
    }
    let e = call(&b, json!({ "op": "view.run", "name": "nope" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    match call(&b, json!({ "op": "kb.query", "dsl": "ns:projects/p/**" })).unwrap() {
        Response::Items { items, .. } => assert_eq!(items.len(), 3, "placed under `also` too"),
        other => panic!("{other:?}"),
    }
    let e = call(
        &b,
        json!({ "op": "kb.context", "item": 1, "n": super::kb::MAX_SEARCH_CONTEXT + 1 }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    let e = call(
        &b,
        json!({ "op": "task.add", "text": "  ", "literal": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    let tight = LocalBackend::new(db).with_read_budget(1);
    match call(&tight, json!({ "op": "view.list" })).unwrap() {
        Response::Views { views, truncated } => assert!(views.is_empty() && truncated),
        other => panic!("{other:?}"),
    }
    let plain = serde_json::to_value(Request::TaskAdd(super::tasks::AddAsk {
        text: "t".into(),
        ..super::tasks::AddAsk::default()
    }))
    .unwrap();
    for field in ["literal", "priority", "due", "also", "body"] {
        assert!(plain.get(field).is_none(), "{field} sent unset: {plain}");
    }
}

/// `task.add` holds the title to the limit after the quick-add modifiers are taken out, and stores a
/// body after it, separated by a blank line wherever the task is homed.
#[test]
fn an_added_title_is_held_to_the_limit_and_the_body_follows_it() {
    let (db, ..) = mutate_fixture();
    let host = LocalBackend::new(db);
    let added = |r: Result<Response, ApiError>| match r.unwrap() {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let content = |uid: &str| match call(&host, json!({ "op": "task.show", "uid": uid })).unwrap() {
        Response::Task { task, .. } => task.item.content.unwrap_or_default(),
        other => panic!("{other:?}"),
    };
    let dep = added(call(
        &host,
        json!({ "op": "task.add", "text": "dep", "managed": true }),
    ));
    // 70 characters of title, and modifiers that would take it well past 72.
    let title = "t".repeat(70);
    let uid = added(call(
        &host,
        json!({ "op": "task.add", "managed": true,
                "text": format!("{title} !p1 #a=b +elsewhere ^{dep}") }),
    ));
    assert_eq!(content(&uid), title);
    // Word for word, 73 characters is one too many, and nothing is written.
    let e = call(
        &host,
        json!({ "op": "task.add", "text": "x".repeat(73), "literal": true, "managed": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(
        e.message.contains("at most 72 characters (73 given)"),
        "{e:?}"
    );
    assert!(e.message.contains(super::tasks::TITLE_REFUSAL), "{e:?}");
    let uid = added(call(
        &host,
        json!({ "op": "task.add", "text": "short", "body": "the detail", "managed": true }),
    ));
    assert_eq!(content(&uid), "short\n\nthe detail");
    // A title of two lines with a body: the second line would silently start the body.
    let e = call(
        &host,
        json!({ "op": "task.add", "text": "one\ntwo", "literal": true, "body": "b", "managed": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    // Homed under a mount the retired `tasks` serializer once wrote, the body is separated the same.
    let uid = added(call(
        &host,
        json!({ "op": "task.add", "text": "homed +repos/in", "body": "a note" }),
    ));
    assert_eq!(content(&uid), "homed\n\na note");
}

/// `task.edit` judges a task's title only when the edit changes it: a long title that is already
/// there (from before the limit, or a file) can still be appended to and its body replaced.
#[test]
fn an_edit_is_held_to_the_title_limit_only_when_it_changes_the_title() {
    let db = Db::open_in_memory().unwrap();
    let long = "l".repeat(300);
    let held = long.clone();
    db.write_txn("t", move |c, m| {
        let mut t = jkb_core::task::NewTask::new("task:long", long.as_str(), Under::inbox_of("t"));
        t.title_source = jkb_core::task::TitleSource::Existing;
        jkb_core::task::create(c, m, &t)?;
        jkb_core::task::create(
            c,
            m,
            &jkb_core::task::NewTask::new("task:short", "short", Under::inbox_of("t")),
        )?;
        Ok(())
    })
    .unwrap();
    let b = LocalBackend::new(db);
    let edit = |uid: &str, text: &str, append: bool| {
        call(
            &b,
            json!({ "op": "task.edit", "uid": uid, "text": text, "append": append }),
        )
    };
    edit("task:long", "appended", true).unwrap();
    edit("task:long", &format!("{held}\n\nnew body"), false).unwrap();
    let e = edit("task:short", &"x".repeat(73), false).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("at most 72 characters"), "{e:?}");
    edit("task:short", &"x".repeat(72), false).unwrap();
}

/// A Save from a draft names the body it started from; a note appended since (an agent's `jkb task
/// edit --append`) makes that base stale, and the replace is refused rather than erasing the note.
#[test]
fn a_task_edit_replace_against_a_stale_base_is_refused_and_writes_nothing() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let id = db
        .write_txn("t", |c, m| {
            jkb_core::task::create(
                c,
                m,
                &jkb_core::task::NewTask::new("task:t", "Title", Under::inbox_of("t")),
            )
        })
        .unwrap();
    let body = || {
        db.read(move |c| jkb_core::item::get_content(c, id))
            .unwrap()
            .unwrap_or_default()
    };
    let base = body();
    call(
        &b,
        json!({ "op": "task.edit", "uid": "task:t", "text": "blocked on X", "append": true }),
    )
    .unwrap();
    let noted = body();
    assert!(noted.contains("blocked on X"), "{noted}");
    let e = call(
        &b,
        json!({ "op": "task.edit", "uid": "task:t", "text": "Title, reworded", "expected": base }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    assert_eq!(body(), noted, "the refused replace wrote nothing");
    // Against the body as it now is, the replace is served; with no base, as before.
    call(
        &b,
        json!({ "op": "task.edit", "uid": "task:t", "text": "Title, reworded", "expected": noted }),
    )
    .unwrap();
    assert_eq!(body(), "Title, reworded");
    call(
        &b,
        json!({ "op": "task.edit", "uid": "task:t", "text": "Again" }),
    )
    .unwrap();
    assert_eq!(body(), "Again");
    // A base guards a replace only.
    let e = call(
        &b,
        json!({ "op": "task.edit", "uid": "task:t", "text": "x", "append": true, "expected": "Again" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert_eq!(body(), "Again");
}

#[test]
fn task_move_reparents_names_the_parent_it_left_and_is_unchanged_when_repeated() {
    let b = backend();
    let add = |r: serde_json::Value| match call(&b, r).unwrap() {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let a = add(json!({ "op": "task.add", "text": "a" }));
    let other = add(json!({ "op": "task.add", "text": "other" }));
    let child = add(json!({ "op": "task.add", "text": "child", "under": a }));
    let moved = |under: &str| match call(
        &b,
        json!({ "op": "task.move", "uid": child, "under": under }),
    )
    .unwrap()
    {
        Response::TaskMoved { moved } => moved,
        other => panic!("{other:?}"),
    };
    let m = moved(&other);
    assert_eq!((m.moved, m.from.as_deref()), (true, Some(a.as_str())));
    assert_eq!(m.under, other);
    let m = moved(&other);
    assert_eq!((m.moved, m.from), (false, None), "already there");
    let kids = |p: &str| match call(&b, json!({ "op": "task.subtasks", "uid": p })).unwrap() {
        Response::Children { children, .. } => children
            .into_iter()
            .map(|c| c.reference)
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(kids(&other), std::slice::from_ref(&child));
    assert!(kids(&a).is_empty());

    let e = call(
        &b,
        json!({ "op": "task.move", "uid": child, "under": "nope" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    let e = call(
        &b,
        json!({ "op": "task.move", "uid": other, "under": child }),
    )
    .unwrap_err();
    assert!(e.message.contains("its own ancestor"), "{e:?}");
}

/// A managed task moves under a task still bound to a line of a retired tasks.md like under any
/// other: nothing syncs that file, so nothing puts the move back.
#[test]
fn task_move_under_a_task_still_bound_to_a_file_goes_through() {
    let (db, inside, _outside, managed) = mutate_fixture();
    let host = LocalBackend::new(db.clone());
    call(
        &host,
        json!({ "op": "task.move", "uid": managed, "under": inside }),
    )
    .unwrap();
    let Response::Children { children, .. } =
        call(&host, json!({ "op": "task.subtasks", "uid": inside })).unwrap()
    else {
        panic!("children")
    };
    assert_eq!(
        children
            .into_iter()
            .map(|c| c.reference)
            .collect::<Vec<_>>(),
        [managed]
    );
}

/// `task.add --under` a task still bound to a line of a retired tasks.md files a managed subtask
/// under it like under any other: nothing syncs that file, so nothing takes the child away again.
#[test]
fn task_add_under_a_task_still_bound_to_a_file_files_a_managed_child() {
    let (db, inside, _outside, _managed) = mutate_fixture();
    let host = LocalBackend::new(db.clone());
    let filed = match call(
        &host,
        json!({ "op": "task.add", "text": "filed", "under": inside }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let Response::Children { children, .. } =
        call(&host, json!({ "op": "task.subtasks", "uid": inside })).unwrap()
    else {
        panic!("children")
    };
    assert_eq!(
        children
            .into_iter()
            .map(|c| c.reference)
            .collect::<Vec<_>>(),
        [filed]
    );
}

/// What a `jkb serve` client keys and may resend: an op that mutates, and never a read — the queue's
/// and the hooks' reads included, though RBAC classes them with the writes as `Hook`.
#[test]
fn mutates_names_the_writes_and_not_the_reads() {
    let op = |v: serde_json::Value| -> Request { serde_json::from_value(v).unwrap() };
    for read in [
        serde_json::json!({ "op": "mq.tail", "topic": "t", "limit": 1 }),
        serde_json::json!({ "op": "mq.inspect" }),
        serde_json::json!({ "op": "notify.open_sessions" }),
        serde_json::json!({ "op": "kb.ls" }),
        serde_json::json!({ "op": "role.whoami" }),
    ] {
        assert!(!op(read.clone()).mutates(), "{read}");
    }
    for write in [
        serde_json::json!({ "op": "task.add", "text": "t" }),
        serde_json::json!({ "op": "mq.send", "topic": "t", "key": "k", "kind": "k.m", "payload": 1, "producer": "p" }),
        serde_json::json!({ "op": "mq.poll", "topic": "t", "group": "g", "max": 1 }),
        serde_json::json!({ "op": "mq.ack", "topic": "t", "group": "g", "seq": 1 }),
    ] {
        assert!(op(write.clone()).mutates(), "{write}");
    }
}

#[test]
fn the_timeline_ops_are_reads_anyone_may_ask_and_answer_through_the_wire() {
    use crate::rbac::{OpPermission, Target};
    let timeline = [
        json!({"op": "timeline.sessions"}),
        json!({"op": "timeline.session", "session": "s-1"}),
        json!({"op": "timeline.task", "uid": "task:t", "after": "1.status.2"}),
        json!({"op": "timeline.plan", "uid": "plan:p"}),
    ];
    for r in &timeline {
        let request: Request = serde_json::from_value(r.clone()).unwrap();
        assert_eq!(request.permission(), OpPermission::Read, "{}", request.op());
        assert!(
            request.is_agent_read(),
            "{} is served on the reader",
            request.op()
        );
        assert!(!request.mutates(), "{}", request.op());
        assert!(matches!(request.target(), Target::Free), "{}", request.op());
    }

    let b = backend();
    b.db.write_txn("t", |c, m| {
        let mut t = jkb_core::task::NewTask::new("task:t", "the task", Under::inbox_of("t"));
        t.home = "tasks/f".into();
        jkb_core::task::create(c, m, &t)
    })
    .unwrap();
    let Response::TimelineTask { task } =
        call(&b, json!({"op": "timeline.task", "uid": "task:t"})).unwrap()
    else {
        panic!("not a timeline_task");
    };
    assert_eq!(task.timeline.uid, "task:t");
    assert_eq!(task.timeline.title, "the task");
    assert_eq!(
        task.graph.task.as_deref(),
        Some("task:t"),
        "the graph is the task's own strategy"
    );
    let wire = serde_json::to_value(Response::TimelineTask { task }).unwrap();
    assert_eq!(wire["result"], "timeline_task");
    assert_eq!(wire["task"]["timeline"]["landing"]["state"], "none");

    let Response::TimelineSessions { overview } =
        call(&b, json!({"op": "timeline.sessions"})).unwrap()
    else {
        panic!("not timeline_sessions");
    };
    assert!(overview.sessions.is_empty() && overview.unattributed.is_empty());
    assert_eq!(
        call(
            &b,
            json!({"op": "timeline.session", "session": "not a session"})
        )
        .unwrap_err()
        .code,
        ErrorCode::Invalid
    );
    assert_eq!(
        call(&b, json!({"op": "timeline.task", "uid": "task:missing"}))
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        call(
            &b,
            json!({"op": "timeline.task", "uid": "task:t", "after": "garbage"})
        )
        .unwrap_err()
        .code,
        ErrorCode::Invalid
    );
    assert!(
        serde_json::from_value::<Request>(
            json!({"op": "timeline.session", "session": "s", "extra": 1})
        )
        .is_err(),
        "an unknown field is refused"
    );
}

/// Newest first: `newest` for the first page, `before` for the next; never with `after`.
#[test]
fn a_sessions_timeline_pages_newest_first_by_before_and_never_both_ways() {
    let b = backend();
    let s = "0f8fad5b-d9cb-469f-a165-70867728950e";
    let Response::TimelineSession { timeline } = call(
        &b,
        json!({"op": "timeline.session", "session": s, "newest": true}),
    )
    .unwrap() else {
        panic!("not timeline_session");
    };
    assert!(timeline.events.is_empty() && timeline.next.is_none());
    assert!(call(
        &b,
        json!({"op": "timeline.session", "session": s, "before": "5.exec.1"})
    )
    .is_ok());
    // A first paint's short page.
    assert!(call(
        &b,
        json!({"op": "timeline.session", "session": s, "newest": true, "limit": 100})
    )
    .is_ok());
    for bad in [
        json!({"op": "timeline.session", "session": s, "after": "5.status.1", "newest": true}),
        json!({"op": "timeline.session", "session": s, "after": "5.status.1", "before": "5.exec.1"}),
        json!({"op": "timeline.session", "session": s, "before": "garbage"}),
        // A limit shortens only a newest-first page.
        json!({"op": "timeline.session", "session": s, "after": "5.status.1", "limit": 100}),
        json!({"op": "timeline.session", "session": s, "limit": 100}),
    ] {
        assert_eq!(
            call(&b, bad.clone()).unwrap_err().code,
            ErrorCode::Invalid,
            "{bad}"
        );
    }
    let wire = serde_json::to_value(Request::TimelineSession {
        session: s.into(),
        after: None,
        before: None,
        newest: false,
        limit: None,
    })
    .unwrap();
    assert_eq!(
        wire,
        json!({"op": "timeline.session", "session": s}),
        "an older daemon reads an oldest-first ask unchanged"
    );
}

/// `session.summary` is a read anyone may ask, served on the reader, and answers through the wire with
/// each session's agents as the live tickets and the records say.
#[test]
fn a_session_summary_is_a_read_and_names_its_live_agents() {
    use crate::rbac::{OpPermission, Target, Tickets};
    use std::sync::Arc;
    let request: Request = serde_json::from_value(
        json!({"op": "session.summary", "sessions": [{"session": "s-1", "branch": "feat"}]}),
    )
    .unwrap();
    assert_eq!(request.permission(), OpPermission::Read);
    assert!(request.is_agent_read() && !request.mutates());
    assert!(matches!(request.target(), Target::Free));
    assert!(
        serde_json::from_value::<Request>(
            json!({"op": "session.summary", "sessions": [{"session": "s-1", "extra": 1}]})
        )
        .is_err(),
        "an unknown field of a session is refused"
    );

    let db = Db::open_in_memory().unwrap();
    let tickets = Arc::new(Tickets::default());
    let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
    let container = match call(&op, json!({ "op": "role.rotate_container" })).unwrap() {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    call(
        &op,
        json!({ "op": "role.map", "agent_type": "implementer", "role": "implementer" }),
    )
    .unwrap();
    let hook = LocalBackend::new(db.clone())
        .with_tickets(Arc::clone(&tickets))
        .with_caller(crate::rbac::Caller::Token(container));
    call(
        &hook,
        json!({ "op": "attest.mint", "session": "s-1", "agent_id": "ag1",
                "agent_type": "implementer", "tool_use_id": "t1" }),
    )
    .unwrap();
    let Response::SessionSummaries { sessions } = call(
        &op,
        json!({"op": "session.summary", "sessions": [{"session": "s-1", "branch": "feat"}]}),
    )
    .unwrap() else {
        panic!("not session_summaries");
    };
    assert_eq!(sessions.len(), 1);
    let card = &sessions[0];
    assert_eq!(
        card.name,
        jkb_core::timeline::SessionName::Branch {
            branch: "feat".into()
        }
    );
    let roles: Vec<(Option<&str>, Option<&str>, bool)> = card
        .agents
        .iter()
        .map(|a| (a.agent_id.as_deref(), a.role.as_deref(), a.live))
        .collect();
    assert_eq!(
        roles,
        [
            (None, Some("coordinator"), false),
            (Some("ag1"), Some("implementer"), true)
        ]
    );
    assert_eq!(card.agents[1].ended_ms, None, "ag1 runs");
    let wire = serde_json::to_value(Response::SessionSummaries { sessions }).unwrap();
    assert_eq!(wire["result"], "session_summaries");
    assert_eq!(wire["sessions"][0]["name"]["rung"], "branch");
    assert_eq!(
        call(
            &op,
            json!({"op": "session.summary", "sessions": [{"session": "not a session"}]})
        )
        .unwrap_err()
        .code,
        ErrorCode::Invalid
    );

    // ag1's `SubagentStop`: the release drops its tickets and records its end, so the card no longer
    // counts it as running (the Sessions design, "A helper agent counts while it runs").
    call(
        &hook,
        json!({ "op": "attest.release", "session": "s-1", "agent_id": "ag1" }),
    )
    .unwrap();
    let Response::SessionSummaries { sessions } = call(
        &op,
        json!({"op": "session.summary", "sessions": [{"session": "s-1"}]}),
    )
    .unwrap() else {
        panic!("not session_summaries");
    };
    // ag1 stays listed, finished: its mint recorded it active, and its stop is later. Only the main
    // agent still runs.
    let running: Vec<Option<&str>> = sessions[0]
        .agents
        .iter()
        .filter(|a| a.ended_ms.is_none())
        .map(|a| a.agent_id.as_deref())
        .collect();
    assert_eq!(running, [None], "{:?}", sessions[0].agents);
    let ends = db
        .read(|c| jkb_core::claude_session::subagent_ends(c, "s-1"))
        .unwrap();
    assert!(ends.contains_key("ag1"), "its end is recorded: {ends:?}");
}

/// An empty agent id names no subagent: `attest.release` treats it like none, releasing the tickets and
/// recording no end (review round 5: it failed `subagent_ended`'s validation after the tickets were
/// released, where it used to be a harmless no-op).
#[test]
fn attest_release_with_an_empty_agent_id_records_nothing_and_succeeds() {
    use crate::rbac::Tickets;
    use std::sync::Arc;
    let db = Db::open_in_memory().unwrap();
    let tickets = Arc::new(Tickets::default());
    let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
    let container = match call(&op, json!({ "op": "role.rotate_container" })).unwrap() {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let hook = LocalBackend::new(db.clone())
        .with_tickets(Arc::clone(&tickets))
        .with_caller(crate::rbac::Caller::Token(container));
    let released = call(
        &hook,
        json!({ "op": "attest.release", "session": "s-1", "agent_id": "" }),
    );
    assert!(
        matches!(released, Ok(Response::TicketsReleased { .. })),
        "{released:?}"
    );
    let ends = db
        .read(|c| jkb_core::claude_session::subagent_ends(c, "s-1"))
        .unwrap();
    assert!(ends.is_empty(), "{ends:?}");
}

/// The hook's records of a subagent, end to end: `attest.active` (its `SubagentStart`) lists it, with
/// its type, as running before it binds or files anything; its stop finishes it; a tool call's
/// `exec.inbox.take` after that (a continued subagent) makes it run again, until its next stop. A
/// repeat that changes nothing writes nothing, and an empty id records nothing.
#[test]
fn a_subagent_runs_from_its_start_and_again_after_a_resume() {
    use crate::rbac::Tickets;
    use std::sync::Arc;
    let db = Db::open_in_memory().unwrap();
    let tickets = Arc::new(Tickets::default());
    let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
    let container = match call(&op, json!({ "op": "role.rotate_container" })).unwrap() {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    call(
        &op,
        json!({ "op": "role.map", "agent_type": "implementer", "role": "implementer" }),
    )
    .unwrap();
    let hook = LocalBackend::new(db.clone())
        .with_tickets(Arc::clone(&tickets))
        .with_caller(crate::rbac::Caller::Token(container));
    let active = |agent: &str| {
        call(
            &hook,
            json!({ "op": "attest.active", "session": "s-1", "agent_id": agent,
                    "agent_type": "implementer" }),
        )
        .unwrap()
    };
    assert!(matches!(active("ag2"), Response::Active { recorded: true }));
    assert!(
        matches!(active("ag2"), Response::Active { recorded: false }),
        "nothing new: no write"
    );
    assert!(matches!(active(""), Response::Active { recorded: false }));

    let ag2 = || {
        let Response::SessionSummaries { sessions } = call(
            &op,
            json!({"op": "session.summary", "sessions": [{"session": "s-1"}]}),
        )
        .unwrap() else {
            panic!("not session_summaries");
        };
        let a = sessions[0]
            .agents
            .iter()
            .find(|a| a.agent_id.as_deref() == Some("ag2"))
            .cloned()
            .unwrap_or_else(|| panic!("ag2 is listed: {:?}", sessions[0].agents));
        (a.agent_type, a.role, a.ended_ms.is_none())
    };
    let running = (Some("implementer".into()), Some("implementer".into()), true);
    let finished = (
        Some("implementer".into()),
        Some("implementer".into()),
        false,
    );
    assert_eq!(ag2(), running, "started: listed with its type, running");

    // The millisecond clock: a stop and a later tool call each need their own instant.
    let tick = || std::thread::sleep(std::time::Duration::from_millis(3));
    let stop = || {
        tick();
        call(
            &hook,
            json!({ "op": "attest.release", "session": "s-1", "agent_id": "ag2" }),
        )
        .unwrap();
    };
    stop();
    assert_eq!(ag2(), finished, "stopped");

    tick();
    call(
        &hook,
        json!({ "op": "exec.inbox.take", "session": "s-1", "agent_id": "ag2" }),
    )
    .unwrap();
    assert_eq!(ag2(), running, "continued: a tool call after its stop");

    stop();
    assert_eq!(ag2(), finished, "its next stop finishes it again");
}

/// The hook backend and database of [`a_handback_ends_a_subagent_and_never_revives_it`].
fn handback_kb() -> (Db, LocalBackend) {
    use crate::rbac::Tickets;
    use std::sync::Arc;
    let db = Db::open_in_memory().unwrap();
    let tickets = Arc::new(Tickets::default());
    let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
    let container = match call(&op, json!({ "op": "role.rotate_container" })).unwrap() {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let hook = LocalBackend::new(db.clone())
        .with_tickets(tickets)
        .with_caller(crate::rbac::Caller::Token(container));
    (db, hook)
}

/// The `PostToolUse` of a subagent's `SubagentHandback` (`exec.inbox.take` with `ends_run`) is its
/// end, never its activity: after its stop it does not revive it, and its end moves to the later time;
/// before a stop (or with the stop lost) it ends it alone. A real resume, a later plain tool call, still
/// runs it again, and its next stop finishes it (the latest end wins). Without an agent id it is a
/// plain take.
#[test]
fn a_handback_ends_a_subagent_and_never_revives_it() {
    let (db, hook) = handback_kb();
    let tick = || std::thread::sleep(std::time::Duration::from_millis(3));
    let send = |v: serde_json::Value| call(&hook, v).unwrap();
    let take = |agent: &str| {
        tick();
        send(json!({ "op": "exec.inbox.take", "session": "s-1", "agent_id": agent }));
    };
    let handback = |agent: &str| {
        tick();
        let r = send(
            json!({ "op": "exec.inbox.take", "session": "s-1", "agent_id": agent,
                             "ends_run": true }),
        );
        assert!(
            matches!(&r, Response::ExecInboxTaken { lines, ids, open }
                if lines.is_empty() && ids.is_empty() && open.is_empty()),
            "{r:?}"
        );
    };
    let stop = |agent: &str| {
        tick();
        send(json!({ "op": "attest.release", "session": "s-1", "agent_id": agent }));
    };
    let running = || {
        db.read(|c| jkb_core::claude_session::running_subagents(c))
            .unwrap()
    };
    let end = |agent: &str| {
        db.read(|c| jkb_core::claude_session::subagent_ends(c, "s-1"))
            .unwrap()
            .get(agent)
            .copied()
    };

    // (1) Stop, then the handback's trailing `PostToolUse`: still finished, ended at the later time.
    take("ag1");
    stop("ag1");
    let stopped = end("ag1").unwrap();
    handback("ag1");
    assert!(!running().contains(&"ag1".to_owned()), "{:?}", running());
    assert!(
        end("ag1").unwrap() > stopped,
        "the handback's later end wins"
    );

    // (2) The handback first, then its stop, or no stop at all: finished either way.
    take("ag2");
    handback("ag2");
    assert!(
        !running().contains(&"ag2".to_owned()),
        "a lost stop: still ended"
    );
    let handed = end("ag2").unwrap();
    stop("ag2");
    assert!(!running().contains(&"ag2".to_owned()));
    assert!(end("ag2").unwrap() > handed);

    // (3) A real resume: a later plain tool call reopens it, and its next stop finishes it again.
    take("ag1");
    assert!(running().contains(&"ag1".to_owned()), "resumed");
    stop("ag1");
    assert!(!running().contains(&"ag1".to_owned()), "stopped again");

    // The session card reads the same.
    let Response::SessionSummaries { sessions } =
        send(json!({"op": "session.summary", "sessions": [{"session": "s-1"}]}))
    else {
        panic!("not session_summaries");
    };
    let mut ended: Vec<(Option<&str>, bool)> = sessions[0]
        .agents
        .iter()
        .filter(|a| a.agent_id.is_some())
        .map(|a| (a.agent_id.as_deref(), a.ended_ms.is_some()))
        .collect();
    ended.sort_unstable();
    assert_eq!(ended, [(Some("ag1"), true), (Some("ag2"), true)]);

    // (5) No agent id, or an empty one: a plain take, recording nothing.
    tick();
    let r = send(json!({ "op": "exec.inbox.take", "session": "s-1", "ends_run": true }));
    assert!(matches!(r, Response::ExecInboxTaken { .. }), "{r:?}");
    let r = send(
        json!({ "op": "exec.inbox.take", "session": "s-1", "agent_id": "",
                         "ends_run": true }),
    );
    assert!(matches!(r, Response::ExecInboxTaken { .. }), "{r:?}");
    let ends = db
        .read(|c| jkb_core::claude_session::subagent_ends(c, "s-1"))
        .unwrap();
    assert_eq!(ends.len(), 2, "{ends:?}");
    // A malformed session is refused, as by a plain take.
    let bad = call(
        &hook,
        json!({ "op": "exec.inbox.take", "session": "not a session", "agent_id": "ag3",
                "ends_run": true }),
    );
    assert_eq!(bad.unwrap_err().code, ErrorCode::Invalid);
}

/// `ends_run` is wire-compatible both ways: absent when false, and a request without it (an older
/// pinned hook) parses as false.
#[test]
fn ends_run_is_absent_when_false_and_defaults_to_false() {
    let plain = Request::ExecInboxTake {
        session: "s".into(),
        agent_id: Some("a".into()),
        open: false,
        ends_run: false,
    };
    let wire = serde_json::to_value(&plain).unwrap();
    assert!(wire.get("ends_run").is_none(), "{wire}");
    let back: Request =
        serde_json::from_value(json!({ "op": "exec.inbox.take", "session": "s", "agent_id": "a" }))
            .unwrap();
    assert!(matches!(
        back,
        Request::ExecInboxTake {
            ends_run: false,
            ..
        }
    ));
    let ending = Request::ExecInboxTake {
        session: "s".into(),
        agent_id: Some("a".into()),
        open: false,
        ends_run: true,
    };
    let wire = serde_json::to_value(&ending).unwrap();
    assert_eq!(wire["ends_run"], true, "{wire}");
    let back: Request = serde_json::from_value(wire).unwrap();
    assert!(matches!(
        back,
        Request::ExecInboxTake { ends_run: true, .. }
    ));
}

/// Recording a subagent's activity is observation: when it fails (here a trigger refuses every write
/// to its table), the mint it rides on still hands out its one ticket, which is live and released by
/// its call as usual, and the take still answers. Only `attest.active` itself reports the failure.
#[test]
fn a_failing_activity_record_leaves_the_mint_and_the_take_intact() {
    use crate::rbac::Tickets;
    use std::sync::Arc;
    let db = Db::open_in_memory().unwrap();
    let tickets = Arc::new(Tickets::default());
    let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
    let container = match call(&op, json!({ "op": "role.rotate_container" })).unwrap() {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let hook = LocalBackend::new(db.clone())
        .with_tickets(Arc::clone(&tickets))
        .with_caller(crate::rbac::Caller::Token(container));
    db.write_txn("test", |c, _| {
        c.execute_batch(
            "CREATE TRIGGER refuse_activity BEFORE INSERT ON claude_subagent_activity
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )?;
        Ok(())
    })
    .unwrap();

    let token = match call(
        &hook,
        json!({ "op": "attest.mint", "session": "s-1", "agent_id": "ag1",
                "agent_type": "implementer", "tool_use_id": "t1" }),
    ) {
        Ok(Response::Ticket { token }) => token,
        other => panic!("the mint goes ahead: {other:?}"),
    };
    let ticket = tickets.get(&token).unwrap();
    assert!(ticket.is_some(), "the ticket it handed out is live");
    let acting = tickets.acting().unwrap();
    assert_eq!(acting.len(), 1, "exactly one ticket: {acting:?}");

    let take_answer = call(
        &hook,
        json!({ "op": "exec.inbox.take", "session": "s-1", "agent_id": "ag1" }),
    );
    assert!(
        matches!(take_answer, Ok(Response::ExecInboxTaken { .. })),
        "the take goes ahead: {take_answer:?}"
    );

    let released = call(
        &hook,
        json!({ "op": "attest.release", "session": "s-1", "tool_use_id": "t1" }),
    );
    assert!(
        matches!(released, Ok(Response::TicketsReleased { count: 1 })),
        "{released:?}"
    );
    assert!(tickets.acting().unwrap().is_empty(), "no stray ticket");
    let act = db
        .read(|c| jkb_core::claude_session::subagent_activity(c, "s-1"))
        .unwrap();
    assert!(act.is_empty(), "nothing was recorded: {act:?}");

    // `attest.active` is the record itself, so its failure is its answer.
    let active = call(
        &hook,
        json!({ "op": "attest.active", "session": "s-1", "agent_id": "ag1" }),
    );
    assert!(active.is_err(), "{active:?}");
}

/// What each op's class sentence must say for that op: the family of ops it belongs to, in the words
/// `OpPermission::describe` uses. One entry per op, so a new op must be worded before this passes.
const OP_WORDS: &[(&str, &str)] = &[
    ("mq.topic_create", "queue"),
    ("mq.send", "queue"),
    ("mq.group_create", "queue"),
    ("mq.poll", "queue"),
    ("mq.ack", "queue"),
    ("mq.group_delete", "queue"),
    ("mq.compact", "compact the queue"),
    ("mq.inspect", "queue"),
    ("mq.tail", "queue"),
    ("notify.event", "notifications"),
    ("notify.open_sessions", "notifications"),
    ("notify.gone", "notifications"),
    ("session.started", "session registry"),
    ("session.ended", "session registry"),
    ("session.gone", "session registry"),
    ("session.gone_many", "session registry"),
    ("session.list", "session registry"),
    ("session.state", "session registry"),
    ("session.observe", "session registry"),
    ("session.rename", "rename sessions"),
    ("session.send", "send work to running sessions"),
    ("session.strategy", "a session's work"),
    ("session.autonomy", "work autonomously"),
    ("session.role", "the role a session acts as"),
    ("kb.ambient", "knowledge base"),
    ("kb.query", "items"),
    ("kb.ls", "items"),
    ("kb.tree", "items"),
    ("kb.cat", "items"),
    ("kb.grep", "items"),
    ("kb.search", "items"),
    ("kb.related", "items"),
    ("kb.blobs", "items"),
    ("kb.blob", "items"),
    ("kb.context", "items"),
    ("kb.health", "knowledge base"),
    ("kb.history", "history"),
    ("item.show", "items"),
    ("inv.read", "knowledge base"),
    ("ns.list", "namespaces"),
    ("view.list", "views"),
    ("view.run", "views"),
    ("task.ready", "tasks"),
    ("task.show", "tasks"),
    ("task.subtasks", "tasks"),
    ("task.why", "tasks"),
    ("task.facts", "tasks"),
    ("task.by_branch", "tasks"),
    ("task.review_findings", "tasks"),
    ("task.claims", "tasks"),
    ("task.staging", "tasks"),
    ("task.unplanned", "tasks"),
    ("task.board", "tasks"),
    ("queue.show", "work queues"),
    ("queue.prompt", "work queues"),
    ("queue.propose", "propose a work queue"),
    ("queue.accept", "accept"),
    ("queue.reject", "reject"),
    ("queue.pin", "pin"),
    ("queue.unpin", "unpin"),
    ("queue.move", "move work-queue"),
    ("onboard.status", "tasks"),
    ("task.pr_facts", "tasks"),
    ("task.open_in_repo", "tasks"),
    ("repo.gate", "tasks"),
    ("removal.list", "removals"),
    ("lease.get", "leases"),
    ("role.list", "roles"),
    ("role.whoami", "roles"),
    ("role.bind", "bind an attested agent"),
    ("board.post", "message board"),
    ("board.read", "message board"),
    ("board.topics", "message board"),
    ("board.check", "message board"),
    ("workflow.show", "workflows"),
    ("workflow.strategies", "workflows"),
    ("workflow.approvals", "workflows"),
    ("workflow.waiting", "workflows"),
    ("workflow.graph", "workflows"),
    ("workflow.roles", "workflows"),
    ("workflow.agents", "workflows"),
    ("workflow.agent", "workflows"),
    ("design.list", "designs"),
    ("design.cat", "designs"),
    ("design.export", "designs"),
    ("design.state", "designs"),
    ("design.spans", "designs"),
    ("design.threads", "designs"),
    ("design.plan", "designs"),
    ("design.plans", "designs"),
    ("design.prompt", "designs"),
    ("design.prompts", "designs"),
    ("design.prompt_of", "designs"),
    ("timeline.sessions", "timelines"),
    ("timeline.session", "timelines"),
    ("timeline.task", "timelines"),
    ("timeline.plan", "timelines"),
    ("trace.task", "timelines"),
    ("trace.session", "timelines"),
    ("trace.report", "timelines"),
    ("trace.status", "timelines"),
    ("session.summary", "timelines"),
    ("work.floor", "timelines"),
    ("staging.retire", "retire a staging branch"),
    ("staging.history", "staging branches share history"),
    ("exec.status", "run requests"),
    ("exec.list", "run requests"),
    ("exec.describe", "run requests"),
    ("exec.follow", "run requests"),
    ("exec.chain.status", "run requests"),
    ("exec.chain.list", "run requests"),
    ("exec.inbox.take", "hand a session the results"),
    ("exec.inbox.ack", "hand a session the results"),
    ("exec.inbox.due", "inbox socket"),
    ("exec.inbox.claim", "inbox socket"),
    ("exec.inbox.report", "inbox socket"),
    ("task.add", "add tasks"),
    ("task.set", "fields"),
    ("task.edit", "text"),
    ("task.tag", "tags"),
    ("task.depend", "dependencies"),
    ("task.undepend", "dependencies"),
    ("task.place", "placement"),
    ("task.move", "placement"),
    ("task.move_many", "placement"),
    ("task.suggest_step", "tasks"),
    ("task.unplace", "placement"),
    ("task.bind", "bindings"),
    ("ingest.text", "ingest text"),
    ("inv.write", "investigations"),
    ("task.locate", "worktree location"),
    ("task.pr_record", "pull request"),
    ("task.pr_absent", "pull request"),
    ("task.claim", "claim"),
    ("task.decline", "decline"),
    ("task.release", "release work"),
    ("task.start", "start"),
    ("task.land_target", "where a task's work"),
    ("task.take", "take"),
    ("task.abandon", "abandon"),
    ("lease.take", "land lease"),
    ("lease.release", "land lease"),
    ("removal.add", "queue"),
    ("removal.archived", "archive"),
    ("removal.cancel", "cancel"),
    ("removal.cancel_task", "cancel"),
    ("removal.drop", "drop worktree removals"),
    ("task.review_file", "file"),
    ("task.review_record", "record a review"),
    ("task.land", "land a task"),
    ("task.land_check", "check whether it may land"),
    ("task.landed", "record a landing"),
    ("task.close_merged", "merged elsewhere"),
    ("workflow.fire", "fire"),
    ("workflow.observe", "observe"),
    ("workflow.declare", "declare"),
    ("design.create", "create"),
    ("design.move", "move"),
    ("design.split", "split"),
    ("design.thread_reply", "reply to threads"),
    ("design.apply", "apply changes"),
    ("design.edit", "edit"),
    ("design.send_back", "edit"),
    ("design.undo_change", "edit"),
    ("design.span", "parts"),
    ("design.stage", "stage"),
    ("design.plan_create", "plans"),
    ("design.plan_step", "plans"),
    ("design.plan_split_step", "plans"),
    ("design.prompt_record", "prompts"),
    ("design.target", "targets"),
    ("design.history", "history flags"),
    ("design.grant_record", "record edit"),
    ("design.sources", "sources"),
    ("design.approve", "approve a part of a design"),
    ("design.approve_change", "approve a part of a design"),
    ("design.approve_changes", "approve a part of a design"),
    ("role.grant", "hand out"),
    ("role.revoke", "revoke"),
    ("attest.mint", "vouch"),
    ("attest.park", "vouch"),
    ("attest.release", "vouch"),
    ("attest.active", "vouch"),
    ("session.pulse", "transcripts grow"),
    ("attest.may_edit", "whether an agent may edit files"),
    ("exec.request", "ask the operator"),
    ("exec.withdraw", "withdraw such a request"),
    ("exec.chain.request", "ask the operator"),
    ("exec.chain.withdraw", "withdraw such a request"),
    ("design.thread_start", "start and resolve design threads"),
    ("design.request_changes", "start and resolve design threads"),
    ("design.thread_resolve", "start and resolve design threads"),
    ("design.approve_selection", "approve selections"),
    ("task.review_waive", "waive reviews"),
    ("task.ran_on_host", "ran on the host"),
    ("task.reclaim", "reclaim work"),
    ("lease.break", "break leases"),
    ("item.rm", "remove items"),
    ("ns.mv", "move namespaces"),
    ("ns.step", "move namespaces"),
    ("role.map", "map agent types"),
    ("role.rotate_container", "rotate the container credential"),
    ("workflow.set", "choose"),
    ("workflow.define", "define strategies"),
    ("workflow.revisit", "revisit designs"),
    ("workflow.agent_copy", "edit agent templates"),
    ("workflow.agent_set", "edit agent templates"),
    ("design.compact", "compact the queue and designs"),
    ("design.retire", "retire"),
    ("design.restore", "restore designs"),
    ("exec.begin", "approve"),
    ("exec.decline", "decline"),
    ("exec.chain.approve", "approve"),
    ("exec.chain.decline", "decline"),
    ("exec.chain.stop", "approve"),
    ("exec.refuse", "refuse"),
    ("exec.finish", "finish run requests"),
    ("exec.output", "run"),
    ("staging.land", "staging branch"),
    ("exec.land.due", "land runner"),
    ("exec.land.claim", "land runner"),
    ("repo.protect", "protect"),
    ("repo.scrub", "landing scan"),
    ("repo.land_profile", "land profile"),
    ("repo.forge", "pin a repository's forge"),
    ("repo.forge.show", "forge pin"),
    ("check.record", "record a check run"),
    ("check.begin", "record a check run"),
    ("check.finish", "record a check run"),
    ("check.show", "check runs"),
    ("check.reuse", "check runs"),
    ("check.waive", "waive failing ci"),
    ("session.gate.get", "landing gates"),
    ("session.gate.set", "landing gate"),
    ("staging.ci.state", "ci state"),
    ("staging.ci.poll", "ci poller"),
    ("ci.watch", "watching it until it finishes"),
    ("ci.state", "a commit's ci"),
];

/// Every op's class sentence names the family the op belongs to, so the Roles view's plain words
/// cover every op a role may run, not just the first ones thought of.
#[test]
fn every_op_class_sentence_names_each_op_it_admits() {
    for r in samples() {
        let op = r.op();
        let word = OP_WORDS
            .iter()
            .find(|(o, _)| *o == op)
            .unwrap_or_else(|| panic!("{op}: add it to OP_WORDS, and word its class's sentence"))
            .1;
        let class = r.permission();
        let sentence = class.describe().to_lowercase();
        assert!(
            sentence.contains(word),
            "{op} is a {} op, but its sentence does not say \"{word}\": {sentence}",
            jkb_rbac::Permission::name(class)
        );
    }
    assert_eq!(OP_WORDS.len(), Request::OPS.len(), "one entry per op");
}

/// The uid of what contains the item `uid`.
fn container_uid(db: &Db, uid: &str) -> Option<String> {
    let uid = uid.to_owned();
    db.read(move |c| {
        let id = jkb_core::item::id_for_uid(c, &uid)?.unwrap();
        Ok(match jkb_core::containment::parent(c, id)? {
            Some(p) => jkb_core::item::get(c, p)?.map(|m| m.uid),
            None => None,
        })
    })
    .unwrap()
}

/// Test 11: from inside a mounted repo, `task.add` with no `--under` files the task in the repo's
/// Open work › Inbox, homed in its inbox — or with `--backlog`, homed in its backlog under the same
/// step; `--under <step>` files it there; `--under` a task in no plan is refused.
#[test]
fn task_add_in_a_repo_files_under_its_inbox_or_the_step_named() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let added = |r: serde_json::Value| match call(&b, r).unwrap() {
        Response::Added { added } => added,
        other => panic!("{other:?}"),
    };
    let plain = added(json!({ "op": "task.add", "text": "plain" }));
    assert_eq!(plain.home, "tasks/repos/t/inbox");
    assert_eq!(
        container_uid(&db, &plain.uid).as_deref(),
        Some("step:inbox@t")
    );
    let later = added(json!({ "op": "task.add", "text": "later", "backlog": true }));
    assert_eq!(later.home, "tasks/repos/t/.backlog");
    assert_eq!(
        container_uid(&db, &later.uid).as_deref(),
        Some("step:inbox@t")
    );
    let step = a_step(&db);
    let planned = added(json!({ "op": "task.add", "text": "planned", "under": step }));
    assert_eq!(
        container_uid(&db, &planned.uid).as_deref(),
        Some(step.as_str())
    );

    let loose = plain.uid.clone();
    db.write_txn("t", move |c, m| {
        let id = jkb_core::item::id_for_uid(c, &loose)?.unwrap();
        let inbox = jkb_core::containment::parent(c, id)?.unwrap();
        jkb_core::edge::unlink(c, m, inbox, id, jkb_types::EdgeType::ParentOf)?;
        jkb_core::containment::uncontain(c, m, id).map(|_| ())
    })
    .unwrap();
    let e = call(
        &b,
        json!({ "op": "task.add", "text": "under loose", "under": plain.uid }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("under no sprint"), "{e:?}");
}

/// Where repo `app` is checked out in the triage-step tests.
const APP_DIR: &str = "/jkb-test/repo-app";

/// Whether the item `uid` exists.
fn exists(db: &Db, uid: &str) -> bool {
    let uid = uid.to_owned();
    db.read(move |c| jkb_core::item::id_for_uid(c, &uid))
        .unwrap()
        .is_some()
}

/// How many items have uid `uid`: a second filing must reuse a triage tree, never build a second.
fn rows_with_uid(db: &Db, uid: &str) -> i64 {
    let uid = uid.to_owned();
    db.read(move |c| {
        Ok(
            c.query_row("SELECT count(*) FROM items WHERE uid = ?1", [&uid], |r| {
                r.get(0)
            })?,
        )
    })
    .unwrap()
}

/// `--under step:inbox@<repo>` — the triage step every filing prompt names — works on a database
/// where nothing has been filed in that repo yet: the Open work tree is created on demand, the task
/// homed in the repo's backlog with `--backlog`, and a second filing reuses the tree.
#[test]
fn task_add_under_a_repos_triage_step_creates_it_on_demand() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    crate::test_repo::mount_repo(&db, "app", APP_DIR);
    assert!(!exists(&db, "design:open-work@app"), "no tree yet");
    let added = |text: &str| match call(
        &b,
        json!({ "op": "task.add", "text": text, "backlog": true,
                "under": "step:inbox@app", "cwd": APP_DIR }),
    )
    .unwrap()
    {
        Response::Added { added } => added,
        other => panic!("{other:?}"),
    };
    let first = added("first");
    assert_eq!(first.home, "tasks/repos/app/.backlog");
    assert_eq!(
        container_uid(&db, &first.uid).as_deref(),
        Some("step:inbox@app")
    );
    let second = added("second");
    assert_eq!(
        container_uid(&db, &second.uid).as_deref(),
        Some("step:inbox@app")
    );
    for uid in [
        "design:open-work@app",
        "plan:open-work@app",
        "step:inbox@app",
    ] {
        assert_eq!(rows_with_uid(&db, uid), 1, "{uid}");
    }
}

/// Where repo `repo-a` is checked out in the step-repository homing tests.
const REPO_A_DIR: &str = "/jkb-test/repo-a";

/// Every namespace the item `uid` is placed in, with its role, sorted.
fn placements_of(db: &Db, uid: &str) -> Vec<(String, String)> {
    let uid = uid.to_owned();
    let mut out = db
        .read(move |c| {
            Ok(c.prepare(
                "SELECT n.path, p.role FROM placements p
                   JOIN namespaces n ON n.id = p.namespace_id
                   JOIN items i ON i.id = p.item_id WHERE i.uid = ?1",
            )?
            .query_map([&uid], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<(String, String)>, _>>()?)
        })
        .unwrap();
    out.sort();
    out
}

/// A KB with `repos/repo-a` mounted at [`REPO_A_DIR`] and `repo-b` known, for a caller standing in
/// repo-a filing under repo-b's triage step.
fn two_repos() -> (Db, LocalBackend) {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    crate::test_repo::mount_repo(&db, "repo-a", REPO_A_DIR);
    crate::test_repo::know(&db, &["repo-b"]);
    (db, b)
}

/// A task filed `--under` another repository's step is homed in that step's repository, whatever
/// the cwd: measured 2026-12-30, a coordinator in jkb's worktree filed client repos' tasks into
/// `tasks/repos/jkb/inbox`.
#[test]
fn task_add_under_another_repos_step_is_homed_in_the_steps_repo() {
    let (db, b) = two_repos();
    let added = match call(
        &b,
        json!({ "op": "task.add", "text": "theirs", "under": "step:inbox@repo-b",
                "cwd": REPO_A_DIR }),
    )
    .unwrap()
    {
        Response::Added { added } => added,
        other => panic!("{other:?}"),
    };
    assert_eq!(added.home, "tasks/repos/repo-b/inbox");
    assert_eq!(
        placements_of(&db, &added.uid),
        vec![
            ("tasks/inbox".to_owned(), "reference".to_owned()),
            ("tasks/repos/repo-b/inbox".to_owned(), "primary".to_owned()),
        ]
    );
    assert_eq!(
        container_uid(&db, &added.uid).as_deref(),
        Some("step:inbox@repo-b")
    );

    // `--backlog` goes to the step's repository's backlog, with no global-backlog question.
    let later = match call(
        &b,
        json!({ "op": "task.add", "text": "later", "under": "step:inbox@repo-b",
                "backlog": true, "cwd": REPO_A_DIR }),
    )
    .unwrap()
    {
        Response::Added { added } => added,
        other => panic!("{other:?}"),
    };
    assert_eq!(later.home, "tasks/repos/repo-b/.backlog");
}

/// An explicit home in the caller's repository under another repository's step is refused, by
/// `--home` and by a `+<ns>` alike, and writes nothing.
#[test]
fn task_add_with_a_home_in_another_repo_than_the_steps_is_refused() {
    let (db, b) = two_repos();
    for (text, home) in [
        ("by home", Some("tasks/repos/repo-a/inbox")),
        ("by plus +repos/repo-a/x", None),
    ] {
        let mut ask = json!({ "op": "task.add", "text": text, "under": "step:inbox@repo-b",
                              "cwd": REPO_A_DIR });
        if let Some(home) = home {
            ask["home"] = json!(home);
        }
        let e = call(&b, ask).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
        assert!(
            e.message.contains("repo `repo-b`'s plan")
                && e.message.contains("tasks/repos/repo-b/inbox"),
            "{e:?}"
        );
    }
    let filed = db
        .read(|c| {
            Ok(
                c.query_row("SELECT count(*) FROM items WHERE kind = 'task'", [], |r| {
                    r.get::<_, i64>(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(filed, 0, "nothing written");
}

/// A step whose design is placed nowhere names no repository, so the ambient mount homes the task.
#[test]
fn task_add_under_a_step_of_a_design_placed_nowhere_homes_by_the_cwd() {
    let (db, b) = two_repos();
    let step = a_step_in_no_repo(&db);
    let added = match call(
        &b,
        json!({ "op": "task.add", "text": "here", "under": step, "cwd": REPO_A_DIR }),
    )
    .unwrap()
    {
        Response::Added { added } => added,
        other => panic!("{other:?}"),
    };
    assert_eq!(added.home, "tasks/repos/repo-a/inbox");
}

/// A swarm files a follow-up already settled for its run, in one write: the coordinator's filed line
/// carries `#swarm-settled=<owner>` (an owner is `<host>:<pid>`), and the tag is written in the
/// transaction that creates the task, so no compaction can fall between the add and the settle.
#[test]
fn a_follow_up_filed_with_its_settled_tag_is_settled_in_the_same_transaction() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    crate::test_repo::mount_repo(&db, "app", APP_DIR);
    let added = match call(
        &b,
        json!({ "op": "task.add", "under": "step:inbox@app", "cwd": APP_DIR,
                "text": "a stray guard — src/lib.rs:12 !p2 #swarm-settled=box:4242" }),
    )
    .unwrap()
    {
        Response::Added { added } => added,
        other => panic!("{other:?}"),
    };
    let id = added.id;
    let (title, tags, txns) = db
        .read(move |c| {
            let title = jkb_core::item::get(c, jkb_types::ItemId::new(id))?
                .unwrap()
                .content;
            let tags = c
                .prepare("SELECT facet, value FROM tag_applications WHERE item_id = ?1")?
                .query_map([id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            // The item's insert and the tag's, by the changelog: one transaction id between them.
            let txns = c
                .prepare(
                    "SELECT DISTINCT c.entity_type, c.txn_id FROM changelog c
                     WHERE (c.entity_type = 'items' AND c.entity_id = ?1)
                        OR (c.entity_type = 'tag_applications' AND c.entity_id IN
                            (SELECT CAST(rowid AS TEXT) FROM tag_applications WHERE item_id = ?1))",
                )?
                .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok((title, tags, txns))
        })
        .unwrap();
    let title = title.unwrap_or_default();
    assert!(
        title.starts_with("a stray guard — src/lib.rs:12") && !title.contains('#'),
        "{title:?}"
    );
    assert!(
        tags.contains(&("swarm-settled".to_owned(), "box:4242".to_owned())),
        "{tags:?}"
    );
    let ids: std::collections::BTreeSet<i64> = txns.iter().map(|(_, t)| *t).collect();
    let kinds: std::collections::BTreeSet<&str> = txns.iter().map(|(e, _)| e.as_str()).collect();
    assert_eq!(
        kinds,
        ["items", "tag_applications"].into_iter().collect(),
        "{txns:?}"
    );
    assert_eq!(
        ids.len(),
        1,
        "the add and the settle are one write: {txns:?}"
    );
}

/// The triage step of a repo this knowledge base does not know is not found, named with how to
/// check the repo, and builds nothing.
#[test]
fn task_add_under_an_unknown_repos_triage_step_is_not_found_and_builds_nothing() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let e = call(
        &b,
        json!({ "op": "task.add", "text": "x", "under": "step:inbox@nope" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    assert!(
        e.message.contains("repo `nope`") && e.message.contains("jkb design ls --repo nope"),
        "{e:?}"
    );
    assert!(!exists(&db, "design:open-work@nope"));
    assert!(!exists(&db, "plan:open-work@nope"));
}

/// `task.move --under step:inbox@<repo>` creates the triage step on demand, as `task.add` does.
#[test]
fn task_move_under_a_repos_triage_step_creates_it_on_demand() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let step = a_step(&db);
    let Response::Added { added } = call(
        &b,
        json!({ "op": "task.add", "text": "planned", "under": step }),
    )
    .unwrap() else {
        panic!("added")
    };
    crate::test_repo::know(&db, &["app"]);
    assert!(!exists(&db, "step:inbox@app"));
    match call(
        &b,
        json!({ "op": "task.move", "uid": added.uid, "under": "step:inbox@app" }),
    )
    .unwrap()
    {
        Response::TaskMoved { moved } => {
            assert!(moved.moved, "{moved:?}");
            assert_eq!(moved.under, "step:inbox@app");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        container_uid(&db, &added.uid).as_deref(),
        Some("step:inbox@app")
    );
}

/// Test 13: a review's findings are filed in the Open work › Inbox of the repo the review's
/// namespace names (`finding_under`).
#[test]
fn review_findings_are_filed_in_the_reviewed_repos_inbox() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    crate::test_repo::know(&db, &["web"]);
    let Response::ReviewFiled { filed } = call(
        &b,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": "repos/web/codereviews/r1",
                "findings": [{ "severity": "nit", "summary": "a nit" },
                             { "severity": "must-fix", "summary": "a bug" }] }),
    )
    .unwrap() else {
        panic!("filed")
    };
    assert_eq!(filed.uids.len(), 2);
    for uid in &filed.uids {
        assert_eq!(container_uid(&db, uid).as_deref(), Some("step:inbox@web"));
    }
    // A review namespace naming no repo has no Inbox to file into.
    let e = call(
        &b,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": "reviews/r2", "findings": [{ "severity": "nit", "summary": "x" }] }),
    )
    .unwrap_err();
    assert!(e.message.contains("repos/<repo>/codereviews/"), "{e:?}");
    assert!(
        !e.message.contains("--under"),
        "no advice this surface cannot take: {e:?}"
    );
}

/// A review namespace naming a repo the knowledge base does not know (a mistyped
/// `repos/<repo>/codereviews/…`) is refused with this surface's own remedy — a codereviews
/// namespace of a repo it knows, never `--under`, which a filing cannot take — and builds nothing.
#[test]
fn a_review_naming_an_unknown_repo_is_refused_with_its_own_remedy() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let e = call(
        &b,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": "repos/jbk/codereviews/r1",
                "findings": [{ "severity": "nit", "summary": "x" }] }),
    )
    .unwrap_err();
    assert!(e.message.contains("repo `jbk`"), "{e:?}");
    assert!(e.message.contains("repos/<repo>/codereviews/"), "{e:?}");
    assert!(
        !e.message.contains("--under"),
        "no advice this surface cannot take: {e:?}"
    );
    let built = db
        .read(|c| {
            Ok((
                jkb_core::ns::get(c, "repos/jbk")?.is_some(),
                jkb_core::item::id_for_uid(c, "design:open-work@jbk")?.is_some(),
            ))
        })
        .unwrap();
    assert_eq!(built, (false, false));
}

/// Agent tracing's reads are authorized exactly as the timelines they extend: the same class, the
/// same agent-read answer, no design text and no task target.
#[test]
fn trace_ops_are_authorized_as_timeline_ops() {
    let timeline = Request::TimelineTask {
        uid: "task:x".into(),
        after: None,
    };
    for r in [
        Request::TraceTask {
            uid: "task:x".into(),
        },
        Request::TraceSession {
            session: "s".into(),
        },
        Request::TraceReport { since_ms: 0 },
        Request::TraceStatus {},
    ] {
        assert_eq!(r.permission(), timeline.permission(), "{}", r.op());
        assert_eq!(r.is_agent_read(), timeline.is_agent_read(), "{}", r.op());
        assert_eq!(
            r.design_text_task(),
            timeline.design_text_task(),
            "{}",
            r.op()
        );
        assert_eq!(
            format!("{:?}", r.target()),
            format!("{:?}", timeline.target()),
            "{}",
            r.op()
        );
    }
}

/// `ErrorCode::ALL` is every code once, and each is read back as itself from the spelling serde
/// writes: the list jkb-cli's `ui_wire` renders into the ui's `WIRE_ERROR_CODES`.
#[test]
fn every_error_code_is_in_all_once_and_round_trips_through_serde() {
    let mut seen = std::collections::BTreeSet::new();
    for &code in ErrorCode::ALL {
        let wire = serde_json::to_value(code).unwrap();
        let spelt = wire
            .as_str()
            .expect("a code serializes as a string")
            .to_owned();
        assert_eq!(
            serde_json::from_value::<ErrorCode>(wire).unwrap(),
            code,
            "{spelt}"
        );
        assert!(
            seen.insert(spelt.clone()),
            "{spelt} is in ErrorCode::ALL twice"
        );
    }
    assert_eq!(seen.len(), ErrorCode::ALL.len());
    assert_eq!(ErrorCode::ALL.last(), Some(&ErrorCode::Unknown));
}

/// Rewrite `ui/core/test/fixtures/api-wire.json` instead of comparing with it.
const WRITE_API_FIXTURE: &str = "JKB_WRITE_API_FIXTURE";

/// The onboarding answer's checks: one in each [`jkb_core::onboard::CheckState`]. The match is
/// exhaustive, so a new state fails to compile here until the fixture shows it (add it to the list).
fn onboard_checks() -> Vec<jkb_core::onboard::Check> {
    use jkb_core::onboard::{Check, CheckState};
    [
        CheckState::Done,
        CheckState::Missing,
        CheckState::Attention,
        CheckState::Info,
        CheckState::Unknown,
    ]
    .into_iter()
    .map(|state| {
        let (name, detail) = match state {
            CheckState::Done => ("repo", "repos/ct is mounted"),
            CheckState::Missing => ("triage_step", "no step:inbox@ct"),
            CheckState::Attention => ("gate", "the stored gate names no script"),
            CheckState::Info => ("strategy", "design-reviewed"),
            CheckState::Unknown => ("sources", "no checkout to read"),
        };
        Check {
            name: name.into(),
            state,
            detail: detail.into(),
        }
    })
    .collect()
}

/// The answers whose shape `@jkb/core` decodes and once read out of the Rust source by regex:
/// `role.whoami`'s (every optional field set), an `in_flight` refusal (one entry in each list) and
/// `onboard.status`'s (one check in each state). Held to `ui/core/test/fixtures/api-wire.json`, which
/// `decodeWhoAmI`, `decodeInFlight` and `decodeOnboardStatus` are tested against, so neither side can
/// rename a field alone.
#[test]
fn the_api_answers_are_the_wire_the_app_decodes() {
    use jkb_core::onboard::{MountFact, OnboardStatus};
    let mount = MountFact {
        namespace: "repos/ct".into(),
        dir: "/r/ct".into(),
        serializer: "document".into(),
        sync_mode: "bidirectional".into(),
        include: Some("**/*.md".into()),
    };
    let answers = json!({
        "whoami": Response::WhoAmI {
            whoami: crate::rbac::WhoAmI {
                label: "ticket:9".into(),
                roles: vec!["implementer".into()],
                task: Some("task:x-1".into()),
                owner: Some("claude-session:11111111-aaaa-4bbb-8ccc-000000000001".into()),
                agent_id: Some("a0b1c2d3e4f5a6b7c".into()),
            },
        },
        "in_flight": crate::queue::tests::in_flight(),
        "onboarding": Response::Onboarding {
            status: OnboardStatus {
                repo: "ct".into(),
                namespace: "repos/ct".into(),
                namespace_exists: true,
                root_mount: Some(mount.clone()),
                mounts: vec![mount],
                triage_step: "step:inbox@ct".into(),
                triage_exists: false,
                overview: vec!["design:ct-1".into()],
                designs: Vec::new(),
                inbox_open: 3,
                legacy: Vec::new(),
                unplanned: 1,
                gate: Some("./scripts/check.sh".into()),
                strategy: "design-reviewed".into(),
                filed: std::collections::BTreeMap::new(),
                checks: onboard_checks(),
            },
        },
    });
    let file = crate::manifest_dir().join("../../ui/core/test/fixtures/api-wire.json");
    if std::env::var_os(WRITE_API_FIXTURE).is_some() {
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
        "{} is not what these ops answer; rewrite it with\n  \
         {WRITE_API_FIXTURE}=1 ./scripts/test.sh -p jkb-api the_api_answers_are_the_wire",
        file.display()
    );
}

/// Whether an op tells the sessions it affects when the operator runs it
/// ([`jkb_core::workflow::notice`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeClass {
    /// Its callee posts an operator notice of what it changed.
    Posts,
    /// It changes nothing a running session works by, or is left out on purpose
    /// (`workflow.define`: a redefinition changes no running task or session grant).
    Silent,
}

/// Every op's [`NoticeClass`]. An exhaustive `match` with no wildcard, so a new op does not compile
/// in the test build until someone classifies it.
#[allow(clippy::too_many_lines)] // one arm per op
pub(crate) const fn notice_class(request: &Request) -> NoticeClass {
    match request {
        Request::SessionStrategy { .. }
        | Request::SessionAutonomy { .. }
        | Request::SessionGateSet { .. }
        | Request::RoleMap { .. }
        | Request::WorkflowFire { .. }
        | Request::WorkflowRevisit { .. }
        | Request::WorkflowSet { .. }
        | Request::WorkflowAgentCopy { .. }
        | Request::WorkflowAgentSet { .. } => NoticeClass::Posts,
        Request::MqTopicCreate { .. }
        | Request::MqSend { .. }
        | Request::MqGroupCreate { .. }
        | Request::MqPoll { .. }
        | Request::MqAck { .. }
        | Request::MqGroupDelete { .. }
        | Request::MqCompact { .. }
        | Request::MqInspect {}
        | Request::MqTail { .. }
        | Request::NotifyEvent { .. }
        | Request::NotifyOpenSessions {}
        | Request::NotifyGone { .. }
        | Request::SessionStarted { .. }
        | Request::SessionEnded { .. }
        | Request::SessionGone { .. }
        | Request::SessionGoneMany { .. }
        | Request::SessionObserve { .. }
        | Request::SessionRename { .. }
        | Request::SessionSend(_)
        | Request::SessionGateGet { .. }
        | Request::SessionRole { .. }
        | Request::SessionList { .. }
        | Request::KbAmbient { .. }
        | Request::KbQuery { .. }
        | Request::KbLs { .. }
        | Request::KbTree { .. }
        | Request::KbCat { .. }
        | Request::KbGrep { .. }
        | Request::KbSearch { .. }
        | Request::TaskReady { .. }
        | Request::TaskShow { .. }
        | Request::TaskSubtasks { .. }
        | Request::TaskWhy { .. }
        | Request::TaskAdd(_)
        | Request::TaskSet { .. }
        | Request::TaskEdit { .. }
        | Request::TaskTag { .. }
        | Request::TaskDepend { .. }
        | Request::TaskUndepend { .. }
        | Request::TaskPlace { .. }
        | Request::TaskMove { .. }
        | Request::TaskMoveMany { .. }
        | Request::TaskSuggestStep { .. }
        | Request::TaskUnplace { .. }
        | Request::TaskBind { .. }
        | Request::TaskClaim { .. }
        | Request::TaskRelease { .. }
        | Request::TaskDecline { .. }
        | Request::IngestText(_)
        | Request::TaskFacts { .. }
        | Request::TaskByBranch { .. }
        | Request::TaskStart(_)
        | Request::TaskLandTarget { .. }
        | Request::TaskTake(_)
        | Request::TaskLocate { .. }
        | Request::TaskAbandon { .. }
        | Request::RepoGate { .. }
        | Request::RepoScrub { .. }
        | Request::StagingRetire(_)
        | Request::StagingHistory(_)
        | Request::SessionPulse { .. }
        | Request::WorkflowWaiting {}
        | Request::WorkFloor(_)
        | Request::SessionState { .. }
        | Request::RemovalAdd { .. }
        | Request::RemovalList { .. }
        | Request::RemovalArchived { .. }
        | Request::RemovalCancel { .. }
        | Request::RemovalCancelTask { .. }
        | Request::RemovalDrop { .. }
        | Request::LeaseGet { .. }
        | Request::LeaseTake { .. }
        | Request::LeaseRelease { .. }
        | Request::LeaseBreak { .. }
        | Request::TaskLand { .. }
        | Request::TaskLandCheck { .. }
        | Request::TaskLanded { .. }
        | Request::TaskReviewFindings { .. }
        | Request::TaskReviewFile(_)
        | Request::TaskReviewRecord(_)
        | Request::TaskReviewWaive { .. }
        | Request::TaskRanOnHost { .. }
        | Request::RoleGrant { .. }
        | Request::RoleRevoke { .. }
        | Request::RoleList { .. }
        | Request::RoleWhoami {}
        | Request::RoleBind { .. }
        | Request::BoardPost { .. }
        | Request::BoardRead { .. }
        | Request::BoardTopics { .. }
        | Request::BoardCheck { .. }
        | Request::RoleRotateContainer { .. }
        | Request::WorkflowShow { .. }
        | Request::WorkflowObserve { .. }
        | Request::WorkflowDeclare { .. }
        | Request::WorkflowApprovals { .. }
        | Request::WorkflowDefine { .. }
        | Request::WorkflowStrategies {}
        | Request::WorkflowGraph { .. }
        | Request::WorkflowRoles { .. }
        | Request::WorkflowAgents {}
        | Request::WorkflowAgent { .. }
        | Request::DesignList { .. }
        | Request::DesignCreate { .. }
        | Request::DesignMove { .. }
        | Request::DesignSplit { .. }
        | Request::DesignCat { .. }
        | Request::DesignExport { .. }
        | Request::DesignTarget { .. }
        | Request::DesignHistory { .. }
        | Request::DesignGrantRecord { .. }
        | Request::DesignSources { .. }
        | Request::DesignState { .. }
        | Request::DesignSpans { .. }
        | Request::DesignThreads { .. }
        | Request::DesignThreadStart { .. }
        | Request::DesignThreadReply { .. }
        | Request::DesignThreadResolve { .. }
        | Request::DesignApproveSelection { .. }
        | Request::DesignApply { .. }
        | Request::DesignEdit { .. }
        | Request::DesignSpan { .. }
        | Request::DesignApprove { .. }
        | Request::DesignApproveChange { .. }
        | Request::DesignApproveChanges { .. }
        | Request::DesignSendBack { .. }
        | Request::DesignRequestChanges { .. }
        | Request::DesignUndoChange { .. }
        | Request::DesignStage { .. }
        | Request::DesignPlanCreate { .. }
        | Request::DesignPlanStep { .. }
        | Request::DesignPlanSplitStep { .. }
        | Request::DesignPlan { .. }
        | Request::DesignPlans { .. }
        | Request::DesignPrompt { .. }
        | Request::DesignPromptRecord { .. }
        | Request::DesignPrompts { .. }
        | Request::DesignPromptOf { .. }
        | Request::TimelineSessions {}
        | Request::TimelineSession { .. }
        | Request::TimelineTask { .. }
        | Request::TimelinePlan { .. }
        | Request::TraceTask { .. }
        | Request::TraceSession { .. }
        | Request::TraceReport { .. }
        | Request::TraceStatus {}
        | Request::SessionSummary { .. }
        | Request::DesignCompact { .. }
        | Request::DesignRetire { .. }
        | Request::DesignRestore { .. }
        | Request::AttestMint { .. }
        | Request::AttestPark { .. }
        | Request::AttestRelease { .. }
        | Request::AttestActive { .. }
        | Request::AttestMayEdit { .. }
        | Request::TaskClaims { .. }
        | Request::TaskReclaim { .. }
        | Request::KbHealth {}
        | Request::TaskStaging { .. }
        | Request::TaskUnplanned { .. }
        | Request::TaskBoard { .. }
        | Request::QueueShow { .. }
        | Request::QueuePrompt { .. }
        | Request::QueuePropose { .. }
        | Request::QueueAccept { .. }
        | Request::QueueReject { .. }
        | Request::QueuePin { .. }
        | Request::QueueUnpin { .. }
        | Request::QueueMove { .. }
        | Request::OnboardStatus { .. }
        | Request::ItemShow { .. }
        | Request::ItemRm { .. }
        | Request::KbRelated { .. }
        | Request::KbBlobs { .. }
        | Request::KbBlob { .. }
        | Request::InvRead(_)
        | Request::InvWrite(_)
        | Request::KbHistory { .. }
        | Request::NsList { .. }
        | Request::NsMv { .. }
        | Request::NsStep { .. }
        | Request::KbContext { .. }
        | Request::ViewList {}
        | Request::ViewRun { .. }
        | Request::TaskPrFacts { .. }
        | Request::TaskOpenInRepo { .. }
        | Request::TaskPrRecord { .. }
        | Request::TaskPrAbsent { .. }
        | Request::TaskCloseMerged { .. }
        | Request::ExecRequest(_)
        | Request::ExecStatus { .. }
        | Request::ExecList { .. }
        | Request::ExecDescribe { .. }
        | Request::ExecFollow { .. }
        | Request::ExecInboxTake { .. }
        | Request::ExecInboxAck { .. }
        | Request::ExecInboxDue { .. }
        | Request::ExecInboxClaim { .. }
        | Request::ExecInboxReport { .. }
        | Request::ExecBegin { .. }
        | Request::ExecDecline { .. }
        | Request::ExecWithdraw { .. }
        | Request::ExecChainRequest(_)
        | Request::ExecChainStatus { .. }
        | Request::ExecChainList { .. }
        | Request::ExecChainApprove { .. }
        | Request::ExecChainDecline { .. }
        | Request::ExecChainWithdraw { .. }
        | Request::ExecChainStop { .. }
        | Request::ExecRefuse { .. }
        | Request::ExecFinish { .. }
        | Request::ExecOutput { .. }
        | Request::StagingLand(_)
        | Request::StagingCiState { .. }
        | Request::StagingCiPoll { .. }
        | Request::CiWatch { .. }
        | Request::CiState { .. }
        | Request::ExecLandDue { .. }
        | Request::ExecLandClaim { .. }
        | Request::RepoProtect { .. }
        | Request::RepoLandProfile { .. }
        | Request::RepoForge { .. }
        | Request::RepoForgeShow { .. }
        | Request::CheckRecord(_)
        | Request::CheckBegin(_)
        | Request::CheckFinish(_)
        | Request::CheckShow { .. }
        | Request::CheckReuse { .. }
        | Request::CheckWaive { .. } => NoticeClass::Silent,
    }
}
