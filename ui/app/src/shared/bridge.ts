//! The typed bridge between the renderer and the main process (D53.1).
//
// The renderer has no Node: it reaches the outside world only through `window.jkb`, which the
// preload script builds from this contract and the main process serves. Everything that crosses
// is plain data — an op in, an `Outcome` out; a terminal spec in, its output out — so the daemon's
// token, the HTTP client and the PTYs stay in main. A capability the renderer needs is added here,
// in the preload and in main's handlers together; nothing reaches the renderer any other way.

import type {
  BaseAnswer,
  BranchesAnswer,
  ChangesAnswer,
  DiffAnswer,
  FileSide,
  FileSidesAnswer,
  WorktreesAnswer,
  ExecChainView,
  ExecPin,
  ExecView,
  ContainerAction,
  ContainerResult,
  ContainerStatus,
  DesignAnnouncement,
  Floor,
  FloorAsk,
  GitPlace,
  Hello,
  OpRequest,
  OpResponse,
  Outcome,
  PromptAnnouncement,
  SpanAnnouncement,
  ThreadAnnouncement,
} from "@jkb/core";

import type { ContainerOutput, ContainerRunEvent, ContainerRunView } from "./containerRun";
import type { Forward, Listener, ListenAddress, PreviewResult } from "./preview";
import type { TerminalEnd, TerminalEvent, TerminalInfo, TerminalResult, TerminalRoots, TerminalSpec } from "./terminal";

/** The IPC channels the bridge uses. One name per call, never built at runtime. */
export const BRIDGE_CHANNELS = {
  hello: "jkb:hello",
  op: "jkb:op",
  info: "jkb:info",
  terminalOpen: "jkb:terminal:open",
  terminalWrite: "jkb:terminal:write",
  terminalResize: "jkb:terminal:resize",
  terminalClose: "jkb:terminal:close",
  terminalAck: "jkb:terminal:ack",
  terminalForeground: "jkb:terminal:foreground",
  terminalDrop: "jkb:terminal:drop",
  /** main → renderer: a terminal's output or exit. */
  terminalEvent: "jkb:terminal:event",
  designSubscribe: "jkb:design:subscribe",
  designUnsubscribe: "jkb:design:unsubscribe",
  /** main → renderer: a design topic's update, gap or error. */
  designEvent: "jkb:design:event",
  containerStatus: "jkb:container:status",
  containerRun: "jkb:container:run",
  containerRuns: "jkb:container:runs",
  containerStop: "jkb:container:stop",
  containerOutput: "jkb:container:output",
  /** main → renderer: a Container action's run started, wrote output, or ended. */
  containerEvent: "jkb:container:event",
  previewListeners: "jkb:preview:listeners",
  previewOpen: "jkb:preview:open",
  previewClose: "jkb:preview:close",
  previewList: "jkb:preview:list",
  /** main → renderer: the open forwards, whenever one opened, closed, or gained or lost a connection. */
  previewEvent: "jkb:preview:event",
  notifySubscribe: "jkb:notify:subscribe",
  notifyUnsubscribe: "jkb:notify:unsubscribe",
  /** main → renderer: a session's notification moved, or the feed's standing changed. */
  notifyEvent: "jkb:notify:event",
  sessionsPlace: "jkb:sessions:place",
  sessionsSweep: "jkb:sessions:sweep",
  /** main → renderer: a sweep main ran because the container came up has finished. */
  sessionsSwept: "jkb:sessions:swept",
  execRun: "jkb:exec:run",
  execPreview: "jkb:exec:preview",
  execPrefetched: "jkb:exec:prefetched",
  execRecheck: "jkb:exec:recheck",
  execAskBase: "jkb:exec:ask-base",
  execPin: "jkb:exec:pin",
  execLog: "jkb:exec:log",
  execChainPreview: "jkb:exec:chain-preview",
  execChainPrefetched: "jkb:exec:chain-prefetched",
  execChainRecheck: "jkb:exec:chain-recheck",
  execChainAskBase: "jkb:exec:chain-ask-base",
  execChainRun: "jkb:exec:chain-run",
  execChainDecline: "jkb:exec:chain-decline",
  execChainStop: "jkb:exec:chain-stop",
  execSubscribe: "jkb:exec:subscribe",
  execUnsubscribe: "jkb:exec:unsubscribe",
  /** main → renderer: a run request was made or moved, or the feed's standing changed. */
  execEvent: "jkb:exec:event",
  codeList: "jkb:code:list",
  codeRead: "jkb:code:read",
  codeWorktrees: "jkb:code:worktrees",
  codeChanges: "jkb:code:changes",
  codeFile: "jkb:code:file",
  codeBranches: "jkb:code:branches",
  appearanceGet: "jkb:appearance:get",
  appearanceSet: "jkb:appearance:set",
  /** main → renderer: the preferences changed (in any window). */
  appearanceChanged: "jkb:appearance:changed",
  /** main → renderer: *jkb ▸ Appearance…* was chosen with this window focused. */
  appearanceOpen: "jkb:appearance:open",
  floorWatch: "jkb:floor:watch",
  floorUnwatch: "jkb:floor:unwatch",
  floorVisible: "jkb:floor:visible",
  floorEvent: "jkb:floor:event",
} as const;

