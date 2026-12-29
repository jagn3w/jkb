//! The environment every Electron smoke launches the app with (electron-harness.mjs's `appEnv`): the
//! XDG base directories are under the launch's own HOME, whatever the runner set. GitHub's Ubuntu
//! runners set XDG_CONFIG_HOME, so the smokes of one CI job shared one Electron profile, and the
//! requests smoke read an earlier launch's record of what the operator had opened. The launch itself
//! checks the profile the app reports (Linux); this pins the rule without Electron.

import assert from "node:assert/strict";
import * as path from "node:path";
import test from "node:test";

import { appEnv, XDG_UNDER_HOME } from "./electron-harness.mjs";

test("a launch's XDG base directories are under its HOME, overriding the runner's", () => {
  const home = path.join(path.sep, "scratch", "home");
  const env = appEnv({ HOME: home, PATH: "/bin", XDG_CONFIG_HOME: "/home/runner/.config", XDG_CACHE_HOME: "/home/runner/.cache", XDG_RUNTIME_DIR: "/run/user/1001" });
  assert.equal(env.XDG_CONFIG_HOME, path.join(home, ".config"), "Electron's profile, localStorage among it");
  assert.equal(env.XDG_CACHE_HOME, path.join(home, ".cache"));
  assert.equal(env.XDG_DATA_HOME, path.join(home, ".local", "share"));
  assert.equal(env.XDG_STATE_HOME, path.join(home, ".local", "state"));
  for (const name of Object.keys(XDG_UNDER_HOME)) assert.ok(env[name].startsWith(home + path.sep), `${name} is under HOME`);
  assert.equal(env.PATH, "/bin", "the rest is passed as given");
  assert.equal(env.XDG_RUNTIME_DIR, "/run/user/1001", "the runtime directory is the session's, not a profile");
});

test("a launch without a HOME of its own is refused", () => {
  assert.throws(() => appEnv({ PATH: "/bin" }), /a HOME of its own/);
  assert.throws(() => appEnv({ HOME: "relative/home" }), /a HOME of its own/);
});
