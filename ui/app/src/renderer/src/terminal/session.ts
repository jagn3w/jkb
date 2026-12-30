//! One terminal's xterm.js instance and the PTY behind it.
//
// Lives outside React: a terminal's screen and scrollback must survive its view being re-rendered,
// so the xterm element is created once and put into its placement's view. It is never taken from
// a view still in the document (the integrated terminal design, "One host element"); only a view
// React has removed gives it up. Its size is its placement's (`geometry.ts`), never its own fit.

import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { Terminal, type ITheme } from "@xterm/xterm";

import { FLOW, chunkWrite, type TerminalEnd, type TerminalEvent, type TerminalSpec } from "../../../shared/terminal";
import type { Keyboard } from "../ask/ask";
import { carriesFiles, filesOf, pastedFiles, takeFiles, type DroppedFile } from "./drop";
import type { Member, Size } from "./geometry";
import type { TerminalEventRouter } from "./router";
import type { TerminalStatus } from "./state";
import { TerminalRun } from "./run";
import { MIN_CONTRAST_RATIO, themeFrom } from "./theme";

/** The terminal's colours, from the design tokens, so it follows the app's light and dark. */
export function themeFromTokens(): ITheme {
  const css = getComputedStyle(document.documentElement);
  return themeFrom((name) => css.getPropertyValue(name));
}

function monoFont(): string {
  return getComputedStyle(document.documentElement).getPropertyValue("--font-mono").trim() || "monospace";
}

/** Resolves once the terminal's font has loaded (or failed to: the fallback is drawn then). */
function fontLoaded(): Promise<void> {
  try {
    return document.fonts.load(`13px ${monoFont()}`).then(
      () => undefined,
      () => undefined,
    );
  } catch {
    return Promise.resolve();
  }
}

/** Dim text, for the lines the terminal itself writes (an exit, a failure to start). */
const note = (text: string): string => `\r\n\x1b[2m${text}\x1b[22m\r\n`;

/** What a terminal asks of its placement (`geometry.ts`'s `Bay`). */
export interface Placed {
  /** The size its program starts at: the placement's, once that has been measured. */
  size(): Promise<Size>;
  /** Its xterm has opened, so it can be measured. */
  opened(): void;
}

export class TerminalSession implements Member {
  readonly term: Terminal;
  private readonly fitAddon = new FitAddon();
  /**
   * Its find row's search over the scrollback. Without decorations: xterm 6 draws them through its
   * proposed API, which stays off (`allowProposedApi`), so the row says found or not, without a count.
   */
  private readonly searchAddon = new SearchAddon();
  private readonly host: HTMLDivElement;
  private opened = false;
  private opening: Promise<void> | undefined;
  private disposed = false;
  /** The person selected it before its xterm could take the focus (the font was still loading). */
  private focusWanted = false;
  /** When its programs start and end (`run.ts`); this class only draws them. */
  private readonly run: TerminalRun;
  /** Drawn output not yet acknowledged to main, and the PTY it came from. */
  private drawn = { id: -1, chars: 0 };

