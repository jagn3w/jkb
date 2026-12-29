//! An image dropped or pasted on a terminal (the Sessions design, "An image dropped or pasted on a
//! session reaches it by path"): main copies it into `~/.jkb/drops` and answers its path on the
//! terminal's side, quoted, a space after it, no Enter; only PNG, JPEG, GIF and WebP up to 20 MB are
//! taken; drops are swept an hour after they were made; the container binds the folder read-only at
//! the path main types; and the renderer refuses, copies and types as the design says.
//
// Bundled with esbuild, as in shell.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

import { repoFile } from "../../test-support/repo-file.mjs";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-drops-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);
const src = path.join(here, "..", "src");

// Named by the path under src/: shared/drops.ts and main/drops.ts share a basename.
async function load(entry) {
  const outfile = path.join(work, `${path.relative(src, entry).replaceAll(path.sep, "-")}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const shared = await load(path.join(src, "shared", "drops.ts"));
const drops = await load(path.join(src, "main", "drops.ts"));
const { TerminalHost } = await load(path.join(src, "main", "terminals.ts"));
const renderer = await load(path.join(src, "renderer", "src", "terminal", "drop.ts"));

const PNG = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]);
const JPEG = Uint8Array.from([0xff, 0xd8, 0xff, 0xe0, 0, 0x10]);
const GIF = new Uint8Array([...Buffer.from("GIF89a"), 1, 2]);
const WEBP = new Uint8Array([...Buffer.from("RIFF"), 0, 0, 0, 0, ...Buffer.from("WEBPVP8 ")]);
const TEXT = new Uint8Array(Buffer.from("not an image at all"));
const UUID_FILE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.(png|jpg|jpeg|gif|webp)$/;

function freshDir() {
  return fs.mkdtempSync(path.join(work, "drops-"));
}

// ---- what is taken ------------------------------------------------------------------------------

test("an image is known by its bytes, never by its name", () => {
  assert.equal(drops.sniffImage(PNG), "png");
  assert.equal(drops.sniffImage(JPEG), "jpeg");
  assert.equal(drops.sniffImage(GIF), "gif");
  assert.equal(drops.sniffImage(new Uint8Array([...Buffer.from("GIF87a")])), "gif");
  assert.equal(drops.sniffImage(WEBP), "webp");
  assert.equal(drops.sniffImage(TEXT), undefined);
  assert.equal(drops.sniffImage(new Uint8Array([...Buffer.from("RIFF"), 0, 0, 0, 0, ...Buffer.from("WAVE")])), undefined, "a RIFF that is not WebP");
  assert.equal(drops.sniffImage(new Uint8Array([0x89, 0x50])), undefined, "a truncated signature");
  assert.equal(drops.sniffImage(new Uint8Array()), undefined);
});

test("a drop keeps its own extension when it is one of its kind's, else takes the kind's", () => {
  assert.equal(drops.extensionFor("jpeg", "photo.JPEG"), "jpeg");
  assert.equal(drops.extensionFor("jpeg", "photo.jpg"), "jpg");
  assert.equal(drops.extensionFor("jpeg", "photo.png"), "jpg", "a misnamed file takes its bytes' extension");
  assert.equal(drops.extensionFor("png", "image"), "png");
  assert.equal(drops.extensionFor("png", ""), "png", "a paste has no name to keep");
  assert.equal(drops.extensionFor("webp", "a.b.webp"), "webp");
});

test("the renderer refuses what is plainly not an image this takes before reading a byte", () => {
  assert.equal(shared.dropRefusal({ type: "image/png", size: 10, name: "a.png" }), undefined);
  assert.equal(shared.dropRefusal({ type: "image/jpeg", size: shared.DROP_MAX_BYTES, name: "a.jpg" }), undefined, "20 MB exactly is taken");
  assert.match(shared.dropRefusal({ type: "image/jpeg", size: shared.DROP_MAX_BYTES + 1, name: "big.jpg" }), /"big\.jpg" is 20\.0 MB; this takes PNG, JPEG, GIF or WebP images up to 20 MB/);
  assert.match(shared.dropRefusal({ type: "application/pdf", size: 10, name: "a.pdf" }), /"a\.pdf" is not an image this takes/);
  assert.match(shared.dropRefusal({ type: "image/svg+xml", size: 10, name: "a.svg" }), /not an image this takes/, "SVG is not one of the four");
  assert.match(shared.dropRefusal({ type: "", size: 10, name: "" }), /^that is not an image/);
  assert.match(shared.dropRefusal({ type: "image/gif", size: 0, name: "a.gif" }), /is empty/);
});

// ---- the copy -----------------------------------------------------------------------------------

test("an image is copied under a random name keeping its extension, byte for byte", () => {
  const dir = path.join(freshDir(), "nested", "drops");
  const saved = drops.saveDrop(dir, PNG, "screen shot.png");
  assert.equal(saved.ok, true, saved.error);
  assert.match(saved.value, UUID_FILE);
  assert.ok(saved.value.endsWith(".png"));
  assert.deepEqual(new Uint8Array(fs.readFileSync(path.join(dir, saved.value))), PNG, "the folder is made, and the bytes are the image's");
  assert.equal(fs.statSync(path.join(dir, saved.value)).mode & 0o777, 0o600, "the operator's image is theirs alone to read");
  const again = drops.saveDrop(dir, PNG, "screen shot.png");
  assert.notEqual(again.value, saved.value, "two drops of one image are two files");
  assert.ok(drops.saveDrop(dir, Buffer.from(JPEG), "x.jpeg").value.endsWith(".jpeg"), "a Buffer is bytes too");
});

test("main refuses anything but an image this takes, of at most 20 MB, and writes nothing for it", () => {
  const dir = freshDir();
  const refused = (bytes, name, why) => {
    const r = drops.saveDrop(dir, bytes, name);
    assert.equal(r.ok, false, `${name} should be refused`);
    assert.match(r.error, why);
  };
  refused(TEXT, "notes.png", /"notes\.png" is not an image this takes \(PNG, JPEG, GIF or WebP images up to 20 MB\)/);
  refused(new Uint8Array(), "a.png", /is empty/);
  refused("a string", "a.png", /the image's bytes/);
  refused([0x89, 0x50], "a.png", /the image's bytes/);
  const big = new Uint8Array(shared.DROP_MAX_BYTES + 1);
  big.set(PNG);
  refused(big, "big.png", /"big\.png" is 20\.0 MB; this takes/);
  assert.deepEqual(fs.readdirSync(dir), [], "nothing refused reached the folder");
  const max = new Uint8Array(shared.DROP_MAX_BYTES);
  max.set(PNG);
  assert.equal(drops.saveDrop(dir, max, "max.png").ok, true, "20 MB exactly is taken");
});

test("a folder that cannot be written is said, not thrown", () => {
  const parent = freshDir();
  const blocker = path.join(parent, "file");
  fs.writeFileSync(blocker, "x");
  const r = drops.saveDrop(path.join(blocker, "drops"), PNG, "a.png");
  assert.equal(r.ok, false);
  assert.match(r.error, /could not copy the image into/);
});

// ---- the path typed in --------------------------------------------------------------------------

test("the path is typed quoted, a space after it, never Enter", () => {
  assert.equal(shared.typedPath("/Users/me/.jkb/drops/a.png"), "'/Users/me/.jkb/drops/a.png' ");
  assert.equal(shared.typedPath("/Users/o'neil/.jkb/drops/a.png"), "'/Users/o'\\''neil/.jkb/drops/a.png' ");
  assert.doesNotMatch(shared.typedPath("/a b/c.png"), /[\r\n]/);
});

test("a host terminal gets the host path; a container terminal gets the same file's container path", () => {
  assert.equal(drops.dropPath("host", "/Users/me/.jkb/drops", "x.png"), "/Users/me/.jkb/drops/x.png");
  assert.equal(drops.dropPath("container", "/Users/me/.jkb/drops", "x.png"), "/home/vscode/.jkb/drops/x.png");
});

test("dropInto copies for the terminal its window owns, and answers the text to type on its side", () => {
  const dir = freshDir();
  const targets = new Map([[1, "container"], [2, "host"]]);
  const deps = { dir, target: (owner, id) => (owner === 7 ? targets.get(id) : undefined) };

  const inContainer = drops.dropInto(deps, 7, 1, PNG, "a.png");
  assert.equal(inContainer.ok, true, inContainer.error);
  const m = /^'\/home\/vscode\/\.jkb\/drops\/([^']+)' $/.exec(inContainer.value);
  assert.ok(m, inContainer.value);
  assert.ok(fs.existsSync(path.join(dir, m[1])), "the container path names the file copied on the host");

  const onHost = drops.dropInto(deps, 7, 2, GIF, "a.gif");
  assert.equal(onHost.ok, true, onHost.error);
  assert.ok(onHost.value.startsWith(`'${dir}/`) && onHost.value.endsWith(".gif' "), onHost.value);

  const before = fs.readdirSync(dir).length;
  assert.deepEqual(drops.dropInto(deps, 8, 1, PNG, "a.png"), { ok: false, error: "no such terminal" }, "another window's terminal");
  assert.deepEqual(drops.dropInto(deps, 7, 3, PNG, "a.png"), { ok: false, error: "no such terminal" });
  assert.equal(drops.dropInto(deps, 7, 1, TEXT, "a.png").ok, false);
  assert.equal(fs.readdirSync(dir).length, before, "nothing is copied for a refusal");
});

