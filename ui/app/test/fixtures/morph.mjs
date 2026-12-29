//! The link morph smoke's stand-in answers: the layout fixtures (fixtures/layout/), plus a pending run
//! request whose Jump goes to a task (`jkb task land task:origin`, exec-845) and `task.show`, which
//! that Jump reads first to find the task's design.

import { answer as layout, SERVED as LAYOUT, SESSION } from "./layout/answers.mjs";

/** Every op the stand-in answers. */
export const SERVED = [...LAYOUT, "task.show"];

/** The titles `task.show` answers, by task. */
const TITLES = { "task:origin": "Build the sidebar", "task:other": "Write the docs", "task:finding": "breaks on empty repos" };

/** The run request the smoke jumps from. */
export const JUMP_REQUEST = {
  id: "exec-845",
  topic: "",
  state: "pending",
  target: "host",
  dir: "/home/vscode/repos/jkb",
  dir_side: "container",
  argv: ["jkb", "task", "land", "task:origin"],
  reason: "",
  session: SESSION,
  role: "coordinator",
  timeout_ms: 60_000,
  created_at: 1,
  expires_at: 9e15,
};

/** What the stand-in answers each op; `undefined`: refused. */
export function answer(req) {
  if (req.op === "task.show") {
    const title = TITLES[req.uid] ?? req.uid;
    return {
      result: "task",
      task: {
        item: { uid: req.uid, title, status: "open", priority: null, namespace: "tasks/x", content: title, tags: [] },
        transitions: [],
        findings: [],
        found_in: [],
        place: { design: { uid: "design:shown", title: "Shown" } },
      },
    };
  }
  const a = layout(req);
  if (req.op === "exec.list" && a !== undefined) {
    const requests = [JUMP_REQUEST, ...a.requests];
    return { ...a, requests: requests.filter((v) => req.state === undefined || v.state === req.state) };
  }
  return a;
}
