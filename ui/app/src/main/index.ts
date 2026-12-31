//! The main process: windows, the bridge's handlers, and the one `jkb serve` client (D53.1).
//
// The process split is a security boundary. The renderer runs with no Node
// (`contextIsolation`, `sandbox`, no `nodeIntegration`), may not navigate or open windows, and
// reaches main only through the named bridge calls — each checked to come from the top frame of
// a window this process created, showing the app's own page. The daemon's token is read and held
// here and never crosses; so are the integrated terminal's PTYs (`terminals.ts`), whose output is
// the only thing about them that does.
//
// It runs from the installed copy (D53.3): a packaged app, built from a host-side clean clone of
// `origin/main` and updated from the menu (*jkb ▸ Update from main…*, `update.ts`). Run from anywhere
// else — a checkout's `out/`, or a package left in a checkout's `dist/` — it refuses unless
// `JKB_APP_FROM_CHECKOUT=1` says that is deliberate.

import { realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  BUILD_EXIT,
  APP_SRC_IN_HOME,
  DEFAULT_DAEMON_ADDR,
  REMOTE_VAR,
  TOKEN_FILE_VAR,
  daemonUrl,
  failed,
  portOf,
  rendererOp,
  tokenPath,
  updateSummary,
  type OpRequest,
} from "@jkb/core";
import {
  BrowserWindow,
  Menu,
  app,
  crashReporter,
  dialog,
  ipcMain,
  nativeTheme,
  shell,
  webContents,
  type IpcMainEvent,
  type IpcMainInvokeEvent,
  type MenuItemConstructorOptions,
  type MessageBoxOptions,
  type MessageBoxReturnValue,
} from "electron";
import type * as NodePty from "node-pty";

import { BRIDGE_CHANNELS, type AppInfo, type Appearance } from "../shared/bridge";
import { DROPS_IN_HOME } from "../shared/drops";
import type { TerminalEnd, TerminalResult, TerminalRoots } from "../shared/terminal";
import { APPEARANCE_FILE, AppearanceStore } from "./appearance";
import type { CloseQuestion } from "./closeGuard";
import { TerminalExits, viewMenu } from "./sessionEnds";
import { ContainerKit, machineKit } from "./container";
import { ContainerRuns } from "./containerRuns";
import { crashDumpsDir, startCrashDumps } from "./crashDumps";
import { DaemonClient } from "./daemon";
import { DesignFeeds } from "./designFeeds";
import { DropSweeper, dropInto } from "./drops";
import { ExecFeed } from "./execFeed";
import { FloorFeed, floorAsk } from "./floorFeed";
import { PreviewPrefetcher } from "./execPrefetch";
import { ExecRunner, bootId, machineBase, machineDiff, machineFindProgram, machinePin, machinePinCommit, readFullLog, readProgramFile } from "./execRun";
import { SessionSweeper } from "./sessionSweep";
import { rendererSource } from "./devRenderer";
import { BranchReads, machineBranchesGit } from "./branchReads";
import { CodeReads, fileAtCommit, listCodeDir, machineCodeGit, readCodeFile } from "./codeReads";
import { gitPlace } from "./gitPlace";
import { NotifyFeed } from "./notifyFeed";
import { PreviewHost, machinePreviews } from "./previews";
import { TerminalHost, accountHome, loginShellFor, machineEnvironment, machineRoots, type SpawnPty } from "./terminals";
import { AppUpdater, builtCommit, machineRunner, machineStarter, startupRefusal } from "./update";

// Crash dumps for the Electron smokes (`crashDumps.ts`): started first, before the app is ready, so
// every process it starts is covered. Nothing unless the harness asked, and never in a packaged app.
const crashDumps = crashDumpsDir(app.isPackaged, process.env);
if (crashDumps !== undefined) startCrashDumps(app, crashReporter, crashDumps, (line) => process.stderr.write(`${line}\n`));

/**
 * Where the page comes from: the built file, or — from `pnpm run dev` only, and only on loopback —
 * the dev server `electron-vite dev` names (`devRenderer.ts`). Never a dev server in a packaged app.
 */
const rendererFrom = rendererSource(app.isPackaged, process.env);

/**
 * Why this process may not run — it is not the installed copy (`startupRefusal`: packaged, and its
 * executable, links resolved, is the one install-app.sh installs), and nobody said that was
 * deliberate; or it was pointed at a renderer it will not load — or `undefined`.
 */
const refusal =
  startupRefusal({ isPackaged: app.isPackaged, exe: app.getPath("exe"), platform: process.platform, home: accountHome(), env: process.env }) ??
  (rendererFrom.kind === "refused" ? rendererFrom.reason : undefined);

/** The dev server's page, when that is where the page comes from. */
const DEV_RENDERER_URL = rendererFrom.kind === "dev" ? rendererFrom.url : undefined;
const RENDERER_FILE = join(__dirname, "../renderer/index.html");

/**
 * The app's own preferences (*jkb ▸ Appearance…*, `appearance.ts`), per machine in userData. A change
 * sets the scheme for every window at once (`nativeTheme.themeSource`, which `prefers-color-scheme`
 * and `shouldUseDarkColors` follow) and is told to each of them.
 */
const appearance = new AppearanceStore(join(app.getPath("userData"), APPEARANCE_FILE), (value) => {
  applyScheme(value);
  for (const w of BrowserWindow.getAllWindows()) {
    if (!w.webContents.isDestroyed()) w.webContents.send(BRIDGE_CHANNELS.appearanceChanged, value);
  }
});

