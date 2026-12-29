//! Run requests in `@jkb/core`: the output frame codec, the renderer-refused ops, the exit-code map
//! and how an argument is shown. The constants copied from Rust are generated from it
//! (`src/generated/wire.ts`, which jkb-cli's `ui_wire` test holds), and the ops checked here against
//! `SERVED_OPS`, its copy of `Request::OPS`. Runs against the emitted `dist/`, so `pnpm run build`
//! precedes it.

import assert from "node:assert/strict";
import test from "node:test";

import {
  EXEC_MAX_CHUNK_BYTES,
  EXEC_CHAIN_OPERATOR_OPS,
  EXEC_RUNNER_OPS,
  OutputText,
  base64ToBytes,
  bytesToBase64,
  decodeExecView,
  decodeOutputFrame,
  isLanding,
  waitsOnOperator,
  encodeOutputChunks,
  NOT_IN_A_REPOSITORY,
  SERVED_OPS,
  TREE_CHANGED,
  escapeArg,
  escapeSegments,
  execExitCode,
  outcomeText,
  parseBaseOutput,
  parseDiffOutput,
  previewVerdict,
  requestView,
  showArg,
  execId,
  execChainId,
  decodeExecChain,
  decodeExecChains,
  chainStopText,
  EXEC_ENDED_STATES,
  EXEC_CHAIN_STEP_GAP_MS,
  parseRunnerName,
  rendererOpRefusal,
  runnerName,
} from "../dist/index.js";

/** A deterministic byte source, so a failure reproduces. */
function bytes(n, seed) {
  const out = new Uint8Array(n);
  let x = seed >>> 0 || 1;
  for (let i = 0; i < n; i++) {
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
    out[i] = x & 255;
  }
  return out;
}

test("the renderer-refused ops are real ops, and only the runner's moves are refused", () => {
  for (const op of EXEC_RUNNER_OPS) {
    assert.ok(SERVED_OPS.includes(op), `${op} is not a jkb_api op`);
    assert.match(rendererOpRefusal(op), /runner/);
  }
  for (const op of ["exec.status", "exec.list", "exec.decline", "exec.follow", "exec.request", "task.show"]) {
    assert.equal(rendererOpRefusal(op), undefined, op);
  }
});

test("the renderer never sends an operator-only chain op, and every chain op is classed", () => {
  for (const op of EXEC_CHAIN_OPERATOR_OPS) {
    assert.ok(SERVED_OPS.includes(op), `${op} is not a jkb_api op`);
    assert.match(rendererOpRefusal(op), /main process/, op);
  }
  // The chain ops a session may send, or anyone may read: never refused.
  const open = ["exec.chain.request", "exec.chain.withdraw", "exec.chain.status", "exec.chain.list"];
  for (const op of open) assert.equal(rendererOpRefusal(op), undefined, op);
  // A new chain op fails here until it is classed one way or the other: adding one in Rust rewrites
  // the generated SERVED_OPS, which changes ui/, so the fast tier runs this test.
  const served = SERVED_OPS.filter((op) => op.startsWith("exec.chain."));
  assert.ok(served.length > 0, "jkb_api serves no exec.chain op");
  for (const op of served) {
    assert.ok(EXEC_CHAIN_OPERATOR_OPS.includes(op) || open.includes(op), `${op} is not classed for the renderer`);
  }
  assert.deepEqual([...new Set(served)].sort(), [...EXEC_CHAIN_OPERATOR_OPS, ...open].sort());
});

test("base64 is the standard alphabet with padding, as Rust's STANDARD engine", () => {
  for (let n = 0; n < 70; n++) {
    const b = bytes(n, n + 1);
    const ours = bytesToBase64(b);
    assert.equal(ours, Buffer.from(b).toString("base64"), `length ${n}`);
    assert.deepEqual(base64ToBytes(ours), b, `length ${n}`);
  }
  for (const bad of ["a", "ab=c", "a b=", "@@@@", "abc=="]) assert.equal(base64ToBytes(bad), undefined, bad);
});

