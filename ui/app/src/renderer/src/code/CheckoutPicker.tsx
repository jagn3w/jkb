//! The Code tab's checkout picker: a button naming the checkout open, and a list of the repository's
//! checkouts in sections — its own folder, the other checkouts, and Claude Code's agent copies folded
//! under one row with their count, since dozens of them would bury the rest. A native `<select>`
//! cannot fold a section, so this is a small listbox of its own, with arrow keys, Home and End, Enter,
//! Escape and type-ahead.

import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import type { CheckoutChoice, CheckoutGroups } from "./model";

/** A row the picker can stand on: a checkout, or the agent copies' fold. */
type Item = { readonly kind: "choice"; readonly choice: CheckoutChoice } | { readonly kind: "agents" };

/** A row the picker offers beside the repository's checkouts: a review's directory. */
export interface ExtraChoice {
  readonly path: string;
  readonly name: string;
  readonly detail: string;
}

/** How long a pause ends a type-ahead word. */
const TYPE_AHEAD_MS = 600;

/**
 * Whether the agent copies are unfolded: as the operator last left them for this repository, and
 * always when the checkout open is one of them, so the open one is never hidden.
 */
export function agentsShown(groups: CheckoutGroups, value: string | undefined, remembered: boolean): boolean {
  return remembered || groups.agents.choices.some((c) => c.path === value);
}

