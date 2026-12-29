//! A pull request number recorded before the repository moved to a new GitHub repository (whose
//! numbers start again at 1) is drawn as `PR #5 (old repository)`, explained on hover and never a
//! link; and every pane that shows a task's recorded pull request draws it through `PrLabel`, so none
//! prints a bare old number a reader would follow into the new repository.
//
// Bundled with esbuild and rendered to a string with react-dom/server, as in approved.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-old-pr-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry, contents) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({
    stdin: { contents, resolveDir: path.dirname(entry), loader: "tsx" },
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  return require(outfile);
}

const src = path.join(here, "..", "src", "renderer", "src");
const read = (...p) => fs.readFileSync(path.join(src, ...p), "utf8");

test("an old repository's number is marked, explained and never a link; this repository's is plain", async () => {
  const { render } = await load(
    path.join(src, "old-pr-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { PrLabel } from "./PrLabel";
     export const render = (pr, old) => renderToString(<PrLabel pr={pr} oldRepository={old} />).replaceAll("<!-- -->", "");`,
  );
  const old = render(5, true);
  assert.match(old, /PR #5 \(old repository\)/);
  assert.doesNotMatch(old, /<a[\s>]|href=/, "an old number is never a link");
  assert.match(old, /new GitHub repository/, "its hover says whose number it is");
  const now = render(7, false);
  assert.equal(now, "PR #7");
});

test("the task and timeline panes draw a recorded pull request through PrLabel", () => {
  const task = read("design", "TaskPane.tsx");
  assert.match(task, /<PrLabel pr=\{t\.pr\} oldRepository=\{t\.old_repository\} \/>/);
  assert.doesNotMatch(task, /PR #\{t\.pr\}/, "no bare number");
  const timeline = read("executions", "TimelinePane.tsx");
  assert.match(timeline, /<PrLabel pr=\{t\.landing\.pr\} oldRepository=\{t\.landing\.pr_old_repository\} \/>/);
  assert.doesNotMatch(timeline, /PR #\$\{t\.landing\.pr\}/, "no bare number");
});
