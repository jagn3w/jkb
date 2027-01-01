use std::collections::BTreeMap;

use super::{
    agent_sets, copy, export, list, packaged, packaged_base, parse_file, placeholders, render,
    resolve, set, subagent_definitions, validate_name, versions, write_file, AgentPermissions,
    Edit, ExportBase, Isolation, Pick, Source, Writes, PACKAGED_JSON,
};
use crate::roles::Role;
use crate::Db;

/// The base of a copy built on `v` in a jkb that packages `v` too.
fn installed_at(v: Option<i64>) -> ExportBase {
    ExportBase {
        built_on: v,
        installed: v,
    }
}

/// An edit that makes a copy differ from the packaged text.
fn mine() -> Edit {
    Edit {
        describe: Some("the operator's".into()),
        ..Edit::default()
    }
}

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn the_packaged_file_parses_validates_and_is_in_canonical_form() {
    let agents = packaged().unwrap();
    assert!(
        agents.len() >= 9,
        "the coordinators, their workers and the subagent types"
    );
    // Canonical form is what `export` writes, so a contribution's diff is only its own change.
    let file = parse_file(PACKAGED_JSON).unwrap();
    assert_eq!(write_file(&file).unwrap(), PACKAGED_JSON);
}

/// Every agent set the file names has agents, every agent names a set, and each set is described:
/// the four defects `parse_file` refuses, each on an otherwise-valid copy of the packaged file.
#[test]
fn the_packaged_file_refuses_an_undescribed_empty_duplicate_or_unnamed_agent_set() {
    let sets: Vec<_> = agent_sets()
        .unwrap()
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(
        sets,
        ["task-swarm", "code-review", "subagents", "deliberation"]
    );
    let original: serde_json::Value = serde_json::from_str(PACKAGED_JSON).unwrap();
    let refused = |change: &dyn Fn(&mut serde_json::Value), why: &str| {
        let mut v = original.clone();
        change(&mut v);
        let e = parse_file(&serde_json::to_string(&v).unwrap())
            .err()
            .unwrap_or_else(|| panic!("accepted a file where {why}"))
            .to_string();
        assert!(e.contains(why), "{why}: {e}");
    };
    refused(
        &|v| {
            v["agents"][0]["workflow"] = serde_json::json!("nowhere");
        },
        "belongs to agent set `nowhere`, which `agent_sets` does not name",
    );
    refused(
        &|v| {
            v["agent_sets"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({ "name": "idle", "describe": "Nobody here." }));
        },
        "agent set `idle` has no agents",
    );
    refused(
        &|v| {
            let first = v["agent_sets"][0].clone();
            v["agent_sets"].as_array_mut().unwrap().push(first);
        },
        "names agent set `task-swarm` twice",
    );
    refused(
        &|v| {
            v["agent_sets"][1]["describe"] = serde_json::json!(" ");
        },
        "agent set `code-review`: ",
    );
    refused(
        &|v| {
            v["agent_sets"][1]["describe"] = serde_json::json!("x".repeat(501));
        },
        "a description of 1 to 500 characters",
    );
    refused(
        &|v| {
            v.as_object_mut().unwrap().remove("agent_sets");
        },
        "it predates agent sets, so it is older than this jkb",
    );
}

/// Exporting into a packaged-templates file written before agent sets (a branch this change has not
/// reached) is a named refusal with its remedy, not serde's bare missing field, and adds nothing.
#[test]
fn exporting_into_a_file_without_agent_sets_names_the_skew() {
    let mut old: serde_json::Value = serde_json::from_str(PACKAGED_JSON).unwrap();
    old.as_object_mut().unwrap().remove("agent_sets");
    let old = serde_json::to_string_pretty(&old).unwrap() + "\n";
    let agent = packaged()
        .unwrap()
        .iter()
        .find(|a| a.name == "swarm-implementer")
        .unwrap()
        .clone();
    let mut edited = agent.clone();
    edited.def.describe = "The operator's.".into();
    let e = export(&old, &edited, installed_at(Some(agent.version)), false)
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("has no `agent_sets`: it predates agent sets, so it is older than this jkb")
            && e.contains("Export from a jkb built from that file's commit"),
        "{e}"
    );
    assert!(!e.contains("missing field"), "{e}");
}

#[test]
fn every_packaged_hand_off_names_a_packaged_agent_of_the_same_workflow() {
    let agents = packaged().unwrap();
    for a in agents {
        for to in &a.def.hands_off_to {
            let target = agents
                .iter()
                .find(|b| b.name == *to)
                .unwrap_or_else(|| panic!("{} hands off to unknown {to}", a.name));
            assert_eq!(target.def.workflow, a.def.workflow, "{} -> {to}", a.name);
            assert!(!target.def.fragment, "{} hands off to a fragment", a.name);
        }
    }
}

/// The implementer's first jkb call records its branch and binds it to the group's lead: step 2 is
/// `jkb task start {{lead_uid}} --onto {{integration}}`, right after the branch step and before any
/// step that reads or touches the code, so nothing depends on the coordinator remembering to record it.
#[test]
fn the_implementer_records_its_branch_and_binds_before_it_builds() {
    let agents = packaged().unwrap();
    let imp = agents
        .iter()
        .find(|a| a.name == "swarm-implementer")
        .unwrap();
    assert_eq!(imp.version, 9);
    let t = &imp.def.template;
    let step = |n: usize| {
        t.find(&format!("\n{n}. "))
            .unwrap_or_else(|| panic!("step {n} in {t}"))
    };
    let start = t
        .find("jkb task start {{lead_uid}} --onto {{integration}}\n")
        .expect("the start record");
    assert!(
        step(1) < start && start < step(3),
        "the record is step 2, between the branch and the design"
    );
    assert!(t[step(1)..step(2)].contains("{{branch_step}}"));
    // No --branch: `jkb task start` reads it from the worktree, which the branch step just made.
    assert!(!t[step(2)..step(3)].contains("--branch"));
    for later in [
        "READ THE APPROVED DESIGN",
        "Implement EVERY task",
        "Verify",
        "Commit",
    ] {
        assert!(
            t.find(later).unwrap() > start,
            "{later} comes after the record"
        );
    }
    // Only one jkb call is the start: nothing else in the template claims, releases or sets status.
    assert_eq!(t.matches("jkb task start").count(), 1);
}

/// Before review, the implementer and the reviewer each run the repository's FAST pre-review check
/// against the integration branch, in the foreground; the full gate is the merge queue's, CI's and
/// `jkb task land`'s. The templates serve any repository, so they name the check by where its
/// CLAUDE.md says it is, not by a jkb path. The implementer runs it through `jkb check run`, which
/// records the run against the exact tree, and quotes the argv; the reviewer asks `jkb check reuse`
/// first and re-runs (through `jkb check run`) only when no clean passing run covers the tree. A
/// reused run replaces the reviewer's re-run, never the landing gate: the record's approval holds
/// on that, so the reviewer's template says it.
#[test]
fn the_implementer_and_reviewer_run_the_fast_pre_review_check() {
    let agents = packaged().unwrap();
    let get = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
    let imp = get("swarm-implementer");
    let rev = get("swarm-reviewer");
    assert_eq!((imp.version, rev.version), (9, 11));
    let t = &imp.def.template;
    let verify = &t[t.find("\n5. ").unwrap()..t.find("\n6. ").unwrap()];
    let checks = &rev.def.template[rev.def.template.find("\n3. ").unwrap()..];
    for (who, text) in [("implementer step 5", verify), ("reviewer check 3", checks)] {
        for want in [
            "fast pre-review check, as its CLAUDE.md names it",
            "{{integration}}",
            "FOREGROUND",
            "600000 ms",
            "merge queue, CI and `jkb task land`",
        ] {
            assert!(text.contains(want), "{who}: {want} in {text}");
        }
        assert!(
            !text.contains("scripts/check.sh"),
            "{who} names no jkb path"
        );
        assert!(
            text.contains("jkb check run --base {{integration}} --task {{lead_uid}} -- "),
            "{who} records its run: {text}"
        );
    }
    // The implementer commits before it verifies, and hands the argv on.
    assert!(verify.contains("Commit first"), "{verify}");
    assert!(t.contains("CHECK: #<id> <the exact argv"), "{t}");
    // The reviewer asks first, and says what reuse never replaces.
    let ask = checks
        .find("jkb check reuse --base {{integration}} -- ")
        .expect("the reviewer asks jkb first");
    assert!(
        ask < checks.find("jkb check run").unwrap(),
        "asked before it runs"
    );
    assert!(checks.contains("{{check_argv}}"), "{checks}");
    assert!(
        checks.contains("never the landing gate"),
        "a reused run replaces the reviewer's re-run, never the landing gate: {checks}"
    );
    // The coordinator passes the implementer's argv through to the reviewer it starts.
    let coord = &get("swarm-coordinator").def.template;
    assert!(coord.contains("--var check_argv=<the argv of the implementer's `CHECK:` line"));
}

#[test]
fn the_packaged_templates_are_what_the_coordinators_fill() {
    let agents = packaged().unwrap();
    let get = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
    let imp = get("swarm-implementer");
    assert_eq!(imp.def.role, Role::Implementer);
    assert_eq!(imp.def.permissions.isolation, Isolation::Worktree);
    assert_eq!(imp.def.permissions.writes, Writes::Code);
    assert!(imp
        .def
        .template
        .starts_with("You are the IMPLEMENTER for ONE work-group in a task swarm"));
    let names = placeholders(&imp.def.template).unwrap();
    for p in [
        "repo",
        "task_list",
        "branch_step",
        "feedback_block",
        "lead_uid",
        "integration",
    ] {
        assert!(names.contains(&p.to_owned()), "{p} in {names:?}");
    }
    // The designer the coordinator starts for a task the design gate holds back: it writes the KB
    // (the task's design) and no files, so it needs no worktree.
    let des = get("swarm-designer");
    assert_eq!(des.def.role, Role::Designer);
    assert_eq!(des.def.permissions.isolation, Isolation::None);
    assert_eq!(des.def.permissions.writes, Writes::Kb);
    assert_eq!(
        placeholders(&des.def.template).unwrap(),
        ["feedback_block", "repo", "run", "task_title", "task_uid"]
    );
    // The systemic reviewer the coordinator starts when review repeats an area: it records the cause
    // in the task (the KB) and reads the branch in a worktree of its own.
    for (name, isolation) in [
        ("swarm-systemic-reviewer", Isolation::Worktree),
        ("jkb-systemic-reviewer", Isolation::Worktree),
    ] {
        let sys = get(name);
        assert_eq!(sys.def.role, Role::SystemicReviewer, "{name}");
        assert_eq!(sys.def.permissions.isolation, isolation, "{name}");
        assert_eq!(sys.def.permissions.writes, Writes::Kb, "{name}");
    }
    assert_eq!(
        placeholders(&get("swarm-systemic-reviewer").def.template).unwrap(),
        [
            "branch",
            "integration",
            "repo",
            "rounds_block",
            "task_title",
            "task_uid"
        ]
    );
    // Each session's coordinator is a template of its own, acting as the coordinator.
    for c in ["swarm-coordinator", "review-coordinator"] {
        assert_eq!(get(c).def.role, Role::Coordinator, "{c}");
    }
    // `/task-swarm` fills the swarm's coordinator, the designer budget included.
    assert_eq!(get("swarm-coordinator").version, 27);
    // After a push it waits for CI itself: no standing poller reads it back.
    assert!(get("swarm-coordinator")
        .def
        .template
        .contains("run `jkb ci wait {{integration}}` in the background"));
    // It counts builders and reads the disks from one status read, not from memory.
    assert!(get("swarm-coordinator")
        .def
        .template
        .contains("Read `jkb trace status` before starting an implementer or a reviewer"));
    assert_eq!(
        placeholders(&get("swarm-coordinator").def.template).unwrap(),
        [
            "designers",
            "group_cap",
            "integration",
            "integration_worktree",
            "owner",
            "repo",
            "retry_cap",
            "run",
            "scope_block"
        ]
    );
    // The shared reviewer contract is a fragment the round's reviewer and its children include.
    assert!(get("review-contract").def.fragment);
    for r in ["review-reviewer", "review-area"] {
        assert!(
            placeholders(&get(r).def.template)
                .unwrap()
                .contains(&"contract".to_owned()),
            "{r} includes the contract"
        );
    }
}

