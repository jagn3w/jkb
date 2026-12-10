//! Does Claude Code re-flow, or duplicate its output, when its terminal is resized? A measurement
//! harness for the integrated terminal design ("The pane's size depends on the window alone, so
//! switching sessions never re-flows Claude"), which asks, before the pane geometry is built: does
//! Claude re-flow on any resize or only when the width changes, and does its fullscreen renderer
//! (`/tui fullscreen`, or `CLAUDE_CODE_NO_FLICKER=1`) fix it in our xterm.
//!
//! Run it by hand from `ui/app` (it is not a `*.test.mjs`, so `pnpm test` never runs it: it needs
//! the `claude` CLI and takes about four minutes per renderer):
//!
//!     pnpm measure:reflow                                        # everything
//!     node test/claude-reflow.measure.mjs "classic tall"         # labels containing the filter
//!     node test/claude-reflow.measure.mjs "fullscreen-env " 3    # and three times over
//!
//! It exits 1 when the control (below) is not judged DIRTY, which would mean the instrument cannot
//! see the fault it measures.
//!
//! # What it does
//!
//! Each run starts a fresh `claude` under `node-pty` at 100x30 and feeds its output into an
//! `@xterm/headless` terminal: the same xterm core (6.0.0) as the app's `@xterm/xterm`, with the
//! app's scrollback (10 000) and `TERM`. A resize is done in the app's order (`session.ts`): the
//! xterm first (`fit()`), then the PTY (`onResize` -> `pty.resize`, the SIGWINCH). The transcript is
//! filled without a model: bash mode (`!`) runs a command locally and Claude renders its output as
//! a transcript entry. Each `claude` gets a throwaway `HOME`, so it reads no account and changes no
//! settings; it says "Not logged in", which bash mode does not need.
//!
//! A run is one renderer x one fill x one scenario. Renderers: `classic` (the default),
//! `fullscreen-env` (`CLAUDE_CODE_NO_FLICKER=1`), `fullscreen-tui` (`/tui fullscreen` typed in the
//! session). Fills (`FILLS`): `none` (the start screen only, which fits: no scrollback yet),
//! `short` (a transcript that overflows the screen by a few lines) and `tall` (41 lines of output,
//! most of the transcript in scrollback). Scenarios (`SCENARIOS`): 30->20 and 30->40 rows, 100->80
//! and 100->120 columns, a drag of each (one step per 16 ms, as a drawer drag sends today), and, as
//! a baseline with no resize, the next bash command (which makes Claude collapse the previous
//! output into a three-line preview).
//!
//! It snapshots the whole buffer (scrollback and screen) once the output has settled (1.2 s with no
//! bytes), runs the scenario, settles, snapshots again, and judges the pair (`verdict`). It counts
//! markers with every space and line break removed, so text re-wrapped at another width counts the
//! same: the banner, the auto-mode notice, the `row-NNN` rows, the wrapped line's last word, the
//! prompt and footer, and repeated lines. In the main screen (classic) a clean run adds or loses no
//! copy of anything. In the alternate screen (fullscreen) there is no scrollback and a smaller screen
//! legitimately shows less, so a clean run is one screen with no repeated line, one prompt and
//! footer, and the fill's visible end intact: the `row-NNN` and `wNNN` words it shows, in order, are
//! the fill's last ones with none missing or repeated. Every before/after buffer and the raw bytes
//! Claude wrote are kept under `$TMPDIR/claude-reflow-<time>/` to be read by eye.
//!
//! The controls (`CONTROLS`) are programs that do what a broken renderer would, and each must be
//! judged DIRTY after `rows-shrink` (and CLEAN before it, so the DIRTY is the resize's doing):
//! - `main-reprint`, in the main screen, does what Claude's tracker reports: on SIGWINCH it
//!   re-prints its whole transcript below the cursor.
//! - `alt-blank`, in the alternate screen, answers SIGWINCH with a clear and a repaint of only the
//!   prompt and footer, losing the transcript.
//! - `alt-gap`, in the alternate screen, repaints the transcript with one row missing.
//!
//! # The findings are recorded in the design
//!
//! What this measured (claude 2.1.332, 2026-12-09) and the decision taken on it are recorded in the
//! integrated terminal design, in the passage "Measured: any resize corrupts the classic renderer,
//! and the fullscreen renderer does not" (`jkb design cat design:the-integrated-terminal-18ddcbc58cce88f8e1f712`).
//! That passage is the record: after a `claude` upgrade, rerun this and correct it there.
//!
//! What this does NOT measure: a model's reply (markdown, tool calls, a streaming answer), only
//! bash-mode output through the same transcript; a resize during streaming output; Electron's DOM
//! renderer and `fit()` (the headless core parses and reflows the same buffer, but nothing is
//! painted, so a stale cell visible only in the DOM is not seen); `docker exec`, which the app puts
//! between the PTY and Claude (it forwards the size; not exercised); and a logged-in session, whose
//! start screen differs.