/**
 * The app's own preferences (*jkb ▸ Appearance…*), kept per machine by main (main/appearance.ts):
 * the colour scheme, the Motion setting (System follows the OS's reduce-motion setting) and sound.
 */
export interface Appearance {
  readonly scheme: "system" | "light" | "dark";
  readonly motion: "system" | "on" | "reduced" | "off";
  /** `volume` is clamped to [0, 1]. */
  readonly sound: { readonly on: boolean; readonly volume: number };
}

/** The preferences before any are chosen: follow the system, and no sound. */
export const DEFAULT_APPEARANCE: Appearance = { scheme: "system", motion: "system", sound: { on: false, volume: 0.5 } };

/** A change to the preferences: only the fields named change. */
export interface AppearancePatch {
  readonly scheme?: Appearance["scheme"];
  readonly motion?: Appearance["motion"];
  readonly sound?: Partial<Appearance["sound"]>;
}

/** `window.jkb.appearance`: the app's own preferences, which every window shares. */
export interface AppearanceBridge {
  get(): Promise<Appearance>;
  /** Change them; answers them as main now holds them. Every window hears `onChange`. */
  set(patch: AppearancePatch): Promise<Appearance>;
  /** Hear every change, from any window. Returns the unsubscribe. */
  onChange(listener: (value: Appearance) => void): () => void;
  /** Hear *jkb ▸ Appearance…* chosen for this window. Returns the unsubscribe. */
  onOpen(listener: () => void): () => void;
}

/** What the renderer may know about where it runs. Nothing secret: no token, no token path. */
export interface AppInfo {
  /** The `jkb serve` URL the main process talks to. */
  readonly daemonUrl: string;
  readonly platform: string;
  readonly versions: { readonly electron: string; readonly chrome: string; readonly node: string };
  /** Which container a container terminal enters, and where each side's working trees are. */
  readonly terminal: TerminalRoots;
}

/** `window.jkb.terminal`: the PTYs main runs for this window (D53.10). */
export interface TerminalBridge {
  /** Start a terminal from `spec` at an initial size. Main validates the spec; nothing is trusted. */
  open(spec: TerminalSpec, cols: number, rows: number): Promise<TerminalResult<TerminalInfo>>;
  /** Send keystrokes or a paste (at most `MAX_WRITE_CHARS` at a time). */
  write(id: number, data: string): void;
  resize(id: number, cols: number, rows: number): void;
  /**
   * End the terminal's program, and say whether it was seen to end (`TerminalEnd`); its exit also
   * arrives as an event. Only `confirmed` may be shown as "ended".
   */
  close(id: number): Promise<TerminalResult<TerminalEnd>>;
  /** The renderer drew `chars` of the terminal's output (flow control, `FLOW`). */
  ack(id: number, chars: number): void;
  /**
   * What runs in the terminal's foreground: a program's name, or `null` when the shell itself is
   * (idle at its prompt). What a shell's × asks about before it ends anything.
   */
  foreground(id: number): Promise<TerminalResult<string | null>>;
  /**
   * An image dropped or pasted on the terminal: main copies `bytes` into `~/.jkb/drops` and answers
   * the text to type in — the copy's path on the terminal's side, quoted, a space after it, no Enter.
   * Refused, with why, unless it is a PNG, JPEG, GIF or WebP of at most 20 MB.
   */
  drop(id: number, bytes: Uint8Array, name: string): Promise<TerminalResult<string>>;
  /** Hear every terminal event for this window. Returns the unsubscribe. */
  onEvent(listener: (event: TerminalEvent) => void): () => void;
}