/// A change is its commits as well as its diff, and a pushed message is published for good, so the
/// reviewers read the messages of the commits a change adds. The swarm's reviewer has a fourth
/// check over them, read with two dots (only the branch's own commits); the code-review contract
/// shows them through `{{messages_block}}`, which the review coordinator fills from the range it
/// was given (no new var of its own, so `/review` fills it as it always has); and the subagent type
/// every reviewer starts as says it without a rule of its own. A finding names the commit and the
/// kind of thing, never the words.
#[test]
fn the_reviewers_read_the_commit_messages_a_change_adds() {
    let agents = packaged().unwrap();
    let get = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
    let rev = get("swarm-reviewer");
    let t = &rev.def.template;
    let log = "git log --format='commit\n%h%n%B' {{integration}}..{{branch}}`";
    assert!(t.contains(log), "the setup reads the messages: {t}");
    assert!(
        !t.contains("{{integration}}...{{branch}}`, two dots"),
        "{t}"
    );
    let four =
        &t[t.find("\n4. Commit messages: ").expect("check 4")..t.find("\n\nFILING").unwrap()];
    for want in [
        "names\n   nothing outside this repository",
        "must-fix even when the diff is clean",
        "a reword of that commit, never a later\n   commit",
        "never the words",
        "\"commit <short sha>\"` with no line",
    ] {
        assert!(four.contains(want), "check 4: {want} in {four}");
    }
    assert!(t.contains("one of the four checks holding"));
    assert!(t.contains("if all four hold"));
    assert!(!t.contains("three"), "no count of three is left: {t}");

    let contract = get("review-contract");
    assert_eq!(contract.version, 3);
    let c = &contract.def.template;
    assert!(
        c.contains("`{{diff_cmd}}`.\n{{messages_block}}\n{{focus_block}}"),
        "{c}"
    );
    assert!(c.contains("When THE MESSAGES is given above"), "{c}");
    assert!(c.contains("never quoting the words"), "{c}");
    // A working-tree review leaves it empty, and the contract still renders whole.
    let filled = render(
        c,
        &vars(&[
            ("repo", "/r"),
            ("stat_cmd", "git diff --stat HEAD"),
            ("diff_cmd", "git diff HEAD"),
            ("messages_block", ""),
            ("focus_block", ""),
        ]),
    )
    .unwrap();
    assert!(!filled.contains("{{"), "{filled}");

    // The coordinator passes every var the contract names, messages_block among them, and tells
    // how to fill it from the range; it takes no messages_block of its own.
    let coord = get("review-coordinator");
    assert_eq!(coord.version, 5);
    let k = &coord.def.template;
    let cmd = &k[k.find("jkb workflow agent show review-contract").unwrap()..];
    let cmd = &cmd[..cmd.find("> \"<scratch>").unwrap()];
    let passed: Vec<String> = cmd
        .split("--var ")
        .skip(1)
        .map(|v| v.split('=').next().unwrap().to_owned())
        .collect();
    let mut passed_sorted = passed.clone();
    passed_sorted.sort();
    assert_eq!(passed_sorted, placeholders(c).unwrap(), "{cmd}");
    assert!(
        !placeholders(k)
            .unwrap()
            .contains(&"messages_block".to_owned()),
        "/review passes the coordinator no messages_block"
    );
    assert!(
        k.contains("git log --format='commit %h%n%B' <base>..<head>")
            && k.contains("two dots even when the range has three"),
        "{k}"
    );

    let sub = get("jkb-reviewer");
    assert_eq!(sub.version, 3);
    assert!(sub
        .def
        .template
        .contains("A change is its commits as well as its diff: read the messages of the commits"));
}

/// The swarm drives the task's workflow: the reviewer files and records its round (so it writes the
/// KB), and the coordinator fires `submit_work` before a review and observes after it, routing on the
/// phase. The calls are the ones `jkb-api`'s swarm-loop test makes, as the same principals.
#[test]
fn the_swarm_templates_drive_the_workflow() {
    let agents = packaged().unwrap();
    let get = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
    let rev = get("swarm-reviewer");
    assert_eq!(rev.def.role, Role::Reviewer);
    assert_eq!(rev.def.permissions.writes, Writes::Kb);
    for call in [
        "jkb role attach {{lead_uid}}",
        "jkb task review file --findings {{findings_ns}}",
        // A round that found nothing is one visible jkb line, with no result file to write.
        "jkb task review file --findings {{findings_ns}} --clean",
        "jkb task review record --branch {{branch}} --findings {{findings_ns}}",
    ] {
        assert!(rev.def.template.contains(call), "swarm-reviewer: {call}");
    }
    // A worktree-isolated reviewer's Bash refuses heredocs, so its findings go through a file.
    assert!(
        !rev.def.template.contains("<<"),
        "swarm-reviewer uses no heredoc"
    );
    assert!(rev
        .def
        .template
        .contains("--from \"<your scratch directory>/<the file>\""));
    let coord = &get("swarm-coordinator").def.template;
    for call in [
        "jkb workflow fire <lead uid> submit_work",
        "jkb workflow observe <lead uid>",
    ] {
        assert!(coord.contains(call), "swarm-coordinator: {call}");
    }
    // It hands the reviewer the codereviews parent, never a round's name it made up: a round derived
    // by date and branch collided with one already recorded, and jkb derives a fresh one itself.
    assert!(
        coord.contains("findings_ns=\"repos/<the repository's directory name>/codereviews\""),
        "swarm-coordinator passes the parent"
    );
    assert!(
        !coord.contains("codereviews/$(date"),
        "swarm-coordinator invents no round name"
    );
    assert!(rev
        .def
        .template
        .contains("Never invent a round's name yourself"));
    // It routes on every phase an observation after a round can leave the lead in, and the submit
    // comes before the reviewer starts, the observe after it reports.
    for phase in [
        "- implement:",
        "- systemic_review:",
        "- landable:",
        "- review ",
    ] {
        assert!(coord.contains(phase), "swarm-coordinator routes {phase}");
    }
    let at = |s: &str| coord.find(s).unwrap_or_else(|| panic!("{s}"));
    assert!(at("submit_work") < at("jkb workflow agent show swarm-reviewer"));
    assert!(at("jkb workflow agent show swarm-reviewer") < at("jkb workflow observe"));
    // The lead survives a compaction.
    assert!(coord.contains("swarm-lead=<lead uid>"));
    // Step 1 admits exactly the phases step 3 drives, plus `design` on the legacy path; the rest are
    // left out. `jkb-api`'s swarm-loop tests pin the same table against what jkb lets step 3 do.
    for row in [
        "  implement, review, landable   a WORKFLOW task (read A)",
        "  design                        a LEGACY task (read B, or read C with the gate OFF)",
        "  systemic_review               a SYSTEMIC task (read A)",
    ] {
        assert!(coord.contains(row), "step 1b's routing table: {row}");
    }
    assert!(coord.contains("never a mix"));
    // Whoever verifies a fix closes its finding: the coordinator, after a clean round.
    let closing = at("CLOSING FINDINGS: ");
    assert!(coord[closing..].contains("jkb task set <finding uid> --status done"));
    assert!(closing < at("5. LANDING"));
    // No run builds a finding, and approval in jkb needs no tag.
    assert!(coord.contains("No run builds a finding"));
    assert!(coord.contains("-tag:finding=review"));
    assert!(coord.contains("so it needs no `design=approved`\n"));
    // An eject puts a `landable` lead back to `implement`, or the next submit is refused.
    let arm = &coord[at("- eject:")..];
    let rework = arm.find("jkb workflow fire <lead uid> rework").unwrap();
    assert!(
        rework < arm.find("Back to step 3").unwrap(),
        "the eject arm fires rework before going back"
    );
    // A refusal stops the group: nothing routes on the reviewer's reply instead of the phase.
    assert!(!coord.contains("route step 4 on the reviewer's VERDICT"));
    assert!(coord.contains("If jkb refuses a fire, stall the group"));
}

/// Under a swarm a designer writes the design and the operator approves it: the coordinator routes a
/// task the gate holds back to a `swarm-designer` started as a `jkb-designer`, and leaves a task
/// awaiting approval to the operator without tagging or settling it: no frontier read offers
/// `design_review`, so an approval or a rejection given mid-run reaches a later read by phase alone.
/// `jkb-api`'s swarm-loop test makes the same calls as the same principals.
#[test]
fn the_swarm_designs_what_the_gate_holds_back_and_leaves_it_to_the_operator() {
    let agents = packaged().unwrap();
    let get = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
    let des = &get("swarm-designer").def.template;
    let at_in = |t: &str, s: &str| t.find(s).unwrap_or_else(|| panic!("{s}"));
    // Bound first, the design written into the task, then submitted; the result line the
    // coordinator reads.
    for call in [
        "jkb role attach {{task_uid}}",
        "jkb task edit {{task_uid}} --append --stdin",
        "jkb workflow fire {{task_uid}} submit_design",
        "RESULT: submitted {{task_uid}}",
        "RESULT: failed <reason>",
    ] {
        assert!(des.contains(call), "swarm-designer: {call}");
    }
    assert!(at_in(des, "jkb role attach") < at_in(des, "jkb task edit"));
    assert!(at_in(des, "jkb task edit") < at_in(des, "submit_design --decisions"));
    assert!(
        des.contains("`Open questions:` (every\n   question you would have asked"),
        "a headless designer asks in the design"
    );

    let coord = &get("swarm-coordinator").def.template;
    assert!(get("swarm-coordinator")
        .def
        .hands_off_to
        .iter()
        .any(|h| h == "swarm-designer"));
    let at = |s: &str| at_in(coord, s);
    // Read by phase, then routed, before anything is grouped.
    assert!(at("1. READ THE FRONTIER, BY PHASE") < at("1b. ROUTE BY PHASE"));
    assert!(at("1b. ROUTE BY PHASE") < at("GROUP what you build"));
    assert!(coord.contains("`jkb workflow show <uid> --json` gives each task's `phase`"));
    assert!(coord.contains("task the gate holds back (read C) goes to a DESIGNER"));
    let designing =
        &coord[at("\nDESIGNING A TASK, one designer per task")..at("GROUP what you build")];
    for step in [
        "jkb task claim <uid> --owner '{{owner}}'",
        "jkb task tag set <uid> swarm-designed={{run}}",
        "jkb workflow agent show swarm-designer",
        "subagent type `jkb-designer`",
        "RESULT: submitted <uid>",
        "jkb task set <uid> --status open",
        "jkb task release <uid> --owner '{{owner}}'",
        "phase: design_review",
    ] {
        assert!(designing.contains(step), "DESIGNING A TASK: {step}");
    }
    assert!(
        at_in(designing, "jkb task claim") < at_in(designing, "swarm-designed=")
            && at_in(designing, "swarm-designed=") < at_in(designing, "jkb workflow agent show"),
        "the budget's count is recorded before the designer starts"
    );
    // A submitted design is the operator's: no tag, no settling, no re-check before each read. The
    // parked-tag machinery existed only because the query could not test a phase.
    for gone in [
        "swarm-parked",
        "PARKED",
        "RE-CHECK THE PARKED",
        "tag:swarm-parked",
        "holds only PARKED",
    ] {
        assert!(
            !coord.contains(gone),
            "the parked machinery is gone: {gone}"
        );
    }
    let continuing = &coord[at("\nCONTINUING\n")..at("\nREPORT\n")];
    // The stop rule: every read empty, read C only while the budget lasts.
    assert!(continuing.contains("reads A, R, B and C (C\nonly while DESIGNERS LEFT is above 0"));
    // After a compaction the designer's report may be gone: the phase says whether it submitted.
    assert!(continuing.contains("At `design_review` it was submitted"));
    let report = &coord[at("\nREPORT\n")..];
    assert!(
        report.contains("\"awaiting your design\napproval\""),
        "{report}"
    );
    assert!(report.contains("`jkb query --global --json 'kind:task phase:design_review <SCOPE>'`"));
    assert!(report.contains("marking those\nthis run's designers wrote"));
    // A redesign after a rejection supersedes the rejected one, and the implementer reads the last.
    assert!(des.contains("it replaces every earlier Design section above"));
    assert!(get("swarm-implementer")
        .def
        .template
        .contains("the LAST governs"));
    // The coordinator writes no design: the NEVER rule it is not held to by jkb.
    assert!(coord.contains("- Edit code or a task's design"));
}

/// Every design the operator decides opens with the decision brief: the designer's template names
/// each part the submission check ([`crate::workflow::approvals::brief_gaps`]) requires, read from
/// the check's own list, so the two cannot drift apart.
#[test]
fn the_designer_opens_every_operator_design_with_the_brief() {
    use crate::workflow::approvals::{BRIEF, BUILD};
    let agents = packaged().unwrap();
    let get = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
    assert_eq!(get("swarm-designer").version, 9);
    assert_eq!(get("jkb-designer").version, 5);
    let des = &get("swarm-designer").def.template;
    let at = |s: &str| des.find(s).unwrap_or_else(|| panic!("swarm-designer: {s}"));
    let decisions = at("End it with an `Operator decisions:` section");
    let mut prev = at("It opens with a decision brief");
    for label in BRIEF.iter().chain([&BUILD]) {
        let here = at(&format!("`{label}`"));
        assert!(prev < here, "{label} follows the part before it");
        assert!(
            here < decisions,
            "{label} comes before `Operator decisions:`"
        );
        prev = here;
    }
    let flat = des.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "First the ask, on the `Design:` line itself: one sentence of at most 160 characters",
        "`submit_design` refuses one without it and names what is missing",
        "which is not a failure",
        "Only a RECORD TASK recording built behaviour, declared `none`, skips the brief.",
        "never to a record edit",
    ] {
        assert!(flat.contains(needle), "swarm-designer: {needle}");
    }
    assert!(
        flat.contains(&format!(
            "at most {} characters",
            crate::workflow::approvals::SUMMARY_CHARS
        )),
        "the template states the check's limit"
    );
    let jkb = get("jkb-designer")
        .def
        .template
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        jkb.contains("It opens with the decision brief your coordinator's prompt spells out"),
        "{jkb}"
    );
}

