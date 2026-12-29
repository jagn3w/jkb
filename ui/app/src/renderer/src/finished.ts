//! The operator's one saved choice of whether finished work is shown: the Tasks tab's four views and a
//! session's Work sub-tab read it, and one "Show finished" button in each writes it. Off by default.
//! What counts as finished is jkb's, carried on its answers; this module only remembers the choice.
//
// Kept in localStorage, so it outlives a relaunch. One store per window, so the Tasks tab and every
// open session page change together, and the `storage` event carries a change to the other windows.
// Nothing resets it: not a repository change, a view change, a filter change or a navigation.

import { useSyncExternalStore } from "react";

/** Where the choice is kept. */
export const SHOW_FINISHED_KEY = "jkb.app.showFinished";

/** What the store reads and writes: the part of `Storage` it uses. */
export interface ChoiceStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

/** A stored value as the choice: only "on" shows finished work; anything else, or nothing, is off. */
export function parseShowFinished(stored: string | null | undefined): boolean {
  return stored === "on";
}

/** The choice as kept in `storage`: off when it holds none, holds something else, or throws. */
export function readShowFinished(storage: () => ChoiceStorage | undefined): boolean {
  try {
    return parseShowFinished(storage()?.getItem(SHOW_FINISHED_KEY));
  } catch {
    return false;
  }
}

/** The choice and who listens to it. */
export interface ShowFinishedStore {
  get(): boolean;
  set(on: boolean): void;
  /** Read the kept value again (another window changed it), telling the listeners when it moved. */
  reload(): void;
  subscribe(listener: () => void): () => void;
}

/** A store over `storage`. A storage that throws on a write keeps the choice for this window only. */
export function createShowFinishedStore(storage: () => ChoiceStorage | undefined): ShowFinishedStore {
  let value = readShowFinished(storage);
  const listeners = new Set<() => void>();
  const tell = () => {
    for (const l of [...listeners]) l();
  };
  return {
    get: () => value,
    set(on) {
      try {
        storage()?.setItem(SHOW_FINISHED_KEY, on ? "on" : "off");
      } catch {
        // Kept for this window only: nothing else depends on it being written.
      }
      if (on === value) return;
      value = on;
      tell();
    },
    reload() {
      const now = readShowFinished(storage);
      if (now === value) return;
      value = now;
      tell();
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

const windowStorage = (): ChoiceStorage | undefined => (typeof window === "undefined" ? undefined : window.localStorage);

/** This window's store. */
export const showFinished: ShowFinishedStore = createShowFinishedStore(windowStorage);

if (typeof window !== "undefined") {
  window.addEventListener("storage", (e) => {
    if (e.key === SHOW_FINISHED_KEY || e.key === null) showFinished.reload();
  });
}

/** Whether finished work is shown, and the setter every "Show finished" button calls. */
export function useShowFinished(): readonly [boolean, (on: boolean) => void] {
  // The same snapshot when rendered outside a window (the tests' server render): there is one store.
  const on = useSyncExternalStore(showFinished.subscribe, showFinished.get, showFinished.get);
  return [on, showFinished.set];
}