/**
 * What main tells a window about a design topic it subscribed to (D53.4).
 * - `update`: an update was announced; merge it (or, with `update: null`, too large to carry,
 *   re-read the state).
 * - `gap`: updates may have been missed; re-read the state.
 * - `error`: the feed cannot reach the daemon and is retrying; informational.
 * - `live`: the feed is back after an `error`; nothing was missed (its place was kept).
 * - `prompt`: a launch recorded (or moved) one of the design's prompts; re-read the Prompts pane (D53.6).
 * - `thread`: a comment thread was started, replied to or resolved; re-read the thread margin.
 */
export type DesignFeedEvent =
  | ({ readonly topic: string; readonly kind: "update" } & DesignAnnouncement)
  | ({ readonly topic: string; readonly kind: "prompt" } & PromptAnnouncement)
  | ({ readonly topic: string; readonly kind: "span" } & SpanAnnouncement)
  | ({ readonly topic: string; readonly kind: "thread" } & ThreadAnnouncement)
  | { readonly topic: string; readonly kind: "gap"; readonly message: string }
  | { readonly topic: string; readonly kind: "error"; readonly message: string }
  | { readonly topic: string; readonly kind: "live" };

/** `window.jkb.design`: live updates of the designs a window has open (D53.4). */
export interface DesignBridge {
  /**
   * Hear `topic` (a design's `design/<uid>`). Resolves once main's consumer group is on the topic:
   * read the design's state after that, and no update falls between the read and the feed.
   */
  subscribe(topic: string): Promise<Outcome<null>>;
  unsubscribe(topic: string): void;
  /** Hear every design event for this window. Returns the unsubscribe. */
  onEvent(listener: (event: DesignFeedEvent) => void): () => void;
}

/**
 * `window.jkb.container`: the dev container, through the installed kit's `run.sh` (D53.8). Main
 * finds the kit and checks it; the renderer only names what it wants done.
 */
export interface ContainerBridge {
  /** `run.sh --status`: what the container is, its image's labels and its drift. */
  status(): Promise<ContainerResult<ContainerStatus>>;
  /**
   * Run `action` (the kit's `run.sh` with that action's one flag) headless in main: its row once it
   * started, or why it was not run (no kit, another action running).
   */
  run(action: ContainerAction): Promise<ContainerResult<ContainerRunView>>;
  /** *Stop* a running action: SIGTERM, then SIGKILL; its exit ends its row and frees the next action. */
  stop(id: number): Promise<ContainerResult<ContainerRunView>>;
  /** The kept runs' rows, newest first. */
  runs(): Promise<readonly ContainerRunView[]>;
  /** A run's output as main keeps it, for *Output*. */
  output(id: number): Promise<ContainerResult<ContainerOutput>>;
  /** Hear each run start, write output and end. Returns the unsubscribe. */
  onEvent(listener: (event: ContainerRunEvent) => void): () => void;
}

/**
 * `window.jkb.preview`: a dev server in the container, forwarded to this Mac's loopback on the
 * operator's click (the Code Factory Preview design). The renderer names a container port and a
 * listen address, or a forward's id; main checks them, builds every command, binds 127.0.0.1 only,
 * and opens the browser itself at the forward's own URL.
 */
export interface PreviewBridge {
  /** The container's TCP listeners, read from its /proc by a fixed script. */
  listeners(): Promise<PreviewResult<Listener[]>>;
  /** Forward container port `containerPort` (listening at `address`) and open it in the browser. */
  open(containerPort: number, address: ListenAddress): Promise<PreviewResult<Forward>>;
  /** Close forward `id`: stop listening and end its connections. */
  close(id: string): Promise<PreviewResult<Forward>>;
  /** The open forwards. */
  list(): Promise<readonly Forward[]>;
  /** Hear the open forwards whenever they change. Returns the unsubscribe. */
  onChange(listener: (forwards: readonly Forward[]) => void): () => void;
}

/**
 * What main tells a window about `claude/notify` (D53.9).
 * - `changed`: a session's notification was posted or withdrawn; re-read `notify.open_sessions`.
 * - `gap`, `error`, `live`: the feed's standing, as for a design topic.
 */