export function CheckoutPicker({
  groups,
  value,
  extra,
  disabled,
  agentsOpen,
  onAgentsOpen,
  onPick,
  initiallyOpen = false,
}: {
  readonly groups: CheckoutGroups;
  /** The checkout open. */
  readonly value: string | undefined;
  readonly extra?: ExtraChoice | undefined;
  readonly disabled: boolean;
  /** Whether the agent copies were left unfolded for this repository. */
  readonly agentsOpen: boolean;
  readonly onAgentsOpen: (open: boolean) => void;
  readonly onPick: (path: string) => void;
  /** Drawn open: for a test, which has no clicks. */
  readonly initiallyOpen?: boolean;
}): React.JSX.Element {
  const id = useId();
  const [open, setOpen] = useState(initiallyOpen);
  const [cursor, setCursor] = useState(0);
  const button = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const root = useRef<HTMLDivElement>(null);
  const typed = useRef<{ text: string; at: number }>({ text: "", at: 0 });
  const unfolded = agentsShown(groups, value, agentsOpen);

  const items = useMemo((): readonly Item[] => {
    const out: Item[] = [];
    if (groups.own !== undefined) out.push({ kind: "choice", choice: groups.own });
    for (const c of groups.checkouts) out.push({ kind: "choice", choice: c });
    if (groups.agents.choices.length > 0 || groups.agents.hidden > 0) out.push({ kind: "agents" });
    if (unfolded) for (const c of groups.agents.choices) out.push({ kind: "choice", choice: c });
    if (extra !== undefined && !isRepoCheckout(groups, extra.path)) {
      out.push({ kind: "choice", choice: { ...extra, landed: null, main: false } });
    }
    return out;
  }, [groups, unfolded, extra]);

  const current = items.find((i): i is Extract<Item, { kind: "choice" }> => i.kind === "choice" && i.choice.path === value)?.choice;
  const optionId = (n: number): string => `${id}-opt-${n}`;

  const show = useCallback(() => {
    const at = items.findIndex((i) => i.kind === "choice" && i.choice.path === value);
    setCursor(at === -1 ? 0 : at);
    setOpen(true);
  }, [items, value]);

  const close = useCallback((refocus: boolean) => {
    setOpen(false);
    if (refocus) button.current?.focus();
  }, []);

  // The list takes the keyboard once open; a press anywhere outside closes it.
  useEffect(() => {
    if (!open) return undefined;
    list.current?.focus();
    const outside = (e: MouseEvent): void => {
      if (root.current !== null && e.target instanceof Node && !root.current.contains(e.target)) setOpen(false);
    };
    document.addEventListener("mousedown", outside);
    return () => document.removeEventListener("mousedown", outside);
  }, [open]);

  // The row stood on stays in view.
  useEffect(() => {
    if (open) document.getElementById(optionId(cursor))?.scrollIntoView({ block: "nearest" });
  });

  const activate = (n: number): void => {
    const item = items[n];
    if (item === undefined) return;
    if (item.kind === "agents") {
      onAgentsOpen(!unfolded);
      return;
    }
    onPick(item.choice.path);
    close(true);
  };

  const onKey = (e: React.KeyboardEvent): void => {
    const last = items.length - 1;
    switch (e.key) {
      case "ArrowDown":
        setCursor((a) => Math.min(last, a + 1));
        break;
      case "ArrowUp":
        setCursor((a) => Math.max(0, a - 1));
        break;
      case "Home":
        setCursor(0);
        break;
      case "End":
        setCursor(last);
        break;
      case "Enter":
      case " ":
        activate(cursor);
        break;
      case "ArrowRight":
      case "ArrowLeft":
        if (items[cursor]?.kind === "agents" && (e.key === "ArrowRight") !== unfolded) onAgentsOpen(e.key === "ArrowRight");
        break;
      case "Escape":
      case "Tab":
        close(e.key === "Escape");
        if (e.key === "Tab") return;
        break;
      default: {
        if (e.key.length !== 1 || e.metaKey || e.ctrlKey || e.altKey) return;
        const now = Date.now();
        const text = (now - typed.current.at > TYPE_AHEAD_MS ? "" : typed.current.text) + e.key.toLowerCase();
        typed.current = { text, at: now };
        const from = text.length === 1 ? cursor + 1 : cursor;
        for (let k = 0; k < items.length; k++) {
          const n = (from + k) % items.length;
          const item = items[n];
          if (item?.kind === "choice" && item.choice.name.toLowerCase().startsWith(text)) {
            setCursor(n);
            break;
          }
        }
      }
    }
    e.preventDefault();
  };

  const option = (choice: CheckoutChoice, n: number): React.JSX.Element => (
    <div
      key={choice.path}
      id={optionId(n)}
      role="option"
      aria-selected={choice.path === value}
      className="checkout-option"
      data-cursor={n === cursor ? "true" : undefined}
      data-landed={choice.landed === true ? "true" : undefined}
      onClick={() => activate(n)}
    >
      <span className="checkout-name">{choice.name}</span>
      {choice.detail !== "" && <span className="checkout-detail muted">{choice.detail}</span>}
      {choice.landed === true && (
        <Explained text={EXPLAIN.code.landed} focusable={false} className="checkout-landed">
          landed
        </Explained>
      )}
    </div>
  );

  let n = 0;
  const next = (): number => n++;
  const heading = (key: string, words: React.JSX.Element): React.JSX.Element => (
    <div id={`${id}-${key}`} role="presentation" className="checkout-heading">
      {words}
    </div>
  );
  const a = groups.agents;

  return (
    <div className="checkout-picker" ref={root}>
      <button
        ref={button}
        type="button"
        className="checkout-button"
        aria-label="Checkout"
        aria-haspopup="listbox"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => (open ? close(false) : show())}
        onKeyDown={(e) => {
          if (!open && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
            e.preventDefault();
            show();
          }
        }}
      >
        <span className="checkout-name">{current?.name ?? "—"}</span>
        {current !== undefined && current.detail !== "" && <span className="checkout-detail muted">{current.detail}</span>}
        <span className="checkout-caret" aria-hidden="true">
          ▾
        </span>
      </button>
      <div className="checkout-popover" hidden={!open}>
        <div
          ref={list}
          role="listbox"
          aria-label="Checkouts"
          tabIndex={-1}
          aria-activedescendant={open && items.length > 0 ? optionId(cursor) : undefined}
          onKeyDown={onKey}
        >
          {groups.own !== undefined && (
            <div role="group" aria-labelledby={`${id}-own`}>
              {heading(
                "own",
                <Explained text={EXPLAIN.code.ownCheckout} focusable={false}>
                  This repository
                </Explained>,
              )}
              {option(groups.own, next())}
            </div>
          )}
          {groups.checkouts.length > 0 && (
            <div role="group" aria-labelledby={`${id}-other`}>
              {heading(
                "other",
                <Explained text={EXPLAIN.code.otherCheckouts} focusable={false}>
                  Other checkouts
                </Explained>,
              )}
              {groups.checkouts.map((c) => option(c, next()))}
            </div>
          )}
          {(a.choices.length > 0 || a.hidden > 0) && (
            <div role="group" aria-labelledby={`${id}-agents`}>
              {(() => {
                const at = next();
                return (
                  <div
                    id={optionId(at)}
                    role="option"
                    aria-selected={false}
                    aria-expanded={unfolded}
                    className="checkout-option checkout-fold"
                    data-cursor={at === cursor ? "true" : undefined}
                    onClick={() => activate(at)}
                  >
                    <span className="checkout-caret" aria-hidden="true">
                      {unfolded ? "▾" : "▸"}
                    </span>
                    <span id={`${id}-agents`} className="checkout-name">
                      <Explained text={EXPLAIN.code.agentCopies} focusable={false}>
                        Agent copies
                      </Explained>
                    </span>
                    <span className="checkout-detail muted">
                      {a.choices.length}
                      {a.landed > 0 && (
                        <>
                          {", "}
                          <Explained text={EXPLAIN.code.agentsLanded} focusable={false}>
                            {`${a.landed} landed`}
                          </Explained>
                        </>
                      )}
                      {a.hidden > 0 && (
                        <>
                          {", "}
                          <Explained text={EXPLAIN.code.agentsHidden} focusable={false}>
                            {`${a.hidden} not visible from here`}
                          </Explained>
                        </>
                      )}
                    </span>
                  </div>
                );
              })()}
              {unfolded && a.choices.map((c) => option(c, next()))}
            </div>
          )}
          {extra !== undefined && !isRepoCheckout(groups, extra.path) && (
            <div role="group" aria-label="This review">
              {option({ ...extra, landed: null, main: false }, next())}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

/** Whether `path` is one of the repository's checkouts. */
function isRepoCheckout(groups: CheckoutGroups, path: string): boolean {
  return groups.own?.path === path || groups.checkouts.some((c) => c.path === path) || groups.agents.choices.some((c) => c.path === path);
}