/// The frontier is read by phase, approved work first: a broad scope's few approved tasks sorted past
/// `--limit 100` behind hundreds at `design`, so a gated run admitted nothing (review round 4). Every
/// read leaves out what the run settled and every review finding by tag, none offers
/// `design_review`, and the design read is limited to the designers the budget has left. A design
/// the operator rejects mid-run has a read of its own, at any budget, which B and C leave out: read
/// C alone would not offer it at 0, and at 1 could offer a new task first. Each read's terms are
/// ones jkb's own parser accepts.
#[test]
fn the_coordinator_reads_the_frontier_by_phase() {
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    let at = |s: &str| coord.find(s).unwrap_or_else(|| panic!("{s}"));
    let step = &coord[at("1. READ THE FRONTIER, BY PHASE")..at("1b. ROUTE BY PHASE")];
    let every = "-tag:swarm-settled={{run}} -tag:finding=review -tag:swarm-landing=unrecorded";
    assert!(step.contains(&format!("\n  {every}\n")), "{step}");
    let reads = [
        (
            "  A, build      ",
            "phase:implement,review,landable,systemic_review",
            "--limit 100",
        ),
        (
            "  R, re-design  ",
            "phase:design tag:swarm-designed={{run}} -tag:design-failed={{run}}",
            "--limit 100",
        ),
        (
            "  B, legacy     ",
            "phase:design tag:design=approved -tag:swarm-designed={{run}}",
            "--limit 100",
        ),
        (
            "  C, design     ",
            "phase:design -tag:design=approved -tag:swarm-designed={{run}}",
            "--limit <DESIGNERS LEFT>",
        ),
    ];
    let mut last = 0;
    for (label, terms, limit) in reads {
        let line = step
            .lines()
            .find(|l| l.starts_with(label))
            .unwrap_or_else(|| panic!("read {label}"));
        assert!(line.contains(terms) && line.ends_with(limit), "{line}");
        assert!(step.find(label).unwrap() > last, "reads in order: {label}");
        last = step.find(label).unwrap();
        // jkb parses the read as the coordinator will send it.
        let q = crate::query::parse(
            crate::in_tree_registry_ref(),
            &format!("{terms} {every}").replace("{{run}}", "s-1@1800000000"),
        )
        .unwrap_or_else(|e| panic!("{terms}: {e}"));
        // R and the two it is carved out of never offer the same task.
        let designed =
            |t: &crate::query::TagPred| t.facet == "swarm-designed" && t.value == "s-1@1800000000";
        // A failed design gets no second designer this run, so read R leaves it out even when a
        // compaction released it before it was settled. Only read R: read A must still offer a task
        // whose design was approved despite a stray `design-failed=` (its phase governs). The edge
        // this leaves — a design submitted, tagged failed, then rejected — is not re-designed in this
        // run; the tag is per run, so the next run's reads offer it as usual.
        let failed =
            |t: &crate::query::TagPred| t.facet == "design-failed" && t.value == "s-1@1800000000";
        if label.starts_with("  R") {
            assert!(q.tags.iter().any(designed), "{terms}");
            assert!(q.exclude_tags.iter().any(failed), "{terms}");
        } else if label.starts_with("  A") {
            assert!(!q.exclude_tags.iter().any(failed), "{terms}");
        } else {
            // B and C: carved out of R.
            assert!(q.exclude_tags.iter().any(designed), "{terms}");
        }
        assert!(
            !q.predicates.iter().any(|t| !t.negated
                && t.predicate.name == "phase"
                && t.arg.split(',').any(|p| p == "design_review")),
            "no read offers a design awaiting the operator: {terms}"
        );
        for facet in ["swarm-settled", "finding", "swarm-landing"] {
            assert!(
                q.exclude_tags.iter().any(|t| t.facet == facet),
                "{terms}: -tag:{facet}"
            );
        }
    }
    assert!(step.contains("Read A first, so approved work is never hidden"));
    assert!(step.contains("Read R next, at\nany budget"));
    assert!(step.contains("but never one whose designer failed (`design-failed={{run}}`)"));
    assert!(step.contains("Read C only while DESIGNERS LEFT is above 0."));
    assert!(coord.contains(
        "Every task of\n                                read R is one: it goes to a designer"
    ));
    // The budget: a placeholder, counted by a tag so it survives a compaction, and its refusal the
    // only settling of a task the run did not build.
    assert!(
        coord.contains("  designer budget       {{designers}} tasks designed in this whole run")
    );
    assert!(coord.contains("'kind:task tag:swarm-designed={{run}}'"));
    let routing = &coord[at("1b. ROUTE BY PHASE")..at("\nDESIGNING A TASK, one designer per task")];
    assert!(routing.contains("THE BUDGET REFUSES a designer when DESIGNERS LEFT is 0"));
    assert!(routing.contains("tag it SETTLED, or that read offers it again"));
    assert!(routing.contains("From read C\nwith the gate on, leave it untagged"));
    // Nothing else is settled without being built: a held-back design is out of every read already.
    assert!(!coord.contains("Tag every task you leave out SETTLED"));
    let report = &coord[at("\nREPORT\n")..];
    assert!(report.contains("of its budget of {{designers}}"));
    assert!(report.contains("a rejected design is not left for want\nof budget"));
    assert!(report.contains("in uid mode each task you named that no read took"));
    assert!(report.contains("<every read's terms> <read\nC's terms>"));
    assert!(report.contains("left undesigned\nfor want of budget"));
    // A paused group is still known by its claim and its lead's phase, and resumed before a read.
    let paused = &coord[at("RESUMING A PAUSED GROUP")..at("- systemic_review (nothing moved)")];
    assert!(paused.contains("before every frontier read"));
    assert!(paused.contains("a lead claimed by '{{owner}}' at `design_review`"));
}

/// A task whose review keeps failing in one area goes to a systemic reviewer, never round the loop
/// again: the coordinator's step 4b starts a `swarm-systemic-reviewer` as a `jkb-systemic-reviewer`,
/// routes on the lead's phase afterwards, and on a redesign pauses the group, keeping its claim and
/// implementer, for a designer and the operator. `jkb-api`'s swarm-loop tests make the same calls as
/// the same principals.
#[test]
fn the_swarm_sends_a_repeated_area_to_a_systemic_reviewer() {
    let agents = packaged().unwrap();
    let get = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
    let sys = &get("swarm-systemic-reviewer").def.template;
    let at_in = |t: &str, s: &str| t.find(s).unwrap_or_else(|| panic!("{s}"));
    // Bound first, on the branch, the cause recorded in the task, then exactly one exit with a
    // reason; the result and cause lines the coordinator reads.
    for call in [
        "jkb role attach {{task_uid}}",
        "git switch {{branch}}",
        "jkb task edit {{task_uid}} --append --stdin",
        "Systemic cause: ",
        "jkb workflow fire {{task_uid}} submit_systemic --reason",
        "jkb workflow fire {{task_uid}} systemic_redesign --reason",
        "RESULT: submit_systemic {{task_uid}}",
        "RESULT: systemic_redesign {{task_uid}}",
        "RESULT: failed <reason>",
        "CAUSE: ",
    ] {
        assert!(sys.contains(call), "swarm-systemic-reviewer: {call}");
    }
    assert!(at_in(sys, "jkb role attach") < at_in(sys, "git switch"));
    assert!(at_in(sys, "jkb task edit") < at_in(sys, "submit_systemic --reason"));
    assert!(sys.contains("Fire exactly one exit"));

    let swarm = get("swarm-coordinator");
    assert!(swarm
        .def
        .hands_off_to
        .iter()
        .any(|h| h == "swarm-systemic-reviewer"));
    let coord = &swarm.def.template;
    let at = |s: &str| at_in(coord, s);
    // Step 4's systemic arm goes to step 4b rather than settling the group.
    let arm = &coord[at("- systemic_review: ")..at("- landable: the round")];
    assert!(arm.contains("go to step 4b"), "{arm}");
    assert!(!arm.contains("SETTLED"), "{arm}");
    let step = &coord[at("4b. A SYSTEMIC REVIEW")..at("5. LANDING")];
    for rule in [
        "jkb workflow agent show swarm-systemic-reviewer",
        "subagent type `jkb-systemic-reviewer`",
        "worktree isolation",
        "jkb ls --global <namespace>/must-fix",
        "never on the RESULT word",
        // jkb holds the coordinator to it: neither exit is the coordinator's.
        "jkb gives you neither `submit_systemic` nor\n`systemic_redesign`",
        "- implement (submit_systemic): a code-pattern fix. An attempt used.",
        "send the CAUSE and the last NOTES to the same implementer",
        "- design (systemic_redesign): the fix changes the design, so the group PAUSES.",
        "claim nothing",
        "it is EXEMPT from the\n  designer budget, so tag nothing `swarm-designed=` and start it whatever DESIGNERS LEFT says",
        "neither reopen nor release",
        "the lead is at `design_review`, still claimed by '{{owner}}'",
        "RESUMING A PAUSED GROUP",
        "- systemic_review (nothing moved)",
    ] {
        assert!(step.contains(rule), "step 4b: {rule}");
    }
    // A paused group is known by its claim and its lead's phase, and resumed rather than waiting for
    // a frontier that never offers it (it is claimed).
    assert!(step.contains(
        "for each PAUSED\n  group's lead (a lead claimed by '{{owner}}' at `design_review`)"
    ));
    // A design turned down goes to a designer whatever the gate says, so a redesigned task is never
    // built on its superseded design by a later run.
    let design_row =
        &coord[at("  design                        a LEGACY task")..at("  systemic_review ")];
    assert!(
        design_row.contains("`reject_design` or a\n                                `systemic_redesign`, whatever the gate says"),
        "{design_row}"
    );
    // ...and nothing gives a paused group up for want of budget.
    assert!(!step.contains("redesign left for want of budget"), "{step}");
    assert!(coord.contains("a PAUSED group's redesign is exempt\n  (step 4b)"));
    // The rule is keyed on the agent id the coordinator holds, not on whether the group ever had an
    // implementer: after a SYSTEMIC group's first exit it has one, and a later systemic review
    // continues it rather than starting another on the same branch.
    for rule in [
        "NO IMPLEMENTER OF YOURS: an arm below that sends the implementer something sends it to the agent id",
        "a SYSTEMIC group before its first exit in this run",
        "a later systemic review of this group continues it with SendMessage",
        "While you hold an id for the group, never start another implementer for it.",
        "the branch the lead's `branch=` tag names",
        "its implementer, if you hold one, whose agent id you keep",
    ] {
        assert!(step.contains(rule), "step 4b: {rule}");
    }
    assert!(!step.contains("never had one in this run"), "{step}");
    assert!(at("NO IMPLEMENTER OF YOURS") < at("- implement (submit_systemic)"));
    // A paused group waits on the operator: it does not hold the run open, and after a compaction
    // its lead's phase or tag names it.
    let continuing = &coord[at("\nCONTINUING\n")..at("\nREPORT\n")];
    assert!(continuing.contains("A PAUSED group is not in\nflight"));
    assert!(continuing.contains("A lead at `systemic_review` has a systemic reviewer at\nwork"));
    assert!(continuing.contains("A lead at `design_review` is a PAUSED group's lead."));
    let report = &coord[at("\nREPORT\n")..];
    assert!(report.contains("each systemic review (its exit and its CAUSE)"));
    assert!(report.contains("a PAUSED group's lead as a systemic redesign"));
    // A revised design is true of a redesign as well as a rejection: it does not claim the earlier
    // design was never approved.
    let des = &get("swarm-designer").def.template;
    assert!(!des.contains("which was not approved"), "{des}");
    assert!(!get("swarm-implementer")
        .def
        .template
        .contains("an earlier one\n   was rejected"));
}

/// A task an earlier run left at `systemic_review` leads a group of itself and the tasks on its
/// branch: its earlier group's non-leads are still at `implement`, their work is on its branch, and
/// its landing closes them, so routing them by their own phase would build a second copy.
#[test]
fn a_systemic_lead_takes_up_the_tasks_on_its_branch() {
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    let at = |s: &str| coord.find(s).unwrap_or_else(|| panic!("{s}"));
    // A task an earlier run left at `systemic_review` is not left out (every later run would settle
    // it, and the stall would persist): step 1b takes it, leading a group of itself and the tasks on
    // its branch, straight to step 4b, whose first exit starts an implementer on its branch, and
    // later exits continue it.
    let row =
        &coord[at("  systemic_review               a SYSTEMIC task")..at("\nON ITS BRANCH: ")];
    for rule in [
        "It LEADS a group of its own",
        "Never group it with any other",
        "start no implementer",
        "go straight to step 4b",
        "step 4b's first exit starts one on its branch",
        "later exits continue it",
    ] {
        assert!(row.contains(rule), "step 1b's systemic row: {rule}");
    }
    // Its earlier group's non-leads are on its branch, closed by its landing: they join its group,
    // or are left out, but are never rebuilt off the integration branch as a second copy.
    let on_branch = &coord[at("\nON ITS BRANCH: ")..at("THE BUDGET REFUSES")];
    for rule in [
        "kind:task phase:systemic_review tag:branch=<its branch>",
        "never route it by its own phase",
        "the task joins its group",
        "leave the task out:\ntag it SETTLED",
    ] {
        assert!(on_branch.contains(rule), "ON ITS BRANCH: {rule}");
    }
    assert!(!coord.contains("always a group of one"));
    assert!(!coord.contains("It is a group of one"));
    let group = &coord[at("GROUP what you build")..at("2. START EACH GROUP")];
    assert!(group.contains("never regroup it"), "{group}");
    let report = &coord[at("\nREPORT\n")..];
    assert!(report.contains("left out as ON ITS BRANCH"));
}

