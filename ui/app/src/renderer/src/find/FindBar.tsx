//! The find bar (the shell design, "Find is one bar in the top bar, over what the tab shows"): the
//! query, how many matches, previous and next, match case, and close. One component in two places:
//! the top bar's, over what the tab shows (`PageFindBar`), and a terminal's find row over its
//! scrollback (`TerminalFind`, in terminal/TerminalChrome.tsx).
//
// It carries `data-find-skip`, so the page's find never counts the text typed into it.

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { IS_MAC, moveKeyNames, openKeyName, terminalKeyName } from "./keys";
import { useFind } from "./FindProvider";

/** What the count reads: the page's matches, or whether the terminal found one. */
export type FindResult =
  | { readonly mode: "page"; readonly total: number; readonly current: number; readonly capped: boolean; readonly folded: number }
  | { readonly mode: "terminal"; readonly found: boolean | undefined };

export interface FindBarProps {
  readonly result: FindResult;
  readonly query: string;
  readonly onQuery: (query: string) => void;
  readonly matchCase: boolean;
  readonly onMatchCase: (on: boolean) => void;
  readonly onPrev: () => void;
  readonly onNext: () => void;
  readonly onClose: () => void;
  readonly fieldRef?: React.Ref<HTMLInputElement>;
  /** The field's own keys (a terminal's row handles Enter and Escape itself). */
  readonly onFieldKey?: (e: React.KeyboardEvent<HTMLInputElement>) => void;
  /** Whatever the bar adds before its close button (the page's note on editors and terminals). */
  readonly children?: React.ReactNode;
}

/** "3 of 12", "10000+" past the cap, "No matches", "Found", or nothing before the first search. */
export function countLabel(result: FindResult, query: string): string {
  if (query.trim() === "") return "";
  if (result.mode === "terminal") return result.found === undefined ? "" : result.found ? "Found" : "No matches";
  if (result.total === 0) return "No matches";
  return `${result.current + 1} of ${result.total}${result.capped ? "+" : ""}`;
}

export function FindBar(p: FindBarProps): React.JSX.Element {
  const keys = moveKeyNames(IS_MAC);
  const { result } = p;
  const page = result.mode === "page";
  const count = countLabel(result, p.query);
  const none = count === "No matches";
  const label = page ? "Find on this tab" : "Find in this terminal";
  return (
    <div className="find-bar" data-mode={result.mode} data-find-skip="" data-find-bar={result.mode} role="search" aria-label={label}>
      <input
        ref={p.fieldRef}
        className="find-field"
        type="text"
        value={p.query}
        placeholder="Find"
        spellCheck={false}
        autoComplete="off"
        aria-label={label}
        aria-description={page ? EXPLAIN.find.field(openKeyName(IS_MAC), keys.next, keys.prev) : EXPLAIN.find.terminalField("Shift+Enter")}
        data-none={none || undefined}
        onChange={(e) => p.onQuery(e.target.value)}
        onKeyDown={p.onFieldKey}
      />
      {count !== "" &&
        (result.mode === "page" ? (
          <Explained text={EXPLAIN.find.count(result.total, result.folded, result.capped)} className="find-count" data={{ "data-none": none ? "" : undefined }}>
            {count}
          </Explained>
        ) : (
          <Explained text={EXPLAIN.find.terminalResult(result.found === true)} className="find-count" data={{ "data-none": none ? "" : undefined }}>
            {count}
          </Explained>
        ))}
      <button type="button" className="find-button" aria-label="Previous match" aria-description={EXPLAIN.find.prev(page ? keys.prev : "Shift+Enter")} onClick={p.onPrev}>
        ↑
      </button>
      <button type="button" className="find-button" aria-label="Next match" aria-description={EXPLAIN.find.next(page ? keys.next : "Enter")} onClick={p.onNext}>
        ↓
      </button>
      <button
        type="button"
        className="find-button find-case"
        aria-label="Match case"
        aria-pressed={p.matchCase}
        aria-description={EXPLAIN.find.matchCase}
        onClick={() => p.onMatchCase(!p.matchCase)}
      >
        Aa
      </button>
      {p.children}
      <button
        type="button"
        className="find-button find-close"
        aria-label="Close find"
        aria-description={page ? EXPLAIN.find.close : EXPLAIN.find.terminalClose}
        onClick={p.onClose}
      >
        ×
      </button>
    </div>
  );
}

/** What the page's note says it leaves to their own search: "skips editor", "skips 2 terminals". */
function elsewhereWords(editors: number, terminals: number): string {
  const one = (n: number, word: string): string => (n === 1 ? word : `${n} ${word}s`);
  if (terminals === 0) return `skips ${one(editors, "editor")}`;
  if (editors === 0) return `skips ${one(terminals, "terminal")}`;
  return "skips editors, terminals";
}

/** The top bar's find bar, while it is open. */
export function PageFindBar(): React.JSX.Element | null {
  const find = useFind();
  if (find === undefined || !find.open) return null;
  // One editor and nothing else left out: its button says so on its own, and the note would crowd
  // the tabs in a narrow window.
  const handOff = find.editors === 1 && find.query.trim() !== "";
  const note = find.editors + find.terminals > 0 && !(handOff && find.terminals === 0);
  return (
    <FindBar
      result={{ mode: "page", total: find.total, current: find.current, capped: find.capped, folded: find.folded }}
      query={find.query}
      onQuery={find.setQuery}
      matchCase={find.matchCase}
      onMatchCase={find.setMatchCase}
      onPrev={find.prev}
      onNext={find.next}
      onClose={find.close}
      fieldRef={find.field}
    >
      {note && (
        <Explained text={EXPLAIN.find.elsewhere(find.editors, find.terminals, openKeyName(IS_MAC), terminalKeyName(IS_MAC))} className="find-elsewhere">
          {elsewhereWords(find.editors, find.terminals)}
        </Explained>
      )}
      {handOff && (
        <button type="button" className="find-button find-editor" aria-description={EXPLAIN.find.searchEditor} onClick={find.searchEditor}>
          Search editor
        </button>
      )}
    </FindBar>
  );
}