export type NotifyFeedEvent =
  | { readonly topic: string; readonly kind: "changed"; readonly session: string }
  | { readonly topic: string; readonly kind: "gap"; readonly message: string }
  | { readonly topic: string; readonly kind: "error"; readonly message: string }
  | { readonly topic: string; readonly kind: "live" };

/** `window.jkb.notify`: the needs-input feed, the app's own consumer group on `claude/notify` (D53.9). */
export interface NotifyBridge {
  /**
   * Hear `claude/notify`. Resolves once main's group is on the topic: read the records after that,
   * and no change falls between the read and the feed.
   */
  subscribe(): Promise<Outcome<null>>;
  unsubscribe(): void;
  /** Hear every notify event for this window. Returns the unsubscribe. */
  onEvent(listener: (event: NotifyFeedEvent) => void): () => void;
}

/**
 * What main tells a window about a floor it watches (`work.floor`), by the watch's key.
 * - `floor`: the floor as it now is (sent only when it moved, and again when a busy daemon recovers).
 * - `busy`: the daemon is busy; main backs off and tries again in `retry_in_ms`. Sent once a spell.
 * - `error`: the read failed otherwise; main keeps trying.
 */
export type FloorFeedEvent =
  | { readonly kind: "floor"; readonly key: string; readonly floor: Floor }
  | { readonly kind: "busy"; readonly key: string; readonly retry_in_ms: number }
  | { readonly kind: "error"; readonly key: string; readonly message: string };

/**
 * `window.jkb.floor`: the Work floor, read by main's one fetcher for the window — at most once each
 * 5 s for each distinct ask, nothing while the window is hidden.
 */
export interface FloorBridge {
  /** Watch the floor `ask` names; resolves to the key its events carry. */
  watch(ask: FloorAsk): Promise<string>;
  /** Stop one watch of `key`. */
  unwatch(key: string): void;
  /** Tell main whether this window is on screen. */
  visible(visible: boolean): void;
  /** Hear every floor event for this window. Returns the unsubscribe. */
  onEvent(listener: (event: FloorFeedEvent) => void): () => void;
}

/** `window.jkb.sessions`: what the Sessions tab needs of the host beyond the op set (D53.9). */
export interface SessionsBridge {
  /**
   * The checkout a session's working directory is in — its root (on the host), repo key and branch —
   * read from git's files by main. Only directories under the repos mount are looked at.
   */
  place(cwd: string): Promise<TerminalResult<GitPlace>>;
  /**
   * The container's session sweep (`jkb notify sweep`, run headless in the container by main), now
   * (*Check again*), or the one running. Re-read the registry after it: a session it proved ended is
   * Ended.
   */
  sweep(): Promise<SweepAnswer>;
  /**
   * Hear each sweep main runs by itself, when the container comes up (at app start, or later, or after
   * a rebuild or restart): re-read the registry. Returns the unsubscribe.
   */
  onSwept(listener: (answer: SweepAnswer) => void): () => void;
}

/** What a sweep did: the sessions whose process it proved gone and ended, or why it did not finish. */
export type SweepAnswer =
  | { readonly ok: true; readonly ended: readonly string[] }
  | { readonly ok: false; readonly error: string; readonly ended?: readonly string[] };

