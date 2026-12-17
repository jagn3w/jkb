//! An image dropped or pasted on a terminal (the Sessions design, "An image dropped or pasted on a
//! session reaches it by path"): the renderer's half. It takes the files a drop or a paste carries,
//! refuses what is plainly not an image this takes before reading a byte, hands the rest to main,
//! and types the path main answers into the terminal.
//
// DOM-free apart from the two `DataTransfer`-shaped readers, so the flow is tested without a window.

import { dropRefusal } from "../../../shared/drops";
import type { TerminalResult } from "../../../shared/terminal";

/** The part of a `File` this reads. */
export interface DroppedFile {
  readonly name: string;
  readonly type: string;
  readonly size: number;
  arrayBuffer(): Promise<ArrayBuffer>;
}

/** The part of a `DataTransfer` (a drop's, or a paste's `clipboardData`) this reads. */
export interface Carried {
  readonly types: readonly string[];
  readonly files: { readonly length: number; item(i: number): DroppedFile | null };
  readonly items?: { readonly length: number; [i: number]: { readonly kind: string; getAsFile(): DroppedFile | null } | undefined };
}

/** Whether a drag carries files (rather than text or a link): the only drags a terminal takes. */
export function carriesFiles(carried: Pick<Carried, "types"> | null | undefined): boolean {
  return carried !== null && carried !== undefined && carried.types.includes("Files");
}

/**
 * The files `carried` holds: its `files`, or, when that is empty, its file items (a screenshot pasted
 * from the clipboard is an item, and some platforms list it only there). Empty for text.
 */
export function filesOf(carried: Carried | null | undefined): DroppedFile[] {
  if (carried === null || carried === undefined) return [];
  const out: DroppedFile[] = [];
  for (let i = 0; i < carried.files.length; i++) {
    const f = carried.files.item(i);
    if (f !== null) out.push(f);
  }
  if (out.length > 0 || carried.items === undefined) return out;
  for (let i = 0; i < carried.items.length; i++) {
    const item = carried.items[i];
    if (item?.kind !== "file") continue;
    const f = item.getAsFile();
    if (f !== null) out.push(f);
  }
  return out;
}

/**
 * The files a paste hands over, or none when the paste is text and so xterm's own. A clipboard that
 * holds plain text is text, even with an image beside it: copying cells from a spreadsheet or a
 * passage from a word processor puts a picture of them there too, and pasting that text must stay a
 * text paste. A screenshot, or an image copied from a browser, holds no plain text.
 */
export function pastedFiles(clipboard: Carried | null | undefined): DroppedFile[] {
  if (clipboard === null || clipboard === undefined || clipboard.types.includes("text/plain")) return [];
  return filesOf(clipboard);
}

/** What taking files needs of its terminal. */
export interface DropTarget {
  /** The running program's PTY id, or `undefined` when nothing runs. */
  id(): number | undefined;
  /** Main's copy (`window.jkb.terminal.drop`): the text to type, or why not. */
  drop(id: number, bytes: Uint8Array, name: string): Promise<TerminalResult<string>>;
  /** Type `text` in as a paste (xterm's `paste`, so a program that asked for bracketed paste sees one). */
  paste(text: string): void;
  /** Say something at the terminal, never to its program. */
  note(text: string): void;
}

/**
 * Take `files`, in order: each is refused with a note, or copied by main and its path typed in.
 * A path is typed only into the program it was copied for: one that ended or was replaced meanwhile
 * gets nothing.
 */
export async function takeFiles(files: readonly DroppedFile[], target: DropTarget): Promise<void> {
  for (const file of files) {
    const id = target.id();
    if (id === undefined) {
      target.note("[nothing runs here to take the image]");
      return;
    }
    const refused = dropRefusal(file);
    if (refused !== undefined) {
      target.note(`[${refused}]`);
      continue;
    }
    let answer: TerminalResult<string>;
    try {
      answer = await target.drop(id, new Uint8Array(await file.arrayBuffer()), file.name);
    } catch (e) {
      answer = { ok: false, error: e instanceof Error ? e.message : String(e) };
    }
    if (!answer.ok) {
      target.note(`[${answer.error}]`);
      continue;
    }
    if (target.id() === id) target.paste(answer.value);
  }
}

/** The part of a drag event the window guard reads. */
interface DragLike {
  readonly dataTransfer: (Pick<Carried, "types"> & { dropEffect: string }) | null;
  readonly defaultPrevented: boolean;
  preventDefault(): void;
}

/**
 * A file dragged over or dropped anywhere a terminal (or an editor) did not take it is refused, so
 * the window never navigates to it. Main's `will-navigate` refusal stays behind this; this is what
 * the operator sees (a drag that is not allowed), rather than a navigation refused after the fact.
 */
export function guardFileDrops(win: { addEventListener(type: "dragover" | "drop", listener: (e: DragLike) => void): void }): void {
  win.addEventListener("dragover", (e) => {
    if (e.defaultPrevented || !carriesFiles(e.dataTransfer)) return;
    e.preventDefault();
    if (e.dataTransfer !== null) e.dataTransfer.dropEffect = "none";
  });
  win.addEventListener("drop", (e) => {
    if (carriesFiles(e.dataTransfer)) e.preventDefault();
  });
}