  constructor(
    private readonly router: TerminalEventRouter,
    private readonly onStatus: (status: TerminalStatus) => void,
    private readonly placed: Placed,
  ) {
    this.term = new Terminal({
      fontFamily: monoFont(),
      fontSize: 13,
      lineHeight: 1.2,
      cursorBlink: true,
      scrollback: 10_000,
      allowProposedApi: false,
      minimumContrastRatio: MIN_CONTRAST_RATIO,
      theme: themeFromTokens(),
    });
    this.term.loadAddon(this.fitAddon);
    this.term.loadAddon(this.searchAddon);
    this.term.onData((data) => this.send(data));
    this.term.onResize(({ cols, rows }) => {
      const id = this.run.id;
      if (id !== undefined) window.jkb.terminal.resize(id, cols, rows);
    });
    this.host = document.createElement("div");
    this.host.className = "terminal-host";
    // An image dropped here, or pasted while this terminal has the focus, is copied by main and its
    // path typed in (`drop.ts`). Only a drag carrying files is taken, so a drop never reaches the
    // window, which would navigate to the file. A paste of text is xterm's own (`pastedFiles`): the
    // listener runs in the capture phase, before xterm's on its textarea, and steps aside for it.
    this.host.addEventListener("dragover", (e) => {
      if (!carriesFiles(e.dataTransfer)) return;
      e.preventDefault();
      if (e.dataTransfer !== null) e.dataTransfer.dropEffect = "copy";
    });
    this.host.addEventListener("drop", (e) => {
      if (!carriesFiles(e.dataTransfer)) return;
      e.preventDefault();
      e.stopPropagation();
      void this.take(filesOf(e.dataTransfer));
    });
    this.host.addEventListener(
      "paste",
      (e) => {
        const files = pastedFiles(e.clipboardData);
        if (files.length === 0) return;
        e.preventDefault();
        e.stopPropagation();
        void this.take(files);
      },
      { capture: true },
    );
    this.run = new TerminalRun(
      { open: (spec, cols, rows) => window.jkb.terminal.open(spec, cols, rows), close: (id) => window.jkb.terminal.close(id) },
      {
        // Open at size: the placement's, so the program's first frame is drawn at the size it
        // keeps, never at xterm's 80x24 and re-flowed by the first fit.
        size: async () => {
          const size = await this.placed.size();
          this.resize(size);
          return { cols: this.term.cols, rows: this.term.rows };
        },
        note: (text) => this.writeNote(text),
        status: (status) => this.onStatus(status),
        attach: (id) => {
          this.router.claim(id, (event) => this.receive(id, event));
          // The size may have changed while the open was in flight.
          window.jkb.terminal.resize(id, this.term.cols, this.term.rows);
        },
        detach: (id) => this.router.retire(id),
      },
    );
  }

  private send(data: string): void {
    const id = this.run.id;
    if (id === undefined) return;
    for (const chunk of chunkWrite(data)) window.jkb.terminal.write(id, chunk);
  }

  /** Copy dropped or pasted images through main and type their paths in (`takeFiles`). */
  private take(files: readonly DroppedFile[]): Promise<void> {
    return takeFiles(files, {
      id: () => (this.disposed ? undefined : this.run.id),
      drop: (id, bytes, name) => window.jkb.terminal.drop(id, bytes, name),
      paste: (text) => {
        if (!this.disposed) this.term.paste(text);
      },
      note: (text) => this.writeNote(text),
    });
  }

  /**
   * This terminal as a keyboard the operator's question is typed on (`ask.ts`'s `typeQuestion`): what
   * it types goes only to the program it was meant for. A paste is sent as `bracketedPaste` spells it,
   * not through xterm's `paste`, which needs the terminal to have been drawn: a session in the pane
   * can be asked before it was ever shown.
   */
  keyboard(): Keyboard {
    return {
      id: () => (this.disposed ? undefined : this.run.id),
      bracketed: () => !this.disposed && this.term.modes.bracketedPasteMode,
      keys: (id, data) => {
        if (!this.disposed && this.run.id === id) this.send(data);
      },
    };
  }

  /** xterm drew `chars` of `id`'s output: tell main in batches, so it reads the PTY again (`FLOW`). */
  private drew(id: number, chars: number): void {
    if (this.drawn.id !== id) this.drawn = { id, chars: 0 };
    this.drawn.chars += chars;
    if (this.drawn.chars >= FLOW.ackBatch) {
      window.jkb.terminal.ack(id, this.drawn.chars);
      this.drawn.chars = 0;
    }
  }

  private writeNote(text: string): void {
    if (!this.disposed) this.term.write(note(text));
  }

  /**
   * Show the terminal in `container`. Its host element is put there once and stays: it is never
   * taken from a view still in the document, only from one React has removed. The first time, xterm
   * is opened only once the monospace font has loaded: it measures its cell from the font when it
   * opens and never again on its own, so a terminal opened on the fallback font keeps the
   * fallback's cell size and draws the real glyphs into it. Attaching neither fits nor focuses:
   * the placement sizes it (`geometry.ts`), and only the person's selection focuses it.
   */
  attach(container: HTMLElement): void {
    const parent = this.host.parentElement;
    if (parent !== container && (parent === null || !parent.isConnected)) container.appendChild(this.host);
    this.opening ??= fontLoaded().then(() => {
      if (this.disposed) return;
      this.term.open(this.host);
      this.opened = true;
      this.placed.opened();
      if (this.focusWanted) this.focus();
    });
  }

