//! Find in page in the built app, in Electron (the shell design, "Find is one bar in the top bar, over
//! what the tab shows"), keyed with Control as on Linux: the bar opens in the top bar, which stays one
//! row at 1440×900 and 1280×800; a word's matches on the active tab are counted and highlighted, Enter
//! and Shift+Enter move between them and bring the current one into its region's view; another tab's
//! text and the bar's own field are never counted, and switching tabs re-scopes the same query; a match
//! inside a closed fold is counted and opens the fold when reached; Escape closes the bar, empties the
//! highlights and gives the focus back. A focused terminal gets its own find row (Ctrl+Shift+F), while
//! Ctrl+F there stays the shell's; a focused editor gets CodeMirror's own panel, and the bar hands its
//! query to the one editor on a tab. The bar is shot with matches in both schemes (`find-bar`).
//
// Against the layout smoke's stand-in `jkb serve` (standin-daemon.mjs, fixtures/layout/), in a HOME
// of its own. The macOS keys (⌘F, ⌘G) cannot run here: find.test.mjs holds their table.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test, { after, before, beforeEach } from "node:test";

import { launch, mainEntry, quit, shoot, SMOKE_TEST_MS, smokeSkip, WINDOW } from "./electron-harness.mjs";
import { answer, SERVED } from "./fixtures/layout/answers.mjs";
import { oneRow } from "./layout.mjs";
import { startStandin } from "./standin-daemon.mjs";

const skip = smokeSkip();
const opts = { skip, timeout: SMOKE_TEST_MS };

let standin;
let app;
let page;

before(async () => {
  if (skip !== undefined) return;
  assert.ok(fs.existsSync(mainEntry), `${mainEntry} is missing: run pnpm run build first`);
  standin = await startStandin({ token: "find-smoke-token", served: SERVED, answer, prefix: "jkb-app-find-smoke-" });
  // An empty .zshrc, so a host zsh starts at its prompt rather than zsh-newuser-install's menu, which
  // would take the first key typed (smoke.test.mjs says how that was found).
  fs.writeFileSync(path.join(standin.env.HOME, ".zshrc"), "");
  ({ app, page } = await launch(standin.env));
  await page.waitForSelector('[role="tablist"]');
});

after(async () => {
  if (app !== undefined) await quit(app);
  if (standin !== undefined) await standin.close();
});

const say = (what, fact) => `${what}: ${JSON.stringify(fact)}`;
const bar = () => page.locator('.topbar [data-find-bar="page"]');
const count = () => bar().locator(".find-count");

/** Open top tab `id` and wait for its pane. */
async function open(id) {
  await page.locator(`#tab-${id}`).click();
  await page.locator(`#pane-${id}`).waitFor({ state: "visible" });
}

/** Open the bar with Ctrl+F from wherever the focus is, and type `query` into it. */
async function find(query) {
  await page.keyboard.press("Control+f");
  await bar().waitFor();
  const field = bar().locator(".find-field");
  try {
    await page.waitForFunction(() => document.activeElement?.classList.contains("find-field") === true, undefined, { timeout: 5_000 });
  } catch {
    assert.fail(`opening focuses the field, and the focus is on ${await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 120))}`);
  }
  await field.fill(query);
}

/** Wait until the count reads `want` (a search waits for typing to pause), and answer it. */
async function countIs(want) {
  const locator = want === "" ? count() : count().filter({ hasText: want });
  try {
    if (want === "") await count().waitFor({ state: "detached", timeout: 5_000 });
    else await locator.first().waitFor({ timeout: 5_000 });
  } catch {
    assert.fail(`the count never read ${JSON.stringify(want)}: it reads ${JSON.stringify(await count().innerText().catch(() => "(none)"))}`);
  }
}

/** Close the bar if it is open, so each test starts with it closed. */
async function closeBar() {
  if ((await bar().count()) === 0) return;
  await bar().locator(".find-close").click();
  await bar().waitFor({ state: "detached" });
}