/** What Run would do for a request now (main's `ExecRunner.preview`): shown before Run is clicked. */
export interface ExecPreview {
  readonly request: ExecView;
  /** Each argument escaped (control and invisible characters shown), one per line. */
  readonly argvShown: readonly string[];
  /** The directory resolved on the host (links and `..` followed), and in the container. */
  readonly hostDir?: string;
  readonly containerDir?: string;
  /**
   * The host program the run starts, resolved to an absolute path (a host run only): relative to
   * the resolved directory, or a bare name found where run.sh looks. Show `programShown`, escaped.
   */
  readonly program?: string;
  readonly programShown?: string;
  /** The run's timeout. */
  readonly timeoutMs: number;
  /**
   * The tree pin recomputed now, against the request's. `base`: a chain's `base` step, which has no
   * pin until its chain is approved and is run only on a clean checkout of the verified base.
   */
  readonly pin:
    | { readonly state: "base" }
    | { readonly state: "match" }
    | { readonly state: "differs"; readonly now: ExecPin | null }
    | { readonly state: "refused"; readonly reason: string; readonly message: string }
    | { readonly state: "error"; readonly message: string };
  /**
   * The base the diff is read against (`PreviewBase`): until the remote is asked, the one the clean
   * clone already knows; then the remote's answer, or why it gave none. Absent for a directory in no
   * repository, or when the request could not be resolved.
   */
  readonly base?: PreviewBase;
  /** The pinned tree against the base, with the commit it was diffed against. */
  readonly diff?: DiffAnswer & { readonly against: string };
  /** The program file, when `argv[0]` is a path in the repository. */
  readonly programFile?: ProgramFile;
  /**
   * Main's verdict on the tree, pin → diff → pin: `changed` (Run will refuse, and is disabled),
   * `match`, or `no_repo`. Absent when the preview stopped before it (see `problem`).
   */
  readonly verdict?: { readonly state: "match" } | { readonly state: "no_repo" } | { readonly state: "changed"; readonly message: string };
  /** Why Run would not start now, when it would not. Run is disabled while there is one. */
  readonly problem?: string;
  /**
   * The tree changed since the request, and is now exactly a clean checkout of the verified base
   * (`jkb exec pin --commit <base>` pins to it): Run re-pins the request onto `pin` and runs it there,
   * keeping `filedPin`, the pin it was filed with. A clean checkout of a verified commit holds nothing
   * unreviewed, so this is the one tree change a request survives (as after a pull of the default
   * branch). The verdict and the diff are of that tree. Absent for every other preview.
   */
  readonly repin?: ExecRepin;
  /**
   * This preview, as Run must name it: main runs a request only for its latest preview, so a click
   * cannot act on another request's preview, or on one *Check again* has replaced.
   */
  readonly nonce?: string;
  /**
   * When main last checked this preview (ms since the epoch): computed in full, or re-checked — the
   * tree still the one it showed, the program file unchanged.
   */
  readonly checkedAt?: number;
  /** When its base, diff and program file were computed in full; `checkedAt` when it was not re-checked since. */
  readonly computedAt?: number;
}

/** A preview's re-pin (`ExecPreview.repin`): the verified base, where it was verified, the filed pin and the pin Run begins on. */
export interface ExecRepin {
  /** The verified base commit: the directory is a clean checkout of it. */
  readonly base: string;
  /** `ls-remote` (the remote itself answered) or `clone` (the host's clean clone of it). */
  readonly source: string;
  readonly filedPin: ExecPin;
  /** The pin of the tree now — a clean checkout of `base` — which Run begins on. */
  readonly pin: ExecPin;
}

/**
 * The base a preview's diff is read against, as the review says it (the Executions design, "Asking
 * the remote never holds Run"). Every preview is computed without the network, against `offline`:
 * the base the clean clone already knows (`jkb exec base --offline`), or unverified when there is
 * none (and then the diff is against the request's own `HEAD` label). The review then asks the
 * remote, live, once, within a deadline (`ExecBridge.askBase`), and Run waits for none of it.
 * - `not_asked`: the remote has not answered yet (the review says it is checking).
 * - `unreached`: it did not answer in time, or could not be reached (`why`); the diff against
 *   `offline` stands, labelled not verified, with when the clean clone last fetched.
 * - otherwise the remote's own answer: `verified` (by `ls-remote`), `unverified` (and why — a remote
 *   the repository chose is never asked), or `no_repo`.
 */
export type PreviewBase =
  | BaseAnswer
  | { readonly state: "not_asked"; readonly offline: BaseAnswer }
  | { readonly state: "unreached"; readonly why: string; readonly offline: BaseAnswer };

/**
 * One step of a chain's preview: the step's own preview, its position, and how its tree is pinned. A
 * `filed` step is previewed as a request is (pin, diff, pin). A `base` step has no diff and no live
 * pin (`pin: { state: "base" }`): it runs only on a clean checkout of the chain's verified base, so
 * its program file is read from that commit, and `basePin` is the pin of that checkout, which the
 * approval records.
 */
export type ExecStepPreview = ExecPreview & {
  readonly pos: number;
  readonly pinMode: "filed" | "base";
  readonly basePin?: ExecPin;
};

/**
 * What Run would do for a chain now (main's `ExecRunner.chainPreview`): every step, in order, shown
 * before the one Run that approves them all. `base` and `baseSha`: the base its `base` steps run on,
 * as the remote answered it (`baseSha` only once it was verified live); `problem`: why Run would not
 * start, when it would not; `nonce`: this preview, as Run must name it — one for the whole chain.
 */
