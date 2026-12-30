//! Find in page without a window (the shell design, "Find is one bar in the top bar, over what the tab
//! shows"): what a query matches in the page's text segments (literal, whitespace-loose, never across
//! a break, Unicode-safe, capped), how the place moves and is kept, and which key press is find's on
//! macOS and elsewhere. Then source checks that the find keys are tested in one file, find/keys.ts.
//
// Bundled with esbuild, as in navigation.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-find-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const renderer = path.join(here, "..", "src", "renderer", "src");
const { findMatches, step, keepPlace, escapeRegExp, FIND_CAP } = await load(path.join(renderer, "find", "match.ts"));
const { findKey } = await load(path.join(renderer, "find", "keys.ts"));

/** Segments from strings; a leading "|" starts a new block. */
const segs = (...parts) => parts.map((p) => (p.startsWith("|") ? { text: p.slice(1), breakBefore: true } : { text: p, breakBefore: false }));
const OFF = { matchCase: false };
const ON = { matchCase: true };

/** The text a hit covers in `ss`. */
function textOf(ss, hit) {
  if (hit.start.seg === hit.end.seg) return ss[hit.start.seg].text.slice(hit.start.off, hit.end.off);
  let t = ss[hit.start.seg].text.slice(hit.start.off);
  for (let i = hit.start.seg + 1; i < hit.end.seg; i++) t += ss[i].text;
  return t + ss[hit.end.seg].text.slice(0, hit.end.off);
}

// ---- findMatches ------------------------------------------------------------------------------------

test("matching is case-insensitive by default, and match case is honoured", () => {
  const ss = segs("Task task TASK");
  assert.equal(findMatches(ss, "task", OFF).hits.length, 3);
  const exact = findMatches(ss, "task", ON).hits;
  assert.equal(exact.length, 1);
  assert.deepEqual(exact[0], { start: { seg: 0, off: 5 }, end: { seg: 0, off: 9 } });
});

test("a query with regex syntax is literal", () => {
  const ss = segs("a.b( axb( [x] x \\d 7 $^ end");
  for (const [q, n] of [["a.b(", 1], ["[x]", 1], ["\\d", 1], ["$^", 1], ["x", 3], ["a|b", 0], ["(", 2], ["/", 0], ["-", 0]]) {
    assert.equal(findMatches(ss, q, OFF).hits.length, n, `"${q}"`);
  }
  assert.equal(escapeRegExp("a.b(c)[d]{e}|f*g+h?i^j$k\\l/m"), "a\\.b\\(c\\)\\[d\\]\\{e\\}\\|f\\*g\\+h\\?i\\^j\\$k\\\\l\\/m");
  // Every escape is one the `u` flag accepts: none of these throws.
  for (const q of ["-", "a-b", "#", "&", "~", "'", '"', ",", ":", "=", "!", "<>", "@", "%", "`"]) findMatches(segs("x"), q, OFF);
});

test("a space in the query matches a newline and a run of spaces", () => {
  const ss = segs("land the\n   branch now; land  the branch");
  const hits = findMatches(ss, "land the branch", OFF).hits;
  assert.equal(hits.length, 2);
  assert.equal(textOf(ss, hits[0]), "land the\n   branch");
  assert.equal(findMatches(segs("a\u00a0b"), "a b", OFF).hits.length, 1, "a no-break space is whitespace too");
});

test("nothing matches across a break between blocks", () => {
  const ss = segs("the end", "|of it");
  assert.equal(findMatches(ss, "end of", OFF).hits.length, 0);
  assert.equal(findMatches(ss, "endof", OFF).hits.length, 0);
  assert.equal(findMatches(ss, "of", OFF).hits.length, 1);
  assert.deepEqual(findMatches(ss, "of", OFF).hits[0], { start: { seg: 1, off: 0 }, end: { seg: 1, off: 2 } });
});

test("a match across two inline segments maps to the right segment and offset at each end", () => {
  const ss = segs("Fix the ", "par", "ser now");
  const [hit] = findMatches(ss, "the parser", OFF).hits;
  assert.deepEqual(hit, { start: { seg: 0, off: 4 }, end: { seg: 2, off: 3 } });
  assert.equal(textOf(ss, hit), "the parser");
  // A match that ends exactly at a segment's end ends in that segment, never at offset 0 of the next.
  const [end] = findMatches(ss, "par", OFF).hits;
  assert.deepEqual(end, { start: { seg: 1, off: 0 }, end: { seg: 1, off: 3 } });
  // Empty segments in between are passed over.
  const gap = segs("ab", "", "cd");
  assert.deepEqual(findMatches(gap, "bc", OFF).hits[0], { start: { seg: 0, off: 1 }, end: { seg: 2, off: 1 } });
});