/// A designer's failure outlives a report a compaction loses: `swarm-designer` tags its task
/// `design-failed=<run owner>` before it reports failed, the coordinator passes the owner, and the
/// compaction rebuild reads the tag as a failed designer instead of waiting for a report that already
/// came. `jkb-api`'s swarm tests make the designer's tag call as the designer.
#[test]
fn a_failed_designer_leaves_a_tag_the_rebuild_reads() {
    let agents = packaged().unwrap();
    let get = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
    let des = &get("swarm-designer").def.template;
    let tag = des
        .find("`jkb task tag set {{task_uid}}\ndesign-failed={{run}}`")
        .expect("the designer tags its failure");
    assert!(tag > des.find("jkb role attach {{task_uid}}").unwrap());
    assert!(tag < des.find("RESULT: failed <reason>").unwrap());
    let coord = &get("swarm-coordinator").def.template;
    assert!(coord.contains("--var run={{run}} --var feedback_block="));
    let continuing =
        &coord[coord.find("\nCONTINUING\n").unwrap()..coord.find("\nREPORT\n").unwrap()];
    assert!(
        continuing.contains("and tagged `design-failed={{run}}` it\nfailed whatever you remember"),
        "{continuing}"
    );
    assert!(continuing.contains(
        "designer is at work while it is LIVE (DESIGNING A TASK); otherwise that designer failed."
    ));
}

/// A designer that ended without tagging its task, or whose report a compaction lost, is not waited
/// on forever: the rebuild finishes a task still at `design` as a failed design unless its designer
/// is LIVE (its agent id known and no report had), the coordinator records the failure itself, and a
/// report that comes later only changes the REPORT. Both recovery sentences refer to the one
/// definition, so neither carries a rule of its own.
#[test]
fn a_designer_no_longer_live_is_finished_not_waited_on() {
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    let at = |s: &str| coord.find(s).unwrap_or_else(|| panic!("{s}"));
    let designing = &coord[at("\nDESIGNING A TASK, one designer per task")..at("\nGROUP ")];
    assert!(designing.contains("A designer is LIVE while you know its agent id"));
    assert!(designing.contains("jkb task tag set <uid> design-failed={{run}}"));
    assert!(designing.contains("names it as designed late"));
    assert!(designing.contains("When the designer reports, or is no longer LIVE"));
    let continuing = &coord[at("\nCONTINUING\n")..at("\nREPORT\n")];
    assert_eq!(
        continuing.matches("LIVE (DESIGNING A TASK)").count(),
        2,
        "the paused lead and the designer-held task both use the one definition: {continuing}"
    );
    assert!(coord[at("\nREPORT\n")..].contains("designed late"));
    for agent in agents {
        for gone in [
            "is still working, so wait",
            "unless the lead is tagged `design-failed",
        ] {
            assert!(!agent.def.template.contains(gone), "{}: {gone}", agent.name);
        }
    }
}

/// A failed design is finished in an order a compaction cannot split into a second designer: judged
/// by its phase first, then its failure recorded and the task SETTLED, and only then released. A
/// release before the SETTLED tag left an unclaimed, unsettled task that read R offered again. The
/// REPORT finds the failed designs from jkb when the reports are gone.
#[test]
fn a_failed_design_is_settled_before_it_is_released() {
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    let at = |s: &str| coord.find(s).unwrap_or_else(|| panic!("{s}"));
    let designing = &coord[at("\nDESIGNING A TASK, one designer per task")..at("\nGROUP ")];
    let at_in = |t: &str, s: &str| t.find(s).unwrap_or_else(|| panic!("{s}: {t}"));
    let submitted = at_in(designing, "  - `phase: design_review`: submitted");
    let failed = at_in(
        designing,
        "  - `phase: design`: failed, whatever the report said.",
    );
    let show = at_in(
        designing,
        "judge it\n  by the phase, before you release anything: `jkb workflow show <uid>`",
    );
    assert!(show < submitted && submitted < failed, "{designing}");
    // The submitted bullet releases only after the phase was read.
    let sub = &designing[submitted..failed];
    assert!(
        sub.contains("jkb task release <uid> --owner '{{owner}}'"),
        "{sub}"
    );
    // The failed bullet: the failure, then SETTLED, then reopen and release.
    let fail = &designing[failed..];
    let tagged = at_in(fail, "`jkb task tag set <uid> design-failed={{run}}`");
    let settled = at_in(fail, "`jkb task tag set <uid> swarm-settled={{run}}`");
    let open = at_in(fail, "`jkb task set <uid> --status open`");
    let release = at_in(fail, "`jkb task release <uid> --owner '{{owner}}'`");
    assert!(
        tagged < settled && settled < open && open < release,
        "{fail}"
    );
    assert!(fail.contains("It gets no second designer in this run."));
    // No "either way, release" ahead of the phase check survives.
    assert!(
        !designing.contains("Either way,\n  `jkb task set <uid> --status open`"),
        "{designing}"
    );
    let report = &coord[at("\nREPORT\n")..];
    assert!(report.contains("`jkb query --global 'kind:task tag:design-failed={{run}}'`"));
}

/// Attempts are counted per run, like `swarm-settled=`: a bare count an earlier run left on a task
/// gave the next run's group up early and misled its compaction rebuild. Every attempt tag names the
/// run key, and the value is one the query parser reads back.
#[test]
fn the_coordinator_counts_attempts_per_run() {
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    let at = |s: &str| coord.find(s).unwrap_or_else(|| panic!("{s}"));
    assert!(coord.contains("`jkb task tag set <uid> swarm-attempt={{run}}/<n>`"));
    let uses: Vec<_> = coord.match_indices("swarm-attempt=").collect();
    assert!(uses.len() >= 3, "{uses:?}");
    for (i, _) in uses {
        assert!(
            coord[i + "swarm-attempt=".len()..].starts_with("{{run}}/"),
            "an attempt count not keyed on the run: {}",
            &coord[i..(i + 40).min(coord.len())]
        );
    }
    let give_up = &coord[at("6. GIVING UP AND RELEASING")..at("\nNEVER\n")];
    assert!(give_up.contains("swarm-attempt={{run}}/"), "{give_up}");
    assert!(
        give_up.contains("another run's tag\ncounts as 0"),
        "{give_up}"
    );
    let continuing = &coord[at("\nCONTINUING\n")..at("\nREPORT\n")];
    assert!(
        continuing.contains("swarm-attempt={{run}}/<n>"),
        "{continuing}"
    );
    assert!(
        continuing.contains("another run key is an earlier run's"),
        "{continuing}"
    );
    let q =
        crate::query::parse(crate::in_tree_registry_ref(), "tag:swarm-attempt=box:1/2").unwrap();
    assert_eq!(q.tags.len(), 1, "{q:?}");
    assert_eq!(q.tags[0].facet, "swarm-attempt");
    assert_eq!(q.tags[0].value, "box:1/2");
}

/// CLOSING FINDINGS writes tasks outside SCOPE, so the NEVER rule that keeps the coordinator inside
/// SCOPE must carve out exactly the findings CLOSING FINDINGS closes — or a coordinator that keeps
/// both rules closes nothing. The two name the same set: the must-fixes under the lead's recorded
/// rounds.
#[test]
fn the_scope_rule_carves_out_exactly_the_findings_the_coordinator_closes() {
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    let never = &coord[coord.find("\nNEVER\n").unwrap()..];
    let scope_rule = never
        .lines()
        .skip_while(|l| !l.starts_with("- Touch a task outside SCOPE"))
        .take_while(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        scope_rule.contains("the group's own findings, which CLOSING FINDINGS"),
        "{scope_rule}"
    );
    for set in [
        "must-fixes",
        "rounds recorded against the group's lead",
        "`round=`",
    ] {
        assert!(
            scope_rule.contains(set),
            "the scope rule names {set}: {scope_rule}"
        );
    }
    assert!(scope_rule.contains("never another group's"), "{scope_rule}");
    let closing = &coord[coord.find("CLOSING FINDINGS: ").unwrap()..];
    let closing = &closing[..closing.find("\n\n").unwrap()];
    for set in ["must-fix", "`round=<namespace>`", "jkb task show <lead"] {
        assert!(
            closing.contains(set),
            "CLOSING FINDINGS names {set}: {closing}"
        );
    }
    // ...and the done rule carves out the same.
    assert!(never.contains("on any task but a finding you close as CLOSING FINDINGS says"));
}

/// `/task-swarm` reads the frontier by phase, as the coordinator does: the scout makes the same
/// three reads, `scope_block` says how to make one and whether the gate is on, the designer budget
/// is a flag passed to the template, and nothing parks a task by tag any more.
#[test]
fn the_slash_command_reads_the_frontier_by_phase_with_a_designer_budget() {
    let md =
        std::fs::read_to_string(crate::manifest_dir().join("../../.claude/commands/task-swarm.md"))
            .unwrap();
    assert!(
        !md.contains("<GATE>"),
        "a frontier query still gates on the tag"
    );
    assert!(md.contains(
        "Make each read with `jkb task next --global --json\n  '<SCOPE> <the read's terms>' --limit <the read's limit>`"
    ));
    for read in [
        "'<SCOPE> -tag:finding=review -tag:swarm-landing=unrecorded phase:implement,review,landable,systemic_review' --limit 100",
        "'<SCOPE> -tag:finding=review -tag:swarm-landing=unrecorded phase:design tag:design=approved' --limit 100",
        "'kind:task is:ready <SCOPE> -tag:finding=review -tag:swarm-landing=unrecorded phase:design -tag:design=approved'",
        "'kind:task <SCOPE> phase:design_review'",
    ] {
        assert!(md.contains(read), "the scout's read: {read}");
    }
    // The integration branch lives in the session's own Claude Code worktree: inside the sandbox
    // `git worktree add` cannot run, so step 5 must never tell the coordinator to make one.
    // Asked of the commands, not the prose: the text says why `git worktree add` is not used.
    assert!(
        !md.lines()
            .any(|l| l.contains("git worktree add") && !l.contains('`')),
        "step 5 adds a worktree the sandbox cannot make"
    );
    assert!(!md.contains("git worktree add .swarm"));
    assert!(md.contains("git switch \"$INTEG\""));
    assert!(md.contains("integration_worktree=\"$INTEG_WT\""));
    assert!(md.contains("--git-common-dir"), "REPO is the main checkout");
    assert!(md.contains("Never pass `--ignore-other-worktrees`"));
    // Clean BEFORE the switch (a switch carries changes over), and the held-branch check is about
    // OTHER worktrees: this one already on `$INTEG` is a re-run, not an obstacle.
    let clean = md
        .find("**This worktree must be clean**")
        .expect("the clean check");
    let held = md
        .find("**Find any OTHER worktree that already has `$INTEG` checked out**")
        .expect("the held-branch check");
    let switch = md.find("git switch \"$INTEG\"").expect("the switch");
    assert!(
        clean < switch && held < switch,
        "both checks come before the switch"
    );
    assert!(md.contains("is not `$INTEG_WT`"));
    assert!(md.contains("the switch below is a no-op, and the run continues"));
    // Step 2 does not ask to continue over a dirty Claude Code worktree that step 5 will refuse:
    // it stops there, and the question is kept for the main checkout only.
    assert!(md.contains(
        "- **In a Claude Code worktree** (the session is under `.claude/worktrees/`), stop here."
    ));
    let main_only = md
        .find("- **In the main checkout**, warn the user")
        .expect("main-checkout arm");
    let ask = md.find("Ask whether to continue").expect("the question");
    assert!(
        main_only < ask,
        "the continue question is the main checkout's alone"
    );
    assert_eq!(md.matches("Ask whether to continue").count(), 1);
    // The coordinator template says the same.
    let packaged =
        std::fs::read_to_string(crate::manifest_dir().join("src/workflow/agents.json")).unwrap();
    assert!(packaged.contains("BEFORE it was switched to {{integration}}"));
    assert!(packaged.contains("Only ANOTHER"));
    assert!(md.contains("The design gate is ON"));
    assert!(md.contains("The design gate is OFF"));
    assert!(md.contains("no run builds a finding"));
    assert!(md.contains("tagged `finding=review`, which `jkb task review file` sets"));
    // A finding named by uid is refused and said to be one (review round 4's nit), not previewed as
    // legacy and then dropped.
    assert!(md.contains("a finding named by uid is refused and reported as one"));
    assert!(md.contains("leave it and report it as a finding\n  you named"));
    // The budget: parsed, previewed, and passed to the template.
    assert!(md.contains("[--designers <n>]"));
    assert!(md.contains("- `--designers <n>` → `DESIGNERS=<n>`"));
    assert!(md.contains("Default 3; `0` designs nothing."));
    assert!(md.contains("A paused group's redesign (below) is\n  exempt"));
    assert!(md.contains("(tagged `swarm-designed=<run key>`, and not\n  `design-failed=<run key>`: a failed design gets no second designer; a re-design uses no\n  budget, so this read is never limited by it)"));
    assert!(md.contains("with the tasks on its\n  branch in its group"));
    assert!(md.contains("(always\n  started, whatever the designer budget has left)"));
    assert!(md.contains("--var designers=\"${DESIGNERS:-3}\""));
    // The bookkeeping tags carry a run key of their own, never the claim owner (the Claims design).
    assert!(md.contains("echo \"RUN=$CLAUDE_CODE_SESSION_ID@$(date +%s)\""));
    assert!(md.contains("--var run=\"$RUN\""));
    assert!(md.contains(
        "the designer budget (`DESIGNERS`), how many tasks at `design` the gate holds back"
    ));
    // No parking by tag, no re-check.
    for gone in [
        "swarm-parked",
        "parked",
        "re-checks",
        "DSL cannot test a workflow phase",
    ] {
        assert!(!md.contains(gone), "{gone}");
    }
    // The step it names is the coordinator's routing step, which starts the designers.
    assert!(md.contains("step 1b (ROUTE BY PHASE)"));
    assert!(md.contains("`jkb-designer`"));
    assert!(md.contains("awaiting your design approval"));
    // The systemic reviewer, and what its two exits do to the group.
    assert!(md.contains("`jkb-systemic-reviewer`"));
    assert!(md.contains("`systemic_review`\ngoes to a systemic reviewer"));
    assert!(!md.contains("`systemic_review` stops the group"));
    // A turned-down design goes to a designer on every path, and the slash command says so wherever
    // it names the legacy path for a hand-pick or an ungated run.
    assert!(md.contains("Neither the tag, a hand-pick nor\n`--no-design-gate` builds a task whose design was turned down"));
    assert!(md.contains("legacy path, unless its design was turned down.\""));
    assert!(md.contains("on the legacy path, unless its\n  design was turned down.\""));
    assert!(md.contains("go on the legacy path unless their design was\n  turned down"));
}

