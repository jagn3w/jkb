//! Which key press is find's, and what it does there: the rule in one place (the shell design, "Find
//! is one bar in the top bar, over what the tab shows"), as navigation.ts keeps Back's. No other file
//! tests for F, G or F3 with a modifier (find.test.mjs checks).
//
// - Cmd+F (macOS) or Ctrl+F opens the page's bar; in a focused terminal, Cmd+F opens the terminal's
//   own search instead, and off macOS Ctrl+F stays the shell's (readline's forward-char) while
//   Ctrl+Shift+F opens the terminal's search, as VS Code and GNOME Terminal do.
// - In a focused CodeMirror editor every find key is CodeMirror's own (its search panel, its Mod-g).
// - Cmd+G / Shift+Cmd+G (macOS) and F3 / Shift+F3 move between matches once the bar has a query.
// - Enter / Shift+Enter and Esc are the bar's only while its field has the focus.
// - Ctrl+F on macOS is left alone: in a field it is Cocoa's emacs binding.

/** Where the keyboard's focus is, as find sees it. */
export type FindFocus = "page" | "bar" | "terminal" | "editor";

export type FindAction = "open" | "next" | "prev" | "close" | "terminal-open";

export interface FindKeyEvent {
  readonly key: string;
  readonly metaKey: boolean;
  readonly ctrlKey: boolean;
  readonly altKey: boolean;
  readonly shiftKey: boolean;
  /** A key pressed while an input method composes text belongs to it. */
  readonly isComposing?: boolean;
}

export interface FindKeyContext {
  readonly mac: boolean;
  readonly focus: FindFocus;
  /** The page's bar is open with a query to move through. */
  readonly hasQuery: boolean;
}

/** What `e` does to find, or `undefined` when it is not find's key. */
export function findKey(e: FindKeyEvent, ctx: FindKeyContext): FindAction | undefined {
  if (e.isComposing === true) return undefined;
  const f = e.key === "f" || e.key === "F";
  const g = e.key === "g" || e.key === "G";
  const editor = ctx.focus === "editor";
  if (ctx.mac) {
    const cmd = e.metaKey && !e.ctrlKey && !e.altKey;
    if (f && cmd && !e.shiftKey) {
      if (editor) return undefined;
      return ctx.focus === "terminal" ? "terminal-open" : "open";
    }
    if (g && cmd) return ctx.hasQuery && !editor ? (e.shiftKey ? "prev" : "next") : undefined;
  } else {
    const ctrl = e.ctrlKey && !e.metaKey && !e.altKey;
    if (f && ctrl) {
      if (editor) return undefined;
      if (ctx.focus === "terminal") return e.shiftKey ? "terminal-open" : undefined;
      return e.shiftKey ? undefined : "open";
    }
    if (e.key === "F3" && !e.ctrlKey && !e.metaKey && !e.altKey) return ctx.hasQuery && !editor ? (e.shiftKey ? "prev" : "next") : undefined;
  }
  if (ctx.focus !== "bar" || e.metaKey || e.ctrlKey || e.altKey) return undefined;
  if (e.key === "Enter") return e.shiftKey ? "prev" : "next";
  if (e.key === "Escape" && !e.shiftKey) return "close";
  return undefined;
}

/** Whether this window runs on macOS, read once. */
export const IS_MAC: boolean = typeof navigator !== "undefined" && navigator.platform.startsWith("Mac");

/** How the shortcut to open the bar is spelled on this machine, for its explanation. */
export const openKeyName = (mac: boolean): string => (mac ? "⌘F" : "Ctrl+F");
/** How the shortcuts to move between matches are spelled on this machine. */
export const moveKeyNames = (mac: boolean): { readonly next: string; readonly prev: string } =>
  mac ? { next: "Enter or ⌘G", prev: "Shift+Enter or ⇧⌘G" } : { next: "Enter or F3", prev: "Shift+Enter or Shift+F3" };
/** How the terminal's own search is opened on this machine. */
export const terminalKeyName = (mac: boolean): string => (mac ? "⌘F" : "Ctrl+Shift+F");