test("the frame codec round-trips arbitrary bytes at any chunk size", () => {
  for (const [n, max] of [[0, 4], [1, 4], [100_000, EXEC_MAX_CHUNK_BYTES], [1000, 7], [EXEC_MAX_CHUNK_BYTES * 2, EXEC_MAX_CHUNK_BYTES]]) {
    const all = bytes(n, n + max);
    const chunks = encodeOutputChunks(all, max);
    const back = chunks.map((b64, i) => decodeOutputFrame({ n: i, b64 }));
    assert.ok(back.every((f, i) => f !== undefined && f.n === i && f.bytes.length <= max));
    assert.deepEqual(Buffer.concat(back.map((f) => f.bytes)), Buffer.from(all), `${n} bytes in ${max}-byte chunks`);
  }
  assert.equal(decodeOutputFrame({ n: 1.5, b64: "" }), undefined);
  assert.equal(decodeOutputFrame({ n: 0, b64: "%%%%" }), undefined);
  assert.equal(decodeOutputFrame(null), undefined);
});

test("text split inside a UTF-8 sequence decodes whole, at every cut", () => {
  const text = "build ✓ — 完成 🦀 done\r\n";
  const encoded = new TextEncoder().encode(text);
  for (let max = 1; max <= encoded.length; max++) {
    const out = new OutputText();
    let got = "";
    for (const b64 of encodeOutputChunks(encoded, max)) got += out.push(decodeOutputFrame({ n: 0, b64 }).bytes);
    got += out.end();
    assert.equal(got, text, `cut every ${max} bytes`);
  }
  const dangling = new OutputText();
  assert.equal(dangling.push(new Uint8Array([0xe2, 0x9c])), "", "half a sequence is held");
  assert.equal(dangling.end(), "\ufffd", "and a dangling half is said at the end");
});

test("an argument shows every control and invisible character escaped, and keeps printable text", () => {
  assert.equal(escapeArg("plain ./scripts/check.sh"), "plain ./scripts/check.sh");
  assert.equal(escapeArg("完成 🦀 é"), "完成 🦀 é");
  assert.equal(escapeArg("a\\b"), "a\\\\b");
  assert.equal(escapeArg("a\nb\tc\rd"), "a\\nb\\tc\\rd");
  assert.equal(escapeArg("\x1b[31mred"), "\\u{001b}[31mred");
  assert.equal(escapeArg("\x7f\x85"), "\\u{007f}\\u{0085}");
  assert.equal(escapeArg("rm\u202e-rf"), "rm\\u{202e}-rf", "a bidi override");
  assert.equal(escapeArg("a\u200bb"), "a\\u{200b}b", "a zero-width space");
  assert.equal(escapeArg("a\u00a0b"), "a\\u{00a0}b", "a space that is not U+0020");
  assert.equal(escapeArg("\ufeffx"), "\\u{feff}x");
  assert.equal(escapeArg("t\u{e0041}"), "t\\u{e0041}", "a tag character");
  assert.equal(escapeArg("\ud800"), "\\u{d800}", "a lone surrogate");
});

test("the exit status is jkb exec request's", () => {
  assert.equal(execExitCode({ state: "finished", outcome: "exited", exit_status: 3 }), 3);
  assert.equal(execExitCode({ state: "finished", outcome: "signalled", exit_status: 15 }), 143);
  assert.equal(execExitCode({ state: "finished", outcome: "timed_out" }), 124);
  assert.equal(execExitCode({ state: "finished", outcome: "interrupted" }), 124);
  assert.equal(execExitCode({ state: "declined" }), 77);
  assert.equal(execExitCode({ state: "refused" }), 78);
  assert.equal(execExitCode({ state: "expired" }), 79);
  assert.equal(execExitCode({ state: "pending" }), undefined);
  assert.equal(execExitCode({ state: "running" }), undefined);
});

test("ids and runner names", () => {
  assert.equal(execId("exec-12"), "exec-12");
  for (const bad of ["12", "exec-0", "exec--1", "exec-1 ", 12, null]) assert.equal(execId(bad), undefined, String(bad));
  const name = runnerName(4242, "3f1c-boot");
  assert.equal(name, "code-factory:4242@3f1c-boot");
  assert.deepEqual(parseRunnerName(name), { pid: 4242, boot: "3f1c-boot" });
  assert.equal(parseRunnerName("cli"), undefined);
  assert.equal(parseRunnerName("code-factory:0@b"), undefined);
});