test("TerminalHost.targetOf answers only the owning window, only while the terminal runs", () => {
  const ptys = [];
  const spawn = () => {
    let exit;
    const p = {
      pid: 4242,
      onData: () => ({ dispose() {} }),
      onExit: (l) => ((exit = l), { dispose() {} }),
      write() {},
      resize() {},
      kill() {},
      pause() {},
      resume() {},
      exit: (code) => exit({ exitCode: code }),
    };
    ptys.push(p);
    return p;
  };
  const env = {
    roots: { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/h/repos", hostReposReal: "/h/repos", hostHome: "/h" },
    docker: () => "/usr/bin/docker",
    dockerSearched: () => [],
    hostShell: "/bin/sh",
    env: {},
    isDirectory: () => true,
    run: async () => ({ code: 0, output: "" }),
    containerRunDir: "/tmp/x",
    processAlive: () => false,
    signalGroup() {},
  };
  const host = new TerminalHost(spawn, env, () => undefined, () => "tag-1");
  const c = host.open(5, { target: "container", cwd: "/home/vscode/repos", argv: [], title: "c" }, 80, 24);
  const h = host.open(5, { target: "host", cwd: "/h", argv: [], title: "h" }, 80, 24);
  assert.equal(host.targetOf(5, c.value.id), "container");
  assert.equal(host.targetOf(5, h.value.id), "host");
  assert.equal(host.targetOf(6, c.value.id), undefined, "another window's terminal");
  assert.equal(host.targetOf(5, "1"), undefined);
  ptys[0].exit(0);
  assert.equal(host.targetOf(5, c.value.id), undefined, "an ended terminal takes no drop");
});

// ---- the sweep ----------------------------------------------------------------------------------

test("drops older than an hour are swept; fresh ones and anything not a drop are kept", () => {
  const dir = freshDir();
  const now = Date.now();
  const at = (name, ageMs, body = "x") => {
    const p = path.join(dir, name);
    fs.writeFileSync(p, body);
    const t = (now - ageMs) / 1000;
    fs.utimesSync(p, t, t);
    return p;
  };
  const old = at("0f8fad5b-d9cb-469f-a165-70867728950e.png", drops.DROP_MAX_AGE_MS + 1000);
  const fresh = at("1f8fad5b-d9cb-469f-a165-70867728950e.jpg", drops.DROP_MAX_AGE_MS - 60_000);
  const notOurs = at("holiday.png", drops.DROP_MAX_AGE_MS * 10);
  const dirLike = path.join(dir, "2f8fad5b-d9cb-469f-a165-70867728950e.gif");
  fs.mkdirSync(dirLike);
  const t = (now - drops.DROP_MAX_AGE_MS * 10) / 1000;
  fs.utimesSync(dirLike, t, t);

  assert.equal(drops.sweepDrops(dir, now), 1);
  assert.equal(fs.existsSync(old), false, "an hour-old drop is gone");
  assert.equal(fs.existsSync(fresh), true, "a drop still on its way into a message is kept");
  assert.equal(fs.existsSync(notOurs), true, "a file not named as a drop is never removed");
  assert.equal(fs.existsSync(dirLike), true, "only regular files are removed");
  assert.equal(drops.sweepDrops(path.join(dir, "missing"), now), 0, "no folder: nothing was dropped");
});

test("the sweeper sweeps when it starts and on every interval after, until stopped", async () => {
  const dir = freshDir();
  let now = Date.now();
  const logged = [];
  const sweeper = new drops.DropSweeper(dir, () => now, (m) => logged.push(m));
  const name = "3f8fad5b-d9cb-469f-a165-70867728950e.webp";
  fs.writeFileSync(path.join(dir, name), "x");
  const t = (now - drops.DROP_MAX_AGE_MS - 5000) / 1000;
  fs.utimesSync(path.join(dir, name), t, t);
  sweeper.start(20);
  assert.equal(fs.existsSync(path.join(dir, name)), false, "swept at once, when the app starts");
  assert.match(logged[0], /swept 1 dropped image/);

  const later = "4f8fad5b-d9cb-469f-a165-70867728950e.png";
  fs.writeFileSync(path.join(dir, later), "x");
  now += drops.DROP_MAX_AGE_MS + 60_000;
  await new Promise((r) => setTimeout(r, 120));
  assert.equal(fs.existsSync(path.join(dir, later)), false, "and again on its interval");
  sweeper.stop();
  const kept = "5f8fad5b-d9cb-469f-a165-70867728950e.png";
  fs.writeFileSync(path.join(dir, kept), "x");
  now += drops.DROP_MAX_AGE_MS * 2;
  await new Promise((r) => setTimeout(r, 80));
  assert.equal(fs.existsSync(path.join(dir, kept)), true, "nothing sweeps once stopped");
  assert.equal(drops.DROP_SWEEP_EVERY_MS <= 10 * 60 * 1000, true, "every few minutes");
});

// ---- the container mount ------------------------------------------------------------------------

test("the container binds the host's ~/.jkb/drops read-only at the path main types", () => {
  const json = fs.readFileSync(repoFile(".container/container.json"), "utf8");
  const specs = [...json.matchAll(/"(source=[^"]*)"/g)].map((m) => m[1]);
  const spec = specs.find((s) => s.includes(`target=${shared.CONTAINER_DROPS},`) || s.endsWith(`target=${shared.CONTAINER_DROPS}`));
  assert.ok(spec, `no mount targets ${shared.CONTAINER_DROPS}: ${specs.join("\n")}`);
  const fields = new Set(spec.split(","));
  assert.ok(fields.has(`source=\${localEnv:HOME}/${shared.DROPS_IN_HOME}`), spec);
  assert.ok(fields.has("type=bind"), spec);
  assert.ok(fields.has("readonly"), `the drops mount is read-only: ${spec}`);
  const runSh = fs.readFileSync(repoFile(".container/run.sh"), "utf8");
  assert.match(runSh, /mkdir -p [^\n]*"\$HOME\/\.jkb\/drops"/, "run.sh makes the bind's source before it binds it");
});

// ---- main's handler ------------------------------------------------------------------------------

test("main's drop handler is the trusted page's, and copies through dropInto into the account's ~/.jkb/drops", () => {
  const index = fs.readFileSync(path.join(src, "main", "index.ts"), "utf8");
  const handler = /ipcMain\.handle\(BRIDGE_CHANNELS\.terminalDrop,[\s\S]*?\n {2}\}\);/.exec(index);
  assert.ok(handler, "a terminalDrop handler");
  assert.match(handler[0], /assertTrusted\(event\);\n\s*return dropInto\(/);
  assert.match(handler[0], /terminals\.targetOf\(owner, tid\)/);
  assert.match(index, /const dropsDir = join\(accountHome\(\), DROPS_IN_HOME\);/);
  assert.match(index, /dropSweeper\.start\(\);/);
  assert.match(index, /dropSweeper\.stop\(\);/);
  const preload = fs.readFileSync(path.join(src, "preload", "index.ts"), "utf8");
  assert.match(preload, /drop: \(id, bytes, name\) => ipcRenderer\.invoke\(BRIDGE_CHANNELS\.terminalDrop, id, bytes, name\)/);
});

// ---- the renderer --------------------------------------------------------------------------------

function file(name, type, bytes) {
  return { name, type, size: bytes.length, arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.length) };
}

