//! No ui code reads a file outside ui/ except through ui/test-support/repo-file.mjs's repoFile(),
//! which takes only paths ui/fast-tier-inputs lists, and never a Rust source. scripts/check.sh's
//! fast tier runs the ui step when ui/ or a listed file changes; a ui test reading any other file
//! outside ui/ is skipped by a change to that file alone, which is how a Rust-only change once
//! broke a ui test that only the merge queue ran. This runs whenever ui/ changes, which is exactly
//! when a new reader can appear: a Rust-only change cannot add one.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { INPUTS_FILE, listedInputs, repoFile } from "../../test-support/repo-file.mjs";

const ui = path.join(import.meta.dirname, "..", "..");
const root = path.dirname(ui);
const SKIPPED_DIRS = new Set(["node_modules", "dist", "out"]);
const THIS_FILE = path.relative(ui, import.meta.filename);
const HELPER = path.join("test-support", "repo-file.mjs");

/** Every *.mjs, *.ts and *.tsx under `dir`, by path relative to ui/. */
function sources(dir) {
  const out = [];
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (!SKIPPED_DIRS.has(entry.name)) out.push(...sources(p));
    } else if (/\.(mjs|ts|tsx)$/.test(entry.name)) {
      out.push(path.relative(ui, p));
    }
  }
  return out;
}

/** ui/<package>/test and ui/<package>/src, for each package directory. */
function scanned() {
  const files = [];
  for (const pkg of fs.readdirSync(ui, { withFileTypes: true })) {
    if (!pkg.isDirectory() || SKIPPED_DIRS.has(pkg.name)) continue;
    for (const sub of ["test", "src"]) files.push(...sources(path.join(ui, pkg.name, sub)));
  }
  return files;
}

// Built from parts, so this file's own text does not match it.
const DOT = String.raw`["']\.\.["']`;
const UP_THREE = new RegExp(`${DOT}\\s*,\\s*${DOT}\\s*,\\s*${DOT}`);

/** The argument text of each `readFileSync(...)` call in `text`, parentheses balanced. */
function readArgs(text) {
  const out = [];
  const call = "readFileSync(";
  for (let at = text.indexOf(call); at !== -1; at = text.indexOf(call, at + 1)) {
    let depth = 1;
    let i = at + call.length;
    while (i < text.length && depth > 0) {
      if (text[i] === "(") depth++;
      else if (text[i] === ")") depth--;
      i++;
    }
    out.push(text.slice(at + call.length, i - 1));
  }
  return out;
}

/** Why `text` reads outside ui/ on its own, or nothing. */
function faults(text) {
  const found = [];
  if (UP_THREE.test(text)) found.push("joins three `..` to reach the repository root");
  for (const args of readArgs(text)) {
    if (/\bcrates\b/.test(args)) found.push(`reads a crates/ path: readFileSync(${args.replace(/\s+/g, " ").slice(0, 120)})`);
  }
  return found;
}

test("the guard sees a raw read of a Rust source, and a walk up to the repository root", () => {
  assert.notDeepEqual(faults(`fs.readFileSync(path.join(crates, "jkb-api", "src", "lib.rs"), "utf8")`), []);
  assert.notDeepEqual(faults(`fs.readFileSync(\n  path.join(here, "x", "crates", "a.rs"),\n  "utf8",\n)`), []);
  assert.notDeepEqual(faults(["path.join(here, ", '"..", ', '"..", ', '"..")'].join("")), []);
  assert.notDeepEqual(faults(["path.join(here, ", "'..', ", "'..', ", "'..')"].join("")), []);
  assert.deepEqual(faults(`fs.readFileSync(path.join(here, "..", "src", "x.ts"), "utf8")`), []);
  assert.deepEqual(faults(`fs.readFileSync(repoFile(PACKAGED_FILE), "utf8")`), []);
});

test("no ui code reads outside ui/ but through repoFile()", () => {
  const files = scanned();
  assert.ok(files.length > 100, `only ${files.length} files scanned: the walk is broken`);
  assert.ok(files.includes(THIS_FILE), "the walk reaches ui/core/test");
  const bad = [];
  for (const file of files) {
    if (file === THIS_FILE || file === HELPER) continue;
    for (const why of faults(fs.readFileSync(path.join(ui, file), "utf8"))) bad.push(`${file}: ${why}`);
  }
  assert.deepEqual(bad, [], "read it through repoFile() from ui/test-support/repo-file.mjs, listing it in ui/fast-tier-inputs");
});

test("ui/fast-tier-inputs lists files that exist, and no Rust source", () => {
  const listed = listedInputs();
  assert.ok(listed.length > 0, `${INPUTS_FILE} lists nothing`);
  for (const rel of listed) {
    assert.equal(rel.endsWith(".rs"), false, `${rel}: a Rust value is generated into src/generated/wire.ts instead`);
    assert.equal(path.isAbsolute(rel) || rel.split("/").includes(".."), false, `${rel} is not a plain repo-relative path`);
    assert.ok(fs.statSync(path.join(root, rel)).isFile(), `${rel} is not a file`);
    assert.equal(repoFile(rel), path.join(root, rel));
  }
  assert.throws(() => repoFile("crates/jkb-api/src/lib.rs"), /Rust source/);
  assert.throws(() => repoFile("scripts/check.sh"), /not listed in ui\/fast-tier-inputs/);
});