test("an empty or all-space query finds nothing", () => {
  const ss = segs("some text  here");
  for (const q of ["", " ", "   ", "\t\n"]) assert.deepEqual(findMatches(ss, q, OFF), { hits: [], capped: false }, JSON.stringify(q));
});

test("the cap stops the search and says so", () => {
  const ss = segs("x ".repeat(50));
  assert.deepEqual(
    { n: findMatches(ss, "x", OFF, 10).hits.length, capped: findMatches(ss, "x", OFF, 10).capped },
    { n: 10, capped: true },
  );
  assert.equal(findMatches(ss, "x", OFF, 50).capped, false, "exactly the cap is not past it");
  assert.equal(findMatches(ss, "x", OFF, 49).capped, true);
  assert.equal(FIND_CAP, 10_000);
});

test("Unicode: accents fold by case, and İ neither throws nor moves an offset out of its segment", () => {
  const ss = segs("Élan élan ÉLAN");
  assert.equal(findMatches(ss, "élan", OFF).hits.length, 3);
  assert.equal(findMatches(ss, "élan", ON).hits.length, 1);
  const turkish = segs("İstanbul", "|istanbul", "|İSTANBUL ı");
  for (const q of ["i", "İ", "istanbul", "ı", "I"]) {
    const { hits } = findMatches(turkish, q, OFF);
    for (const h of hits) {
      for (const at of [h.start, h.end]) assert.ok(at.off >= 0 && at.off <= turkish[at.seg].text.length, `"${q}": ${JSON.stringify(h)}`);
      assert.ok(textOf(turkish, h).length > 0);
    }
  }
  // An astral character is one match, its two code units together.
  const emoji = segs("a 🚀 b 🚀");
  assert.deepEqual(findMatches(emoji, "🚀", OFF).hits.map((h) => [h.start.off, h.end.off]), [[2, 4], [7, 9]]);
});

/** A seeded generator (mulberry32), so a failure reproduces. */
function rng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

test("property: over 500 random pages, every hit covers text that is the query, loosely spaced and case-folded", () => {
  const alphabet = ["a", "b", "A", "B", "é", "É", " ", "  ", "\n", ".", "(", "x"];
  const norm = (s) => s.replace(/\s+/gu, " ").toLowerCase();
  for (let seed = 1; seed <= 500; seed++) {
    const r = rng(seed);
    const pick = () => alphabet[Math.floor(r() * alphabet.length)];
    const ss = Array.from({ length: 1 + Math.floor(r() * 8) }, (_, i) => ({
      text: Array.from({ length: Math.floor(r() * 12) }, pick).join(""),
      breakBefore: i > 0 && r() < 0.3,
    }));
    const query = Array.from({ length: 1 + Math.floor(r() * 3) }, pick).join("");
    const { hits } = findMatches(ss, query, OFF);
    let last = { seg: -1, off: 0 };
    for (const h of hits) {
      assert.equal(norm(textOf(ss, h)), norm(query), `seed ${seed}: ${JSON.stringify({ ss, query, h })}`);
      for (let s = h.start.seg + 1; s <= h.end.seg; s++) assert.equal(ss[s].breakBefore, false, `seed ${seed}: a hit spans a break`);
      const after = h.start.seg > last.seg || (h.start.seg === last.seg && h.start.off >= last.off);
      assert.ok(after, `seed ${seed}: hits in document order, not overlapping`);
      last = h.end;
    }
  }
});

// ---- the place ---------------------------------------------------------------------------------------

test("step wraps around both ways", () => {
  assert.equal(step(0, 3, 1), 1);
  assert.equal(step(2, 3, 1), 0);
  assert.equal(step(0, 3, -1), 2);
  assert.equal(step(1, 3, -1), 0);
  assert.equal(step(-1, 3, 1), 0, "no place yet: the first");
  assert.equal(step(-1, 3, -1), 2, "no place yet, backwards: the last");
  assert.equal(step(0, 0, 1), -1, "no matches: no place");
});