test("a request decodes, and a malformed one says why", () => {
  const view = {
    id: "exec-3", topic: "exec/3", state: "pending", target: "host", dir: "/r", dir_side: "host",
    argv: ["./scripts/check.sh"], reason: "", session: "s", role: "implementer", timeout_ms: 900000,
    created_at: 1, expires_at: 2, pin: { head: "a", changes: "b" }, extra_field_from_a_newer_daemon: 1,
  };
  assert.equal(decodeExecView(view).ok, true);
  assert.equal(decodeExecView({ ...view, argv: [] }).ok, false);
  assert.equal(decodeExecView({ ...view, id: "3" }).ok, false);
  assert.equal(decodeExecView({ ...view, pin: { head: 1 } }).ok, false);
  // A re-pinned request: its filed pin and the base it ran on are held to their types.
  assert.equal(decodeExecView({ ...view, filed_pin: { head: "a".repeat(40), changes: "b".repeat(64) }, repin_base: "c".repeat(40) }).ok, true);
  assert.equal(decodeExecView({ ...view, filed_pin: { head: 1 } }).ok, false);
  assert.equal(decodeExecView({ ...view, repin_base: 7 }).ok, false);
});

test("a landing decodes with its kind and land, a row without them is a run request, and only a run request waits on the operator", () => {
  const run = {
    id: "exec-3", topic: "exec/3", state: "pending", target: "host", dir: "/r", dir_side: "host",
    argv: ["./scripts/check.sh"], reason: "", session: "s", role: "implementer", timeout_ms: 900000,
    created_at: 1, expires_at: 2,
  };
  const old = decodeExecView(run);
  assert.equal(old.ok, true, "an older daemon's row, with no kind");
  assert.equal(isLanding(old.value), false);
  assert.equal(waitsOnOperator(old.value), true);
  assert.equal(waitsOnOperator(decodeExecView({ ...run, kind: "run" }).value), true);
  const land = { ...run, kind: "land", target: "container", dir_side: "container", land: { repo: "jkb", branch: "b", onto: "staging", head: "ab".repeat(20) } };
  const l = decodeExecView(land);
  assert.equal(l.ok, true, l.ok ? "" : l.error.message);
  assert.equal(l.value.kind, "land");
  assert.deepEqual([l.value.land.repo, l.value.land.branch, l.value.land.onto], ["jkb", "b", "staging"]);
  assert.equal(isLanding(l.value), true);
  assert.equal(waitsOnOperator(l.value), false, "a pending landing waits on the land runner");
  assert.equal(waitsOnOperator({ ...run, state: "running" }), false);
  assert.equal(decodeExecView({ ...land, land: undefined }).ok, false, "a landing without its land");
  assert.equal(decodeExecView({ ...land, land: "jkb" }).ok, false, "a land that is not an object");
  assert.equal(decodeExecView({ ...land, land: { repo: "jkb", branch: 1, onto: "staging" } }).ok, false, "a malformed land");
  assert.equal(decodeExecView({ ...run, kind: 1 }).ok, false, "a kind that is not a string");
});

test("the generic op gate never sends a runner's op, and sends everything else", async () => {
  const { rendererOp } = await import("../dist/index.js");
  const sent = [];
  const send = async (r) => {
    sent.push(r.op);
    return { ok: true, value: { result: "ok" } };
  };
  const refused = await rendererOp({ op: "exec.begin", id: "exec-1", runner: "x" }, send);
  assert.equal(refused.ok, false);
  assert.equal(refused.error.code, "forbidden");
  const approve = await rendererOp({ op: "exec.chain.approve", id: "exec-chain-1", base_sha: null, base_pins: [] }, send);
  assert.equal(approve.ok, false);
  assert.equal(approve.error.code, "forbidden");
  assert.equal((await rendererOp({ op: "exec.status", id: "exec-1" }, send)).ok, true);
  assert.deepEqual(sent, ["exec.status"]);
});