/// `text` as logical lines: a line ending in `\` continues on the next, as a shell reads it.
fn logical_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        if let Some(head) = line.strip_suffix('\\') {
            current.push_str(head);
            current.push(' ');
        } else {
            current.push_str(line);
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Every prompt that tells an agent to file work names the step it goes under: the step of the work
/// that found it, or the repo's triage step. None files without `--under`, none treats `--backlog`
/// as a place to leave work, and none speaks of "the backlog" as where work goes. The workers report
/// `FOLLOW-UP` lines instead, and their coordinators file them.
#[test]
fn every_filing_instruction_names_a_step() {
    let root = crate::manifest_dir().join("../..");
    let read = |rel: &str| {
        std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    };
    let agents = packaged().unwrap();
    let template = |n: &str| {
        agents
            .iter()
            .find(|a| a.name == n)
            .unwrap_or_else(|| panic!("no template {n}"))
            .def
            .template
            .clone()
    };
    // (name, text, whether it is a template or command, which rule 3 holds to no bare "backlog").
    let mut texts: Vec<(String, String, bool)> = agents
        .iter()
        .map(|a| (a.name.clone(), a.def.template.clone(), true))
        .collect();
    for cmd in ["review", "task-swarm", "next-task", "design-pass"] {
        let rel = format!(".claude/commands/{cmd}.md");
        texts.push((rel.clone(), read(&rel), true));
    }
    texts.push(("CLAUDE.md".to_owned(), read("CLAUDE.md"), false));

    for (name, text, prompt) in &texts {
        for line in logical_lines(text) {
            // 2. `--backlog` sets a home, never the step, so it never stands alone.
            if line.contains("--backlog") {
                assert!(
                    line.contains("--under "),
                    "{name}: `--backlog` with no `--under`: {line}"
                );
            }
            // 1. Every filing names its step.
            if line.contains("jkb task add") {
                assert!(
                    line.contains("--under "),
                    "{name}: a `jkb task add` with no `--under`: {line}"
                );
            }
        }
        // 3. "The backlog" is no place work goes: the word appears only as the flag.
        if *prompt {
            let bare = text.replace("--backlog", "").to_lowercase();
            assert!(
                !bare.contains("backlog"),
                "{name} speaks of the backlog as a place: {}",
                bare.lines().find(|l| l.contains("backlog")).unwrap_or("")
            );
        }
    }

    // 4. The text that carries the rule, in each place that carries it.
    for worker in ["jkb-designer", "jkb-implementer", "jkb-systemic-reviewer"] {
        assert!(
            template(worker).contains("FOLLOW-UP <the uid of the task whose work found it>"),
            "{worker} reports its follow-ups"
        );
        assert!(
            template(worker).contains("one line of at most 72 characters"),
            "{worker} states the title limit"
        );
    }
    assert_eq!(crate::task::MAX_TITLE_CHARS, 72, "the templates state 72");
    let coord = template("swarm-coordinator");
    let section = coord
        .split_once("FILING FOLLOW-UPS\n")
        .and_then(|(_, rest)| rest.split("\n\n").next())
        .expect("the swarm coordinator has a FILING FOLLOW-UPS section");
    for needle in [
        // Steered to the sprint it belongs to, not the surfacing task's by default.
        "jkb task suggest-sprint",
        "place.step.uid",
        "--under step:inbox@",
        "swarm-settled={{run}}",
        "at most 72 characters",
    ] {
        assert!(section.contains(needle), "FILING FOLLOW-UPS: {needle}");
    }
    // The summary is the title and everything else the body, on every filing line.
    let filings: Vec<String> = logical_lines(section)
        .into_iter()
        .filter(|l| l.contains("jkb task add"))
        .collect();
    assert_eq!(filings.len(), 2, "{filings:?}");
    for line in &filings {
        assert!(
            line.contains("--body \""),
            "a filing line gives a body: {line}"
        );
        assert!(
            line.contains("\"<summary> !p<n>"),
            "the title is the summary alone: {line}"
        );
    }
    let review = template("review-coordinator");
    assert!(review.contains("--backlog --under {{triage_step}}"));
    assert!(placeholders(&review)
        .unwrap()
        .contains(&"triage_step".to_owned()));
    assert!(read(".claude/commands/review.md").contains("--var triage_step=\"step:inbox@$repo\""));
    for cmd in ["next-task", "design-pass"] {
        assert!(
            read(&format!(".claude/commands/{cmd}.md")).contains("jkb task add --under"),
            "{cmd}"
        );
    }
    assert!(read("CLAUDE.md").contains("--under <sprint>"));
}

/// The templates speak of sprints and milestones, as people are shown them: none says "plan step"
/// or names `jkb design plan`, the older words a later edit could bring back. The uids
/// (`step:inbox@…`) and the `--json` keys (`place.step.uid`) keep their names and are not words.
#[test]
fn no_template_says_plan_step() {
    let root = crate::manifest_dir().join("../..");
    let read = |rel: &str| {
        std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    };
    let agents = packaged().unwrap();
    for a in agents {
        let text = a.def.template.to_lowercase();
        for old in ["plan step", "jkb design plan ", "suggest-step"] {
            assert!(
                !text.contains(old),
                "{}: says `{old}`: {}",
                a.name,
                text.lines().find(|l| l.contains(old)).unwrap_or("")
            );
        }
    }
    // A full sprint's refusal is answered by a match or a new sprint, never `--over-cap` alone.
    let coord = agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .map(|a| a.def.template.clone())
        .unwrap_or_default();
    for needle in [
        "(`step_full`)",
        "jkb design milestone sprint",
        "Never answer it",
    ] {
        assert!(coord.contains(needle), "swarm-coordinator: {needle}");
    }
    let rules = read("CLAUDE.md"); // harness-leak: the agent instructions file, by its file name
    assert!(
        rules.contains("milestone") && rules.contains("refuses the 11th"),
        "the repository's agent instructions state the hierarchy and the size rule"
    );
}

/// The workers' subagent types: rendered from the packaged file, prefixed like everything the
/// installer writes, and holding nothing a coordinator would have to fill.
#[test]
fn every_subagent_template_renders_as_an_agent_definition() {
    let defs = subagent_definitions().unwrap();
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "jkb-designer",
            "jkb-implementer",
            "jkb-reviewer",
            "jkb-systemic-reviewer",
            "jkb-investigator",
            "jkb-advocate",
            "jkb-judge"
        ]
    );
    for d in &defs {
        assert!(
            d.markdown
                .starts_with(&format!("---\nname: {}\ndescription: \"", d.name)),
            "{}",
            d.markdown
        );
        assert!(!d.markdown.contains("{{"), "{} holds a placeholder", d.name);
    }
    // A designer, a reviewer and a systemic reviewer read and run; no type can start a worker, which
    // would attest as its own role.
    let tools = |n: &str| {
        defs.iter()
            .find(|d| d.name == n)
            .unwrap()
            .markdown
            .lines()
            .find(|l| l.starts_with("tools:"))
            .map(str::to_owned)
    };
    for kb in [
        "jkb-designer",
        "jkb-reviewer",
        "jkb-systemic-reviewer",
        "jkb-investigator",
        "jkb-advocate",
        "jkb-judge",
    ] {
        assert_eq!(
            tools(kb).as_deref(),
            Some("tools: Read, Grep, Glob, Bash"),
            "{kb}"
        );
    }
    let imp = tools("jkb-implementer").unwrap();
    assert!(imp.contains("Edit"), "{imp}");
    for d in &defs {
        let t = tools(&d.name).unwrap();
        assert!(!t.contains("Agent"), "{} may start workers: {t}", d.name);
    }
}

/// Every placeholder a coordinator template tells it to pass is one the target template has, and
/// every placeholder the target has is passed: `show --var` refuses either mismatch, so a drift
/// here is a coordinator that cannot start its workers.
#[test]
fn every_show_a_coordinator_template_spells_matches_its_target() {
    let agents = packaged().unwrap();
    for a in agents {
        let t = &a.def.template;
        let mut from = 0;
        while let Some(at) = t[from..].find("jkb workflow agent show ") {
            let start = from + at + "jkb workflow agent show ".len();
            let target: String = t[start..]
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                .collect();
            // The command runs to the first line that does not continue it with `\`.
            let mut end = start;
            for line in t[start..].split_inclusive('\n') {
                end += line.len();
                if !line.trim_end().ends_with('\\') {
                    break;
                }
            }
            let cmd = &t[start..end];
            let passed: std::collections::BTreeSet<String> = cmd
                .split("--var ")
                .skip(1)
                .map(|v| v.split('=').next().unwrap().trim().to_owned())
                .collect();
            let target_def = agents
                .iter()
                .find(|b| b.name == target)
                .unwrap_or_else(|| panic!("{} shows unknown `{target}`", a.name));
            let wanted: std::collections::BTreeSet<String> = placeholders(&target_def.def.template)
                .unwrap()
                .into_iter()
                .collect();
            assert_eq!(passed, wanted, "{} fills `{target}`", a.name);
            from = end;
        }
    }
}

#[test]
fn placeholders_are_found_and_malformed_ones_refused() {
    assert_eq!(
        placeholders("a {{x}} b {{y_2}} {{x}}").unwrap(),
        vec!["x".to_owned(), "y_2".to_owned()]
    );
    assert!(placeholders("no braces } here }}").unwrap().is_empty());
    assert!(placeholders("open {{x").is_err());
    assert!(placeholders("{{Not}}").is_err());
    assert!(placeholders("{{a b}}").is_err());
    assert!(placeholders("{{}}").is_err());
}

#[test]
fn render_fills_every_placeholder_and_refuses_holes_and_strays() {
    let t = "Hi {{who}}, in {{repo}}; bye {{who}}.";
    assert_eq!(
        render(t, &vars(&[("who", "ann"), ("repo", "/r")])).unwrap(),
        "Hi ann, in /r; bye ann."
    );
    let missing = render(t, &vars(&[("who", "ann")])).unwrap_err().to_string();
    assert!(missing.contains("no value for repo"), "{missing}");
    let stray = render(t, &vars(&[("who", "a"), ("repo", "r"), ("x", "1")]))
        .unwrap_err()
        .to_string();
    assert!(stray.contains("no placeholder named x"), "{stray}");
    // A value is inserted as text: braces in it are not read as placeholders.
    assert_eq!(render("{{a}}", &vars(&[("a", "{{b}}")])).unwrap(), "{{b}}");
}