import { createRequire } from "node:module";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

const require = createRequire(import.meta.url);
const pty = require("node-pty");
const { Terminal } = require("@xterm/headless");

const COLS = 100;
const ROWS = 30;
const SCROLLBACK = 10_000;
const SETTLE_MS = 1200;
const SETTLE_CAP_MS = 20_000;
const DRAG_STEP_MS = 16;

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** One program in a PTY, mirrored into a headless xterm, with everything it wrote kept. */
class Session {
  constructor(file, args, env) {
    this.term = new Terminal({ cols: COLS, rows: ROWS, scrollback: SCROLLBACK, allowProposedApi: true });
    this.raw = "";
    this.last = Date.now();
    this.exited = false;
    this.pty = pty.spawn(file, args, { cols: COLS, rows: ROWS, cwd: process.cwd(), env });
    this.pty.onData((d) => {
      this.raw += d;
      this.last = Date.now();
      this.term.write(d);
    });
    this.pty.onExit(() => { this.exited = true; });
    // Device-attribute and similar replies go back to the program, as the app's xterm does.
    this.term.onData((d) => { if (!this.exited) this.pty.write(d); });
  }

  /**
   * Until nothing has arrived for `SETTLE_MS` (or the cap), counted from now at the earliest, so a
   * program that answers a resize late (Claude debounces) is still waited for; then until xterm has
   * parsed it all.
   */
  async settle() {
    const start = Date.now();
    this.last = Math.max(this.last, start);
    while (Date.now() - this.last < SETTLE_MS && Date.now() - start < SETTLE_CAP_MS) await sleep(100);
    await new Promise((resolve) => this.term.write("", resolve));
  }

  async waitFor(re, capMs = 30_000) {
    const start = Date.now();
    while (!re.test(this.screen()) && Date.now() - start < capMs) await sleep(200);
    if (!re.test(this.screen())) throw new Error(`timed out waiting for ${re}:\n${this.screen()}`);
  }

  async type(text) {
    for (const c of text) {
      this.pty.write(c);
      await sleep(20);
    }
    await sleep(400);
    this.pty.write("\r");
  }

  /** The app's order: the xterm (`fit()`), then the PTY (`onResize` -> `pty.resize`). */
  resize(cols, rows) {
    this.term.resize(cols, rows);
    this.pty.resize(cols, rows);
  }

  lines(from = 0) {
    const b = this.term.buffer.active;
    const out = [];
    for (let i = from; i < b.length; i++) out.push(b.getLine(i).translateToString(true));
    return out;
  }

  screen() {
    return this.lines(this.term.buffer.active.baseY).join("\n");
  }

  kill() {
    if (!this.exited) this.pty.kill();
  }
}

/**
 * The counts a clean resize leaves unchanged. Each is counted in the whole buffer (scrollback and
 * screen) with every space and line break removed, so the same text wrapped at another width (by
 * Claude, or by xterm's own reflow) counts the same, and only a copy added or lost changes it.
 */
const MARKERS = {
  banner: /ClaudeCodev/g,
  notice: /Automodeisnow/g,
  rows: /row-\d{3}/g,
  tail: /w040/g,
  login: /Pleaserun\/login/g,
  prompt: /❯/g,
  footer: /automodeon/g,
};

/** A word of a fill: a `row-NNN` row or a `wNNN` word of the wide line. */
const FILL_WORD = /row-\d{3}|w\d{3}/g;
const WIDE_WORDS = 40;
const pad = (n) => String(n).padStart(3, "0");

/** Every word a fill of `rows` rows prints, in order: its rows, then the wide line's words. */
function fillWords(rows) {
  return [
    ...Array.from({ length: rows }, (_, i) => `row-${pad(i + 1)}`),
    ...Array.from({ length: WIDE_WORDS }, (_, i) => `w${pad(i + 1)}`),
  ];
}

