//! The one way a ui test reads a file outside ui/: `repoFile(rel)`, for a repo-relative path listed
//! in ui/fast-tier-inputs. scripts/check.sh reads the same list, so its fast tier runs the ui step
//! when a listed file changes: a ui test reading a file the list does not name would be skipped by
//! a change to that file alone, which is how a ui test came to fail first in the merge queue.
//! ui/core/test/repo-reads.test.mjs refuses any read outside ui/ that does not come through here.
//!
//! A Rust source is never one: a Rust value the ui copies is generated into
//! ui/core/src/generated/wire.ts, and a struct's shape is a wire fixture a Rust test writes.

import * as fs from "node:fs";
import * as path from "node:path";

const ui = path.join(import.meta.dirname, "..");
const root = path.dirname(ui);

/** ui/fast-tier-inputs, absolute. */
export const INPUTS_FILE = path.join(ui, "fast-tier-inputs");

/** The paths ui/fast-tier-inputs lists: one per line, blank lines and `#` comments skipped. */
export function listedInputs() {
  return fs
    .readFileSync(INPUTS_FILE, "utf8")
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line !== "" && !line.startsWith("#"));
}

/** The absolute path of `rel`, a repo-relative path ui/fast-tier-inputs lists; throws otherwise. */
export function repoFile(rel) {
  if (rel.endsWith(".rs")) {
    throw new Error(`${rel} is a Rust source: generate the value into ui/core/src/generated/wire.ts, or hold its shape in a wire fixture`);
  }
  if (!listedInputs().includes(rel)) {
    throw new Error(`${rel} is not listed in ui/fast-tier-inputs: list it there, so the fast tier runs the ui step when it changes`);
  }
  return path.join(root, rel);
}
