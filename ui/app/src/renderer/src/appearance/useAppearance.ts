//! The app's own preferences in this window (*jkb ▸ Appearance…*; main holds them, main/appearance.ts):
//! what the Motion setting comes to, as `<html data-motion="on|reduced|off">` (which tokens.css and
//! the link morph read), and the sound setting, which the window's player takes. The colour scheme
//! needs nothing here: main sets `nativeTheme.themeSource`, and `prefers-color-scheme` follows it.

import { useSyncExternalStore } from "react";

import { DEFAULT_APPEARANCE, type Appearance, type AppearancePatch } from "../../../shared/bridge";
import { resolveMotion } from "../morph/plan";
import { sfx } from "../sound/sfx";

const REDUCE_QUERY = "(prefers-reduced-motion: reduce)";

let current: Appearance = DEFAULT_APPEARANCE;
const listeners = new Set<() => void>();

/** Draw `value`: `<html data-motion>` resolved against the OS now, and the player's sound setting. */
function apply(value: Appearance): void {
  current = value;
  const osReduce = window.matchMedia(REDUCE_QUERY).matches;
  document.documentElement.dataset.motion = resolveMotion(value.motion, osReduce);
  sfx.configure(value.sound);
  for (const l of listeners) l();
}

/**
 * Start following the preferences: drawn at once from the defaults (System follows the OS), then
 * from main's, then on every change in any window, and on the OS's reduce-motion setting changing.
 * Called once, from main.tsx, before the first render.
 */
export function startAppearance(): void {
  apply(current);
  window.matchMedia(REDUCE_QUERY).addEventListener("change", () => apply(current));
  window.jkb.appearance.onChange(apply);
  void window.jkb.appearance.get().then(apply, () => undefined);
}

/** Change the preferences: drawn here at once, and saved and told to every window by main. */
export function setAppearance(patch: AppearancePatch): void {
  apply({ ...current, ...patch, sound: { ...current.sound, ...patch.sound } });
  void window.jkb.appearance.set(patch).then(apply, () => undefined);
}

const subscribe = (l: () => void): (() => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

/** The preferences, re-rendering on every change. */
export function useAppearance(): Appearance {
  return useSyncExternalStore(subscribe, () => current);
}

/** What System comes to for motion on this screen now: "On" or "Reduced". */
export function systemMotionNow(): "on" | "reduced" {
  return window.matchMedia(REDUCE_QUERY).matches ? "reduced" : "on";
}
