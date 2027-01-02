//! The operator's saved choice of a compact Work floor: each card on one line. Kept in localStorage
//! per window, as "Show finished" is (`finished.ts`), so every floor in the window changes together and
//! the `storage` event carries a change to the other windows. Off by default.

import { useSyncExternalStore } from "react";

import type { ChoiceStorage } from "../finished";

/** Where the choice is kept. */
export const COMPACT_KEY = "floor.compact";

/** The choice and who listens to it. */
export interface CompactStore {
  get(): boolean;
  set(on: boolean): void;
  reload(): void;
  subscribe(listener: () => void): () => void;
}

/** The choice as kept in `storage`: only "on" is compact; nothing, anything else, or a throw is off. */
function readCompact(storage: () => ChoiceStorage | undefined): boolean {
  try {
    return storage()?.getItem(COMPACT_KEY) === "on";
  } catch {
    return false;
  }
}

/** A store over `storage`. A storage that throws on a write keeps the choice for this window only. */
export function createCompactStore(storage: () => ChoiceStorage | undefined): CompactStore {
  let value = readCompact(storage);
  const listeners = new Set<() => void>();
  const move = (to: boolean): void => {
    if (to === value) return;
    value = to;
    for (const l of [...listeners]) l();
  };
  return {
    get: () => value,
    set(on) {
      try {
        storage()?.setItem(COMPACT_KEY, on ? "on" : "off");
      } catch {
        // Kept for this window only.
      }
      move(on);
    },
    reload: () => move(readCompact(storage)),
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

/** This window's store. */
export const compact: CompactStore = createCompactStore(() => (typeof window === "undefined" ? undefined : window.localStorage));

if (typeof window !== "undefined") {
  window.addEventListener("storage", (e) => {
    if (e.key === COMPACT_KEY || e.key === null) compact.reload();
  });
}

/** Whether the floor is compact, and the setter its toggle calls. */
export function useCompact(): readonly [boolean, (on: boolean) => void] {
  const on = useSyncExternalStore(compact.subscribe, compact.get, compact.get);
  return [on, compact.set];
}