function measure(s) {
  const lines = s.lines();
  const flat = lines.join("").replace(/\s+/g, "");
  const out = { buffer: s.term.buffer.active.type, lines: lines.length };
  for (const [k, re] of Object.entries(MARKERS)) out[k] = (flat.match(re) ?? []).length;
  // The fill's words in the order they show, for the alternate screen's content check.
  out.words = flat.match(FILL_WORD) ?? [];
  // Extra copies of a line, ignoring blanks, the prompt box's rules and the answer to each bash
  // command, which repeat by design.
  const seen = new Set();
  out.dupLines = 0;
  for (const line of lines.map((l) => l.trim())) {
    if (!line || /^[─\s]+$/.test(line) || line.includes("Please run /login")) continue;
    if (seen.has(line)) out.dupLines += 1;
    seen.add(line);
  }
  return out;
}

/**
 * Whether the scenario left the buffer clean, given the fill's `rows` (0 for no fill).
 *
 * In the main screen (classic) xterm keeps the scrollback, so the test is that no copy was added or
 * lost: no repeated line, the banner, notice and wide line as often as before, one prompt and
 * footer, and the rows either all still there or collapsed to Claude's three-line preview (the
 * `next-command` baseline collapses them).
 *
 * In the alternate screen (fullscreen) there is no scrollback and a smaller screen legitimately
 * shows less, so the counts may change; the test is that the one screen holds no repeated line,
 * exactly one prompt and footer, and the fill's visible end intact. Its words (`row-NNN`, then the
 * wide line's `wNNN`) must be exactly the last ones of the fill, in order: the wide line's last word
 * is present, no row or word is missing between the first shown and the end, none is repeated, and
 * at least one row shows (every scenario's screen has room for one). Collapsed to the preview, the
 * words are the first three rows and nothing else. A repaint that kept the prompt and footer and
 * lost or scrambled the transcript fails here.
 */
function verdict(before, after, fillRows) {
  const faults = [];
  if (after.dupLines > 0) faults.push(`${after.dupLines} repeated lines`);
  if (after.prompt !== 1 || after.footer !== 1) faults.push(`prompt ${after.prompt}, footer ${after.footer}`);
  // Collapsed to the preview, the output keeps its first three rows and hides the wide line.
  const collapsed = after.rows === 3 && before.rows > 3;
  if (after.buffer === "normal") {
    for (const k of ["banner", "notice", ...(collapsed ? [] : ["tail"])]) {
      if (after[k] !== before[k]) faults.push(`${k} ${before[k]}->${after[k]}`);
    }
    if (after.rows !== before.rows && !collapsed) faults.push(`rows ${before.rows}->${after.rows}`);
  } else if (fillRows > 0) {
    const all = fillWords(fillRows);
    const want = collapsed ? all.slice(0, 3) : all.slice(all.length - after.words.length);
    const shown = after.words.join(" ");
    if (!collapsed && after.tail !== 1) faults.push(`the wide line's last word shows ${after.tail} times`);
    if (shown !== want.join(" ")) {
      faults.push(`fill shows ${summarize(after.words)}, not ${collapsed ? "the preview" : "the fill's end"} ${summarize(want)}`);
    } else if (!collapsed && after.rows === 0) {
      faults.push(`no row of the fill shows (${summarize(after.words)})`);
    }
  }
  return faults.length === 0 ? "CLEAN" : `DIRTY (${faults.join("; ")})`;
}

/** A word list short enough for one line: its length, first and last. */
function summarize(words) {
  return words.length === 0 ? "nothing" : `${words.length} words ${words[0]}..${words.at(-1)}`;
}

/** Which clears, screen switches and how many bytes a stretch of output holds. */
function emitted(raw) {
  const has = (seq) => raw.split(seq).length - 1;
  return {
    bytes: Buffer.byteLength(raw),
    "CSI 2J": has("\x1b[2J"),
    "CSI 3J": has("\x1b[3J"),
    altEnter: has("\x1b[?1049h"),
  };
}

/**
 * What each scenario does to the filled session: a resize in one step, a drag (one row or column
 * per animation frame, as a drawer drag sends today), or, as a baseline with no resize at all, the
 * next bash command, which makes Claude collapse the previous output above it.
 */
const SCENARIOS = {
  "next-command": { command: "true" },
  "rows-shrink": { steps: [[COLS, 20]] },
  "rows-grow": { steps: [[COLS, 40]] },
  "rows-drag": { steps: Array.from({ length: 10 }, (_, i) => [COLS, ROWS - 1 - i]) },
  "cols-shrink": { steps: [[80, ROWS]] },
  "cols-grow": { steps: [[120, ROWS]] },
  "cols-drag": { steps: Array.from({ length: 20 }, (_, i) => [COLS - 1 - i, ROWS]) },
};