function carried(files, { types = files.length > 0 ? ["Files"] : ["text/plain"], items } = {}) {
  return { types, files: { length: files.length, item: (i) => files[i] ?? null }, ...(items === undefined ? {} : { items }) };
}

test("a drag carrying files is a drop; text and links are not", () => {
  assert.equal(renderer.carriesFiles({ types: ["Files"] }), true);
  assert.equal(renderer.carriesFiles({ types: ["text/plain", "text/uri-list"] }), false);
  assert.equal(renderer.carriesFiles(null), false);
});

test("the files a drop or a paste carries: its files, else its file items (a pasted screenshot)", () => {
  const a = file("a.png", "image/png", PNG);
  assert.deepEqual(renderer.filesOf(carried([a])), [a]);
  const shot = file("image.png", "image/png", PNG);
  const items = { length: 2, 0: { kind: "string", getAsFile: () => null }, 1: { kind: "file", getAsFile: () => shot } };
  assert.deepEqual(renderer.filesOf(carried([], { types: ["Files"], items })), [shot]);
  assert.deepEqual(renderer.filesOf(carried([], { types: ["text/plain"], items: { length: 1, 0: { kind: "string", getAsFile: () => null } } })), [], "text is xterm's own paste");
  assert.deepEqual(renderer.filesOf(null), []);
});