export interface ExecChainPreview {
  readonly chain: ExecChainView;
  readonly steps: readonly ExecStepPreview[];
  readonly base?: PreviewBase;
  readonly baseSha?: string;
  readonly problem?: string;
  readonly nonce?: string;
  readonly checkedAt?: number;
  readonly computedAt?: number;
}

/**
 * The cheap re-check of a chain's prefetched preview (main's `ExecRunner.chainRecheck`), as for a
 * request: it `holds`, or what changed and the preview computed again. Either way the base is asked
 * live again before Run (`chainAskBase`).
 */
export type ExecChainRecheck =
  | { readonly holds: true; readonly preview: ExecChainPreview }
  | { readonly holds: false; readonly changed: readonly string[]; readonly preview: ExecChainPreview };

/**
 * What the chain's live base ask found (main's `ExecRunner.chainAskBase`): `checked`, the preview with
 * its base as the remote answered — verified, with every `base` step's pin computed and its program
 * read from that commit, or why not — under a new nonce; or `superseded`, the preview named is no
 * longer the chain's latest.
 */
export type ExecChainBaseAsked = { readonly state: "checked"; readonly preview: ExecChainPreview } | { readonly state: "superseded" };

/**
 * What the live base ask found (main's `ExecRunner.askBase`):
 * - `stands`: the diff on screen stands; `preview` is it with the base relabelled, under the same
 *   nonce, so a Run clicked while the remote was asked still names the latest preview.
 * - `moved`: the remote's tip is another commit, so the preview was computed again in full against
 *   it, under a new nonce, and `changed` says so.
 * - `superseded`: the preview named is no longer the request's latest (re-checked or computed again
 *   meanwhile): nothing was done, and the newer one asks for itself.
 */
export type ExecBaseAsked =
  | { readonly state: "stands"; readonly preview: ExecPreview }
  | { readonly state: "moved"; readonly changed: readonly string[]; readonly preview: ExecPreview }
  | { readonly state: "superseded" };

/**
 * The cheap re-check of a prefetched preview (main's `ExecRunner.recheck`): it `holds` (the same
 * preview, checked now), or what changed and the preview computed again. Either way `preview` carries
 * the request's latest nonce, which Run must name.
 */
export type ExecRecheck =
  | { readonly holds: true; readonly preview: ExecPreview }
  | { readonly holds: false; readonly changed: readonly string[]; readonly preview: ExecPreview };

/**
 * Whether a request's directory still matches the pin it was asked with (main's `ExecRunner.pinCheck`),
 * as the Code tab's banner says it. Checked at `checkedAt` (ms since the epoch). It changes nothing:
 * no preview is made, so the review's own preview is still the one Run must name.
 * - `match`: the tree is the one pinned; `differs`: it changed since, and Run will refuse.
 * - `not_pending`: the request is no longer waiting (`requestState`), so nothing is left to run.
 * - `unchecked`: it could not be checked (`message` says why).
 */
export type ExecPinCheck =
  | { readonly state: "match" | "differs"; readonly checkedAt: number }
  | { readonly state: "not_pending"; readonly requestState: string; readonly checkedAt: number }
  | { readonly state: "unchecked"; readonly message: string; readonly checkedAt: number };

/** A program file as the queue shows it: read without following a link, capped. */
export type ProgramFile = (
  | { readonly path: string; readonly kind: "file"; readonly text: string; readonly truncated: boolean }
  | { readonly path: string; readonly kind: "link"; readonly target: string }
  | { readonly path: string; readonly kind: "absent" | "other" }
) & {
  /**
   * Whether the pin covers it. One that is not (under an ignored directory) can change between the
   * preview and Run unnoticed, so it is not reviewed code.
   */
  readonly pinned?: boolean;
};

/**
 * What main tells a window about the run-request index (`exec/requests`, the operator's own group).
 * - `changed`: request `id` was made or moved to `state`; re-read the queue.
 * - `gap`, `error`, `live`: the feed's standing, as for a design topic.
 */
export type ExecFeedEvent =
  | { readonly topic: string; readonly kind: "changed"; readonly id: string; readonly state: string }
  | { readonly topic: string; readonly kind: "gap"; readonly message: string }
  | { readonly topic: string; readonly kind: "error"; readonly message: string }
  | { readonly topic: string; readonly kind: "live" };

/**
 * What Run started. Main runs it headless: no window opens a terminal for it, and its status and
 * output are read from the request (`exec.status`, `exec.follow`).
 */