test("keepPlace keeps the same hit, moves on to the next when it went, and clamps at the end", () => {
  const h = (seg, off, len = 3) => ({ start: { seg, off }, end: { seg, off: off + len } });
  const hits = [h(0, 0), h(2, 4), h(5, 1)];
  assert.equal(keepPlace(h(2, 4), hits), 1, "the same hit");
  assert.equal(keepPlace(h(1, 0), hits), 1, "gone: the first after it");
  assert.equal(keepPlace(h(2, 4, 5), [h(0, 0), h(2, 9)]), 1, "a different hit at the same start is not the same one");
  assert.equal(keepPlace(h(9, 0), hits), 2, "gone past the last: the last");
  assert.equal(keepPlace(undefined, hits), 0);
  assert.equal(keepPlace(h(0, 0), []), -1);
});

// ---- the keys -------------------------------------------------------------------------------------------

const key = (k, mods = {}) => ({ key: k, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...mods });
const at = (focus, mac, hasQuery = true) => ({ mac, focus, hasQuery });

test("macOS: ⌘F opens, or the terminal's search in a terminal, and is CodeMirror's in an editor", () => {
  const cmdF = key("f", { metaKey: true });
  assert.equal(findKey(cmdF, at("page", true)), "open");
  assert.equal(findKey(cmdF, at("bar", true)), "open", "again from the bar: re-selects the field");
  assert.equal(findKey(cmdF, at("terminal", true)), "terminal-open");
  assert.equal(findKey(cmdF, at("editor", true)), undefined);
  assert.equal(findKey(key("F", { metaKey: true }), at("page", true)), "open", "with caps lock");
  assert.equal(findKey(key("f", { ctrlKey: true }), at("page", true)), undefined, "Ctrl+F is Cocoa's in a field");
  assert.equal(findKey(key("f", { ctrlKey: true }), at("terminal", true)), undefined);
  assert.equal(findKey(key("f", { metaKey: true, altKey: true }), at("page", true)), undefined);
  assert.equal(findKey(key("f", { metaKey: true, shiftKey: true }), at("page", true)), undefined);
  assert.equal(findKey(key("f"), at("page", true)), undefined, "a bare F is typing");
});

test("macOS: ⌘G and ⇧⌘G move once there is a query, but never in an editor", () => {
  assert.equal(findKey(key("g", { metaKey: true }), at("page", true)), "next");
  assert.equal(findKey(key("G", { metaKey: true, shiftKey: true }), at("page", true)), "prev");
  assert.equal(findKey(key("g", { metaKey: true }), at("bar", true)), "next");
  assert.equal(findKey(key("g", { metaKey: true }), at("terminal", true)), "next");
  assert.equal(findKey(key("g", { metaKey: true }), at("page", true, false)), undefined, "no query");
  assert.equal(findKey(key("g", { metaKey: true }), at("editor", true)), undefined, "CodeMirror's Mod-g");
  assert.equal(findKey(key("F3"), at("page", true)), undefined, "F3 is not the Mac's");
});

test("elsewhere: Ctrl+F opens, stays the shell's in a terminal, where Ctrl+Shift+F is the terminal's search", () => {
  const ctrlF = key("f", { ctrlKey: true });
  assert.equal(findKey(ctrlF, at("page", false)), "open");
  assert.equal(findKey(ctrlF, at("bar", false)), "open");
  assert.equal(findKey(ctrlF, at("terminal", false)), undefined, "readline's forward-char");
  assert.equal(findKey(ctrlF, at("editor", false)), undefined, "CodeMirror's");
  const ctrlShiftF = key("F", { ctrlKey: true, shiftKey: true });
  assert.equal(findKey(ctrlShiftF, at("terminal", false)), "terminal-open");
  assert.equal(findKey(ctrlShiftF, at("page", false)), undefined);
  assert.equal(findKey(ctrlShiftF, at("editor", false)), undefined);
  assert.equal(findKey(key("f", { metaKey: true }), at("page", false)), undefined, "the Windows key is not find's");
  assert.equal(findKey(key("f", { ctrlKey: true, altKey: true }), at("page", false)), undefined);
});

test("elsewhere: F3 and Shift+F3 move once there is a query, but never in an editor", () => {
  assert.equal(findKey(key("F3"), at("page", false)), "next");
  assert.equal(findKey(key("F3", { shiftKey: true }), at("terminal", false)), "prev");
  assert.equal(findKey(key("F3"), at("page", false, false)), undefined);
  assert.equal(findKey(key("F3"), at("editor", false)), undefined);
  assert.equal(findKey(key("F3", { ctrlKey: true }), at("page", false)), undefined);
  assert.equal(findKey(key("g", { ctrlKey: true }), at("page", false)), undefined, "Ctrl+G is not find's off the Mac");
});

