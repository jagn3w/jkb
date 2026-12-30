//! The app's own preferences in main, without a window (the Code Factory design, "Appearance: the
//! app's own preferences"): the defaults; a field the file gets wrong (an unknown scheme, a volume out
//! of range, a corrupt file) reads as the default for that field, never an error; a change names only
//! what it changes; and a write is atomic, a temporary file renamed over the old one. Then source
//! checks of the wiring: the scheme set before the first window, the menu item and its accelerator,
//! the three channels in the bridge, the preload and main, and autoplay for an alert's sound.
//
// main/appearance.ts imports no Electron, so it is bundled with esbuild and run in node.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as path from "node:path";
import test from "node:test";

import * as esbuild from "esbuild";

import { bundleDir } from "./bundle-dir.mjs";

const here = import.meta.dirname;
const { dir: work, guard } = bundleDir("jkb-app-appearance-");
const require = createRequire(import.meta.url);

const load = guard(async (entry) => {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
});

const src = path.join(here, "..", "src");
const a = await load(path.join(src, "main", "appearance.ts"));
const read = (...p) => fs.readFileSync(path.join(src, ...p), "utf8");

const DEFAULT = { scheme: "system", motion: "system", sound: { on: false, volume: 0.5 } };
let n = 0;
const fresh = () => {
  const dir = path.join(work, `profile-${++n}`);
  fs.mkdirSync(dir, { recursive: true });
  return path.join(dir, a.APPEARANCE_FILE);
};

test("the defaults: follow the system for scheme and motion, and no sound at half volume", () => {
  assert.deepEqual(a.DEFAULT_APPEARANCE, DEFAULT);
  assert.deepEqual(a.loadAppearance(fresh()), DEFAULT, "no file: the defaults");
});

test("each field the file gets wrong reads as that field's default, and the rest are kept", () => {
  assert.deepEqual(a.validate({ scheme: "sepia", motion: "off", sound: { on: true, volume: 0.3 } }), { ...DEFAULT, motion: "off", sound: { on: true, volume: 0.3 } });
  assert.deepEqual(a.validate({ scheme: "dark", motion: "wobbly" }), { ...DEFAULT, scheme: "dark" });
  assert.equal(a.validate({ sound: { on: true, volume: 7 } }).sound.volume, 1, "a volume over 1 is 1");
  assert.equal(a.validate({ sound: { on: true, volume: -2 } }).sound.volume, 0, "under 0 is 0");
  assert.equal(a.validate({ sound: { on: "yes", volume: "loud" } }).sound.on, false);
  assert.equal(a.validate({ sound: { volume: Number.NaN } }).sound.volume, 0.5);
  for (const raw of [null, 3, "dark", [], undefined]) assert.deepEqual(a.validate(raw), DEFAULT, JSON.stringify(raw));
});

test("a corrupt file reads as the defaults, is no error, and is left for the next write to replace", () => {
  const file = fresh();
  fs.writeFileSync(file, "{ not json");
  assert.deepEqual(a.loadAppearance(file), DEFAULT);
  assert.equal(fs.readFileSync(file, "utf8"), "{ not json", "the bad file is left as it was");
  const store = new a.AppearanceStore(file);
  store.set({ scheme: "dark" });
  assert.deepEqual(JSON.parse(fs.readFileSync(file, "utf8")), { ...DEFAULT, scheme: "dark" });
});

test("a change names only what it changes, is saved, read back, and told", () => {
  const file = fresh();
  const told = [];
  const store = new a.AppearanceStore(file, (v) => told.push(v));
  store.set({ sound: { on: true } });
  store.set({ sound: { volume: 0.8 }, motion: "reduced" });
  const want = { scheme: "system", motion: "reduced", sound: { on: true, volume: 0.8 } };
  assert.deepEqual(store.get(), want);
  assert.deepEqual(told.at(-1), want);
  assert.equal(told.length, 2);
  assert.deepEqual(new a.AppearanceStore(file).get(), want, "a relaunch reads the same");
  store.set({ scheme: "nope", motion: 4 });
  assert.deepEqual(store.get(), want, "a patch of bad values changes nothing");
  store.set("dark");
  assert.deepEqual(store.get(), want, "nor does a patch that is no object");
});

test("a write is atomic: a temporary file beside it, renamed over it, none left behind", () => {
  const file = fresh();
  const renames = [];
  // The bundle calls node:fs's renameSync through the module object `require` answers, which this
  // patch reaches (an ESM namespace cannot be assigned to).
  const cjsFs = require("node:fs");
  const orig = cjsFs.renameSync;
  cjsFs.renameSync = (from, to) => {
    renames.push([from, to, fs.existsSync(from)]);
    return orig(from, to);
  };
  try {
    a.saveAppearance(file, { ...DEFAULT, scheme: "light" });
  } finally {
    cjsFs.renameSync = orig;
  }
  assert.equal(renames.length, 1, "one rename");
  const [from, to, existed] = renames[0];
  assert.equal(to, file);
  assert.equal(path.dirname(from), path.dirname(file), "the temporary file is beside it, on the same file system");
  assert.ok(existed, "written in full before the rename");
  assert.deepEqual(fs.readdirSync(path.dirname(file)), [a.APPEARANCE_FILE], "nothing else left");
  assert.equal(JSON.parse(fs.readFileSync(file, "utf8")).scheme, "light");
});

test("main sets the scheme before the first window, and on every change; the menu opens the dialog", () => {
  const main = read("main", "index.ts");
  const ready = main.slice(main.indexOf("void app.whenReady().then(() => {"));
  assert.ok(ready.indexOf("applyScheme(appearance.get())") < ready.indexOf("createWindow()"), "the scheme before createWindow");
  assert.match(main, /nativeTheme\.themeSource = value\.scheme;/);
  assert.match(main, /label: "Appearance…", accelerator: "CmdOrCtrl\+,"/);
  assert.match(main, /webContents\.send\(BRIDGE_CHANNELS\.appearanceOpen\)/);
  assert.match(main, /autoplayPolicy: "no-user-gesture-required"/);
  for (const ch of ["appearanceGet", "appearanceSet"]) {
    assert.match(main, new RegExp(`ipcMain\\.handle\\(BRIDGE_CHANNELS\\.${ch}, \\(event[^)]*\\)[^{]*\\{\\s*assertTrusted\\(event\\);`), `${ch}: handled, from the app's own page only`);
  }
  assert.match(main, /webContents\.send\(BRIDGE_CHANNELS\.appearanceChanged, value\)/, "a change is told to every window");
  const bridge = read("shared", "bridge.ts");
  for (const [k, v] of Object.entries({ appearanceGet: "jkb:appearance:get", appearanceSet: "jkb:appearance:set", appearanceChanged: "jkb:appearance:changed", appearanceOpen: "jkb:appearance:open" })) {
    assert.match(bridge, new RegExp(`${k}: "${v}"`));
  }
  const preload = read("preload", "index.ts");
  for (const ch of ["appearanceGet", "appearanceSet", "appearanceChanged", "appearanceOpen"]) assert.match(preload, new RegExp(`BRIDGE_CHANNELS\\.${ch}\\b`), `the preload uses ${ch}`);
});
