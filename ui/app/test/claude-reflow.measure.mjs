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
//! copy of anything; in the alternate screen (fullscreen) there is no scrollback, so a clean run is
//! one screen with no repeated line and one prompt and footer. Every before/after buffer and the
//! raw bytes Claude wrote are kept under `$TMPDIR/claude-reflow-<time>/` to be read by eye.
//!
//! The control is a program that does what Claude's tracker reports: on SIGWINCH it re-prints its
//! whole transcript below the cursor. It must be judged DIRTY.
//!
//! # Findings (claude 2.1.332, in the dev container, 2026-12-09)
//!
//! Every classic run was made three times and every fullscreen run twice; the verdicts below held
//! in each, except where a ratio says otherwise.
//!
//! Classic renderer: it re-flows on ANY resize, not only on a width change, once the transcript is
//! taller than the screen. It never clears (no `CSI 2J` or `CSI 3J` in any run): it moves the cursor
//! up over what it last drew, erases and redraws. Whatever xterm has meanwhile moved into
//! scrollback is out of its reach, so a resize leaves a stale copy behind or loses lines.
//! - `none` (nothing scrolled off yet): growing rows, every width change and the width drag were
//!   clean. Shrinking rows below the start screen's height lost the banner's first line (Claude
//!   redraws only the bottom 20 lines of its 21-line frame, and the cut line goes nowhere, not even
//!   to scrollback); the rows drag was clean in 2 of 3 runs and duplicated the banner in 1.
//! - `short` and `tall` (a real session): every resize was dirty, rows-only included. Rows 30->40
//!   duplicated 11 rows (tall) or the banner (short); rows 30->20 lost 5 rows (tall) or the notice
//!   (short); a width change duplicated lines; a width drag left 46-59 repeated lines. The rows
//!   drag was dirty in 5 of 6 runs.
//! - With no resize at all, the next command collapsing a tall output left the 22 rows that had
//!   scrolled off, and a second copy of the notice, in scrollback (`tall next-command`, 3 of 3).
//!   So duplication is not only a resize fault: any redraw of a frame taller than the screen does it.
//! - So "only the width matters" is false here: a fixed column count with rows-only resizes does
//!   NOT remove the bug in the classic renderer. Fewer SIGWINCHes (fit on settle) make it rarer
//!   (a drag is one chance per step), but one rows-only resize is enough.
//!
//! Fullscreen renderer (both ways of turning it on behave alike): all 21 runs clean in both passes,
//! except two runs of the first `/tui` pass that could not be set up (the typed `!` was dropped
//! while the renderer was switching; `bash()` now waits) and were measured clean in the second.
//! Claude draws in the alternate screen and answers each resize step with one `CSI 2J` and a
//! repaint of one screen, 1.5-3 KB a step (a drag repaints once per step: 14-57 KB for 10-20
//! steps). The transcript re-wraps at the new width, and nothing reaches xterm's scrollback, so
//! nothing can be left behind in it. The price: xterm's own scrollback, find and selection see one
//! screen (Claude scrolls its transcript itself and turns on mouse reporting, `CSI ?1000h`/`1002h`/
//! `1003h`/`1006h`, so the mouse goes to Claude; it notes "Hold Shift while selecting to use your
//! terminal's native copy instead").
//!
//! What this does NOT measure: a model's reply (markdown, tool calls, a streaming answer), only
//! bash-mode output through the same transcript; a resize during streaming output; Electron's DOM
//! renderer and `fit()` (the headless core parses and reflows the same buffer, but nothing is
//! painted, so a stale cell visible only in the DOM is not seen); `docker exec`, which the app puts
//! between the PTY and Claude (it forwards the size; not exercised); and a logged-in session, whose
//! start screen differs. The renderer is Claude Code's and changes between versions: run this again
//! after a `claude` upgrade before relying on these numbers.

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

function measure(s) {
  const lines = s.lines();
  const flat = lines.join("").replace(/\s+/g, "");
  const out = { buffer: s.term.buffer.active.type, lines: lines.length };
  for (const [k, re] of Object.entries(MARKERS)) out[k] = (flat.match(re) ?? []).length;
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
 * Whether the scenario left the buffer clean. In the alternate screen (fullscreen) there is no
 * scrollback and a smaller screen legitimately shows less, so the test is that the one screen holds
 * no repeated line and exactly one prompt and footer. In the main screen (classic) xterm keeps the
 * scrollback, so the test is that no copy was added or lost: no repeated line, the banner, notice
 * and wide line as often as before, one prompt and footer, and the 40 rows either all still there
 * or collapsed to Claude's three-line preview (the `next-command` baseline collapses them).
 */
function verdict(before, after) {
  const faults = [];
  if (after.dupLines > 0) faults.push(`${after.dupLines} repeated lines`);
  if (after.prompt !== 1 || after.footer !== 1) faults.push(`prompt ${after.prompt}, footer ${after.footer}`);
  if (after.buffer === "normal") {
    // Collapsed to the preview, the output keeps its first three rows and hides the wide line.
    const collapsed = after.rows === 3 && before.rows > 3;
    for (const k of ["banner", "notice", ...(collapsed ? [] : ["tail"])]) {
      if (after[k] !== before[k]) faults.push(`${k} ${before[k]}->${after[k]}`);
    }
    if (after.rows !== before.rows && !collapsed) faults.push(`rows ${before.rows}->${after.rows}`);
  }
  return faults.length === 0 ? "CLEAN" : `DIRTY (${faults.join("; ")})`;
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
const FILLS = {
  none: "",
  short: "seq -f row-%03g 1 5; seq -s ' ' -f w%03g 1 40",
  tall: "seq -f row-%03g 1 40; seq -s ' ' -f w%03g 1 40",
};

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
      await bash(s, FILLS[fill]);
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

/** The control: a program that, like the reports against Claude, re-prints its transcript on SIGWINCH. */
const CONTROL = `
const out = () => { for (let n = 1; n <= 40; n++) process.stdout.write("row-" + String(n).padStart(3, "0") + "\\r\\n"); process.stdout.write("\\u276f \\r\\n"); };
process.on("SIGWINCH", out); out(); setInterval(() => {}, 1000);
`;

async function runControl(scenario) {
  const s = new Session(process.execPath, ["-e", CONTROL], { PATH: process.env.PATH, TERM: "xterm-256color" });
  try {
    await s.waitFor(/❯/);
    await s.settle();
    return await resizeAndMeasure(s, scenario);
  } finally {
    s.kill();
  }
}

const KEYS = ["buffer", "lines", ...Object.keys(MARKERS), "dupLines"];
const row = (r) => KEYS.map((k) => `${k}=${r[k]}`).join(" ");

async function main() {
  const filter = process.argv[2] ?? "";
  const repeat = Number(process.argv[3] ?? "1");
  const work = fs.mkdtempSync(path.join(process.env.TMPDIR ?? os.tmpdir(), `claude-reflow-${Date.now()}-`));
  console.log(`buffers under ${work}`);

  const control = await runControl(SCENARIOS["rows-shrink"]);
  const controlVerdict = verdict(control.before, control.after);
  console.log(`control rows-shrink             ${controlVerdict}`);
  console.log(`    before: ${row(control.before)}`);
  console.log(`    after:  ${row(control.after)}`);
  if (!controlVerdict.startsWith("DIRTY")) {
    console.error("the control re-printed its transcript and the instrument saw no duplicate: the measurement is broken");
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
          console.log(`${label.padEnd(34)} ${verdict(r.before, r.after)}`);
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
