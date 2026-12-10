//! The one way the app's terminals die (the integrated terminal design, "Ending a working session is
//! never one click").
//
// Plain Node (no Electron), so it is tested with stand-ins. Everything outside it is injected for the
// same reason.
//
// Every exit goes through `TerminalExits.exit`: *End session…* and a pane or shell close (one
// terminal, which the renderer already asked about), closing a window, quitting, a reload, a renderer
// that crashed or navigated. It (1) asks once when Claude sessions run, for the exits that can still
// be refused (`exitAsks`: a window's close and a quit; a crash or a navigation already happened), and
// (2) records the end of exactly the registry holds whose process this app's terminal ended
// (`ownedHolds`: by the pid and pid namespace the container's end proved, never by start time), with
// the reason `ended_here`, so the session shows *Ended* with *Resume here*, never *Live elsewhere*.
// Nothing else calls `TerminalHost.closeAll`.

import { decodeSessionPage, sessionOps, type OpRequest, type OpResponse, type Outcome, type SessionHolder } from "@jkb/core";

import type { TerminalSpec } from "../shared/terminal";
import { closeQuestion, type CloseQuestion } from "./closeGuard";
import type { EndProof, Ended } from "./terminals";

/** The registry's reason for a session the app ended: what the Sessions tab words "you ended it here". */
export const ENDED_HERE = "ended_here";

/**
 * How the app's terminals are going:
 * - `close`: one terminal, at the renderer's ask (*End session…*, a shell's ×), which asked first;
 * - `window`: a window is closing, which can still be refused;
 * - `quit`: the app is quitting, which can still be refused;
 * - `gone`: a window closed (after its own ask, or with no question to ask);
 * - `navigate`: a window's page reloaded or navigated (already under way);
 * - `crash`: a window's renderer died;
 * - `shutdown`: the app is exiting, after its quit was asked about.
 */
export type ExitKind = "close" | "window" | "quit" | "gone" | "navigate" | "crash" | "shutdown";

/** Whether an exit asks before it ends Claude sessions: only the ones that can still be refused. */
export function exitAsks(kind: ExitKind): boolean {
  return kind === "window" || kind === "quit";
}

/** An instance's pid namespace part, as `jkb_cli::notify::instance_from` cleans it. */
function cleanPart(s: string): string {
  return [...s].filter((c) => c >= " " && c !== "\x7f" && c !== "#" && c !== "/").slice(0, 48).join("");
}

/**
 * The live holds of the sessions the app's terminals ran whose process those terminals ended: the
 * same session, the pid the container's end named, and an instance in that pid namespace (its
 * `/pidns` part). Never chosen by start time: a `claude --resume` of the same session elsewhere is
 * another process with another pid, and is left live.
 */
export function ownedHolds(holders: readonly SessionHolder[], ended: readonly { readonly session: string; readonly proof: EndProof }[]): SessionHolder[] {
  return holders.filter(
    (h) =>
      h.endedAt === null &&
      ended.some(
        ({ session, proof }) =>
          h.session === session &&
          h.pid === proof.pid &&
          proof.pidns !== "" &&
          h.instance.endsWith(`/${cleanPart(proof.pidns)}`),
      ),
  );
}

/** What an exit did. */
export type ExitResult =
  | { readonly kind: "kept" }
  | { readonly kind: "ended"; readonly ended: readonly Ended[]; readonly recorded: number; readonly problem?: string };

export interface ExitDeps {
  /** The Claude sessions running in `owner`'s terminals, or every window's (`TerminalHost.sessions`). */
  sessions(owner: number | undefined): TerminalSpec[];
  /** End `owner`'s terminals, or every terminal (`TerminalHost.closeAll`). */
  closeAll(owner: number | undefined): Promise<Ended[]>;
  /** End one terminal (`TerminalHost.closeOne`). */
  closeOne(owner: number, id: unknown): Promise<{ readonly ok: true; readonly value: Ended } | { readonly ok: false; readonly error: string }>;
  /** Ask `question` over `owner`'s window (or the focused one): whether to end them. */
  ask(question: CloseQuestion, owner: number | undefined): Promise<boolean>;
  /** One daemon op (`DaemonClient.op`). */
  op(request: OpRequest): Promise<Outcome<OpResponse>>;
  log(message: string): void;
}