/**
 * What Run answered: what started, or why nothing did. `recheck`: the tree changed between the
 * preview and the click, so nothing began and nothing was refused, and the window checks it again —
 * the new preview says whether it will run (a re-pin) or is refused.
 */
export type ExecRunResult = TerminalResult<ExecStarted> | { readonly ok: false; readonly error: string; readonly recheck: true };

export interface ExecStarted {
  readonly id: string;
  /** The chain it is the first step of, when Run approved a chain. */
  readonly chain?: string;
  /** The program and its arguments as they run: the resolved host program, then the request's arguments. */
  readonly argv: readonly string[];
  readonly timeoutMs: number;
}

/** A run's log, as *Open full log* reads it: untrusted text, which the renderer shows escaped. */
export interface ExecLog {
  readonly path: string;
  readonly text: string;
  readonly totalBytes: number;
  /** How many bytes from its start were left out (only its last 8 MiB are read). */
  readonly skippedBytes: number;
}

/**
 * `window.jkb.exec`: running a run request (the Executions design). The renderer names a request id
 * and nothing else: main reads the request, recomputes the pin, begins it, builds the terminal spec
 * and runs it headless itself. The generic `op` refuses the runner's own ops (`EXEC_RUNNER_OPS`)
 * and the operator-only chain ops (`EXEC_CHAIN_OPERATOR_OPS`).
 */
export interface ExecBridge {
  /** What Run would do now. Changes nothing. */
  preview(id: string): Promise<TerminalResult<ExecPreview>>;
  /**
   * The preview main computed ahead of *Review & run* (it prefetches each pending request's), or
   * `null`. Shown at once, but Run waits for `recheck` to confirm it.
   */
  prefetched(id: string): Promise<TerminalResult<ExecPreview | null>>;
  /** Re-check the preview on screen (`nonce`): the tree and the program file; recomputed if either moved. */
  recheck(id: string, nonce: string): Promise<TerminalResult<ExecRecheck>>;
  /**
   * Ask the remote, live, for the base of the preview on screen (`nonce`), within a deadline: the
   * review's one network call, which Run never waits for.
   */
  askBase(id: string, nonce: string): Promise<TerminalResult<ExecBaseAsked>>;
  /** Whether request `id`'s directory still matches its pin, checked now: the Code tab's banner. Changes nothing. */
  pin(id: string): Promise<TerminalResult<ExecPinCheck>>;
  /**
   * Run request `id`, headless in main: what started, or why nothing did (refused, expired, already
   * run, a spawn that failed).
   * `shown` is what its preview showed (`hostDir`, and `program` for a host run): if the request now
   * resolves to anything else, it is refused rather than run somewhere the operator was not shown.
   * `preview` is that preview's `nonce`: anything but the request's latest is answered with an error
   * and nothing runs.
   */
  run(id: string, shown: { readonly hostDir: string; readonly program?: string; readonly preview: string }): Promise<ExecRunResult>;
  /** Request `id`'s whole log (its last 8 MiB), read by main from the path main names: *Open full log*. */
  log(id: string): Promise<TerminalResult<ExecLog>>;
  /** What Run would do for chain `id` now: every step. Changes nothing. */
  chainPreview(id: string): Promise<TerminalResult<ExecChainPreview>>;
  /** The chain preview main computed ahead of its review, or `null`. */
  chainPrefetched(id: string): Promise<TerminalResult<ExecChainPreview | null>>;
  /** Re-check the chain preview on screen (`nonce`); recomputed if a step moved. */
  chainRecheck(id: string, nonce: string): Promise<TerminalResult<ExecChainRecheck>>;
  /** Ask the remote, live, for the base the chain's `base` steps run on: Run waits for it. */
  chainAskBase(id: string, nonce: string): Promise<TerminalResult<ExecChainBaseAsked>>;
  /**
   * Approve chain `id` and run its steps in order, headless in main: what step 1 started, or why
   * nothing did. `shown` is what the preview showed (its `nonce`, and each step's `hostDir` and host
   * `program`, in order); main approves only the chain's latest preview, and runs a step only where it
   * was shown.
   */
  chainRun(
    id: string,
    shown: { readonly preview: string; readonly steps: readonly { readonly hostDir: string; readonly program?: string }[] },
  ): Promise<TerminalResult<ExecStarted>>;
  /** Decline pending chain `id`, every step with it, with a note for the session. */
  chainDecline(id: string, note: string): Promise<TerminalResult<ExecChainView>>;
  /** Stop approved chain `id`: its running step finishes, and no later step begins. */
  chainStop(id: string): Promise<TerminalResult<ExecChainView>>;
  /**
   * Hear the run-request index. Resolves once main's group is on it: read the queue after that, and
   * no change falls between the read and the feed.
   */
  subscribe(): Promise<Outcome<null>>;
  unsubscribe(): void;
  /** Hear every exec event for this window. Returns the unsubscribe. */
  onEvent(listener: (event: ExecFeedEvent) => void): () => void;
}