/** Set the colour scheme every window draws in. */
function applyScheme(value: Appearance): void {
  nativeTheme.themeSource = value.scheme;
}

const url = daemonUrl(process.env[REMOTE_VAR]);
const tokenFile = process.env[TOKEN_FILE_VAR]?.trim() || tokenPath(homedir(), portOf(url));
const daemon = new DaemonClient({ url, tokenFile, trustedRoot: homedir() });

/**
 * Where terminals run (`machineRoots`): the container `.container/run.sh` starts and the repos
 * mount, both spellings of the host's side resolved once, here.
 */
const terminalRoots: TerminalRoots = machineRoots(homedir(), process.env);

/**
 * `node-pty`, loaded on the first terminal rather than at startup: it is a native module, and a
 * build that cannot load it should lose its terminals, not its window.
 */
let ptyModule: typeof NodePty | undefined;
const spawnPty: SpawnPty = (file, args, options) => {
  ptyModule ??= require("node-pty") as typeof NodePty;
  return ptyModule.spawn(file, args, options);
};

const terminalEnvironment = machineEnvironment(terminalRoots, process.env, loginShellFor(app.isPackaged, process.env));

const terminals = new TerminalHost(
  spawnPty,
  terminalEnvironment,
  (owner, event) => {
    const contents = webContents.fromId(owner);
    if (contents !== undefined && !contents.isDestroyed()) contents.send(BRIDGE_CHANNELS.terminalEvent, event);
  },
);

/**
 * Where an image dropped or pasted on a terminal is copied (`drops.ts`): `~/.jkb/drops` under the
 * ACCOUNT's home, the folder `run.sh` binds into the container read-only. Swept of drops older than
 * an hour when the app starts and every few minutes after.
 */
const dropsDir = join(accountHome(), DROPS_IN_HOME);
const dropSweeper = new DropSweeper(dropsDir, Date.now, (message) => process.stderr.write(`code-factory: ${message}\n`));

/** The installed container kit (D53.8), under the ACCOUNT's home (`accountHome`). */
const containerKit = new ContainerKit(machineKit(accountHome(), process.env));

/**
 * The installed copy's clean clone and its builder, under the same account home as the kit (D53.3).
 * It is told what is running — this executable, and the commit built into `out/` (this file is
 * `out/main/index.js`) — and updates only the installed copy.
 */
const updater = new AppUpdater(accountHome(), machineRunner(accountHome(), process.env), machineStarter(accountHome(), process.env), {
  exe: app.getPath("exe"),
  platform: process.platform,
  commit: builtCommit(join(__dirname, "..")),
});

/**
 * The Code tab's git reads, by the host's own jkb: the default branch verified as a run request's
 * base is (`jkb exec base`, the clean clone consulted when the remote cannot be asked), and the
 * clean clone offered as a source of the base's objects.
 */
const codeReads = new CodeReads(
  machineCodeGit(
    accountHome(),
    machineRunner(accountHome(), process.env),
    join(accountHome(), APP_SRC_IN_HOME),
    machineBase(accountHome(), machineRunner(accountHome(), process.env), join(accountHome(), APP_SRC_IN_HOME)),
  ),
  terminalRoots,
);

/** The Work tab's staging-branch facts, by the host's own jkb (`jkb code branches`), cached by ref. */
const branchReads = new BranchReads(machineBranchesGit(accountHome(), machineRunner(accountHome(), process.env)), terminalRoots);

/**
 * Run requests (the Executions design): main reads the request, recomputes its pin with the host's
 * own jkb (`~/.cargo/bin/jkb` under the ACCOUNT's home, run with git's repository selection scrubbed),
 * begins it, and runs it headless, once. The renderer only names an id.
 */
const execRunner = new ExecRunner({
  op: (request) => daemon.op(request),
  pin: machinePin(accountHome(), machineRunner(accountHome(), process.env)),
  // The base is verified on the host: `git ls-remote` on the audited remote URL, else Code Factory's
  // own clean clone — never the request repository's `origin/main`, which the container can write.
  // The prefetch asks it `--offline` (no network); opening the review asks it live, as before.
  base: machineBase(accountHome(), machineRunner(accountHome(), process.env), join(accountHome(), APP_SRC_IN_HOME)),
  diff: machineDiff(accountHome(), machineRunner(accountHome(), process.env), join(accountHome(), APP_SRC_IN_HOME)),
  // A chain's `base` step: pinned to a clean checkout of the verified base, its program read from it.
  pinCommit: machinePinCommit(accountHome(), machineRunner(accountHome(), process.env), join(accountHome(), APP_SRC_IN_HOME)),
  fileAt: (hostDir, path, sha) => fileAtCommit(codeReads, hostDir, path, sha),
  readProgram: readProgramFile,
  roots: terminalRoots,
  isDirectory: (p) => terminalEnvironment.isDirectory(p),
  realpath: (p) => {
    try {
      return realpathSync.native(p);
    } catch {
      return undefined;
    }
  },
  identity: (p) => {
    try {
      const st = statSync(p, { bigint: true });
      return { dev: st.dev.toString(), ino: st.ino.toString() };
    } catch {
      return undefined;
    }
  },
  findHostProgram: machineFindProgram(accountHome()),
  docker: () => terminalEnvironment.docker(),
  runHeadless: (spec, run) => terminals.runHeadless(spec, run),
  processAlive: (pid) => terminalEnvironment.processAlive(pid),
  pid: process.pid,
  boot: bootId(),
  home: accountHome(),
  log: (message) => process.stderr.write(`code-factory: ${message}\n`),
});