/** How many ranges each highlight holds. */
function highlights() {
  return page.evaluate(() => ({ all: CSS.highlights.get("jkb-find")?.size ?? 0, current: CSS.highlights.get("jkb-find-current")?.size ?? 0 }));
}

/** Whether the current match is drawn inside every region that scrolls it, and inside the window. */
function currentInView() {
  return page.evaluate(() => {
    const h = CSS.highlights.get("jkb-find-current");
    const range = h === undefined ? undefined : [...h][0];
    if (range === undefined) return { ok: false, why: "no current match" };
    const r = range.getBoundingClientRect();
    const out = [];
    for (let el = range.startContainer.parentElement; el !== null; el = el.parentElement) {
      const s = getComputedStyle(el);
      if (!/(auto|scroll)/.test(s.overflowY) || el.scrollHeight <= el.clientHeight) continue;
      const b = el.getBoundingClientRect();
      out.push({ cls: el.className, top: b.top, bottom: b.bottom });
      if (r.top < b.top - 1 || r.bottom > b.bottom + 1) return { ok: false, why: "outside its region", match: { top: r.top, bottom: r.bottom }, region: out.at(-1) };
    }
    const inWindow = r.top >= 0 && r.bottom <= window.innerHeight && r.height > 0;
    return { ok: inWindow, match: { top: r.top, bottom: r.bottom, h: r.height }, regions: out, frame: document.querySelector(".panes")?.scrollTop };
  });
}

/** How often `text` occurs in what `selector` renders (its innerText: what is on screen, folds closed). */
function occurrences(selector, text) {
  return page.locator(selector).evaluate((el, t) => el.innerText.split(t).length - 1, text);
}

/** Resize the window's content; answers the size it had. */
async function windowSize(width, height) {
  const was = await page.evaluate(() => ({ width: window.innerWidth, height: window.innerHeight }));
  await app.evaluate(({ BrowserWindow }, [w, h]) => BrowserWindow.getAllWindows()[0]?.setContentSize(w, h), [width, height]);
  await page.waitForFunction(([w, h]) => window.innerWidth === w && window.innerHeight === h, [width, height]);
  return was;
}

/**
 * Wait until the shown terminal's screen says `text`, or fail saying what it shows. Polled rather than
 * a Playwright wait, whose timeout the harness reads as the app having stalled.
 */
async function shows(pane, text) {
  const rows = pane.locator(".terminal-panel:not([hidden]) .xterm-rows");
  let seen = "";
  for (let i = 0; i < 60; i++) {
    seen = await rows.innerText().catch(() => "");
    if (seen.includes(text)) return;
    await page.waitForTimeout(250);
  }
  assert.fail(`the terminal never showed ${text}; it shows:\n${seen}`);
}

const TOPBAR = ".topbar .wordmark, .topbar [role='tab'], .topbar .back-button, .topbar [data-find-bar='page'], .topbar .daemon-status";

// Each test starts with the bar closed, whatever the one before it left.
beforeEach(async () => {
  if (page !== undefined) await closeBar();
});

test("Ctrl+F opens the bar in the top bar, which stays one row at 1440×900 and at 1280×800", opts, async () => {
  await open("sessions");
  await find("task");
  const row = await oneRow(page.locator(TOPBAR));
  assert.ok(row.ok, say("1440: the top bar is one row with the find bar in it", row));
  const was = await windowSize(1280, 800);
  try {
    const narrow = await oneRow(page.locator(TOPBAR));
    assert.ok(narrow.ok, say("1280: the top bar is one row with the find bar in it", narrow));
    const fits = await page.locator(".topbar").evaluate((el) => el.scrollWidth <= el.clientWidth + 1);
    assert.ok(fits, "1280: nothing in the top bar is pushed past its edge");
  } finally {
    await windowSize(was.width, was.height);
    assert.deepEqual(was, WINDOW);
  }
  await closeBar();
});