test("an argument escapes one code point of every hidden category, by Unicode property", () => {
  for (const [ch, shown, category] of [
    ["\u{001b}", "\\u{001b}", "Cc"],
    ["\u{0085}", "\\u{0085}", "Cc (C1)"],
    ["\u{0600}", "\\u{0600}", "Cf"],
    ["\u{1d173}", "\\u{1d173}", "Cf, default-ignorable"],
    ["\u{200b}", "\\u{200b}", "Cf"],
    ["\u{e000}", "\\u{e000}", "Co"],
    ["\u{0378}", "\\u{0378}", "Cn"],
    ["\u{2028}", "\\u{2028}", "Zl"],
    ["\u{2029}", "\\u{2029}", "Zp"],
    ["\u{034f}", "\\u{034f}", "default-ignorable (Mn)"],
    ["\u{180b}", "\\u{180b}", "default-ignorable (Mn)"],
    ["\u{ffa0}", "\\u{ffa0}", "default-ignorable (Lo)"],
    ["\u{00a0}", "\\u{00a0}", "Zs"],
    ["\u{3000}", "\\u{3000}", "Zs"],
    ["\u{1bca0}", "\\u{1bca0}", "Cf"],
  ]) {
    assert.equal(escapeArg(`a${ch}b`), `a${shown}b`, category);
  }
  assert.equal(escapeArg("./scripts/check.sh a b"), "./scripts/check.sh a b", "U+0020 is a space like any other");
});

test("an argument in the queue: every hidden and every non-ASCII character spelt out, a trailing space shown", () => {
  const table = [
    ["rm‮-rf", "rm\\u{202e}-rf", "an RLO"],
    ["a‍b", "a\\u{200d}b", "a ZWJ"],
    ["a\tb", "a\\tb", "a tab"],
    ["\x1b[2J", "\\u{001b}[2J", "a clear-screen escape"],
    ["a\u0000b", "a\\u{0000}b", "a NUL"],
    ["make ", "make␠", "a trailing space"],
    ["x  ", "x␠␠", "two trailing spaces"],
    ["аdd", "\\u{0430}dd", "a Cyrillic а passing for a Latin a"],
    ["␠", "\\u{2420}", "a literal ␠ is not a trailing space"],
    ["", "∅", "an empty argument"],
    ["plain/path.sh", "plain/path.sh", "plain ASCII"],
  ];
  for (const [arg, text, what] of table) assert.equal(showArg(arg).text, text, what);
  // The glyph is shown alongside where the text spelt a character out.
  assert.deepEqual(showArg("\u0430dd"), { text: "\\u{0430}dd", glyphs: "\u0430dd" });
  assert.equal(showArg("make ").glyphs, undefined, "a trailing space alone needs no glyph");
  assert.equal(showArg("plain").glyphs, undefined);
});

test("text that is not an argument is escaped into marked segments, newlines kept", () => {
  assert.deepEqual(escapeSegments("a\u202eb\r\nc\td"), [
    { text: "a", escaped: false },
    { text: "\\u{202e}", escaped: true },
    { text: "b\nc\td", escaped: false },
  ]);
  assert.deepEqual(escapeSegments("x\ry"), [
    { text: "x", escaped: false },
    { text: "\\r", escaped: true },
    { text: "y", escaped: false },
  ]);
  // A literal escape spelt in the text is plain text, never marked.
  assert.deepEqual(escapeSegments("\\u{202e}"), [{ text: "\\u{202e}", escaped: false }]);
});