/**
 * The container's session sweep (`jkb notify sweep`), run headless in the container on the run
 * requests' path: each time the container is seen coming up (`SessionSweeper.watch`), and on the
 * Sessions tab's *Check again*. Every window hears the first kind, and re-reads.
 */
const sessionSweeper = new SessionSweeper({
  roots: terminalRoots,
  runHeadless: (spec, run) => terminals.runHeadless(spec, run),
  containerRunning: async () => containerRunning(await containerKit.status()),
  onSwept: (answer) => {
    for (const w of BrowserWindow.getAllWindows()) {
      if (!w.webContents.isDestroyed()) w.webContents.send(BRIDGE_CHANNELS.sessionsSwept, answer);
    }
  },
  log: (message) => process.stderr.write(`code-factory: ${message}\n`),
});

/**
 * The one way the app's terminals die (sessionEnds.ts): every close, window close, quit, reload and
 * crash below goes through it, so the sessions it ends are asked about where they can be, and always
 * recorded ended. Nothing else calls `terminals.closeAll`.
 */
const terminalExits = new TerminalExits({
  sessions: (owner) => terminals.sessions(owner),
  closeAll: (owner) => terminals.closeAll(owner),
  closeOne: (owner, id) => terminals.closeOne(owner, id),
  ask: (question, owner) => {
    const win = owner === undefined ? BrowserWindow.getFocusedWindow() : BrowserWindow.getAllWindows().find((w) => !w.isDestroyed() && w.webContents.id === owner) ?? null;
    return askToEnd(question, win);
  },
  op: (request) => daemon.op(request),
  log: (message) => process.stderr.write(`code-factory: ${message}\n`),
});

/** The Container tab's actions, run headless on the run requests' path; every window hears them. */
const containerRuns = new ContainerRuns({
  spec: (action) => containerKit.spec(action),
  runHeadless: (spec, run) => terminals.runHeadless(spec, run),
  emit: (event) => {
    for (const w of BrowserWindow.getAllWindows()) {
      if (!w.webContents.isDestroyed()) w.webContents.send(BRIDGE_CHANNELS.containerEvent, event);
    }
  },
  // A build, stop or restart may replace the container's boot: its next running answer is swept.
  changing: () => sessionSweeper.changing(),
});

/**
 * Previews (the Code Factory Preview design): container dev servers forwarded to this Mac's
 * 127.0.0.1 on the operator's click, through main's own `docker exec` relay, into the container the
 * terminals enter. Never the port `jkb serve` uses: the default's (`DEFAULT_DAEMON_ADDR`) and the
 * one this app actually connects to. Every window hears the open forwards.
 */
const previews = new PreviewHost(
  machinePreviews(terminalEnvironment, terminalRoots.container, process.env, [portOf(`http://${DEFAULT_DAEMON_ADDR}`), portOf(url)]),
  (forwards) => {
    for (const w of BrowserWindow.getAllWindows()) {
      if (!w.webContents.isDestroyed()) w.webContents.send(BRIDGE_CHANNELS.previewEvent, forwards);
    }
  },
);

/** Whether a `--status` answer says the container runs. */
function containerRunning(s: Awaited<ReturnType<ContainerKit["status"]>>): boolean {
  return s.ok && s.value.container?.state === "running";
}

/** Set by an update that staged a build: install it as this process quits, relaunching or not. */
let installOnQuit: { relaunch: boolean } | undefined;

/** Live design updates, one long-poll per open design shared by every window showing it (D53.4). */
const designFeeds = new DesignFeeds(
  (request, options) => daemon.op(request, options),
  (owner, event) => {
    const contents = webContents.fromId(owner);
    if (contents !== undefined && !contents.isDestroyed()) contents.send(BRIDGE_CHANNELS.designEvent, event);
  },
);

/** The needs-input feed: the app's own consumer group on `claude/notify`, one for every window (D53.9). */
const notifyFeed = new NotifyFeed(
  (request, options) => daemon.op(request, options),
  (owner, event) => {
    const contents = webContents.fromId(owner);
    if (contents !== undefined && !contents.isDestroyed()) contents.send(BRIDGE_CHANNELS.notifyEvent, event);
  },
  { log: (message) => process.stderr.write(`code-factory: ${message}\n`) },
);

/**
 * Each pending request's preview, computed ahead of *Review & run* (the Executions design): main
 * learns of requests from the feed below, and reads the pending list at startup and when a window
 * starts listening or the feed had a gap.
 */
const prefetcher = new PreviewPrefetcher({
  op: (request) => daemon.op(request),
  runner: execRunner,
  log: (message) => process.stderr.write(`code-factory: ${message}\n`),
});

/** The run-request feed: the app's own (operator) group on `exec/requests`, one for every window. */
const execFeed = new ExecFeed(
  (request, options) => daemon.op(request, options),
  (owner, event) => {
    if (event.kind === "changed") prefetcher.learn(event.id, event.state);
    else if (event.kind === "gap") void prefetcher.sync();
    const contents = webContents.fromId(owner);
    if (contents !== undefined && !contents.isDestroyed()) contents.send(BRIDGE_CHANNELS.execEvent, event);
  },
  { log: (message) => process.stderr.write(`code-factory: ${message}\n`) },
);

/** The Work floor: one fetcher for each window, at most one read each 5 s for each distinct ask. */
const floorFeed = new FloorFeed(
  (request, options) => daemon.op(request, options),
  (owner, event) => {
    const contents = webContents.fromId(owner);
    if (contents !== undefined && !contents.isDestroyed()) contents.send(BRIDGE_CHANNELS.floorEvent, event);
  },
  { log: (message) => process.stderr.write(`code-factory: ${message}\n`) },
);