const RENDERERS = {
  classic: { env: {}, tui: false },
  "fullscreen-env": { env: { CLAUDE_CODE_NO_FLICKER: "1" }, tui: false },
  "fullscreen-tui": { env: {}, tui: true },
};

/** A throwaway HOME: onboarding done and this directory trusted, so the session opens at its prompt. */
function freshHome(work) {
  const home = fs.mkdtempSync(path.join(work, "home-"));
  fs.writeFileSync(
    path.join(home, ".claude.json"),
    JSON.stringify({ hasCompletedOnboarding: true, theme: "dark", projects: { [process.cwd()]: { hasTrustDialogAccepted: true } } }),
  );
  return home;
}

/** Bash mode: `!` switches the prompt to it, then the command runs locally, with no model. */
async function bash(s, command) {
  // Not while Claude is still busy (just after `/tui fullscreen`, say): it would drop the `!`.
  for (let i = 0; i < 75 && s.screen().includes("esc to interrupt"); i++) await sleep(200);
  // A keystroke that lands while Claude is still switching renderers is dropped: press `!` until
  // the prompt shows bash mode (`!`, then a no-break space and the cursor cell: hence `\s`).
  for (let i = 0; i < 5 && !/^!\s*$/m.test(s.screen()); i++) {
    s.pty.write("!");
    await sleep(500);
  }
  if (!/^!\s*$/m.test(s.screen())) throw new Error(`the prompt never showed bash mode:\n${s.screen()}`);
  await s.type(command);
}

/**
 * What the session holds when the scenario runs: nothing but Claude's start screen (which fits in
 * 30 rows, so xterm has no scrollback yet), or one bash command's output, short (the transcript
 * just overflows the screen by a few lines) or tall (41 lines, so most of the transcript is in
 * scrollback). How much has scrolled off is what decides how much a redraw can no longer reach.
 */
const FILLS = { none: 0, short: 5, tall: 40 };
const fillCommand = (rows) => `seq -f row-%03g 1 ${rows}; seq -s ' ' -f w%03g 1 ${WIDE_WORDS}`;

async function runClaude(work, renderer, fill, scenario) {
  const env = { PATH: process.env.PATH, HOME: freshHome(work), TERM: "xterm-256color", COLORTERM: "truecolor", ...RENDERERS[renderer].env };
  const s = new Session("claude", [], env);
  try {
    await s.waitFor(/❯/);
    await s.settle();
    if (RENDERERS[renderer].tui) {
      await s.type("/tui fullscreen");
      await s.settle();
    }
    // One command, so nothing is collapsed (and re-rendered) before the scenario runs.
    if (FILLS[fill]) {
      await bash(s, fillCommand(FILLS[fill]));
      await s.waitFor(/w040/);
      await s.settle();
    }
    return await resizeAndMeasure(s, scenario);
  } finally {
    s.kill();
  }
}

async function resizeAndMeasure(s, { steps = [], command }) {
  const before = { ...measure(s), text: s.lines().join("\n") };
  const mark = s.raw.length;
  if (command) await bash(s, command);
  for (const [cols, rows] of steps) {
    s.resize(cols, rows);
    if (steps.length > 1) await sleep(DRAG_STEP_MS);
  }
  await s.settle();
  const after = { ...measure(s), text: s.lines().join("\n") };
  return { before, after, emitted: emitted(s.raw.slice(mark)), output: s.raw.slice(mark) };
}

/**
 * What every control prints: a tall fill's 40 rows and wide line, then a prompt and a footer that
 * the markers count as Claude's.
 */
const CONTROL_LIB = `
const pad = (n) => String(n).padStart(3, "0");
const rows = Array.from({ length: ${FILLS.tall} }, (_, i) => "row-" + pad(i + 1));
const wide = Array.from({ length: ${WIDE_WORDS} }, (_, i) => "w" + pad(i + 1)).join(" ");
const end = ["\\u276f ", "auto mode on"];
const keepAlive = () => setInterval(() => {}, 1000);
// One screen of the transcript's end, as the fullscreen renderer draws it in the alternate screen.
const paint = (rs) => {
  const { columns, rows: height } = process.stdout;
  const shown = rs.slice(-(height - Math.ceil(wide.length / columns) - end.length));
  process.stdout.write("\\x1b[2J\\x1b[H" + [...shown, wide, ...end].join("\\r\\n"));
};
`;

/**
 * Each control is a program that renders the way a broken renderer would, run like Claude: filled,
 * then `rows-shrink`. Each must read CLEAN before the resize (so the instrument accepts its screen)
 * and DIRTY after it.
 */
