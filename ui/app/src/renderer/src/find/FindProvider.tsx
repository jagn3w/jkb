//! Find in page (the shell design, "Find is one bar in the top bar, over what the tab shows"): one bar
//! for the window, its state, and the window's find keys. Everything runs here in the renderer: no
//! main-process, preload or bridge channel, and no reads.
//
// Mounted once, inside the navigation context so it sees which tab is on screen: a tab switch
// re-scopes the search to the new tab and keeps the query. The bar itself (`FindBar`) sits in the
// top bar and reads this context.

import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { SearchQuery, findNext as cmFindNext, openSearchPanel, setSearchQuery } from "@codemirror/search";
import { EditorView } from "@codemirror/view";

import { useNavigation } from "../navigation";
import { carry, collect, findRoot, focusOf, paint, reveal, unpaint, watch, type Collected } from "./dom";
import { IS_MAC, findKey } from "./keys";
import { findMatches, keepPlace, step, type Hit } from "./match";

/** The event a find key sends a focused terminal, which opens its own find row (`TerminalFind`). */
export const TERMINAL_FIND_EVENT = "jkb-terminal-find";

/** How long typing waits before it searches again. */
const TYPE_MS = 80;
/** The longest selection that fills the query when the bar opens. */
const SELECTION_MAX = 200;

export interface FindState {
  readonly open: boolean;
  readonly query: string;
  readonly matchCase: boolean;
  readonly total: number;
  /** The current match's index, or -1 with none. */
  readonly current: number;
  readonly capped: boolean;
  /** How many of the matches are inside closed sections. */
  readonly folded: number;
  /** The shown editors and terminals the search leaves to their own. */
  readonly editors: number;
  readonly terminals: number;
}

export interface FindApi extends FindState {
  setQuery(query: string): void;
  setMatchCase(on: boolean): void;
  next(): void;
  prev(): void;
  close(): void;
  /** Open the one shown editor's own search with the query. */
  searchEditor(): void;
  /** The bar's field, which opening focuses. */
  readonly field: React.RefObject<HTMLInputElement | null>;
}

const CLOSED: FindState = { open: false, query: "", matchCase: false, total: 0, current: -1, capped: false, folded: 0, editors: 0, terminals: 0 };

const FindContext = createContext<FindApi | undefined>(undefined);

export function useFind(): FindApi | undefined {
  return useContext(FindContext);
}

