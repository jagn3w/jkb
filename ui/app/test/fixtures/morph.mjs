//! The link morph smoke's stand-in answers: the layout fixtures (fixtures/layout/), plus a pending run
//! request whose Jump goes to a task (`jkb task land task:origin`, exec-845) and `task.show`, which
//! that Jump reads first to find the task's design; and one whose Jump goes to a passage (`jkb design
//! approve span:paragraph`, exec-846), with the `exec.describe` that names it.

import { answer as layout, PARAGRAPH, SERVED as LAYOUT, SESSION } from "./layout/answers.mjs";

/** Every op the stand-in answers. */
export const SERVED = [...LAYOUT, "task.show", "exec.describe"];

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

/** The run request whose Jump goes to the layout design's paragraph, a span's mark in the editor. */
export const SPAN_REQUEST = { ...JUMP_REQUEST, id: "exec-846", argv: ["jkb", "design", "approve", "span:paragraph", "--base", "1.v1"], created_at: 2 };

/** `exec.describe` of the span request: the paragraph's span, in the layout design. */
const SPAN_DESCRIBED = (() => {
  const text = PARAGRAPH.join("\n");
  return {
    result: "exec_described",
    description: {
      id: SPAN_REQUEST.id,
      argv: SPAN_REQUEST.argv,
      spans: [
        {
          uid: "span:paragraph",
          design: "design:shown",
          design_title: "Shown",
          reviewer: "operator",
          anchored: true,
          state: "PROPOSED",
          text,
          approved_by: null,
          approved_at: null,
          approved_version: null,
          at: [{ version: "1.v1", text }],
        },
      ],
      designs: [],
      tasks: [],
    },
  };
})();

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
  if (req.op === "exec.describe") return req.id === SPAN_REQUEST.id ? SPAN_DESCRIBED : undefined;
  const a = layout(req);
  if (req.op === "exec.list" && a !== undefined) {
    const requests = [JUMP_REQUEST, SPAN_REQUEST, ...a.requests];
    return { ...a, requests: requests.filter((v) => req.state === undefined || v.state === req.state) };
  }
  return a;
}