const CONTROLS = {
  // Main screen, as the reports against Claude describe: on SIGWINCH it re-prints its transcript
  // below the cursor, leaving the first copy in scrollback.
  "main-reprint": `${CONTROL_LIB}
const out = () => process.stdout.write([...rows, wide, ...end].join("\\r\\n") + "\\r\\n");
process.on("SIGWINCH", out); out(); keepAlive();
`,
  // Alternate screen: one screen of the transcript's end, like the fullscreen renderer; a resize
  // clears and repaints only the prompt and footer, losing the transcript.
  "alt-blank": `${CONTROL_LIB}
process.stdout.write("\\x1b[?1049h"); paint(rows);
process.stdout.on("resize", () => process.stdout.write("\\x1b[2J\\x1b[H" + end.join("\\r\\n"))); keepAlive();
`,
  // Alternate screen: a resize repaints the transcript's end with one row missing.
  "alt-gap": `${CONTROL_LIB}
process.stdout.write("\\x1b[?1049h"); paint(rows);
process.stdout.on("resize", () => paint(rows.filter((r) => r !== "row-035"))); keepAlive();
`,
};

async function runControl(program, scenario) {
  const s = new Session(process.execPath, ["-e", program], { PATH: process.env.PATH, TERM: "xterm-256color" });
  try {
    await s.waitFor(/auto mode on/);
    await s.settle();
    return await resizeAndMeasure(s, scenario);
  } finally {
    s.kill();
  }
}

const KEYS = ["buffer", "lines", ...Object.keys(MARKERS), "dupLines"];
const row = (r) => KEYS.map((k) => `${k}=${r[k]}`).join(" ");

/**
 * Runs every control and says whether the instrument passed: each must read CLEAN before its
 * resize and DIRTY after it. One that does not means the instrument cannot see the fault it
 * measures, so nothing it says about Claude can be trusted.
 */
async function checkControls() {
  let ok = true;
  for (const [name, program] of Object.entries(CONTROLS)) {
    const r = await runControl(program, SCENARIOS["rows-shrink"]);
    const before = verdict(r.before, r.before, FILLS.tall);
    const after = verdict(r.before, r.after, FILLS.tall);
    console.log(`${`control ${name} rows-shrink`.padEnd(34)} ${after}`);
    console.log(`    before: ${row(r.before)} (${before})`);
    console.log(`    after:  ${row(r.after)}`);
    if (before !== "CLEAN") {
      console.error(`control ${name}: its screen before the resize reads ${before}, so its DIRTY would prove nothing: the measurement is broken`);
      ok = false;
    }
    if (!after.startsWith("DIRTY")) {
      console.error(`control ${name}: the instrument judged a broken repaint CLEAN: the measurement is broken`);
      ok = false;
    }
  }
  return ok;
}

async function main() {
  const filter = process.argv[2] ?? "";
  const repeat = Number(process.argv[3] ?? "1");
  const work = fs.mkdtempSync(path.join(process.env.TMPDIR ?? os.tmpdir(), `claude-reflow-${Date.now()}-`));
  console.log(`buffers under ${work}`);

  if (!(await checkControls())) {
    process.exitCode = 1;
    return;
  }

  for (let n = 1; n <= repeat; n++) {
    for (const renderer of Object.keys(RENDERERS)) {
      for (const fill of Object.keys(FILLS)) {
        for (const [name, scenario] of Object.entries(SCENARIOS)) {
          const label = `${renderer} ${fill} ${name}`;
          if (!label.includes(filter)) continue;
          let r;
          try {
            r = await runClaude(work, renderer, fill, scenario);
          } catch (e) {
            const failed = path.join(work, `${label.replaceAll(" ", "-")}-${n}.failed.txt`);
            fs.writeFileSync(failed, e.message);
            console.log(`${label}: could not measure: ${e.message.split("\n")[0]} (screen in ${failed})`);
            continue;
          }
          const base = path.join(work, `${label.replaceAll(" ", "-")}-${n}`);
          fs.writeFileSync(`${base}.before.txt`, r.before.text);
          fs.writeFileSync(`${base}.after.txt`, r.after.text);
          fs.writeFileSync(`${base}.output.json`, JSON.stringify(r.output));
          console.log(`${label.padEnd(34)} ${verdict(r.before, r.after, FILLS[fill])}`);
          console.log(`    before: ${row(r.before)}`);
          console.log(`    after:  ${row(r.after)}`);
          console.log(`    emitted: ${JSON.stringify(r.emitted)}`);
        }
      }
    }
  }
}

await main();
process.exit(process.exitCode ?? 0);