/** The most registry pages read to find the holds to end. */
const MAX_PAGES = 10;

export class TerminalExits {
  constructor(private readonly deps: ExitDeps) {}

  /**
   * Terminals are going: `scope.owner`'s (every window's when absent), or just `scope.id` of it. Asks
   * first when the exit can be refused and Claude sessions run (`exitAsks`); kept, nothing ends. Else
   * every terminal in scope is ended and the sessions among them are recorded ended.
   */
  async exit(scope: { readonly owner?: number; readonly id?: number }, kind: ExitKind): Promise<ExitResult> {
    if (exitAsks(kind)) {
      const question = closeQuestion(this.deps.sessions(scope.owner), kind === "quit" ? "quit" : "window");
      if (question !== undefined && !(await this.deps.ask(question, scope.owner))) return { kind: "kept" };
    }
    let ended: Ended[];
    if (scope.id !== undefined && scope.owner !== undefined) {
      const one = await this.deps.closeOne(scope.owner, scope.id);
      if (!one.ok) return { kind: "ended", ended: [], recorded: 0, problem: one.error };
      ended = [one.value];
    } else {
      ended = await this.deps.closeAll(scope.owner);
    }
    const recorded = await this.record(ended);
    return { kind: "ended", ended, ...recorded };
  }

  /** Record the sessions among `ended` whose end was proved, as ended here. */
  private async record(ended: readonly Ended[]): Promise<{ recorded: number; problem?: string }> {
    const proved = ended.flatMap((e) =>
      e.spec.sessionUuid !== undefined && e.end.confirmed && e.proof !== undefined ? [{ session: e.spec.sessionUuid, proof: e.proof }] : [],
    );
    if (proved.length === 0) return { recorded: 0 };
    const holders: SessionHolder[] = [];
    let after: string | undefined;
    for (let page = 0; page < MAX_PAGES; page++) {
      const answer = decodeSessionPage(await this.deps.op(sessionOps.list(false, after)));
      if (!answer.ok) return this.failed(`could not read the session registry: ${answer.error.message}`);
      holders.push(...answer.value.holders);
      if (answer.value.next === null || answer.value.next === after) break;
      after = answer.value.next;
    }
    let recorded = 0;
    for (const h of ownedHolds(holders, proved)) {
      const answer = await this.deps.op(endedOp(h));
      if (!answer.ok) return this.failed(`could not record ${h.session} ended: ${answer.error.message}`, recorded);
      recorded++;
    }
    return { recorded };
  }

  private failed(problem: string, recorded = 0): { recorded: number; problem: string } {
    this.deps.log(`session end: ${problem}`);
    return { recorded, problem };
  }
}

/**
 * The View menu. A packaged app offers no Reload or Force Reload (Cmd/Ctrl+R): a reload ends every
 * terminal in the window, after it has started, where nothing can ask first. A dev build keeps them
 * for its own edit-and-reload loop; its reloads still go through `TerminalExits.exit` ("navigate"),
 * which records what they end.
 */
export function viewMenu(packaged: boolean): { readonly label: string; readonly submenu: readonly { readonly role?: string; readonly type?: "separator" }[] } {
  return {
    label: "View",
    submenu: [
      ...(packaged ? [] : [{ role: "reload" }, { role: "forceReload" }]),
      { role: "toggleDevTools" },
      { type: "separator" as const },
      { role: "resetZoom" },
      { role: "zoomIn" },
      { role: "zoomOut" },
      { type: "separator" as const },
      { role: "togglefullscreen" },
    ],
  };
}

/** `session.ended` for a hold the app ended: its process, with the reason `ended_here`. */
export function endedOp(h: Pick<SessionHolder, "session" | "pid" | "instance">): OpRequest {
  return { op: "session.ended", session: h.session, reason: ENDED_HERE, pid: h.pid, instance: h.instance };
}