  /**
   * The size this terminal would fit its view at, or `undefined` when it cannot be measured now
   * (not opened, hidden, or a size xterm cannot take). Measuring never resizes.
   */
  measure(): Size | undefined {
    if (!this.opened || this.host.clientWidth === 0 || this.host.clientHeight === 0) return undefined;
    try {
      const dims = this.fitAddon.proposeDimensions();
      if (dims === undefined || !Number.isFinite(dims.cols) || !Number.isFinite(dims.rows)) return undefined;
      return { cols: dims.cols, rows: dims.rows };
    } catch {
      return undefined; // Not yet measurable (fonts loading).
    }
  }

  /** Take `size`, unmeasured: what every terminal of a placement does when it is measured. */
  resize(size: Size): void {
    if (this.disposed || (this.term.cols === size.cols && this.term.rows === size.rows)) return;
    this.term.resize(size.cols, size.rows);
  }

  /**
   * Take the focus (the person selected this terminal), or give up a wish to: `false` when they
   * selected another before this one's xterm had opened.
   */
  focus(wanted = true): void {
    this.focusWanted = wanted && !this.opened;
    if (wanted && this.opened && !this.disposed) this.term.focus();
  }

  /**
   * Find `query` in the screen and scrollback, after the current match (`dir` 1) or before it (-1),
   * and select it, scrolling to it. `incremental` while the query is typed, so the match grows in
   * place. Answers whether one was found.
   */
  find(query: string, options: { readonly caseSensitive: boolean; readonly dir: 1 | -1; readonly incremental?: boolean }): boolean {
    if (this.disposed || query === "") return false;
    const o = { caseSensitive: options.caseSensitive, ...(options.incremental === true ? { incremental: true } : {}) };
    return options.dir === 1 ? this.searchAddon.findNext(query, o) : this.searchAddon.findPrevious(query, o);
  }

  /** The find row closed: clear what it selected. */
  endFind(): void {
    if (!this.disposed) this.searchAddon.clearDecorations();
  }

  setTheme(theme: ITheme): void {
    this.term.options.theme = theme;
  }

  /**
   * Start (or start again) the program `spec` names, ending the one running first (`TerminalRun`):
   * not while the last end is unconfirmed, unless `override` (the person's Restart).
   */
  start(spec: TerminalSpec, options: { readonly override?: boolean } = {}): Promise<void> {
    return this.run.start(spec, options);
  }

  /**
   * What runs in the terminal's foreground (main's `TerminalHost.foreground`): a program's name,
   * `null` when the shell itself is, or `undefined` when that could not be told or nothing runs.
   */
  async foreground(): Promise<string | null | undefined> {
    const id = this.run.id;
    if (id === undefined) return undefined;
    try {
      const answer = await window.jkb.terminal.foreground(id);
      return answer.ok ? answer.value : undefined;
    } catch {
      return undefined;
    }
  }

  /** End the program (the tab is closing), and answer how that went; the screen stays and says so. */
  async end(): Promise<TerminalEnd | undefined> {
    const end = await this.run.stop();
    if (end !== undefined && !end.confirmed) this.writeNote(`[${end.detail}] Close the tab again to forget it.`);
    return end;
  }

  private receive(id: number, event: TerminalEvent): void {
    if (id !== this.run.id) return;
    if (event.kind === "data") {
      const chars = event.data.length;
      this.term.write(event.data, () => this.drew(id, chars));
      return;
    }
    this.run.exited(id);
    this.term.write(note(event.signal ? `[ended by signal ${event.signal}]` : `[exited with code ${event.exitCode}]`));
    this.onStatus({ kind: "exited", exitCode: event.exitCode, ...(event.signal ? { signal: event.signal } : {}) });
  }

  /** Dispose of the screen and end the program; answers how the end went. */
  dispose(): Promise<TerminalEnd | undefined> {
    this.disposed = true;
    const end = this.run.dispose();
    this.term.dispose();
    this.host.remove();
    return end;
  }
}
