//! Images dropped or pasted on a terminal (the Sessions design, "An image dropped or pasted on a
//! session reaches it by path"): main copies each into `~/.jkb/drops` and answers the path its
//! terminal's program can read, and sweeps drops older than an hour.
//
// Plain Node (no Electron), so it is tested outside the app. Claude Code attaches an image from a
// path in the prompt; a session in the container can reach neither the host's clipboard nor the
// host's paths, so the image is handed over as a file in a folder both sides see: the container
// binds `~/.jkb/drops` read-only at `CONTAINER_DROPS` (`.container/container.json`).

import { randomUUID } from "node:crypto";
import { lstatSync, mkdirSync, readdirSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { CONTAINER_DROPS, DROP_KINDS, DROP_MAX_BYTES, DROP_TAKES, megabytes, typedPath, type DropKind } from "../shared/drops";
import type { TerminalResult, TerminalTarget } from "../shared/terminal";

/** How old a drop is when it is swept: the time it takes to finish the message it was dropped into. */
export const DROP_MAX_AGE_MS = 60 * 60 * 1000;

/** How often drops are swept while the app runs (and once when it starts). */
export const DROP_SWEEP_EVERY_MS = 5 * 60 * 1000;

/** A drop's file name: a random UUID and the image's extension. Nothing else in the folder is swept. */
const DROP_NAME = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.(png|jpg|jpeg|gif|webp)$/;

/** The kind of image `bytes` holds, by its signature, or `undefined` when it is none taken. */
export function sniffImage(bytes: Uint8Array): DropKind | undefined {
  const at = (offset: number, sig: readonly number[]): boolean => sig.every((b, i) => bytes[offset + i] === b);
  const ascii = (s: string): number[] => [...s].map((c) => c.charCodeAt(0));
  if (at(0, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) return "png";
  if (at(0, [0xff, 0xd8, 0xff])) return "jpeg";
  if (at(0, ascii("GIF87a")) || at(0, ascii("GIF89a"))) return "gif";
  if (at(0, ascii("RIFF")) && at(8, ascii("WEBP"))) return "webp";
  return undefined;
}

/**
 * The extension a drop of `kind` keeps: the dropped file's own when it is one of the kind's
 * (`photo.jpeg` stays `.jpeg`), else the kind's own (a paste's, or a misnamed file's).
 */
export function extensionFor(kind: DropKind, name: string): string {
  const ext = /\.([A-Za-z0-9]+)$/.exec(name)?.[1]?.toLowerCase();
  const allowed: readonly string[] = DROP_KINDS[kind];
  return ext !== undefined && allowed.includes(ext) ? ext : allowed[0]!;
}

/**
 * Copy `bytes` into `dir` under a random name keeping the image's extension, and answer that name.
 * Refused, with why, unless it is an image this takes (`sniffImage`) of at most `DROP_MAX_BYTES`.
 */
export function saveDrop(dir: string, bytes: unknown, name: unknown): TerminalResult<string> {
  if (!(bytes instanceof Uint8Array)) return { ok: false, error: "a drop is the image's bytes" };
  const label = typeof name === "string" && name !== "" && name.length <= 1024 ? JSON.stringify(name) : "that";
  if (bytes.length === 0) return { ok: false, error: `${label} is empty` };
  if (bytes.length > DROP_MAX_BYTES) return { ok: false, error: `${label} is ${megabytes(bytes.length)}; this takes ${DROP_TAKES}` };
  const kind = sniffImage(bytes);
  if (kind === undefined) return { ok: false, error: `${label} is not an image this takes (${DROP_TAKES})` };
  const file = `${randomUUID()}.${extensionFor(kind, typeof name === "string" ? name : "")}`;
  try {
    // The operator's own image: readable by them alone (the container runs as the same user).
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    writeFileSync(join(dir, file), bytes, { flag: "wx", mode: 0o600 });
  } catch (e) {
    return { ok: false, error: `could not copy the image into ${dir}: ${e instanceof Error ? e.message : String(e)}` };
  }
  return { ok: true, value: file };
}

/**
 * Where a terminal on `target` reads drop `file`: the host's folder for a host terminal, the
 * container's bind of it (`CONTAINER_DROPS`) for a container one.
 */
export function dropPath(target: TerminalTarget, hostDir: string, file: string): string {
  return target === "container" ? `${CONTAINER_DROPS}/${file}` : join(hostDir, file);
}

/** What a terminal drop needs of the rest of main. */
export interface DropDeps {
  /** The host's drops folder (`~/.jkb/drops` under the account's home, where `run.sh` binds it from). */
  readonly dir: string;
  /** The target of `owner`'s terminal `id`, or `undefined` when it owns no such running terminal. */
  target(owner: number, id: unknown): TerminalTarget | undefined;
}

/**
 * An image dropped or pasted on `owner`'s terminal `id`: copied into the drops folder, and
 * answered as the text to type in — its path on the terminal's side, quoted, with a space after it
 * and no Enter (`typedPath`). The renderer types it through its terminal's paste, so a program that
 * asked for bracketed paste (Claude Code does) reads it as a paste, which is how it recognises an
 * image's path.
 */
export function dropInto(deps: DropDeps, owner: number, id: unknown, bytes: unknown, name: unknown): TerminalResult<string> {
  const target = deps.target(owner, id);
  if (target === undefined) return { ok: false, error: "no such terminal" };
  const saved = saveDrop(deps.dir, bytes, name);
  if (!saved.ok) return saved;
  return { ok: true, value: typedPath(dropPath(target, deps.dir, saved.value)) };
}

/**
 * Remove the drops in `dir` last written more than `maxAgeMs` before `now`: only regular files named
 * as a drop is (`DROP_NAME`), never anything else that is there. Answers how many it removed.
 */
export function sweepDrops(dir: string, now: number, maxAgeMs: number = DROP_MAX_AGE_MS): number {
  let names: string[];
  try {
    names = readdirSync(dir);
  } catch {
    return 0; // No folder yet: nothing was ever dropped.
  }
  let removed = 0;
  for (const name of names) {
    if (!DROP_NAME.test(name)) continue;
    const path = join(dir, name);
    try {
      const st = lstatSync(path);
      if (!st.isFile() || now - st.mtimeMs <= maxAgeMs) continue;
      unlinkSync(path);
      removed += 1;
    } catch {
      // Gone already, or not ours to remove: the next sweep asks again.
    }
  }
  return removed;
}

/** Sweeps the drops folder when the app starts and every `DROP_SWEEP_EVERY_MS` after. */
export class DropSweeper {
  private timer: ReturnType<typeof setInterval> | undefined;

  constructor(
    private readonly dir: string,
    private readonly now: () => number = Date.now,
    private readonly log: (message: string) => void = () => undefined,
  ) {}

  /** Sweep now, and every `everyMs` until `stop`. */
  start(everyMs: number = DROP_SWEEP_EVERY_MS): void {
    this.sweep();
    if (this.timer !== undefined) return;
    this.timer = setInterval(() => this.sweep(), everyMs);
    this.timer.unref?.();
  }

  stop(): void {
    if (this.timer !== undefined) clearInterval(this.timer);
    this.timer = undefined;
  }

  /** One sweep; answers how many drops it removed. */
  sweep(): number {
    const removed = sweepDrops(this.dir, this.now());
    if (removed > 0) this.log(`swept ${removed} dropped image(s) older than an hour from ${this.dir}`);
    return removed;
  }
}