test("a word on the active tab is counted and highlighted, and Enter and Shift+Enter move through it in view", opts, async () => {
  await open("sessions");
  const word = "waiting to be scheduled";
  const n = await occurrences("#pane-sessions", word);
  assert.ok(n >= 3, `the fixture shows "${word}" several times (${n})`);
  await find(word);
  await countIs(`1 of ${n}`);
  assert.deepEqual(await highlights(), { all: n, current: 1 }, "every match is highlighted, and one is current");
  await page.keyboard.press("Enter");
  await countIs(`2 of ${n}`);
  let seen = await currentInView();
  assert.ok(seen.ok, say("the second match is in view", seen));
  // Back past the first wraps to the last, the one furthest down the list.
  await page.keyboard.press("Shift+Enter");
  await page.keyboard.press("Shift+Enter");
  await countIs(`${n} of ${n}`);
  seen = await currentInView();
  assert.ok(seen.ok, say("the last match is scrolled into its region's view", seen));
  assert.equal(await page.locator(".panes").evaluate((el) => el.scrollTop), 0, "the frame never scrolls, only the regions in it");
  await page.keyboard.press("F3");
  await countIs(`1 of ${n}`);
  await closeBar();
});

test("another tab's text and the bar's own field are never counted, and switching tabs searches the same query there", opts, async () => {
  await open("sessions");
  const word = "Re-rank";
  assert.equal(await occurrences("#pane-sessions", word), 0, "the Sessions tab does not say it");
  await open("tasks");
  assert.equal(await occurrences("#pane-tasks", word), 1, "the Tasks tab says it once");
  await open("sessions");
  await find(word);
  await countIs("No matches");
  assert.deepEqual(await highlights(), { all: 0, current: 0 }, "the field's own text is no match");
  await open("tasks");
  await countIs("1 of 1");
  assert.equal(await bar().locator(".find-field").inputValue(), word, "the query is kept across the switch");
  await closeBar();
});

test("matches inside a closed fold are counted, and reaching one opens the fold and brings it into view", opts, async () => {
  await open("sessions");
  const fold = page.locator("#pane-sessions details.finished-fold");
  await fold.waitFor();
  assert.equal(await fold.evaluate((d) => d.open), false, "the finished tasks start folded");
  const inside = await fold.evaluate((d) => d.textContent.split("Landed task").length - 1);
  assert.ok(inside > 0, "the fold holds finished tasks");
  // "task" is on screen and in the fold: the first match is one on screen, so typing opens nothing.
  const shown = await occurrences("#pane-sessions", "task");
  await find("task");
  await countIs(" of ");
  const said = await count().innerText();
  const total = Number(/of (\d+)/.exec(said)?.[1]);
  assert.ok(total > shown, say("the folded matches are counted beside the shown ones", { said, shown }));
  assert.equal(await fold.evaluate((d) => d.open), false, "typing does not open a fold");
  const explained = await count().locator("[hidden]").first().textContent();
  assert.match(explained, /inside closed sections, which open when you reach a match there/, "the count's card says so");
  // The fold is the last thing on the page: back from the first match is the last match, in it.
  await page.keyboard.press("Shift+Enter");
  await countIs(`${total} of ${total}`);
  await page.waitForFunction(() => document.querySelector("#pane-sessions details.finished-fold")?.open === true);
  const seen = await currentInView();
  assert.ok(seen.ok, say("the match in the opened fold is in view", seen));
  await closeBar();
  // Put the fold back as the other tests found it.
  await fold.evaluate((d) => {
    d.open = false;
  });
});

test("Escape closes the bar, empties both highlights and gives the focus back", opts, async () => {
  await open("sessions");
  const refresh = page.locator("#pane-sessions").getByRole("button", { name: "Refresh" }).first();
  await refresh.focus();
  await find("task");
  await countIs(" of ");
  assert.ok((await highlights()).all > 0);
  await page.keyboard.press("Escape");
  await bar().waitFor({ state: "detached" });
  assert.deepEqual(await highlights(), { all: 0, current: 0 }, "no highlight outlives the bar");
  assert.equal(await refresh.evaluate((el) => el === document.activeElement), true, "the focus is back where it was");
});