test("the request view model escapes every field a session chose", () => {
  const v = {
    id: "exec-3", topic: "exec/3", state: "pending", target: "host", dir: "/w/r\u202e", dir_side: "container",
    argv: ["sh", "-c", "echo \u0430 "], reason: "need \u001b[2Jdocker", session: "s\u200b1", role: "implementer",
    agent_type: "implementer", task: "task:x", timeout_ms: 90_000, created_at: 0, expires_at: 7_200_000,
    pin: { head: "a".repeat(40), changes: "b".repeat(64) },
  };
  const r = requestView(v, 3_600_000);
  assert.equal(r.session, "s\\u{200b}1");
  assert.equal(r.dir, "/w/r\\u{202e}");
  assert.deepEqual(r.argv.map((a) => a.text), ["sh", "-c", "echo \\u{0430}␠"]);
  assert.ok(r.reason.some((s) => s.escaped && s.text === "\\u{001b}"));
  assert.equal(r.timeout, "90s");
  assert.equal(r.expiresIn, "60m");
  assert.equal(requestView({ ...v, state: "declined" }, 0).expiresIn, undefined);
  assert.equal(outcomeText({ state: "finished", outcome: "exited", exit_status: 2 }), "exited 2");
  assert.equal(outcomeText({ state: "refused", refuse_reason: "tree_changed" }), "refused (tree_changed)");
  assert.equal(outcomeText({ state: "declined" }), "declined");
  assert.equal(outcomeText({ state: "expired", expire_reason: "withdrawn" }), "expired (withdrawn)");
  assert.equal(outcomeText({ state: "expired", expire_reason: "superseded" }), "expired (superseded)");
  assert.equal(outcomeText({ state: "expired", expire_reason: "session_ended" }), "expired (session ended)");
  assert.equal(outcomeText({ state: "expired" }), "expired", "an older daemon names no reason");
});

test("the preview's verdict: all pins the request's, one that differs, no repository", () => {
  const p = { head: "a".repeat(40), changes: "b".repeat(64) };
  const q = { head: "a".repeat(40), changes: "c".repeat(64) };
  assert.deepEqual(previewVerdict(p, [p, p, p]), { state: "match" });
  assert.deepEqual(previewVerdict(p, [p, q, p]), { state: "changed", message: TREE_CHANGED });
  assert.deepEqual(previewVerdict(p, [p, p, q]), { state: "changed", message: TREE_CHANGED }, "moved after the diff");
  assert.deepEqual(previewVerdict(p, [null]), { state: "changed", message: TREE_CHANGED }, "the repository went away");
  assert.deepEqual(previewVerdict(undefined, [null, undefined, null]), { state: "no_repo" });
  assert.deepEqual(previewVerdict(p, [p, undefined, p]), { state: "match" }, "a pin not taken is said elsewhere");
  assert.equal(NOT_IN_A_REPOSITORY, "Not in a repository: no tree pin, no diff.");
});

test("jkb exec base and jkb exec diff are read as answers or faults", () => {
  const sha = "d".repeat(40);
  assert.deepEqual(parseBaseOutput(0, JSON.stringify({ dir: "/r", base: { sha, ref: "refs/heads/main", source: "ls-remote", url: "u" } }), ""), {
    state: "verified", sha, ref: "refs/heads/main", source: "ls-remote", url: "u",
  });
  // A base from the clone carries when it last fetched, and why the remote was not the answer.
  const fromClone = { sha, ref: "refs/heads/main", source: "clone", url: "u", fetched_at_ms: 1_765_000_000_000, remote_error: "git ls-remote u failed: no route" };
  assert.deepEqual(parseBaseOutput(0, JSON.stringify({ dir: "/r", base: fromClone }), ""), {
    state: "verified", sha, ref: "refs/heads/main", source: "clone", url: "u", fetchedAtMs: 1_765_000_000_000, remoteError: "git ls-remote u failed: no route",
  });
  const noTime = parseBaseOutput(0, JSON.stringify({ dir: "/r", base: { ...fromClone, fetched_at_ms: null, remote_error: null } }), "");
  assert.equal("fetchedAtMs" in noTime || "remoteError" in noTime, false, "nulls are left out");
  assert.deepEqual(parseBaseOutput(0, JSON.stringify({ dir: "/r", unverified: { message: "offline" } }), ""), { state: "unverified", message: "offline" });
  assert.deepEqual(parseBaseOutput(0, JSON.stringify({ dir: "/r", repo: null }), ""), { state: "no_repo" });
  assert.equal(parseBaseOutput(0, JSON.stringify({ base: { sha: "HEAD", ref: "x" } }), "").state, "unverified", "a base that is not an object id");
  assert.match(parseBaseOutput(1, "", "boom").message, /failed \(exit 1\): boom/);
  const pin = { head: "a".repeat(40), changes: "b".repeat(64) };
  const shown = parseDiffOutput(0, JSON.stringify({ dir: "/r", top: "/r", base: sha, pin, files: [{ status: "M", path: "a" }], files_truncated: false, patch: "+x", truncated: true }), "");
  assert.equal(shown.state, "shown");
  assert.equal(shown.truncated, true);
  assert.equal(shown.programPinned, undefined, "no program asked about");
  const asked = parseDiffOutput(0, JSON.stringify({ dir: "/r", top: "/r", base: sha, pin, files: [], patch: "", truncated: false, program_pinned: false }), "");
  assert.equal(asked.programPinned, false);
  assert.deepEqual(shown.files, [{ status: "M", path: "a" }]);
  assert.deepEqual(parseDiffOutput(1, JSON.stringify({ dir: "/r", refused: { reason: "tree_changed", message: "moved" } }), ""), {
    state: "refused", reason: "tree_changed", message: "moved",
  });
  assert.deepEqual(parseDiffOutput(0, JSON.stringify({ dir: "/r", repo: null }), ""), { state: "no_repo" });
  assert.equal(parseDiffOutput(1, "", "no base").state, "error");
});