test("a paste hands over an image only when it holds no plain text; text stays xterm's paste", () => {
  const shot = file("image.png", "image/png", PNG);
  assert.deepEqual(renderer.pastedFiles(carried([shot], { types: ["Files"] })), [shot], "a screenshot");
  assert.deepEqual(renderer.pastedFiles(carried([shot], { types: ["text/html", "Files"] })), [shot], "an image copied from a browser");
  assert.deepEqual(
    renderer.pastedFiles(carried([shot], { types: ["text/plain", "text/html", "Files"] })),
    [],
    "spreadsheet cells carry a picture of themselves too: the paste is their text",
  );
  assert.deepEqual(renderer.pastedFiles(carried([], { types: ["text/plain"] })), []);
  assert.deepEqual(renderer.pastedFiles(null), []);
});

function target({ id, answer } = { id: 3 }) {
  const seen = { notes: [], pasted: [], dropped: [] };
  let current = id;
  return {
    seen,
    set: (v) => (current = v),
    t: {
      id: () => current,
      drop: async (tid, bytes, name) => {
        seen.dropped.push({ tid, bytes: [...bytes], name });
        return answer ? answer(tid, bytes, name) : { ok: true, value: `'/home/vscode/.jkb/drops/${name}' ` };
      },
      paste: (text) => seen.pasted.push(text),
      note: (text) => seen.notes.push(text),
    },
  };
}

