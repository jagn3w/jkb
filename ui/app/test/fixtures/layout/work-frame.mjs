//! The Work tab's staging frame for the layout smoke: a session whose checkout is on an open staging
//! branch with work in every bucket, a landing running and a push waiting on it; a second open branch
//! to choose instead; open work stranded on a branch that merged; work with no target; and a history of
//! a merged branch and one that no longer exists. `session.summary`, `exec.list` and main's
//! `code.branches` answer from it while the smoke draws the frame (`WORK` in answers.mjs).

const SHA = (c) => c.repeat(40);

/** One hold in `session.summary`'s wire shape. */
function hold(uid, title, over = {}) {
  return {
    uid,
    title,
    status: "in_progress",
    phase: "implement",
    claimed: true,
    claimed_at_ms: null,
    bound_agents: [],
    strategy: null,
    unreadable: null,
    branch: null,
    onto: null,
    lead: null,
    pr: null,
    waits_on: [],
    review_rounds: 0,
    group: `task:${uid}`,
    group_agents: [],
    touched_ms: null,
    earlier: false,
    ...over,
  };
}
const done = (uid, title, onto) => hold(uid, title, { status: "done", phase: "landed", claimed: false, onto });

/** The session's card, with its checkout on `fleet/next`. */
export function workCard(base) {
  return {
    ...base,
    branch: "fleet/next",
    holds: [
      hold("task:w-land", "Show the staging frame", { onto: "fleet/next", phase: "landable", branch: "swarm/frame" }),
      hold("task:w-review", "Cache the branch read by ref", { onto: "fleet/next", phase: "review", branch: "swarm/cache", review_rounds: 1 }),
      hold("task:w-wait", "Offer a land target", { onto: "fleet/next", phase: "implement", branch: "swarm/offer" }),
      hold("task:w-design", "Rank the newest cut first", { onto: "fleet/next", phase: "design", claimed: false }),
      done("task:w-done", "Read the branches from the host", "fleet/next"),
      hold("task:w-side", "A second staging branch's work", { onto: "fleet/side", phase: "review", branch: "swarm/side" }),
      hold("task:w-stranded", "Still open on a merged branch", { onto: "fleet/old", branch: "swarm/late" }),
      done("task:w-old", "Landed before the merge", "fleet/old"),
      done("task:w-gone", "Landed on a deleted branch", "fleet/deleted"),
      hold("task:w-none-1", "Work with no target yet", { phase: "implement", branch: "swarm/none-1" }),
      hold("task:w-none-2", "More work with no target", { phase: "design_review", branch: "swarm/none-2" }),
    ],
    agents: [],
  };
}

/** The session's open requests: a landing running onto `fleet/next`, and a push of it waiting on you. */
export function workRequests(session) {
  const base = { topic: "", target: "host", dir: "/home/vscode/repos/jkb", dir_side: "container", reason: "", session, role: "coordinator", timeout_ms: 60_000, created_at: 1, expires_at: 9e15 };
  return [
    { ...base, id: "exec-801", state: "running", argv: ["./scripts/merge-queue.sh", "swarm/frame", "fleet/next", "/wt"], kind: "land", land: { repo: "jkb", branch: "swarm/frame", onto: "fleet/next" } },
    { ...base, id: "exec-802", state: "pending", argv: ["git", "push", "origin", "fleet/next"] },
  ];
}

const facts = (name, over = {}) => ({
  name,
  local: SHA("a"),
  remote: SHA("a"),
  exists: "both",
  ahead: 0,
  unpushed: 0,
  merged: { evidence: "none", commit: null, pr: null, reason: null },
  pr: null,
  ...over,
});

/** What main's `code.branches` answers for the frame's branches. */
export const WORK_BRANCHES = {
  state: "read",
  top: "/home/vscode/repos/jkb",
  trunk: { name: "main", ref: "origin/main" },
  branches: [
    facts("fleet/next", { ahead: 12, unpushed: 3, pr: { number: 99, state: "open", reason: null } }),
    facts("fleet/side", { ahead: 2, local: SHA("b"), remote: null, exists: "local", unpushed: 2 }),
    facts("fleet/old", { merged: { evidence: "merge_commit", commit: SHA("d"), pr: 84, reason: null } }),
    facts("fleet/deleted", { local: null, remote: null, exists: "none" }),
  ],
};