/** `window.jkb`: everything the renderer can ask of the main process. */
export interface JkbBridge {
  /** `GET /v1/hello`: whether the daemon is reachable, and which schema and ops it serves. */
  hello(): Promise<Outcome<Hello>>;
  /** `POST /v1/op`: one op of `jkb serve`'s set, authenticated by main. */
  op(request: OpRequest): Promise<Outcome<OpResponse>>;
  /** Where the app is running. */
  info(): Promise<AppInfo>;
  /** The integrated terminal's PTYs. */
  readonly terminal: TerminalBridge;
  /** Live design updates. */
  readonly design: DesignBridge;
  /** The dev container, through the kit. */
  readonly container: ContainerBridge;
  /** Container dev servers forwarded to this Mac's loopback. */
  readonly preview: PreviewBridge;
  /** The needs-input feed. */
  readonly notify: NotifyBridge;
  /** Where sessions run. */
  readonly sessions: SessionsBridge;
  /** Running run requests. */
  readonly exec: ExecBridge;
  /** The Code tab's reads. */
  readonly code: CodeBridge;
  /** The app's own preferences. */
  readonly appearance: AppearanceBridge;
  /** The Work floor. */
  readonly floor: FloorBridge;
}

/** A directory entry, as the file tree shows it. A link says where it leads, and is never listed through. */
export interface CodeEntry {
  readonly name: string;
  readonly kind: "dir" | "file" | "link" | "other";
  /** For a link: what it resolves to, or `outside` (out of the directory: not followed) or `missing`. */
  readonly leadsTo?: "dir" | "file" | "other" | "outside" | "missing";
}

/** A directory's entries, sorted by name. */
export interface CodeListing {
  readonly entries: readonly CodeEntry[];
  readonly truncated: boolean;
}

/** The changed files and the base they were read against — or why no base could be verified. */
export type CodeChangesAnswer = ChangesAnswer | { readonly state: "unverified"; readonly message: string };

/**
 * `window.jkb.code`: what the Code tab reads (the Code tab design). The window never reads the disk:
 * it names a directory under the repos directory (either side's spelling) and paths in it. Main
 * reads the files, refusing a path that leads out of the directory; the host `jkb` reads git
 * (`jkb code`), never a raw `git` in main.
 */
export interface CodeBridge {
  /** The entries of directory `rel` (`""`: the directory itself) of `dir`. */
  list(dir: string, rel: string): Promise<TerminalResult<CodeListing>>;
  /** File `rel` of `dir`: its text, or what it is when it is not drawn. */
  read(dir: string, rel: string): Promise<TerminalResult<FileSide>>;
  /** The worktrees of the repository `dir` is in. */
  worktrees(dir: string): Promise<TerminalResult<WorktreesAnswer>>;
  /**
   * The files `dir` changes, with their status: against `base` as given (the base a review used),
   * or, without one, against where its `HEAD` left the verified default branch.
   */
  changes(dir: string, base?: string): Promise<TerminalResult<CodeChangesAnswer>>;
  /** One file's two sides: the work tree's, and `base`'s (at `oldPath` for a rename) when given. */
  file(dir: string, path: string, oldPath?: string, base?: string): Promise<TerminalResult<FileSidesAnswer>>;
  /**
   * What the repository `dir` is in says of `branches` (the Work tab's staging branches): where each
   * exists, how far ahead of trunk, whether merged and by what evidence, its pull request. Main
   * re-reads only when a ref they depend on moved, or on `refresh`; GitHub is asked at most once per
   * branch per five minutes.
   */
  branches(dir: string, branches: readonly string[], refresh?: boolean): Promise<TerminalResult<BranchesAnswer>>;
}