test("each image is copied and its path typed in; what is refused is noted at the terminal, and the rest still go", async () => {
  const { seen, t } = target({ id: 3 });
  await renderer.takeFiles(
    [file("a.png", "image/png", PNG), file("doc.pdf", "application/pdf", TEXT), file("b.jpg", "image/jpeg", JPEG)],
    t,
  );
  assert.deepEqual(seen.dropped.map((d) => d.name), ["a.png", "b.jpg"], "the PDF is never read or sent");
  assert.deepEqual(seen.dropped[0].bytes, [...PNG], "the bytes main gets are the file's");
  assert.deepEqual(seen.pasted, ["'/home/vscode/.jkb/drops/a.png' ", "'/home/vscode/.jkb/drops/b.jpg' "]);
  assert.equal(seen.notes.length, 1);
  assert.match(seen.notes[0], /^\["doc\.pdf" is not an image this takes/);
});

test("a file over 20 MB is refused before it is read", async () => {
  const { seen, t } = target({ id: 3 });
  let read = false;
  const big = { name: "big.png", type: "image/png", size: 21 * 1024 * 1024, arrayBuffer: async () => ((read = true), new ArrayBuffer(0)) };
  await renderer.takeFiles([big], t);
  assert.equal(read, false);
  assert.equal(seen.dropped.length, 0);
  assert.match(seen.notes[0], /"big\.png" is 21\.0 MB/);
});

test("main's refusal, or a failed call, is noted; nothing is typed", async () => {
  const refusing = target({ id: 3, answer: () => ({ ok: false, error: '"x.png" is not an image this takes' }) });
  await renderer.takeFiles([file("x.png", "image/png", TEXT)], refusing.t);
  assert.deepEqual(refusing.seen.pasted, []);
  assert.deepEqual(refusing.seen.notes, ['["x.png" is not an image this takes]']);

  const throwing = target({ id: 3, answer: () => Promise.reject(new Error("bridge call refused")) });
  await renderer.takeFiles([file("a.png", "image/png", PNG)], throwing.t);
  assert.deepEqual(throwing.seen.pasted, []);
  assert.deepEqual(throwing.seen.notes, ["[bridge call refused]"]);
});

test("a path is typed only into the program it was copied for", async () => {
  const { seen, t, set } = target({ id: 3, answer: () => (set(4), { ok: true, value: "'/p.png' " }) });
  await renderer.takeFiles([file("a.png", "image/png", PNG)], t);
  assert.deepEqual(seen.pasted, [], "the program was replaced while the copy was made");

  const idle = target({ id: undefined });
  await renderer.takeFiles([file("a.png", "image/png", PNG)], idle.t);
  assert.equal(idle.seen.dropped.length, 0);
  assert.deepEqual(idle.seen.notes, ["[nothing runs here to take the image]"]);
});

test("a file dropped where nothing took it is refused, so the window never navigates to it", () => {
  const listeners = {};
  renderer.guardFileDrops({ addEventListener: (type, l) => (listeners[type] = l) });
  const event = (types, defaultPrevented = false) => {
    const e = { dataTransfer: { types, dropEffect: "copy" }, defaultPrevented, prevented: false, preventDefault() { this.prevented = true; } };
    return e;
  };
  const over = event(["Files"]);
  listeners.dragover(over);
  assert.equal(over.prevented, true);
  assert.equal(over.dataTransfer.dropEffect, "none", "the operator sees the drop is not allowed here");
  const taken = event(["Files"], true);
  listeners.dragover(taken);
  assert.equal(taken.dataTransfer.dropEffect, "copy", "a terminal that took the drag keeps its copy cursor");
  const drop = event(["Files"]);
  listeners.drop(drop);
  assert.equal(drop.prevented, true, "a file drop never reaches the window's default, a navigation");
  const text = event(["text/plain"]);
  listeners.dragover(text);
  listeners.drop(text);
  assert.equal(text.prevented, false, "dragging text is left to the page");
});