test("a run's output is followed on its topic: in order, a dropped chunk counted, a repeat skipped, the end seen", async () => {
  const { EXEC_FOLLOW_MAX, OutputFollow, decodeFollowed, execOps } = await import("../dist/index.js");
  assert.deepEqual(execOps.follow("exec-3", 0), { op: "exec.follow", id: "exec-3", max: EXEC_FOLLOW_MAX });
  assert.deepEqual(execOps.follow("exec-3", 9, 10), { op: "exec.follow", id: "exec-3", after: 9, max: 10 });
  const enc = (s) => bytesToBase64(new TextEncoder().encode(s));
  const euro = new TextEncoder().encode("€");
  const f = new OutputFollow();
  // A UTF-8 sequence split across two chunks is held until the second arrives.
  const first = [
    { seq: 1, kind: "exec.decision", payload: { state: "running" } },
    { seq: 2, kind: "exec.output", payload: { n: 0, b64: bytesToBase64(euro.subarray(0, 1)) } },
  ];
  assert.equal(f.push(first), "");
  assert.equal(f.push([{ seq: 3, kind: "exec.output", payload: { n: 1, b64: bytesToBase64(euro.subarray(1)) } }]), "€");
  assert.equal(f.push([{ seq: 3, kind: "exec.output", payload: { n: 1, b64: enc("dup") } }]), "", "a chunk seen twice");
  assert.equal(f.push([{ seq: 5, kind: "exec.output", payload: { n: 3, b64: enc("late\n") } }]), "late\n");
  assert.equal(f.missed, 1, "chunk 2 was dropped");
  assert.equal(f.ended, false);
  f.push([{ seq: 6, kind: "exec.end", payload: {} }]);
  assert.equal(f.ended, true);
  assert.equal(f.after, 6);
  const declined = new OutputFollow();
  declined.push([{ seq: 1, kind: "exec.decision", payload: { state: "declined" } }]);
  assert.equal(declined.ended, true, "a decision that is not running ends it");
  const d = decodeFollowed({ result: "messages", messages: [{ seq: 1, kind: "exec.end", payload: null }] });
  assert.ok(d.ok);
  assert.equal(decodeFollowed({ result: "messages", messages: [{ seq: "1", kind: "x" }] }).ok, false);
  assert.equal(decodeFollowed({ result: "exec_request" }).ok, false);
});

// ---- chains ------------------------------------------------------------------------------------

const STEP = {
  topic: "exec/1", state: "pending", target: "container", dir: "/r", dir_side: "container",
  argv: ["cargo", "install"], reason: "", session: "s", role: "implementer", timeout_ms: 900000,
  created_at: 1, expires_at: 2,
};
const steps3 = (state = "pending") => [1, 2, 3].map((pos) => ({ ...STEP, id: `exec-${pos + 10}`, topic: `exec/${pos + 10}`, state, chain: "exec-chain-7", chain_pos: pos, pin_mode: pos === 1 ? "filed" : "base" }));
const CHAIN = { id: "exec-chain-7", state: "pending", reason: "update and pin", session: "s", role: "implementer", created_at: 1, expires_at: 2, steps: steps3() };