/** Every feed a window can hold, ended together when it closes or reloads. */
function closeFeeds(owner?: number): void {
  floorFeed.closeAll(owner);
  designFeeds.closeAll(owner);
  notifyFeed.closeAll(owner);
  execFeed.closeAll(owner);
}

/** The windows this process created: the only senders the bridge answers. */
const windows = new Set<number>();

/** Whether `frameUrl` is the app's own page, as opposed to anything it might be navigated to. */
function isAppPage(frameUrl: string): boolean {
  try {
    const page = new URL(frameUrl);
    if (DEV_RENDERER_URL !== undefined) return page.origin === new URL(DEV_RENDERER_URL).origin;
    page.search = "";
    page.hash = "";
    return page.protocol === "file:" && fileURLToPath(page) === RENDERER_FILE;
  } catch {
    return false;
  }
}

/** Whether a bridge call came from the top frame of one of our windows, on our page. */
function isTrusted(event: IpcMainInvokeEvent | IpcMainEvent): boolean {
  const frame = event.senderFrame;
  return windows.has(event.sender.id) && frame !== null && frame.parent === null && isAppPage(frame.url);
}

/** Refuse a bridge call from anything but the top frame of one of our windows, on our page. */
function assertTrusted(event: IpcMainInvokeEvent): void {
  if (!isTrusted(event)) throw new Error("bridge call refused: not from the app's own page");
}

function isOpRequest(value: unknown): value is OpRequest {
  return (
    typeof value === "object" &&
    value !== null &&
    !Array.isArray(value) &&
    typeof (value as { op?: unknown }).op === "string"
  );
}