export function FindProvider({ children }: { readonly children: React.ReactNode }): React.JSX.Element {
  const { active } = useNavigation();
  const [state, setState] = useState<FindState>(CLOSED);
  const now = useRef(state);
  now.current = state;
  const field = useRef<HTMLInputElement | null>(null);
  // What the last search found, kept out of React: the nodes the hits are in.
  const found = useRef<{ collected: Collected; hits: Hit[]; root: HTMLElement; current: number } | undefined>(undefined);
  /** How many times the bar was opened: each one focuses its field. */
  const [opened, setOpened] = useState(0);
  /** The element focused before the bar opened, which closing gives the focus back to. */
  const before = useRef<Element | null>(null);

  /**
   * Search again over what the tab shows now. `fresh`: the query changed, so the place is the first
   * match on screen (and it is brought into view); otherwise the place is kept (`keepPlace`).
   */
  const search = useCallback((fresh: boolean): void => {
    const s = now.current;
    const root = findRoot(document);
    if (!s.open || root === undefined) {
      found.current = undefined;
      unpaint();
      return;
    }
    const collected = collect(root);
    const { hits, capped } = findMatches(collected.segs, s.query, { matchCase: s.matchCase });
    const last = found.current;
    let current: number;
    if (fresh || last === undefined || last.root !== root) {
      // The first match not inside a closed section, so typing does not burst folds open.
      const shown = hits.findIndex((h) => !collected.folded[h.start.seg]);
      current = hits.length === 0 ? -1 : Math.max(0, shown);
    } else {
      const prev = last.hits[last.current];
      current = keepPlace(carry(prev, last.collected.nodes, collected.nodes), hits);
    }
    found.current = { collected, hits, root, current };
    paint(hits, current, collected.nodes);
    const hit = hits[current];
    if (fresh && hit !== undefined) reveal(hit, collected.nodes, root);
    const folded = hits.reduce((n, h) => n + (collected.folded[h.start.seg] === true ? 1 : 0), 0);
    setState((p) => ({ ...p, total: hits.length, current, capped, folded, editors: collected.editors.length, terminals: collected.terminals }));
  }, []);

  /** Move to the next or previous match, opening its fold and bringing it into view. */
  const move = useCallback((dir: 1 | -1): void => {
    const f = found.current;
    if (f === undefined || f.hits.length === 0) return;
    const current = step(f.current, f.hits.length, dir);
    const hit = f.hits[current];
    if (hit === undefined) return;
    f.current = current;
    reveal(hit, f.collected.nodes, f.root);
    paint(f.hits, current, f.collected.nodes);
    setState((p) => ({ ...p, current }));
  }, []);

  const openBar = useCallback((): void => {
    const active = document.activeElement;
    if (focusOf(active) !== "bar") before.current = active;
    // A short selection on the page is what the operator wants to find.
    const sel = window.getSelection();
    const root = findRoot(document);
    const picked = sel !== null && !sel.isCollapsed && root !== undefined && sel.anchorNode !== null && root.contains(sel.anchorNode) ? sel.toString() : "";
    const query = picked.trim() !== "" && picked.length <= SELECTION_MAX ? picked : undefined;
    setState((p) => ({ ...p, open: true, ...(query === undefined ? {} : { query }) }));
    setOpened((n) => n + 1);
  }, []);

  // Each open focuses and selects the field, once the bar it is in has rendered.
  useEffect(() => {
    if (opened === 0) return;
    field.current?.focus();
    field.current?.select();
  }, [opened]);

  const close = useCallback((): void => {
    found.current = undefined;
    unpaint();
    setState((p) => ({ ...CLOSED, query: p.query, matchCase: p.matchCase }));
    const back = before.current;
    before.current = null;
    if (back instanceof HTMLElement && back !== document.body && back.isConnected && back.checkVisibility()) back.focus();
    else document.getElementById(`tab-${active ?? "sessions"}`)?.focus();
  }, [active]);

  // The query or match case changed: search again once typing pauses.
  useEffect(() => {
    if (!state.open) return undefined;
    const t = setTimeout(() => search(true), TYPE_MS);
    return () => clearTimeout(t);
  }, [state.open, state.query, state.matchCase, search]);

  // Another tab came forward: the same query over its text.
  useEffect(() => {
    if (now.current.open) search(false);
  }, [active, search]);

  // The page changed under the bar (text, a fold, a modal): count again, keeping the place.
  useEffect(() => {
    if (!state.open) return undefined;
    return watch(
      document,
      () => findRoot(document),
      () => search(false),
    );
  }, [state.open, search]);

  // The window's find keys, ahead of any field, terminal, editor or dialog that would take them
  // (`keys.ts`). The listener is registered ONCE, when the window's shell first mounts, so it is the
  // first capture listener on `window`: every dialog's own Escape listener (AskDialog, OnboardDialog,
  // AppearanceDialog, MoveConfirm, ConfirmEnd) is added later, when the dialog opens, and listeners on
  // one target run in the order they were added. Re-registering it (on a tab switch, say) would put it
  // after a dialog's, which then closed the dialog on the Escape that only meant to close find. A key
  // find acts on stops there (`stopImmediatePropagation`), so no listener after it sees the key; a key
  // it does not act on goes on untouched. What it calls is read through a ref, so nothing it depends
  // on can re-register it. No dialog has to know find exists.
  const actions = useRef({ openBar, move, close });
  actions.current = { openBar, move, close };
  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      const s = now.current;
      const action = findKey(e, { mac: IS_MAC, focus: focusOf(document.activeElement), hasQuery: s.open && s.query.trim() !== "" });
      if (action === undefined) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      const act = actions.current;
      if (action === "open") act.openBar();
      else if (action === "terminal-open") document.activeElement?.dispatchEvent(new CustomEvent(TERMINAL_FIND_EVENT, { bubbles: true }));
      else if (action === "next") act.move(1);
      else if (action === "prev") act.move(-1);
      else act.close();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  // Highlights never outlive the provider.
  useEffect(() => () => unpaint(), []);

  const searchEditor = useCallback((): void => {
    const f = found.current;
    const el = f?.collected.editors.length === 1 ? f.collected.editors[0] : undefined;
    const view = el instanceof HTMLElement ? EditorView.findFromDOM(el) : null;
    if (view === null) return;
    const { query, matchCase } = now.current;
    close();
    view.focus();
    openSearchPanel(view);
    view.dispatch({ effects: setSearchQuery.of(new SearchQuery({ search: query, caseSensitive: matchCase, literal: true })) });
    cmFindNext(view);
  }, [close]);

  const api = useMemo<FindApi>(
    () => ({
      ...state,
      setQuery: (query) => setState((p) => ({ ...p, query })),
      setMatchCase: (matchCase) => setState((p) => ({ ...p, matchCase })),
      next: () => move(1),
      prev: () => move(-1),
      close,
      searchEditor,
      field,
    }),
    [state, move, close, searchEditor],
  );

  return <FindContext.Provider value={api}>{children}</FindContext.Provider>;
}