test("in a terminal, Ctrl+Shift+F opens its own find row over its output, and Ctrl+F stays the shell's", opts, async () => {
  await open("shells");
  const pane = page.locator("#pane-shells");
  await pane.getByRole("button", { name: "New host terminal" }).click();
  const screen = pane.locator(".terminal-panel:not([hidden]) .xterm");
  await screen.waitFor();
  await screen.click();
  const token = `find-smoke-${Math.random().toString(36).slice(2, 8)}`;
  await page.keyboard.type(`echo ${token}`);
  await page.keyboard.press("Enter");
  await shows(pane, token);

  // Ctrl+F reaches the program (it is readline's forward-char): the page's bar stays closed, and
  // `cat -v` prints the ^F it read, whatever shell runs it.
  await page.keyboard.type("cat -v");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(500);
  await page.keyboard.press("Control+f");
  await page.keyboard.type("Q");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Control+d");
  assert.equal(await bar().count(), 0, "Ctrl+F in a terminal opens no page find");
  await shows(pane, "^FQ");

  await page.keyboard.press("Control+Shift+F");
  const row = pane.locator('.terminal-panel:not([hidden]) [data-find-bar="terminal"]');
  await row.waitFor();
  const before = await pane.locator(".terminal-panel:not([hidden]) .xterm-screen").boundingBox();
  // Opening focuses the row's field, so what is typed next is the query, never the shell's input.
  await page.waitForFunction(() => document.activeElement?.closest('[data-find-bar="terminal"]') !== null, undefined, { timeout: 5_000 });
  await page.keyboard.type(token);
  await row.locator(".find-count", { hasText: "Found" }).waitFor({ timeout: 5_000 });
  const after = await pane.locator(".terminal-panel:not([hidden]) .xterm-screen").boundingBox();
  assert.deepEqual(after, before, "the row is drawn over the terminal, never resizing it");
  await row.locator(".find-field").fill(`${token}-not-there`);
  await row.locator(".find-count", { hasText: "No matches" }).waitFor({ timeout: 5_000 });
  await shoot(page, "find-terminal");
  await page.keyboard.press("Escape");
  await row.waitFor({ state: "detached" });
  assert.equal(await bar().count(), 0);
  const back = await page.evaluate(() => document.activeElement?.closest(".xterm") !== null);
  assert.ok(back, "Escape gives the focus back to the terminal");
  // The page's bar on this tab leaves the terminal to its own search, and says so.
  await page.locator("#tab-shells").focus();
  await find(token);
  await countIs("No matches");
  assert.equal(await bar().locator(".find-elsewhere").innerText(), "skips terminal");
  await closeBar();
});

test("in an editor, Ctrl+F is CodeMirror's own search, and the bar hands its query to a tab's one editor", opts, async () => {
  await open("design");
  const pane = page.locator("#pane-design");
  const editor = pane.locator(".cm-editor").first();
  await editor.waitFor();
  // The page's bar over a tab with one editor: it says the editor searches itself, and hands over.
  await page.locator("#tab-design").focus();
  await find("paragraph");
  await bar().getByRole("button", { name: "Search editor" }).click();
  await bar().waitFor({ state: "detached" });
  const panel = pane.locator(".cm-search");
  await panel.waitFor();
  assert.equal(await panel.locator("input[name=search]").inputValue(), "paragraph", "the editor's search has the bar's query");
  const replace = await panel.locator("[name=replace], [name=replaceAll]").evaluateAll((els) => els.map((el) => el.checkVisibility()));
  assert.deepEqual(replace.filter(Boolean), [], "its search only selects: no replace");
  await page.keyboard.press("Escape");
  await panel.waitFor({ state: "detached" });
  // Ctrl+F inside the editor opens its panel, not the page's bar.
  await pane.locator(".cm-content").first().click();
  await page.keyboard.press("Control+f");
  await panel.waitFor();
  assert.equal(await bar().count(), 0, "the page's bar stays closed");
  await shoot(page, "find-editor");
  await page.keyboard.press("Escape");
  await panel.waitFor({ state: "detached" });
});