function registerBridge(): void {
  ipcMain.handle(BRIDGE_CHANNELS.hello, (event) => {
    assertTrusted(event);
    return daemon.hello();
  });
  ipcMain.handle(BRIDGE_CHANNELS.op, (event, request: unknown) => {
    assertTrusted(event);
    if (!isOpRequest(request)) return failed("bad_request", "an op is an object with a string `op`");
    // A run starts only through `execRun`, which reads the request and recomputes its pin itself:
    // the runner's own ops and the operator-only chain ops are refused here (`rendererOpRefusal`).
    return rendererOp(request, (r) => daemon.op(r));
  });
  ipcMain.handle(BRIDGE_CHANNELS.info, (event): AppInfo => {
    assertTrusted(event);
    return {
      daemonUrl: daemon.url,
      platform: process.platform,
      versions: {
        electron: process.versions.electron,
        chrome: process.versions.chrome,
        node: process.versions.node,
      },
      terminal: terminalRoots,
    };
  });

  // The terminal. Main validates every argument (`terminals.ts`); a terminal answers only the
  // window that opened it. Writes, resizes and acks are fire-and-forget (`send`, not `invoke`):
  // one round trip per keystroke buys nothing, and an untrusted one is dropped. Close is invoked:
  // its answer (`TerminalEnd`) is the only confirmation that the program ended.
  ipcMain.handle(BRIDGE_CHANNELS.terminalOpen, (event, spec: unknown, cols: unknown, rows: unknown): TerminalResult<unknown> => {
    assertTrusted(event);
    return terminals.open(event.sender.id, spec, cols, rows);
  });
  ipcMain.on(BRIDGE_CHANNELS.terminalWrite, (event, id: unknown, data: unknown) => {
    if (isTrusted(event)) terminals.write(event.sender.id, id, data);
  });
  ipcMain.on(BRIDGE_CHANNELS.terminalResize, (event, id: unknown, cols: unknown, rows: unknown) => {
    if (isTrusted(event)) terminals.resize(event.sender.id, id, cols, rows);
  });
  ipcMain.on(BRIDGE_CHANNELS.terminalAck, (event, id: unknown, chars: unknown) => {
    if (isTrusted(event)) terminals.ack(event.sender.id, id, chars);
  });
  ipcMain.handle(BRIDGE_CHANNELS.terminalClose, async (event, id: unknown): Promise<TerminalResult<TerminalEnd>> => {
    assertTrusted(event);
    // The renderer asked first (*End session…*, a busy shell's ×); the exit records a session it ended.
    const done = await terminalExits.exit({ owner: event.sender.id, id: typeof id === "number" ? id : -1 }, "close");
    if (done.kind === "kept") return { ok: false, error: "kept" };
    const one = done.ended[0];
    return one === undefined ? { ok: false, error: done.problem ?? "no such terminal" } : { ok: true, value: one.end };
  });
  ipcMain.handle(BRIDGE_CHANNELS.terminalForeground, (event, id: unknown) => {
    assertTrusted(event);
    return terminals.foreground(event.sender.id, id);
  });
  // An image dropped or pasted on a terminal: copied into the drops folder, its path answered for
  // the renderer to type in. Main checks the bytes; the renderer's own check only saves a read.
  ipcMain.handle(BRIDGE_CHANNELS.terminalDrop, (event, id: unknown, bytes: unknown, name: unknown) => {
    assertTrusted(event);
    return dropInto({ dir: dropsDir, target: (owner, tid) => terminals.targetOf(owner, tid) }, event.sender.id, id, bytes, name);
  });


  // Live design updates. Only a design's own topic is subscribed to (`isDesignTopic`, checked in
  // the feeds), with the app's one consumer group.
  ipcMain.handle(BRIDGE_CHANNELS.designSubscribe, (event, topic: unknown) => {
    assertTrusted(event);
    return designFeeds.subscribe(event.sender.id, topic);
  });
  ipcMain.on(BRIDGE_CHANNELS.designUnsubscribe, (event, topic: unknown) => {
    if (isTrusted(event)) designFeeds.unsubscribe(event.sender.id, topic);
  });

  // The dev container, through the kit's run.sh (D53.8). The renderer names an action; main finds
  // the kit, checks it, and builds the terminal spec that runs the action's one flag.
  ipcMain.handle(BRIDGE_CHANNELS.containerStatus, async (event) => {
    assertTrusted(event);
    const answer = await containerKit.status();
    // Every answer is an observation: a container seen coming up is swept (`SessionSweeper`).
    sessionSweeper.observe(containerRunning(answer));
    return answer;
  });
  // A button's action runs headless in main (`ContainerRuns`): the renderer names it, and hears its
  // row and output; no window opens a terminal for it.
  ipcMain.handle(BRIDGE_CHANNELS.containerRun, (event, action: unknown) => {
    assertTrusted(event);
    return containerRuns.start(action);
  });
  ipcMain.handle(BRIDGE_CHANNELS.containerStop, (event, id: unknown) => {
    assertTrusted(event);
    return containerRuns.stop(id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.containerRuns, (event) => {
    assertTrusted(event);
    return containerRuns.list();
  });
  ipcMain.handle(BRIDGE_CHANNELS.containerOutput, (event, id: unknown) => {
    assertTrusted(event);
    return containerRuns.output(id);
  });

  // Previews: the renderer names a container port and a listen address, or a forward's id; main
  // checks both and builds every command (`previews.ts`). The browser opens at the forward's own URL,
  // which main reads from the forward it holds, never from the renderer.
  ipcMain.handle(BRIDGE_CHANNELS.previewListeners, (event) => {
    assertTrusted(event);
    return previews.listeners();
  });
  ipcMain.handle(BRIDGE_CHANNELS.previewOpen, async (event, containerPort: unknown, address: unknown) => {
    assertTrusted(event);
    const opened = await previews.open(containerPort, address);
    if (!opened.ok) return opened;
    const target = previews.openTarget(opened.value.id);
    if (target === undefined) return { ok: false, error: "the forward closed before it could be opened" };
    await shell.openExternal(target).catch((e: unknown) => process.stderr.write(`code-factory: could not open ${target}: ${String(e)}\n`));
    return opened;
  });
  ipcMain.handle(BRIDGE_CHANNELS.previewClose, (event, id: unknown) => {
    assertTrusted(event);
    return previews.close(id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.previewList, (event) => {
    assertTrusted(event);
    return previews.list();
  });

  // The Sessions tab (D53.9): the needs-input feed — `claude/notify` and nothing else, with the
  // app's one group — and where a session's directory is, read from git's files.
  ipcMain.handle(BRIDGE_CHANNELS.notifySubscribe, (event) => {
    assertTrusted(event);
    return notifyFeed.join(event.sender.id);
  });
  ipcMain.on(BRIDGE_CHANNELS.notifyUnsubscribe, (event) => {
    if (isTrusted(event)) notifyFeed.leave(event.sender.id);
  });
  // The Work floor: a window watches an ask (which repositories, which session) and says whether it
  // is on screen; main's one fetcher for it does the reading.
  ipcMain.handle(BRIDGE_CHANNELS.floorWatch, (event, ask: unknown) => {
    assertTrusted(event);
    return floorFeed.watch(event.sender.id, floorAsk(ask));
  });
  ipcMain.on(BRIDGE_CHANNELS.floorUnwatch, (event, key: unknown) => {
    if (isTrusted(event) && typeof key === "string") floorFeed.unwatch(event.sender.id, key);
  });
  ipcMain.on(BRIDGE_CHANNELS.floorVisible, (event, visible: unknown) => {
    if (isTrusted(event) && typeof visible === "boolean") floorFeed.visible(event.sender.id, visible);
  });
  ipcMain.handle(BRIDGE_CHANNELS.sessionsPlace, (event, cwd: unknown) => {
    assertTrusted(event);
    return gitPlace(cwd, terminalRoots);
  });
  // The container's session sweep, now (*Check again*), or the one running.
  ipcMain.handle(BRIDGE_CHANNELS.sessionsSweep, (event) => {
    assertTrusted(event);
    return sessionSweeper.sweep();
  });

  // Run requests: the renderer names an id; main does the rest (`execRun.ts`) and runs the program
  // headless, in a PTY no window owns.
  ipcMain.handle(BRIDGE_CHANNELS.execPreview, (event, id: unknown) => {
    assertTrusted(event);
    return execRunner.preview(id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execPrefetched, (event, id: unknown) => {
    assertTrusted(event);
    return execRunner.prefetched(id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execRecheck, (event, id: unknown, nonce: unknown) => {
    assertTrusted(event);
    return execRunner.recheck(id, nonce);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execAskBase, (event, id: unknown, nonce: unknown) => {
    assertTrusted(event);
    return execRunner.askBase(id, nonce);
  });
  // The Code tab's pin banner: whether a request's directory still matches its pin. Changes nothing.
  ipcMain.handle(BRIDGE_CHANNELS.execPin, (event, id: unknown) => {
    assertTrusted(event);
    return execRunner.pinCheck(id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execRun, (event, id: unknown, shown: unknown) => {
    assertTrusted(event);
    return execRunner.run(id, shown);
  });
  // Chains: one preview of every step, one Run that approves them all and runs them in order, here
  // in main. Approval, decline and stop are sent only from here: the renderer's `op` refuses them.
  ipcMain.handle(BRIDGE_CHANNELS.execChainPreview, (event, id: unknown) => {
    assertTrusted(event);
    return execRunner.chainPreview(id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execChainPrefetched, (event, id: unknown) => {
    assertTrusted(event);
    return execRunner.chainPrefetched(id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execChainRecheck, (event, id: unknown, nonce: unknown) => {
    assertTrusted(event);
    return execRunner.chainRecheck(id, nonce);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execChainAskBase, (event, id: unknown, nonce: unknown) => {
    assertTrusted(event);
    return execRunner.chainAskBase(id, nonce);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execChainRun, (event, id: unknown, shown: unknown) => {
    assertTrusted(event);
    return execRunner.chainRun(id, shown);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execChainDecline, (event, id: unknown, note: unknown) => {
    assertTrusted(event);
    return execRunner.chainDecline(id, note);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execChainStop, (event, id: unknown) => {
    assertTrusted(event);
    return execRunner.chainStop(id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execLog, (event, id: unknown) => {
    assertTrusted(event);
    // The path is main's own (`logPathFor`), from a validated id: the renderer names a request only.
    return readFullLog(accountHome(), id);
  });
  ipcMain.handle(BRIDGE_CHANNELS.execSubscribe, async (event) => {
    assertTrusted(event);
    const joined = await execFeed.join(event.sender.id);
    // Main hears every change from here on: read what is pending now, and prefetch it.
    if (joined.ok) void prefetcher.sync();
    return joined;
  });
  ipcMain.on(BRIDGE_CHANNELS.execUnsubscribe, (event) => {
    if (isTrusted(event)) execFeed.leave(event.sender.id);
  });

  // The Code tab: main reads the files, inside the directory the window names (`codeReads.ts`);
  // the host jkb reads git (`jkb code`).
  ipcMain.handle(BRIDGE_CHANNELS.codeList, (event, dir: unknown, rel: unknown) => {
    assertTrusted(event);
    return listCodeDir(dir, rel, terminalRoots);
  });
  ipcMain.handle(BRIDGE_CHANNELS.codeRead, (event, dir: unknown, rel: unknown) => {
    assertTrusted(event);
    return readCodeFile(dir, rel, terminalRoots);
  });
  ipcMain.handle(BRIDGE_CHANNELS.codeWorktrees, (event, dir: unknown) => {
    assertTrusted(event);
    return codeReads.worktrees(dir);
  });
  ipcMain.handle(BRIDGE_CHANNELS.codeChanges, (event, dir: unknown, base: unknown) => {
    assertTrusted(event);
    return codeReads.changes(dir, base);
  });
  ipcMain.handle(BRIDGE_CHANNELS.codeFile, (event, dir: unknown, path: unknown, oldPath: unknown, base: unknown) => {
    assertTrusted(event);
    return codeReads.file(dir, path, oldPath, base);
  });
  ipcMain.handle(BRIDGE_CHANNELS.codeBranches, (event, dir: unknown, branches: unknown, refresh: unknown) => {
    assertTrusted(event);
    return branchReads.read(dir, branches, refresh);
  });

  // The app's own preferences: read by every window, changed from the Appearance dialog. The patch
  // is validated field by field (`appearance.ts`): what it gets wrong changes nothing.
  ipcMain.handle(BRIDGE_CHANNELS.appearanceGet, (event): Appearance => {
    assertTrusted(event);
    return appearance.get();
  });
  ipcMain.handle(BRIDGE_CHANNELS.appearanceSet, (event, patch: unknown): Appearance => {
    assertTrusted(event);
    return appearance.set(patch);
  });
}

function createWindow(): void {
  const win = new BrowserWindow({
    width: 1280,
    height: 820,
    minWidth: 720,
    minHeight: 480,
    show: false,
    title: "Code Factory",
    // The page's own --bg (tokens.css), so the first frame does not flash the other theme. The
    // layout smoke holds these two to the page's computed ground in each scheme.
    backgroundColor: nativeTheme.shouldUseDarkColors ? "#0c0c12" : "#f3f1ea",
    webPreferences: {
      preload: join(__dirname, "../preload/index.js"),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webviewTag: false,
      spellcheck: false,
      // An alert's sound (sound/sfx.ts, off unless chosen) may play before the window's first click.
      autoplayPolicy: "no-user-gesture-required",
    },
  });
  const id = win.webContents.id;
  windows.add(id);
  // Every way this window's terminals die goes through `terminalExits.exit` (sessionEnds.ts). Closing
  // the window with Claude sessions running asks once, listing them, and records the ones it ends; a
  // quit already asked for every window.
  let closing: "no" | "asking" | "done" = "no";
  win.on("close", (event) => {
    if (quitAsked || closing === "done") return;
    // No Claude session to ask about: the window closes now, and "closed" ends its shells.
    if (closing === "no" && terminals.sessions(id).length === 0) return;
    event.preventDefault();
    if (closing === "asking") return;
    closing = "asking";
    void terminalExits.exit({ owner: id }, "window").then((done) => {
      closing = done.kind === "kept" ? "no" : "done";
      if (done.kind !== "kept" && !win.isDestroyed()) win.close();
    });
  });
  win.on("closed", () => {
    windows.delete(id);
    void terminalExits.exit({ owner: id }, "gone");
    closeFeeds(id);
  });
  // A reload starts a renderer that knows none of the old page's terminals: end them, and record the
  // sessions among them, rather than leave processes nobody can see or type into. The packaged menu
  // offers no Reload (`installMenu`), so this is a dev build's reload, or a navigation.
  win.webContents.on("did-start-navigation", (details) => {
    if (details.isMainFrame && !details.isSameDocument) {
      void terminalExits.exit({ owner: id }, "navigate");
      closeFeeds(id);
    }
  });
  win.webContents.on("render-process-gone", () => {
    void terminalExits.exit({ owner: id }, "crash");
    closeFeeds(id);
  });
  win.once("ready-to-show", () => win.show());

  // The app is one page. Links never open in it or in a new window.
  win.webContents.setWindowOpenHandler(() => ({ action: "deny" }));
  win.webContents.on("will-navigate", (event) => event.preventDefault());
  win.webContents.on("will-attach-webview", (event) => event.preventDefault());

  if (DEV_RENDERER_URL !== undefined) {
    void win.loadURL(DEV_RENDERER_URL);
  } else {
    void win.loadFile(RENDERER_FILE);
  }
}

/** Set once a quit has asked about the running sessions and was told to end them: nothing asks again. */
let quitAsked = false;

/** Ask `question` (`closeQuestion`) over `win`: whether to end the sessions. Escape keeps them. */
async function askToEnd(question: CloseQuestion, win: BrowserWindow | null): Promise<boolean> {
  const options: MessageBoxOptions = {
    type: "warning",
    message: question.message,
    detail: question.detail,
    buttons: [...question.buttons],
    defaultId: question.keep,
    cancelId: question.keep,
    noLink: true,
  };
  const { response } = win === null || win.isDestroyed() ? await dialog.showMessageBox(options) : await dialog.showMessageBox(win, options);
  return response === question.end;
}

/** A message box, over the focused window when there is one. */
function messageBox(options: MessageBoxOptions): Promise<MessageBoxReturnValue> {
  const win = BrowserWindow.getFocusedWindow();
  return win === null ? dialog.showMessageBox(options) : dialog.showMessageBox(win, options);
}

/** Every window's progress bar: indeterminate while `busy`, cleared otherwise. */
function showBusy(busy: boolean): void {
  for (const win of BrowserWindow.getAllWindows()) win.setProgressBar(busy ? 2 : -1);
}

/**
 * *jkb ▸ Update from main…*: fetch `main`, show the commits it would take, and on a yes build and
 * stage exactly that commit while the app keeps running; then install it as the app quits — now,
 * relaunching, or whenever the user next quits (D53.3). A running app is never swapped under.
 */
async function updateFromMain(): Promise<void> {
  if (updater.busy) {
    await messageBox({ type: "info", message: "An update is already building." });
    return;
  }
  showBusy(true);
  const plan = await updater.plan();
  showBusy(false);
  if (!plan.ok) {
    await messageBox({ type: "error", message: "Could not check main for an update", detail: plan.error });
    return;
  }
  const summary = updateSummary(plan.value);
  if (summary === undefined) {
    await messageBox({ type: "info", message: "Code Factory is up to date with main", detail: `Installed: ${plan.value.target.slice(0, 12)}` });
    return;
  }
  // A build of this commit already staged (an install that did not go through) is installed as it is.
  const staged = updater.stagedCommit() === plan.value.target;
  const { response } = await messageBox({
    type: "question",
    buttons: [staged ? "Install It" : "Build Update", "Cancel"],
    defaultId: 0,
    cancelId: 1,
    message: summary.message,
    detail: staged ? `${summary.detail}\n\nThis commit is already built and staged; it is not built again.` : summary.detail,
  });
  if (response !== 0) return;
  showBusy(true);
  const done = await updater.apply(plan.value.target);
  showBusy(false);
  if (!done.ok) {
    await messageBox({ type: "error", message: "The update was not built", detail: done.error });
    return;
  }
  await offerInstall(`Code Factory ${done.value.slice(0, 12)} is ready`, "It is installed once the app has quit — never while it runs. Open terminals close.");
}

/**
 * Ask when to install the staged build: now (quit, install, relaunch), at the next quit, or not now
 * (nothing is set; the build stays staged). Answers whether it was declined.
 */
async function offerInstall(message: string, detail: string): Promise<boolean> {
  const ready = await messageBox({
    type: "question",
    buttons: ["Quit and Install", "Install When I Quit", "Not Now"],
    defaultId: 0,
    cancelId: 2,
    message,
    detail,
  });
  if (ready.response === 2) return true;
  installOnQuit = { relaunch: ready.response === 0 };
  if (ready.response === 0) app.quit();
  return false;
}

/**
 * At startup: a staged build that is not what runs — its install failed after the app quit, where
 * nobody saw why, or the app quit while it was building. Said, with the reason when the install
 * step left one for that build, and offered; *Not Now* stops the same offer coming back unchanged.
 */
async function notePendingInstall(): Promise<void> {
  const pending = updater.pendingInstall();
  if (pending === undefined) return;
  const why =
    pending.status === undefined
      ? "It has not been installed yet."
      : pending.status === BUILD_EXIT.running
        ? "The last install did not go through: a copy of Code Factory was still running."
        : pending.status === BUILD_EXIT.busy
          ? "The last install did not go through: another build or install held its lock."
          : `The last install failed (status ${pending.status}); its output is in ${updater.installLogFile}. If it keeps failing, deleting ${join(updater.appHome, "staged")} discards this build.`;
  const declined = await offerInstall(`Code Factory ${pending.commit.slice(0, 12)} is built but not installed`, why);
  if (declined) updater.dismissPending(pending);
}

/** Open the Appearance dialog in the focused window (else the first). */
function openAppearance(): void {
  const win = BrowserWindow.getFocusedWindow() ?? BrowserWindow.getAllWindows()[0];
  if (win !== undefined && !win.webContents.isDestroyed()) win.webContents.send(BRIDGE_CHANNELS.appearanceOpen);
}

/** The application menu: the platform's standard menus, plus *jkb* with *Update from main…* and *Appearance…*. */
function installMenu(): void {
  const mac = process.platform === "darwin";
  const jkb: MenuItemConstructorOptions = {
    label: "jkb",
    submenu: [
      { label: "Update from main…", click: () => void updateFromMain() },
      // The app's own preferences: colour scheme, motion and sound, in a dialog of the window in front.
      { label: "Appearance…", accelerator: "CmdOrCtrl+,", click: () => openAppearance() },
      // On macOS Quit is in the app menu; elsewhere this is the first menu, and it goes here.
      ...(mac ? [] : [{ type: "separator" as const }, { role: "quit" as const }]),
    ],
  };
  const template: MenuItemConstructorOptions[] = [
    ...(mac ? [{ role: "appMenu" as const }] : []),
    jkb,
    { role: "editMenu" },
    viewMenu(app.isPackaged) as MenuItemConstructorOptions,
    { role: "windowMenu" },
  ];
  Menu.setApplicationMenu(Menu.buildFromTemplate(template));
}

// Nothing may be granted to a page by asking: no camera, notifications, clipboard reads, ….
app.on("web-contents-created", (_event, contents) => {
  contents.session.setPermissionRequestHandler((_wc, _permission, callback) => callback(false));
});

if (refusal !== undefined) {
  process.stderr.write(`code-factory: ${refusal}\n`);
  app.exit(1);
} else {
  void app.whenReady().then(() => {
    // The scheme before the first window: its first frame's backgroundColor follows it.
    applyScheme(appearance.get());
    installMenu();
    registerBridge();
    createWindow();
    void notePendingInstall();
    // Runs a quit or a crash left `running`: their PTYs died with that app.
    void execRunner.reconcile();
    // Each pending request's preview, ready before the operator opens it.
    void prefetcher.sync();
    // ...and the sessions their terminals ran: a killed `claude` sends no `SessionEnd`, so the
    // container's sweep proves them ended once it is up (now, or later), and Resume appears at once.
    sessionSweeper.watch();
    // Dropped images are only the hand-off to a message: removed once an hour old.
    dropSweeper.start();
    app.on("activate", () => {
      if (BrowserWindow.getAllWindows().length === 0) createWindow();
    });
  });
}

/** How long quitting waits for the daemon to take the app's group off `claude/notify` (D53.9). */
const LEAVE_WAIT_MS = 1500;
let leftNotify = false;
let installerStarted = false;

// Quitting with Claude sessions running in any window asks once, listing them all; the windows'
// own close then asks nothing.
let quitAsking = false;
app.on("before-quit", (event) => {
  if (quitAsked) return;
  // No Claude session to ask about: the quit goes on, and will-quit ends the rest.
  if (!quitAsking && terminals.sessions().length === 0) return;
  event.preventDefault();
  if (quitAsking) return;
  quitAsking = true;
  // Asks when Claude sessions run; ended, they are recorded before the quit goes on.
  void terminalExits.exit({}, "quit").then((done) => {
    quitAsking = false;
    if (done.kind === "kept") return;
    quitAsked = true;
    app.quit();
  });
});

/** How long quitting waits for the last terminals' ends to be recorded. */
const SHUTDOWN_WAIT_MS = 6_000;

app.on("will-quit", (event) => {
  // Whatever is left (headless runs; anything a quit's own exit did not reach) ends here, recorded.
  const shutdown = Promise.all([terminalExits.exit({}, "shutdown"), previews.closeAll()]);
  sessionSweeper.stop();
  dropSweeper.stop();
  closeFeeds();
  // The staged build goes in once this process — and every other copy — has exited. Started on the
  // first pass, before the notify leave below holds the quit: it is a detached spawn that returns at
  // once, and the step itself waits for this process to exit, so neither delays the other. Once,
  // because a second quit during the leave below runs this handler again. A quit during a build leaves that build
  // running (its output goes to update.log, not to this process) to finish staging, and the next
  // start offers whatever is staged and not running (`pendingInstall`). If the build still holds the
  // lock when an install step started here gets to it, the step records 75 and that start says why.
  if (installOnQuit !== undefined && !installerStarted) {
    installerStarted = true;
    const started = updater.startInstaller(process.pid, installOnQuit.relaunch);
    if (!started.ok) process.stderr.write(`code-factory: ${started.error}\n`);
  }
  // Once: hold the quit until the app's group is off `claude/notify` (or the wait runs out), then
  // exit. A group left there would keep every later notification unreapable until the topic's cap
  // refuses `notify.event`.
  //
  // EXIT, NOT QUIT. This used to call `app.quit()` again, expecting a second will-quit that this
  // guard lets through. Measured in CI (Electron 44, Linux, the Electron smoke): the window and
  // every terminal were gone, and the main process then sat idle until killed — the second
  // `app.quit()` after a prevented will-quit never ended the process. `app.exit()` ends it at once
  // without emitting the quit events again, which is all this second pass ever did: the windows
  // are closed and the cleanup above has run.
  if (leftNotify) return;
  leftNotify = true;
  event.preventDefault();
  const bounded = Promise.race([shutdown, new Promise((resolve) => setTimeout(resolve, SHUTDOWN_WAIT_MS))]);
  void Promise.allSettled([notifyFeed.leaveAll(LEAVE_WAIT_MS), execFeed.leaveAll(LEAVE_WAIT_MS), bounded]).finally(() => app.exit(0));
});

app.on("window-all-closed", () => {
  if (process.platform !== "darwin") app.quit();
});
