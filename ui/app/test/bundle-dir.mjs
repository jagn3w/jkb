// A test file's bundle directory, and the teardown that removes it only once no load still writes
// or reads there.
//
// node:test runs a file's after() as soon as every test registered SO FAR has finished. A
// module-level `await load(...)` placed after a test() therefore lets the teardown run mid-load: it
// removed the directory between a bundle's write and its require ("Cannot find module …cjs",
// reported as asynchronous activity after the test ended), and the later loads silently recreated
// and leaked it. So a file's module-level loads go before its first test(), and the loader that
// `bundleDir` guards makes a misplaced one fail every run instead of flaking: the teardown waits for
// every load in flight and then fails the file, naming them, and a load started after it throws.

import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { after } from "node:test";

/**
 * Makes a temporary directory named `prefix…` and registers its teardown. Returns the directory and
 * `guard(load)`, which wraps an async loader so the teardown waits for its calls and refuses any
 * made after it.
 */
export function bundleDir(prefix) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  const loading = new Map();
  let tornDown = false;
  after(async () => {
    tornDown = true;
    // A test awaits its own loads, so one still in flight here is a module-level load after a
    // test(): wait it out before removing the directory, then fail the file, naming it.
    const late = [...loading.values()];
    await Promise.allSettled(loading.keys());
    fs.rmSync(dir, { recursive: true, force: true });
    if (late.length > 0) throw new Error(`the teardown ran while ${late.join(", ")} still loaded: module-level loads go before the first test()`);
  });
  const guard =
    (load) =>
    (...args) => {
      if (tornDown) throw new Error(`load(${args[0]}) after the teardown: module-level loads go before the first test()`);
      const loaded = load(...args);
      loading.set(loaded, String(args[0]));
      return loaded.finally(() => loading.delete(loaded));
    };
  return { dir, guard };
}
