//! The app's own preferences (the Code Factory design, "Appearance: the app's own preferences"):
//! colour scheme, motion and sound, chosen in *jkb ▸ Appearance…* and kept per machine in
//! `<userData>/appearance.json`. Main owns them, not the window's localStorage: the scheme must be
//! known before the first window exists (`nativeTheme.themeSource`, the first frame's
//! `backgroundColor`), and every window must agree.
//!
//! A missing or unreadable file, or an unknown value, reads as the default for that field. It is
//! never an error, and the bad file is left for the next write to replace. A write is atomic: a
//! temporary file beside it, then a rename.
//!
//! No Electron here: index.ts applies a value (`nativeTheme`), so the tests load this in plain node.

import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

import { DEFAULT_APPEARANCE, type Appearance } from "../shared/bridge";

export { DEFAULT_APPEARANCE };

/** The file the preferences live in, in Electron's userData directory. */
export const APPEARANCE_FILE = "appearance.json";

const SCHEMES = ["system", "light", "dark"] as const;
const MOTIONS = ["system", "on", "reduced", "off"] as const;

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const oneOf = <T extends string>(allowed: readonly T[], v: unknown, fallback: T): T => (allowed.includes(v as T) ? (v as T) : fallback);

/** `raw` as preferences: each field it gets wrong is `d`'s (the defaults, unless given). */
export function validate(raw: unknown, d: Appearance = DEFAULT_APPEARANCE): Appearance {
  if (!isRecord(raw)) return d;
  const sound = isRecord(raw.sound) ? raw.sound : {};
  const volume = typeof sound.volume === "number" && Number.isFinite(sound.volume) ? Math.min(1, Math.max(0, sound.volume)) : d.sound.volume;
  return {
    scheme: oneOf(SCHEMES, raw.scheme, d.scheme),
    motion: oneOf(MOTIONS, raw.motion, d.motion),
    sound: { on: typeof sound.on === "boolean" ? sound.on : d.sound.on, volume },
  };
}

/** `current` with a change applied: only the fields `patch` names, each validated; a bad one changes nothing. */
export function merge(current: Appearance, patch: unknown): Appearance {
  if (!isRecord(patch)) return current;
  const sound = isRecord(patch.sound) ? { ...current.sound, ...patch.sound } : current.sound;
  return validate({ ...current, ...patch, sound }, current);
}

/** The preferences in `file`, or the defaults where it is missing, unreadable or wrong. */
export function loadAppearance(file: string): Appearance {
  try {
    return validate(JSON.parse(readFileSync(file, "utf8")));
  } catch {
    return DEFAULT_APPEARANCE;
  }
}

/** Write `value` to `file` atomically: a temporary file beside it, then a rename over it. */
export function saveAppearance(file: string, value: Appearance): void {
  mkdirSync(dirname(file), { recursive: true });
  const tmp = join(dirname(file), `.${APPEARANCE_FILE}.${process.pid}.${Date.now()}.tmp`);
  writeFileSync(tmp, `${JSON.stringify(value, null, 2)}\n`, { mode: 0o600 });
  renameSync(tmp, file);
}

/** The preferences, held in main: read once, changed through `set`, which saves and tells `onChange`. */
export class AppearanceStore {
  private value: Appearance;

  constructor(
    private readonly file: string,
    private readonly onChange: (value: Appearance) => void = () => undefined,
  ) {
    this.value = loadAppearance(file);
  }

  get(): Appearance {
    return this.value;
  }

  /** Apply `patch` (validated), save it, and tell `onChange`. Answers the preferences now. */
  set(patch: unknown): Appearance {
    const next = merge(this.value, patch);
    this.value = next;
    try {
      saveAppearance(this.file, next);
    } catch (e) {
      process.stderr.write(`code-factory: could not save ${this.file}: ${String(e)}\n`);
    }
    this.onChange(next);
    return next;
  }
}