/** Open the Ask dialog from a word selected in the Design document, and type `question` into it. */
async function openAsk(question) {
  await open("design");
  const pane = page.locator("#pane-design");
  await pane.locator(".cm-content").first().waitFor();
  await pane.locator(".cm-line", { hasText: "A long paragraph" }).first().dblclick();
  await pane.locator('.cm-selection-actions button[data-action="ask"]').click();
  const dialog = page.getByRole("dialog", { name: "Ask a session" });
  await dialog.waitFor();
  const box = dialog.locator("textarea");
  await box.click();
  await page.keyboard.type(question);
  assert.equal(await box.inputValue(), question);
  return { dialog, box };
}

/** Find in the dialog from its field, and close find with Escape: the dialog stays, its text with it. */
async function findThenEscape(dialog, box, question) {
  await page.keyboard.press("Control+f");
  await bar().waitFor();
  await page.waitForFunction(() => document.activeElement?.classList.contains("find-field") === true);
  // The dialog is what find searches now: its own label is found.
  await bar().locator(".find-field").fill("Your question");
  await countIs("1 of 1");
  await page.keyboard.press("Escape");
  await bar().waitFor({ state: "detached" });
  assert.equal(await dialog.isVisible(), true, "Escape closed find, and only find: the dialog is still open");
  assert.equal(await box.inputValue(), question, "the question typed into it is kept");
  assert.equal(await box.evaluate((el) => el === document.activeElement), true, "the focus is back in the question");
}

test("Escape in the bar closes find and leaves the dialog it searched open, before and after a tab switch", opts, async () => {
  const question = "Why is this paragraph so long?";
  const { dialog, box } = await openAsk(question);
  try {
    await findThenEscape(dialog, box, question);
    // A tab switch while the dialog is open (Ctrl+1, then Ctrl+3 back to Design) must not change who
    // gets Escape first.
    await page.keyboard.press("Control+1");
    await page.locator("#pane-sessions").waitFor({ state: "visible" });
    await page.keyboard.press("Control+3");
    await page.locator("#pane-design").waitFor({ state: "visible" });
    await box.click();
    await findThenEscape(dialog, box, question);
    // Keys find does not act on reach the dialog: Enter is a new line of the question, and F3 with no
    // query is no find key.
    await page.keyboard.press("End");
    await page.keyboard.press("Enter");
    await page.keyboard.type("more");
    assert.equal(await box.inputValue(), `${question}\nmore`, "Enter in the dialog's field is the field's");
    await page.keyboard.press("F3");
    assert.equal(await bar().count(), 0, "F3 with nothing to find opens nothing");
  } finally {
    // Escape with the focus in the dialog, and no bar open, is the dialog's: it closes.
    await box.focus().catch(() => undefined);
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
  }
});

test("Ctrl+G and Enter outside the bar are never find's, so they reach what has the focus", opts, async () => {
  await open("sessions");
  await find("task");
  await countIs(" of ");
  const before = await count().innerText();
  // The focus leaves the bar for the page: Enter there is the page's, not find's next.
  await page.locator("#tab-sessions").focus();
  await page.keyboard.press("Enter");
  assert.equal(await count().innerText(), before, "Enter outside the bar does not move find");
  await page.keyboard.press("Control+g");
  assert.equal(await count().innerText(), before, "Ctrl+G is not find's off the Mac");
  await page.keyboard.press("F3");
  await page.waitForFunction((was) => document.querySelector(".topbar .find-count")?.firstChild?.textContent !== was, before);
  await closeBar();
});

test("the bar with matches, shot in both schemes", opts, async () => {
  await open("sessions");
  await find("task");
  await countIs(" of ");
  await page.keyboard.press("Enter");
  if (process.env.JKB_SMOKE_SHOTS) {
    try {
      for (const colorScheme of ["light", "dark"]) {
        await page.emulateMedia({ colorScheme });
        await shoot(page, `find-bar-${colorScheme}`);
      }
    } finally {
      await page.emulateMedia({ colorScheme: null });
    }
  }
  await closeBar();
});