test("chain ids: exec-chain-<n> only", () => {
  assert.equal(execChainId("exec-chain-7"), "exec-chain-7");
  for (const bad of ["exec-7", "exec-chain-0", "exec-chain-", "exec-chain-07", "chain-7", 7, null]) assert.equal(execChainId(bad), undefined, String(bad));
  assert.equal(execId("exec-chain-7"), undefined, "a chain id is no request id");
});

test("a pending chain waits on the operator once: only its first step counts", () => {
  const [a, b, c] = steps3().map((v) => decodeExecView(v).value);
  assert.deepEqual([a, b, c].map(waitsOnOperator), [true, false, false]);
  assert.equal(waitsOnOperator({ ...a, state: "running" }), false);
});

test("not_run is an ended state, said in plain words", () => {
  assert.ok(EXEC_ENDED_STATES.includes("not_run"));
  assert.equal(outcomeText({ state: "not_run" }), "not run: the chain stopped before it");
});

test("a chain decodes with its steps in order, and a malformed one says why", () => {
  const d = decodeExecChain({ result: "exec_chain", chain: CHAIN });
  assert.equal(d.ok, true, d.ok ? "" : d.error.message);
  assert.deepEqual(d.value.steps.map((s) => [s.id, s.chain_pos, s.pin_mode]), [["exec-11", 1, "filed"], ["exec-12", 2, "base"], ["exec-13", 3, "base"]]);
  assert.equal(decodeExecChain({ result: "exec_request", request: STEP }).ok, false, "another answer");
  const bad = (over, why) => assert.equal(decodeExecChain({ result: "exec_chain", chain: { ...CHAIN, ...over } }).ok, false, why);
  bad({ id: "exec-7" }, "a request id");
  bad({ state: 1 }, "a state that is not a string");
  bad({ created_at: "1" }, "a time that is not a number");
  bad({ base_sha: 5 }, "a base that is not a string");
  bad({ stopped_at_pos: "2" }, "a position that is not a number");
  bad({ steps: [] }, "no steps");
  bad({ steps: [CHAIN.steps[1], CHAIN.steps[0], CHAIN.steps[2]] }, "steps out of order");
  bad({ steps: CHAIN.steps.map((s) => ({ ...s, chain: "exec-chain-8" })) }, "steps of another chain");
  assert.equal(decodeExecView({ ...STEP, id: "exec-1", chain: "exec-chain-7" }).ok, false, "a step with no position");
  assert.equal(decodeExecView({ ...STEP, id: "exec-1", chain: "chain-7", chain_pos: 1 }).ok, false, "a chain that is no chain id");
  const page = decodeExecChains({ result: "exec_chains", chains: [CHAIN], next: 3 });
  assert.equal(page.ok, true);
  assert.equal(page.value.next, 3);
});

test("a stopped chain names the step that stopped it and why", () => {
  assert.equal(chainStopText({ state: "finished" }), undefined);
  assert.equal(chainStopText({ state: "stopped", stopped_at_pos: 2, stop_reason: "step_failed" }), "stopped at step 2: that step failed");
  assert.equal(chainStopText({ state: "stopped", stopped_at_pos: 2, stop_reason: "step_refused" }), "stopped at step 2: that step was refused before it ran");
  assert.equal(chainStopText({ state: "stopped", stopped_at_pos: 3, stop_reason: "operator_stopped" }), "stopped at step 3: you stopped it");
  assert.equal(chainStopText({ state: "stopped", stopped_at_pos: 1, stop_reason: "gap_exceeded" }), "stopped at step 1: that step did not begin in time");
  assert.equal(chainStopText({ state: "stopped", stopped_at_pos: 1, stop_reason: "step_interrupted" }), "stopped at step 1: that step was interrupted");
});

test("the chain step gap is core's two minutes", () => {
  assert.equal(EXEC_CHAIN_STEP_GAP_MS, 2 * 60 * 1000);
});