test("Enter, Shift+Enter and Escape are the bar's only while its field has the focus", () => {
  for (const mac of [true, false]) {
    assert.equal(findKey(key("Enter"), at("bar", mac)), "next");
    assert.equal(findKey(key("Enter", { shiftKey: true }), at("bar", mac)), "prev");
    assert.equal(findKey(key("Escape"), at("bar", mac)), "close");
    assert.equal(findKey(key("Enter"), at("bar", mac, false)), "next", "with no query it moves nowhere, harmlessly");
    for (const focus of ["page", "terminal", "editor"]) {
      for (const k of ["Enter", "Escape"]) assert.equal(findKey(key(k), at(focus, mac)), undefined, `${k} in ${focus}`);
    }
    assert.equal(findKey(key("Enter", { metaKey: true }), at("bar", mac)), undefined);
    assert.equal(findKey(key("Enter", { isComposing: true }), at("bar", mac)), undefined, "an input method's Enter is its own");
  }
});

// ---- the rule in one place ---------------------------------------------------------------------------

const sources = fs
  .readdirSync(renderer, { recursive: true })
  .filter((f) => /\.tsx?$/.test(f))
  .map((f) => ({ file: f, text: fs.readFileSync(path.join(renderer, f), "utf8") }));

test("no file but find/keys.ts tests for F, G or F3 with a modifier, and App.tsx registers no other find key", () => {
  // A test of e.key against "f", "g" or "F3" in a file that also reads a modifier.
  const findish = /\.key\s*===?\s*["'](?:f|F|g|G|F3)["']|["'](?:f|F|g|G|F3)["']\s*===?\s*\w*\.?key\b/;
  const modifier = /\b(?:metaKey|ctrlKey)\b/;
  for (const { file, text } of sources) {
    if (file === path.join("find", "keys.ts")) continue;
    assert.ok(!(findish.test(text) && modifier.test(text)), `${file} tests a find key itself: route it through find/keys.ts's findKey`);
  }
  const keys = sources.find((s) => s.file === path.join("find", "keys.ts")).text;
  assert.match(keys, /export function findKey\(/);
  const app = sources.find((s) => s.file === "App.tsx").text;
  assert.doesNotMatch(app, /["']f["']|["']F3["']/, "App.tsx tests for no find key");
  assert.match(app, /<FindProvider>/, "the provider is mounted in the window's shell");
  assert.match(app, /<BackButton[^>]*\/>\s*<PageFindBar \/>\s*<DaemonStatus \/>/, "the bar sits after Back and before the connection status");
  // The search stays in the renderer: no bridge channel, no main-process find.
  const main = fs.readdirSync(path.join(here, "..", "src", "main"), { recursive: true }).filter((f) => f.endsWith(".ts"));
  for (const f of main) assert.doesNotMatch(fs.readFileSync(path.join(here, "..", "src", "main", f), "utf8"), /findInPage/, `src/main/${f} uses webContents.findInPage`);
});

test("highlights are CSS ranges, never elements wrapped around the text", () => {
  const dom = sources.find((s) => s.file === path.join("find", "dom.ts")).text;
  assert.match(dom, /CSS\.highlights\.set\(/);
  for (const { file, text } of sources.filter((s) => s.file.startsWith(`find${path.sep}`))) {
    const code = text.replace(/^\s*\/\/.*$/gm, "");
    assert.doesNotMatch(code, /createElement\(\s*["']mark["']|<mark\b|surroundContents|\.innerHTML\s*=/, `${file} edits the page's DOM to highlight`);
  }
});

test("find's key listener is registered once and stops a key it acts on before any dialog's listener", () => {
  // A dialog's Escape listener is a capture listener on window too: only being added first, and
  // stopImmediatePropagation, keep find's Escape from also closing the dialog it searched.
  const provider = sources.find((s) => s.file === path.join("find", "FindProvider.tsx")).text;
  const at = provider.indexOf('window.addEventListener("keydown", onKey, true)');
  assert.ok(at > 0, "the provider listens on window, in the capture phase");
  const effect = provider.slice(provider.lastIndexOf("useEffect(", at), provider.indexOf("]);", at) + 3);
  assert.match(effect, /\}, \[\]\);$/, "registered once: no dependency can re-register it after a dialog's");
  assert.match(effect, /e\.stopImmediatePropagation\(\)/, "a key find acts on reaches no later listener");
  assert.doesNotMatch(effect, /e\.stopPropagation\(\)/);
});