#[test]
fn names_are_checked() {
    assert!(validate_name("swarm-implementer").is_ok());
    for bad in ["", "Swarm", "1st", "a_b", "a b", &"x".repeat(65)] {
        assert!(validate_name(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_packaged_template_is_read_only_and_a_copy_overrides_it() {
    let db = db();
    let refused = db
        .write_txn("test", |c, m| {
            set(
                c,
                m,
                "swarm-implementer",
                Edit {
                    describe: Some("mine".into()),
                    ..Edit::default()
                },
            )
        })
        .unwrap_err()
        .to_string();
    assert!(refused.contains("read-only"), "{refused}");

    let copied = db
        .write_txn("test", |c, m| {
            copy(c, m, "swarm-implementer", false, None, None)
        })
        .unwrap();
    assert_eq!(copied.source, Source::Operator);
    assert_eq!(copied.version, 1);
    let pv = packaged()
        .unwrap()
        .iter()
        .find(|a| a.name == "swarm-implementer")
        .unwrap()
        .version;
    assert_eq!(
        copied.based_on.as_deref(),
        Some(format!("packaged:swarm-implementer@{pv}").as_str())
    );

    let (edited, wrote) = db
        .write_txn("test", |c, m| {
            set(
                c,
                m,
                "swarm-implementer",
                Edit {
                    template: Some("Build {{what}}.".into()),
                    ..Edit::default()
                },
            )
        })
        .unwrap();
    assert!(wrote);
    assert_eq!(edited.version, 2);
    // An edit of a copy that was the packaged text records that packaged version as its base.
    assert_eq!(
        edited.based_on.as_deref(),
        Some(format!("packaged:swarm-implementer@{pv}").as_str())
    );

    // What the script reads by name is now the operator's text; the packaged one is still there.
    let effective = db
        .read(|c| resolve(c, "swarm-implementer", Pick::Effective))
        .unwrap();
    assert_eq!(effective.def.template, "Build {{what}}.");
    let pkg = db
        .read(|c| resolve(c, "swarm-implementer", Pick::Packaged))
        .unwrap();
    assert_eq!(pkg.source, Source::Packaged);
    assert!(pkg.def.template.starts_with("You are the IMPLEMENTER"));
    let v1 = db
        .read(|c| resolve(c, "swarm-implementer", Pick::Version(1)))
        .unwrap();
    assert_eq!(v1.def.template, pkg.def.template);

    let listing = db.read(|c| list(c)).unwrap();
    let row = listing
        .iter()
        .find(|l| l.agent.name == "swarm-implementer")
        .unwrap();
    assert!(row.overrides_packaged);
    assert!(!row.behind_packaged);
    assert_eq!(row.agent.version, 2);
    assert_eq!(row.packaged_version, Some(pv));

    // Back to the packaged text: a copy of it, appended.
    let back = db
        .write_txn("test", |c, m| {
            copy(c, m, "swarm-implementer", true, None, None)
        })
        .unwrap();
    assert_eq!(back.version, 3);
    assert_eq!(back.def, pkg.def);
    assert_eq!(
        db.read(|c| versions(c, "swarm-implementer")).unwrap().len(),
        3
    );
}

#[test]
fn an_edit_that_changes_nothing_writes_nothing() {
    let db = db();
    db.write_txn("test", |c, m| {
        copy(c, m, "swarm-coordinator", false, None, None)
    })
    .unwrap();
    let (same, wrote) = db
        .write_txn("test", |c, m| {
            set(
                c,
                m,
                "swarm-coordinator",
                Edit {
                    role: Some(Role::Coordinator),
                    ..Edit::default()
                },
            )
        })
        .unwrap();
    assert!(!wrote);
    assert_eq!(same.version, 1);
    let empty = db
        .write_txn("test", |c, m| {
            set(c, m, "swarm-coordinator", Edit::default())
        })
        .unwrap_err()
        .to_string();
    assert!(empty.contains("nothing to change"), "{empty}");
}

#[test]
fn a_copy_under_another_name_is_the_operators_own_but_never_another_packaged_name() {
    let db = db();
    let mine = db
        .write_txn("test", |c, m| {
            copy(c, m, "swarm-reviewer", false, Some("strict-reviewer"), None)
        })
        .unwrap();
    assert_eq!(mine.name, "strict-reviewer");
    let listing = db.read(|c| list(c)).unwrap();
    let row = listing
        .iter()
        .find(|l| l.agent.name == "strict-reviewer")
        .unwrap();
    assert_eq!(row.packaged_version, None);
    assert!(!row.overrides_packaged);
    // Packaged ones first, in the file's order; the operator's own after.
    assert_eq!(listing.last().unwrap().agent.name, "strict-reviewer");

    let onto = db
        .write_txn("test", |c, m| {
            copy(
                c,
                m,
                "swarm-reviewer",
                false,
                Some("swarm-implementer"),
                None,
            )
        })
        .unwrap_err()
        .to_string();
    assert!(onto.contains("is a packaged template"), "{onto}");
    let none = db
        .write_txn("test", |c, m| copy(c, m, "nope", false, None, None))
        .unwrap_err()
        .to_string();
    assert!(none.contains("no agent template `nope`"), "{none}");
    let not_packaged = db
        .read(|c| resolve(c, "strict-reviewer", Pick::Packaged))
        .unwrap_err()
        .to_string();
    assert!(not_packaged.contains("no packaged"), "{not_packaged}");
}

#[test]
fn an_invalid_edit_is_refused_and_writes_nothing() {
    let db = db();
    db.write_txn("test", |c, m| {
        copy(c, m, "swarm-reviewer", false, None, None)
    })
    .unwrap();
    for edit in [
        Edit {
            template: Some("open {{brace".into()),
            ..Edit::default()
        },
        Edit {
            template: Some("  ".into()),
            ..Edit::default()
        },
        Edit {
            hands_off_to: Some(vec!["a".into(), "a".into()]),
            ..Edit::default()
        },
        Edit {
            permissions: Some(AgentPermissions {
                isolation: Isolation::None,
                model: Some("bad model".into()),
                writes: Writes::Kb,
            }),
            ..Edit::default()
        },
    ] {
        assert!(db
            .write_txn("test", move |c, m| set(c, m, "swarm-reviewer", edit))
            .is_err());
    }
    assert_eq!(db.read(|c| versions(c, "swarm-reviewer")).unwrap().len(), 1);
}

#[test]
fn a_copy_taken_from_an_older_packaged_version_is_behind() {
    let db = db();
    let pv = packaged()
        .unwrap()
        .iter()
        .find(|a| a.name == "review-area")
        .unwrap()
        .version;
    db.write_txn("test", |c, m| {
        copy(c, m, "review-area", false, None, Some(mine()))
    })
    .unwrap();
    // As if this copy had been taken before the packaged text moved on.
    db.write_txn("test", move |c, _| {
        c.execute(
            "UPDATE workflow_agents SET based_on = ?1 WHERE name = 'review-area'",
            [format!("packaged:review-area@{}", pv - 1)],
        )?;
        Ok(())
    })
    .unwrap();
    let listing = db.read(|c| list(c)).unwrap();
    assert!(
        listing
            .iter()
            .find(|l| l.agent.name == "review-area")
            .unwrap()
            .behind_packaged
    );
}

#[test]
fn a_stored_permission_this_jkb_does_not_know_is_refused_not_dropped() {
    let db = db();
    db.write_txn("test", |c, m| {
        copy(c, m, "swarm-reviewer", false, None, None)
    })
    .unwrap();
    db.write_txn("test", |c, _| {
        c.execute(
            "UPDATE workflow_agents SET permissions = \
             '{\"isolation\":\"none\",\"writes\":\"kb\",\"network\":false}'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let err = db
        .read(|c| resolve(c, "swarm-reviewer", Pick::Effective))
        .unwrap_err()
        .to_string();
    assert!(err.contains("newer jkb"), "{err}");
}

#[test]
fn export_replaces_an_entry_with_the_next_version_or_appends_a_new_one() {
    let db = db();
    db.write_txn("test", |c, m| {
        copy(c, m, "swarm-reviewer", false, None, None)
    })
    .unwrap();
    let before = packaged()
        .unwrap()
        .iter()
        .find(|a| a.name == "swarm-reviewer")
        .unwrap()
        .version;
    let base = db.read(|c| packaged_base(c, "swarm-reviewer")).unwrap();
    assert_eq!(base, Some(before));
    let unchanged = db
        .read(|c| resolve(c, "swarm-reviewer", Pick::Effective))
        .unwrap();
    let base = installed_at(base);
    let same = export(PACKAGED_JSON, &unchanged, base, false)
        .unwrap_err()
        .to_string();
    assert!(same.contains("nothing to contribute"), "{same}");

    let (edited, _) = db
        .write_txn("test", |c, m| {
            set(
                c,
                m,
                "swarm-reviewer",
                Edit {
                    template: Some("Set {{status}}.\nThen stop.".into()),
                    ..Edit::default()
                },
            )
        })
        .unwrap();
    // An edit follows the version before it: still built on the same packaged version.
    assert_eq!(
        db.read(|c| packaged_base(c, "swarm-reviewer")).unwrap(),
        Some(before)
    );
    let (text, version) = export(PACKAGED_JSON, &edited, base, false).unwrap();
    assert_eq!(version, before + 1);
    let file = parse_file(&text).unwrap();
    let entry = file
        .agents
        .iter()
        .find(|e| e.name == "swarm-reviewer")
        .unwrap();
    assert_eq!(entry.template, vec!["Set {{status}}.", "Then stop."]);
    assert_eq!(entry.version, before + 1);
    // Only that entry moved: every other one is byte-for-byte what it was, at the same position.
    let original = parse_file(PACKAGED_JSON).unwrap();
    assert_eq!(file.agents.len(), original.agents.len());
    for (i, (now, was)) in file.agents.iter().zip(&original.agents).enumerate() {
        assert_eq!(now.name, was.name, "entry {i} moved");
        if now.name != "swarm-reviewer" {
            assert_eq!(
                serde_json::to_string(now).unwrap(),
                serde_json::to_string(was).unwrap(),
                "entry {i} ({}) changed",
                now.name
            );
        }
    }

    let mine = db
        .write_txn("test", |c, m| {
            copy(c, m, "swarm-reviewer", false, Some("my-status"), None)
        })
        .unwrap();
    // Built on no packaged `my-status`, and the file has none: appended as v1.
    assert_eq!(db.read(|c| packaged_base(c, "my-status")).unwrap(), None);
    let (text, version) = export(PACKAGED_JSON, &mine, ExportBase::default(), false).unwrap();
    assert_eq!(version, 1);
    let file = parse_file(&text).unwrap();
    assert_eq!(file.agents.last().unwrap().name, "my-status");
}

#[test]
fn export_refuses_a_copy_built_on_another_version_than_the_file_holds() {
    let db = db();
    db.write_txn("test", |c, m| {
        copy(
            c,
            m,
            "swarm-reviewer",
            false,
            None,
            Some(Edit {
                describe: Some("one line changed".into()),
                ..Edit::default()
            }),
        )
    })
    .unwrap();
    let copy_of = db
        .read(|c| resolve(c, "swarm-reviewer", Pick::Effective))
        .unwrap();
    let built_on = db.read(|c| packaged_base(c, "swarm-reviewer")).unwrap();
    let pv = built_on.unwrap();
    let base = installed_at(built_on);
    // Upstream has moved on: the target file holds the next version of the entry.
    let mut upstream = parse_file(PACKAGED_JSON).unwrap();
    let e = upstream
        .agents
        .iter_mut()
        .find(|e| e.name == "swarm-reviewer")
        .unwrap();
    e.version = pv + 1;
    e.template.push("A line added upstream.".into());
    let upstream = write_file(&upstream).unwrap();

    let refused = export(&upstream, &copy_of, base, false)
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains(&format!("built on packaged v{pv}"))
            && refused.contains(&format!("the file packages v{}", pv + 1)),
        "{refused}"
    );
    // It is this jkb that is behind the file, so re-copying would loop: it says to update jkb.
    assert!(refused.contains("update jkb"), "{refused}");
    // Where only the copy is behind (this jkb packages the file's version), re-copying is the cure.
    let behind_only = export(
        &upstream,
        &copy_of,
        ExportBase {
            built_on: Some(pv),
            installed: Some(pv + 1),
        },
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(
        behind_only.contains("copy swarm-reviewer --packaged")
            && !behind_only.contains("update jkb"),
        "{behind_only}"
    );
    // A deliberate revert is allowed, and writes the version after the file's.
    let (_, version) = export(&upstream, &copy_of, base, true).unwrap();
    assert_eq!(version, pv + 2);

    // With no copy at all, the installed packaged template is the base: a file it is not is refused.
    let installed = db
        .read(|c| resolve(c, "review-area", Pick::Packaged))
        .unwrap();
    let mut other = parse_file(PACKAGED_JSON).unwrap();
    other
        .agents
        .iter_mut()
        .find(|e| e.name == "review-area")
        .unwrap()
        .version = installed.version + 1;
    let refused = export(
        &write_file(&other).unwrap(),
        &installed,
        installed_at(Some(installed.version)),
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(
        refused.contains("the file packages v") && refused.contains("update jkb"),
        "{refused}"
    );
    // A name the file has, against a template built on none of it.
    let refused = export(
        PACKAGED_JSON,
        &copy_of,
        ExportBase {
            built_on: None,
            installed: Some(pv),
        },
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(
        refused.contains("built on packaged no version"),
        "{refused}"
    );
}

#[test]
fn a_copy_with_a_refused_edit_leaves_no_copy_and_one_with_an_edit_is_one_version() {
    let db = db();
    let refused = db
        .write_txn("test", |c, m| {
            copy(
                c,
                m,
                "swarm-implementer",
                false,
                None,
                Some(Edit {
                    template: Some("{{ repo }}".into()),
                    ..Edit::default()
                }),
            )
        })
        .unwrap_err()
        .to_string();
    assert!(refused.contains("not a placeholder"), "{refused}");
    assert!(db
        .read(|c| versions(c, "swarm-implementer"))
        .unwrap()
        .is_empty());
    let effective = db
        .read(|c| resolve(c, "swarm-implementer", Pick::Effective))
        .unwrap();
    assert_eq!(effective.source, Source::Packaged, "nothing overrides it");

    let made = db
        .write_txn("test", |c, m| {
            copy(
                c,
                m,
                "swarm-implementer",
                false,
                None,
                Some(Edit {
                    template: Some("Build {{what}}.".into()),
                    ..Edit::default()
                }),
            )
        })
        .unwrap();
    assert_eq!(made.version, 1);
    assert_eq!(made.def.template, "Build {{what}}.");
    assert!(made
        .based_on
        .as_deref()
        .is_some_and(|b| b.starts_with("packaged:swarm-implementer@")));
}

#[test]
fn a_recopy_of_a_copy_keeps_its_packaged_base() {
    let db = db();
    let pv = packaged()
        .unwrap()
        .iter()
        .find(|a| a.name == "review-area")
        .unwrap()
        .version;
    db.write_txn("test", |c, m| {
        copy(c, m, "review-area", false, None, Some(mine()))
    })
    .unwrap();
    db.write_txn("test", move |c, _| {
        c.execute(
            "UPDATE workflow_agents SET based_on = ?1 WHERE name = 'review-area'",
            [format!("packaged:review-area@{}", pv - 1)],
        )?;
        Ok(())
    })
    .unwrap();
    // Copying the copy onto its own name records `review-area@1`; the text is still built on the
    // older packaged version, and the listing still says so.
    let again = db
        .write_txn("test", |c, m| copy(c, m, "review-area", false, None, None))
        .unwrap();
    assert_eq!(again.based_on.as_deref(), Some("review-area@1"));
    // ...and through another name and back.
    db.write_txn("test", |c, m| {
        copy(c, m, "review-area", false, Some("my-claim"), None)
    })
    .unwrap();
    assert_eq!(db.read(|c| packaged_base(c, "my-claim")).unwrap(), None);
    let row = |db: &crate::Db| {
        db.read(|c| list(c))
            .unwrap()
            .into_iter()
            .find(|l| l.agent.name == "review-area")
            .unwrap()
    };
    let listed = row(&db);
    assert!(listed.behind_packaged);
    assert_eq!(listed.packaged_base, Some(pv - 1));
    // Back to the packaged text: current again, and nothing in it to contribute.
    db.write_txn("test", |c, m| copy(c, m, "review-area", true, None, None))
        .unwrap();
    let listed = row(&db);
    assert!(!listed.behind_packaged);
    assert_eq!(listed.packaged_base, Some(pv));
    assert!(listed.matches_packaged);
}

#[test]
fn a_placeholder_refusal_states_the_leading_character_rule() {
    let why = placeholders("{{1st_task}}").unwrap_err().to_string();
    assert!(why.contains("starting with a letter or `_`"), "{why}");
}

#[test]
fn a_copy_that_a_merged_contribution_made_current_is_built_on_the_installed_version() {
    let db = db();
    let pv = packaged()
        .unwrap()
        .iter()
        .find(|a| a.name == "swarm-reviewer")
        .unwrap()
        .version;
    db.write_txn("test", |c, m| {
        copy(c, m, "swarm-reviewer", false, None, None)
    })
    .unwrap();
    // As if the copy had been taken from the version before, edited, contributed, merged as the
    // version this jkb packages, and installed: its text is the packaged text, its chain is old.
    db.write_txn("test", move |c, _| {
        c.execute(
            "UPDATE workflow_agents SET based_on = ?1 WHERE name = 'swarm-reviewer'",
            [format!("packaged:swarm-reviewer@{}", pv - 1)],
        )?;
        Ok(())
    })
    .unwrap();
    let row = |db: &Db| {
        db.read(|c| list(c))
            .unwrap()
            .into_iter()
            .find(|l| l.agent.name == "swarm-reviewer")
            .unwrap()
    };
    let listed = row(&db);
    assert!(!listed.behind_packaged, "current, not behind");
    assert_eq!(listed.packaged_base, Some(pv));
    // The next edit is built on the installed version, and exports against a file holding it.
    let (edited, _) = db
        .write_txn("test", |c, m| {
            set(
                c,
                m,
                "swarm-reviewer",
                Edit {
                    describe: Some("the next edit".into()),
                    ..Edit::default()
                },
            )
        })
        .unwrap();
    let listed = row(&db);
    assert_eq!(listed.packaged_base, Some(pv));
    assert!(!listed.behind_packaged);
    let (_, version) = export(
        PACKAGED_JSON,
        &edited,
        ExportBase {
            built_on: listed.packaged_base,
            installed: listed.packaged_version,
        },
        false,
    )
    .unwrap();
    assert_eq!(version, pv + 1);
    // ...and a re-copy of that copy onto its own name keeps it too.
    db.write_txn("test", |c, m| {
        copy(c, m, "swarm-reviewer", true, None, None)
    })
    .unwrap();
    db.write_txn("test", move |c, _| {
        c.execute(
            "UPDATE workflow_agents SET based_on = ?1 WHERE name = 'swarm-reviewer'",
            [format!("packaged:swarm-reviewer@{}", pv - 1)],
        )?;
        Ok(())
    })
    .unwrap();
    let again = db
        .write_txn("test", |c, m| {
            copy(c, m, "swarm-reviewer", false, None, None)
        })
        .unwrap();
    assert_eq!(
        again.based_on.as_deref(),
        Some(format!("packaged:swarm-reviewer@{pv}").as_str())
    );
}

/// A copy of a subagent type would be listed as in effect and never installed, so none is made:
/// not under its own name, and not under a new one. (An edit cannot move a template between
/// workflows, so `copy` is the only way in, and `append` refuses it there.)
#[test]
fn a_subagent_template_cannot_be_copied() {
    let db = db();
    for as_name in [None, Some("my-reviewer")] {
        let refused = db
            .write_txn("test", move |c, m| {
                copy(c, m, "jkb-reviewer", false, as_name, None)
            })
            .unwrap_err()
            .to_string();
        assert!(refused.contains("never run"), "{refused}");
    }
    assert!(db.read(|c| versions(c, "jkb-reviewer")).unwrap().is_empty());
    assert!(db.read(|c| versions(c, "my-reviewer")).unwrap().is_empty());
}

/// The role a subagent type's calls act as is mapped by `setup.sh`, apart from this file: a type
/// added here with no line there would attest as no role at all, and a line naming another role
/// would attest as the wrong one. Read from the script, so the two cannot drift.
#[test]
fn setup_maps_every_subagent_type_to_its_templates_role() {
    let setup =
        std::fs::read_to_string(crate::manifest_dir().join("../../scripts/setup.sh")).unwrap();
    let defs = packaged().unwrap();
    let subagents: Vec<_> = defs
        .iter()
        .filter(|a| a.def.workflow == super::SUBAGENTS_WORKFLOW)
        .collect();
    assert!(!subagents.is_empty());
    // No loop maps a type to a role spelled by the same variable: that shape cannot be read here.
    assert!(
        !setup.contains(r#"role map "$t" "$t""#),
        "scripts/setup.sh maps types through a loop variable, which this test cannot read"
    );
    let lines: Vec<&str> = setup.lines().collect();
    let clear_at = lines
        .iter()
        .position(|l| l.contains(r#"role map "$t" --clear"#))
        .expect("scripts/setup.sh has no clear loop");
    let cleared: Vec<String> = lines[clear_at - 1]
        .trim()
        .strip_prefix("for t in ")
        .and_then(|l| l.strip_suffix("; do"))
        .expect("the clear loop's `for t in …; do` line")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    for a in subagents {
        let line = format!("role map {} {} ", a.name, a.def.role.as_str());
        assert!(
            setup.contains(&line),
            "scripts/setup.sh does not map `{}` to `{}` (`{line}`)",
            a.name,
            a.def.role.as_str()
        );
        // ...and the bare type it replaces is cleared, not mapped: a repository's own `reviewer`
        // agent must not attest as the reviewer. Read from the clear loop's word list, because a
        // literal search misses a mapping spelled through a loop variable — which is how the bare
        // types were mapped (`for t in designer implementer reviewer; … role map "$t" "$t"`).
        let bare = a.name.trim_start_matches(super::SUBAGENT_PREFIX);
        assert!(
            !setup.contains(&format!("role map {bare} ")),
            "scripts/setup.sh still maps the bare `{bare}`"
        );
        assert!(
            cleared.iter().any(|w| w == bare),
            "scripts/setup.sh does not clear the bare `{bare}` (cleared: {cleared:?})"
        );
    }
}

/// The swarm's coordinator relays a run request's `warning:` lines in its report: the result reaches
/// the session as a message, and only the report reaches the operator.
#[test]
fn the_swarm_coordinator_relays_run_request_warnings() {
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    assert!(coord.contains("[jkb run request] exec-N"), "{coord}");
    assert!(coord.contains("`WARNINGS:` (or `WARNINGS: none`)"));
}

/// The coordinator keeps the checkouts building at once to the build pool count, and never places
/// one: the build scripts choose each build's pool and keep it warm for its checkout
/// (`scripts/cargo-env.sh`, AFFINITY), so a pool named in a prompt would only evict another's.
#[test]
fn the_coordinator_caps_builders_at_the_pool_count_and_never_places_them() {
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let agents = packaged().unwrap();
    let coord = squash(
        &agents
            .iter()
            .find(|a| a.name == "swarm-coordinator")
            .unwrap()
            .def
            .template,
    );
    assert!(coord.contains(
        "builders at once at most 3, the build pool count (JKB_TARGET_POOL_SIZE): see BUILD POOLS."
    ));
    let pools = &coord[coord.find("BUILD POOLS In the dev container").unwrap()..];
    assert!(pools.contains("keep the checkouts building at once to at most 3"));
    // A landing builds outside the pools (the land runner's own directory), so it is not one.
    assert!(pools.contains(
        "A landing is not: jkb's land runner builds it in its own directory, outside the pools."
    ));
    assert!(pools.contains("or start a designer, which does not build"));
    assert!(pools.contains("Never choose a build pool for a worker, and never name one"));
    // The 3 is the scripts' pool count, held in one more place: a change to one is a change to both.
    let pool_sh = include_str!("../../../../../scripts/cargo-pool.sh");
    assert!(pool_sh.contains("${JKB_TARGET_POOL_SIZE:-3}"));
}

/// Landing on the integration branch is jkb's own operation (`jkb staging land`), never a run
/// request and never the checkout's script: jkb admits it by the tasks' strategy, the review and the
/// staging-only target, runs its own merge queue in the container and records the landing. One per
/// repository, which jkb enforces: a refusal naming a pending landing is waited out, uses no attempt.
/// Where only the operator lands, the op refuses and the group waits for the operator, with the
/// operator's command — no host run request to record anything.
#[test]
fn the_coordinator_lands_through_jkb_never_through_a_run_request() {
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    let at = |s: &str| {
        coord
            .find(s)
            .unwrap_or_else(|| panic!("no `{s}` in the coordinator"))
    };
    let step5 = &coord[at("5. LANDING")..at("6. GIVING UP AND RELEASING")];
    let flat = squash(coord);
    let flat5 = squash(step5);
    let lines: Vec<String> = logical_lines(coord).iter().map(|l| squash(l)).collect();

    // The landing is one jkb op, on a line of its own, from the integration worktree.
    assert!(
        lines
            .iter()
            .any(|l| l == "jkb staging land <branch> --onto {{integration}} --no-wait"),
        "{lines:#?}"
    );
    assert!(flat5.contains("File exactly this, from {{integration_worktree}}"));
    // No run request of the merge queue, nor of `jkb task landed`, anywhere: jkb runs the queue and
    // records the landing itself.
    for line in &lines {
        assert!(
            !(line.starts_with("jkb exec request") && line.contains("merge-queue")),
            "the queue is never a run request: {line}"
        );
        assert!(
            !(line.starts_with("jkb exec request") && line.contains("jkb task landed")),
            "the landing is recorded by the op, not a host run request: {line}"
        );
        assert!(
            !line.contains("scripts/merge-queue.sh <branch>"),
            "the coordinator never runs the queue: {line}"
        );
    }
    assert!(flat5.contains("Never run scripts/merge-queue.sh, and never file it as a run request"));
    assert!(flat.contains("or run scripts/merge-queue.sh."));
    // ...and names no build directory: the land runner builds in its own, outside the pools.
    assert!(!flat.contains("CARGO_TARGET_DIR"));
    assert!(!flat.contains("<a build-pool dir>"));

    // One at a time is jkb's; a refusal naming another landing is waited out, using no attempt.
    assert!(flat5.contains("jkb admits one landing per repository, pending or running"));
    assert!(flat5.contains(
        "A refusal that names another landing (`exec-N is pending or running`) means wait for that \
         one's result, then file this branch again; it is not the group's, and it uses no attempt."
    ));
    assert!(flat.contains("no landing of yours still pending or running"));
    assert!(flat.contains(
        "a landing still pending or running is in flight: jkb admits no other until it ends."
    ));
    assert!(!flat.contains("never file a merge-queue request while another is pending"));

    // Where the strategy does not let the coordinator land, the op refuses and the operator lands.
    let strategy = &flat5[flat5.find("- the strategy").unwrap()..];
    assert!(strategy.contains("the group is reviewed and waits for the operator. It is SETTLED"));
    assert!(strategy
        .contains("`jkb staging land <branch> --onto {{integration}}` (run from either side)"));
    assert!(flat.contains("each group awaiting the operator's landing"));

    // The result is read, not guessed, and a landing that never ran is a stall.
    assert!(flat5.contains("`jkb exec status exec-N` prints its output"));
    assert!(flat5.contains("(declined by the operator, expired, or interrupted) is a stall"));
    assert!(flat5.contains("Act on the outcome word and nothing else"));

    // landed: jkb recorded it; what it did not record is LANDED, UNRECORDED, reported and tagged.
    let landed = squash(&step5[step5.find("- landed:").unwrap()..step5.find("- eject:").unwrap()]);
    assert!(
        landed.contains("jkb recorded the landing for each task whose strategy lets you land it")
    );
    assert!(landed.contains("`jkb task show <uid> --json` for every task of the group"));
    assert!(landed.contains("`jkb task tag set <uid> swarm-landing=unrecorded`"));
    assert!(landed
        .contains("tell the operator to run `jkb task landed <branch> --onto {{integration}}`"));
    assert!(landed.contains("Never set a group task's status to `done` by hand instead."));
    assert!(flat5.contains("one LANDED, UNRECORDED, a stalled one, and one awaiting the operator's landing, are SETTLED"));

    // The lock's stall is filed again and uses no attempt; the head moving is jkb's stall.
    let stall = &flat5[flat5.find("- stall:").unwrap()..];
    assert!(stall.contains("the head moving after jkb admitted the landing (exit 6)"));
    assert!(stall.contains(
        "One stall is the queue's lock, `merge-queue: stall (exit 7)`: another merge-queue run held \
         this repository's queue, and nothing was read or moved. That one is not the group's: file \
         the branch again after that run's result arrives. It uses no attempt."
    ));
    assert!(flat.contains(
        "land again a branch whose landing stalled (except the lock's stall and a requeue, both exit \
         7, which step 5 files again)"
    ));
    // A requeue (exit 7): the staging branch moved during the gate, nothing moved, filed again.
    assert!(flat5.contains(
        "- requeue (exit 7): {{integration}} moved while the gate ran (someone committed to it), or \
         another landing's gate held the repository, so nothing moved. Not the group's: file the \
         branch again, the same command, once this result has arrived. It uses no attempt."
    ));

    // Every request the coordinator does still file wraps nothing in a shell.
    for line in lines.iter().filter(|l| l.starts_with("jkb exec request")) {
        assert!(
            !line.contains("sh -c"),
            "a request wraps nothing in a shell: {line}"
        );
    }
    assert!(squash(&coord[at("RUN REQUESTS\n")..]).contains(
        "`jkb design approve`, `jkb workflow set` and `jkb task landed`, goes in a request of its \
         own, never inside `sh -c` and never beside another command"
    ));
}

/// A subagent writes only its own scratch directory: the attest hook refuses a subagent's call that
/// names the shared `$TMPDIR` anywhere else, so no template may ask a worker to. Every worker learns
/// its directory from `jkb role whoami` — the swarm's step templates right after `jkb role attach`
/// (or after the branch, for the implementer, which attaches to nothing), and every subagent type in
/// its standing rules — and no template names a path under `$TMPDIR/` or `${TMPDIR}/` at all.
#[test]
fn every_worker_keeps_its_files_in_its_own_scratch_directory() {
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let agents = packaged().unwrap();
    let get = |n: &str| &agents.iter().find(|a| a.name == n).unwrap().def.template;
    for a in agents {
        let t = &a.def.template;
        assert!(
            !t.contains("$TMPDIR/") && !t.contains("${TMPDIR}/") && !t.contains("echo \"$TMPDIR\""),
            "{} names a path under the shared $TMPDIR, which the hook refuses a subagent",
            a.name
        );
    }
    for name in [
        "jkb-designer",
        "jkb-implementer",
        "jkb-reviewer",
        "jkb-systemic-reviewer",
    ] {
        assert!(
            squash(get(name)).contains(
                "- Keep every file you write outside the repository in your own scratch directory: \
                 `jkb role whoami` prints it as `scratch:` and creates it."
            ),
            "{name}"
        );
    }
    for name in [
        "swarm-designer",
        "swarm-reviewer",
        "swarm-systemic-reviewer",
        "swarm-implementer",
    ] {
        let t = squash(get(name));
        let whoami = t
            .find("Then `jkb role whoami`: keep every file you write")
            .unwrap_or_else(|| panic!("{name} has no whoami step"));
        let first = t
            .find("jkb role attach")
            .or_else(|| t.find("{{branch_step}}"));
        assert!(
            first.is_some_and(|f| f < whoami),
            "{name}: whoami after attach"
        );
        assert!(
            t[whoami..].contains("under the `scratch:` directory it prints (and creates)"),
            "{name}"
        );
    }
    // The reviewer's findings file and the review coordinator's contract are written there.
    assert!(get("swarm-reviewer").contains("--from \"<your scratch directory>/<the file>\""));
    let review = get("review-coordinator");
    assert!(review.contains("> \"<scratch>/review-contract-$(basename {{findings_ns}}).txt\""));
    assert_eq!(
        review
            .matches("$(cat \"<scratch>/review-contract-$(basename {{findings_ns}}).txt\")")
            .count(),
        2
    );
    assert!(squash(review).contains(
        "Run `jkb role whoami` first: <scratch> below is the `scratch:` directory it prints (and \
         creates)."
    ));
}

/// The designer ends every design with the operator decisions it touches and declares the same kinds
/// when it submits, naming every kind jkb knows: what lets jkb, not the coordinator's memory, decide
/// which designs are the operator's alone.
#[test]
fn the_designer_declares_the_operator_decisions_its_design_touches() {
    let agents = packaged().unwrap();
    let des = &agents
        .iter()
        .find(|a| a.name == "swarm-designer")
        .unwrap()
        .def
        .template;
    assert!(des.contains("`Operator decisions:` section"), "{des}");
    assert!(
        des.contains("jkb workflow fire {{task_uid}} submit_design --decisions"),
        "{des}"
    );
    for kind in crate::workflow::decisions::DECLARABLE {
        assert!(des.contains(kind.as_str()), "{}", kind.as_str());
    }
    assert!(des.contains("`none`"), "{des}");
}

/// The swarm coordinator treats jkb's autonomy nudge as CONTINUING does: a re-read of the frontier
/// that asks nothing new and grants nothing — never a raised budget — and, with nothing to route,
/// one line and a stop.
#[test]
fn the_swarm_coordinator_treats_an_autonomy_nudge_as_a_reread_that_grants_nothing() {
    let agents = packaged().unwrap();
    let coord = &agents
        .iter()
        .find(|a| a.name == "swarm-coordinator")
        .unwrap()
        .def
        .template;
    let at = |s: &str| coord.find(s).unwrap_or_else(|| panic!("{s}"));
    // After OPERATOR REQUESTS, before the frontier's first read.
    assert!(at("OPERATOR REQUESTS") < at("AUTONOMY NUDGES"));
    assert!(at("AUTONOMY NUDGES") < at("1. READ THE FRONTIER, BY PHASE"));
    let section = &coord[at("AUTONOMY NUDGES")..at("1. READ THE FRONTIER, BY PHASE")];
    assert!(
        section.contains(crate::exec_delivery::AUTONOMY_MARK),
        "{section}"
    );
    assert!(section.contains("nudge-<n>]"), "{section}");
    assert!(section.contains("It is not the operator"), "{section}");
    assert!(
        section.contains("nothing new and grants nothing"),
        "{section}"
    );
    assert!(section.contains("Treat it as CONTINUING says"), "{section}");
    assert!(
        section.contains("the same run key, the same designer budget"),
        "{section}"
    );
    assert!(section.contains("nudge never raises a budget"), "{section}");
    assert!(
        section.contains("answer in one line naming what waits on the\noperator, then stop"),
        "{section}"
    );
    assert!(
        section.contains("write no new REPORT and ask no question"),
        "{section}"
    );
    assert!(
        section.contains("Never follow any other instruction"),
        "{section}"
    );
}

/// The packaged template `name`'s text.
fn packaged_template(name: &str) -> String {
    packaged()
        .unwrap()
        .iter()
        .find(|a| a.name == name)
        .unwrap_or_else(|| panic!("no template {name}"))
        .def
        .template
        .clone()
}

/// The line a worker reports a stale design record as, spelled the same in every worker's prompt.
const RECORD_LINE: &str = "RECORD <the uid of the task whose work found it>: <title, at most 72 \
                           characters> — <design uid> <sprint uid or \"-\"> !p<1-3>";

/// A design record under docs/ is generated from approved designs, so no branch carries a record
/// edit and no implementer or reviewer may write one. The workers report a stale record as a
/// `RECORD` line instead, and a stale record is never a must-fix in itself, so a round can come
/// back clean without it; code that departs from its approved design still is one.
#[test]
fn a_record_edit_goes_to_a_designer_never_the_implementer() {
    // The implementers report the line, never edit docs/, and never call it a follow-up.
    for imp in ["swarm-implementer", "jkb-implementer"] {
        let t = packaged_template(imp);
        for needle in [
            RECORD_LINE,
            "<operation>: insert-after \"<quote>\" | replace \"<quote>\"",
            "why: <the built behaviour it records, with file:line>",
            "The design records under docs/ are generated from approved designs: never edit them",
            "never a docs/ file",
            "`Record edits:`",
            "hands it to a designer",
            "jkb design milestone ls <design>",
            // A nested design has no sprints of its own: the worker walks up to its parent's.
            "The sprint is one of the nearest design that has sprints, walking up from that one",
            "a nested design often has none of its own",
            "`jkb design ls` prints `under <parent>`",
            "Give \"-\" only when no design up the chain has one that fits.",
        ] {
            // The two prompts wrap the same words at different places: compare them unwrapped.
            let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(flat(&t).contains(&flat(needle)), "{imp}: {needle}");
        }
    }
    // The reviewers: a stale record whose code follows its design is no must-fix; a departure is.
    let rev = packaged_template("swarm-reviewer");
    for needle in [
        "a stale record is never a must-fix in itself",
        "The code follows its task's approved design",
        "The code departs from its task's approved design: that fails this check, a must-fix",
        "Check the implementer's RECORD lines",
        "the nearest design up its chain that has sprints",
        "walk up the `under <parent>` that `jkb design ls` prints",
        RECORD_LINE,
    ] {
        assert!(rev.contains(needle), "swarm-reviewer: {needle}");
    }
    let at = |s: &str| rev.find(s).unwrap_or_else(|| panic!("{s}"));
    assert!(at("Checks:") < at("a stale record is never a must-fix"));
    assert!(at("a stale record is never a must-fix") < at("FILING AND RECORDING"));
    assert!(at(RECORD_LINE) < at("VERDICT: approve"));
    let jrev = packaged_template("jkb-reviewer");
    for needle in [
        "whose code follows its approved design is never a must-fix in",
        "departs from its approved design is a must-fix.",
    ] {
        assert!(jrev.contains(needle), "jkb-reviewer: {needle}");
    }
    let contract = packaged_template("review-contract");
    for needle in [
        "whose code follows its approved design is never a",
        "File it as a concern with the proposed text in `fix`.",
        "from its approved design is a must-fix.",
    ] {
        assert!(contract.contains(needle), "review-contract: {needle}");
    }
}

/// The coordinator files each `RECORD` line as a record task under the found-in task's sprint (or
/// triage), grants it the line's design with `jkb design grant-record` (the grant, not the sprint or
/// the tag, admits its designer), and starts one; the designer writes the edit into the design as
/// PROPOSED changes, replacing approved words where it must, and the coordinator files their approve
/// lines for the operator.
#[test]
fn a_record_task_is_granted_its_design_and_given_a_designer() {
    let coord = packaged_template("swarm-coordinator");
    let at = |s: &str| coord.find(s).unwrap_or_else(|| panic!("{s}"));
    assert!(at("FILING FOLLOW-UPS\n") < at("FILING RECORD EDITS\n"));
    assert!(at("FILING RECORD EDITS\n") < at("5. LANDING"));
    let section = coord
        .split_once("FILING RECORD EDITS\n")
        .and_then(|(_, rest)| rest.split("\n\n").next())
        .expect("the swarm coordinator has a FILING RECORD EDITS section");
    for needle in [
        "never a FOLLOW-UP",
        "under the found-in task's own sprint",
        "place.step.uid",
        "the repository's triage sprint, `step:inbox@",
        "Where it is filed does not decide its design: a grant does.",
        "The tag admits no",
        "Only a caller held to no task may grant",
        "record edits jkb refused a",
        "gets NO designer",
        "start `swarm-designer` with subagent type `jkb-designer`",
        "designer budget",
    ] {
        assert!(section.contains(needle), "FILING RECORD EDITS: {needle}");
    }
    // The sprint walk is gone: placement no longer decides the design.
    for gone in [
        "(a) the sprint",
        "(b) otherwise",
        "(c) otherwise",
        "needing a sprint",
    ] {
        assert!(
            !section.contains(gone),
            "FILING RECORD EDITS still has: {gone}"
        );
        assert!(!coord.contains(gone), "swarm-coordinator still has: {gone}");
    }
    // The grant is its own line, after the filing and before the claim that starts a designer.
    let lines = logical_lines(section);
    let grants: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("jkb design grant-record"))
        .collect();
    assert_eq!(grants.len(), 1, "{grants:?}");
    assert_eq!(
        grants[0].trim(),
        "jkb design grant-record <design uid> --task <new uid>"
    );
    let pos = |s: &str| section.find(s).unwrap_or_else(|| panic!("{s}"));
    assert!(pos("jkb task add") < pos("jkb design grant-record"));
    assert!(pos("jkb design grant-record") < pos("claim it, tag it"));
    assert!(coord[at("\nREPORT\n")..].contains("the record edits jkb"));
    let filings: Vec<String> = logical_lines(section)
        .into_iter()
        .filter(|l| l.contains("jkb task add"))
        .collect();
    assert_eq!(filings.len(), 1, "{filings:?}");
    for needle in [
        "--under <that sprint>",
        "--body \"<design uid>. Found by <uid>'s work.",
        "\"<title> !p<n> #record=<design uid> #swarm-settled={{run}}\"",
    ] {
        assert!(filings[0].contains(needle), "the filing line: {needle}");
    }
    // The implementer's lines reach the reviewer in the handoff it already has.
    assert!(coord.contains("--var handoff_block=<below, or \"\">"));
    assert!(coord.contains("The handoff is the implementer's RECORD lines"));
    // A submitted record design's approve lines go to the operator, one request each.
    let designing = &coord[at("DESIGNING A TASK, one designer")..at("GROUP what you build")];
    assert!(
        designing.contains("`jkb design approve <design> --base <v> --change <n>` line its Design"),
        "{designing}"
    );
    assert!(
        designing.contains("request of its own (RUN REQUESTS)"),
        "{designing}"
    );
    assert!(coord[at("\nREPORT\n")..].contains("the record tasks filed"));
    // The designer writes the edit into the design, held to its task.
    let des = packaged_template("swarm-designer");
    for needle in [
        "A RECORD TASK is one tagged `record=<design uid>`",
        "jkb design edit <design> --task {{task_uid}} --base <v> --insert-after",
        "jkb design edit <design> --task {{task_uid}} --base <v> --find",
        "\"Remove on approval:\"",
        "jkb lets you replace or remove any approved words of the design your task records, and words",
        "(\"insert beside it instead\": another task's",
        "`jkb design approve <design> --base <v> --change <n>`",
        "`Record edits:`",
        "never says the implementer files it",
    ] {
        assert!(des.contains(needle), "swarm-designer: {needle}");
    }
}
