//! An image dropped or pasted on a terminal (the Sessions design, "An image dropped or pasted on a
//! session reaches it by path"): what is taken, and how its path is typed in.
//
// Pure data and pure functions, compiled into main and the renderer alike. The renderer refuses
// what it can see is not an image before reading a byte (`dropRefusal`); main checks the bytes
// themselves (`drops.ts`), since a file's type is only its name's guess.

/** The largest image taken: 20 MB. */
export const DROP_MAX_BYTES = 20 * 1024 * 1024;

/** The image kinds taken, each with the extensions its file may keep (the first is its own). */
export const DROP_KINDS = {
  png: ["png"],
  jpeg: ["jpg", "jpeg"],
  gif: ["gif"],
  webp: ["webp"],
} as const;

export type DropKind = keyof typeof DROP_KINDS;

/** The MIME type a browser gives each kind (`File.type`). */
const DROP_MIME: Readonly<Record<string, DropKind>> = {
  "image/png": "png",
  "image/jpeg": "jpeg",
  "image/gif": "gif",
  "image/webp": "webp",
};

/** What a refusal says the app takes. */
export const DROP_TAKES = "PNG, JPEG, GIF or WebP images up to 20 MB";

/**
 * Where the container sees the host's drops: `.container/container.json` binds `~/.jkb/drops` here,
 * read-only. A test holds the two equal.
 */
export const CONTAINER_DROPS = "/home/vscode/.jkb/drops";

/** The drops folder under the account's home, on the host (what `run.sh` binds). */
export const DROPS_IN_HOME = ".jkb/drops";

/**
 * Why a file the operator dropped or pasted is not taken, from what the renderer can see before
 * reading it (its MIME type and size), or `undefined`. Main checks the bytes again.
 */
export function dropRefusal(file: { readonly type: string; readonly size: number; readonly name?: string }): string | undefined {
  const what = file.name !== undefined && file.name !== "" ? JSON.stringify(file.name) : "that";
  if (DROP_MIME[file.type] === undefined) return `${what} is not an image this takes (${DROP_TAKES})`;
  if (file.size > DROP_MAX_BYTES) return `${what} is ${megabytes(file.size)}; this takes ${DROP_TAKES}`;
  if (file.size === 0) return `${what} is empty`;
  return undefined;
}

/** `bytes` as a person reads a size: one decimal place of MB. */
export function megabytes(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/**
 * `path` as it is typed into a session: single-quoted, as a shell or Claude Code reads it, and
 * followed by a space, never Enter, so the operator finishes the message.
 */
export function typedPath(path: string): string {
  return `'${path.replace(/'/g, `'\\''`)}' `;
}
