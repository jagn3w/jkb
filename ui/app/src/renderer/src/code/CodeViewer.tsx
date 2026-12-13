import { useEffect, useRef } from "react";

import type { FileSide } from "@jkb/core";

import { mountDiff, mountFile, type CodeSelection } from "./editor";
import type { DiffLayout } from "./model";

/** What the viewer shows: being read, a file, a file's two sides, or why it could not be read. */
export type ViewerContent =
  | { readonly kind: "loading" }
  | { readonly kind: "file"; readonly side: FileSide }
  | { readonly kind: "diff"; readonly old: FileSide; readonly now: FileSide }
  | { readonly kind: "failed"; readonly error: string };

/** A side's text as a diff draws it: an absent side is empty; anything not text is not drawn. */
export function diffText(side: FileSide): string | undefined {
  if (side.kind === "text") return side.text;
  if (side.kind === "absent") return "";
  return undefined;
}

/** How a side that is not drawn is named: what it is, and its size when it has one. */
export function sideWords(side: FileSide): string {
  switch (side.kind) {
    case "text":
      return "text";
    case "binary":
      return `not text (${sizeWords(side.size)})`;
    case "too_large":
      return `too large to show (${sizeWords(side.size)})`;
    case "link":
      return `a link to ${side.target}`;
    case "absent":
      return "not there";
    case "other":
      return "not a file";
  }
}

export function sizeWords(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/**
 * The right pane's body (the Code tab design): the chosen file, read-only and coloured by its type,
 * or its diff against the base, side by side or as one unified column. A file too large, or not
 * text, is named as such and not drawn.
 */
export function CodeViewer({
  path,
  content,
  layout,
  onAsk,
}: {
  readonly path: string;
  readonly content: ViewerContent;
  readonly layout: DiffLayout;
  /** *Ask a session…* on a selection: offered when given. */
  readonly onAsk?: (selection: CodeSelection) => void;
}): React.JSX.Element {
  const host = useRef<HTMLDivElement>(null);
  // The latest handler, read at the press: a new one never redraws the editor.
  const ask = useRef(onAsk);
  ask.current = onAsk;
  const asks = onAsk !== undefined;
  const drawn = drawable(content);
  // What is drawn, as plain values: a new answer with the same text redraws nothing.
  const kind = drawn?.kind;
  const first = drawn === undefined ? undefined : drawn.kind === "file" ? drawn.text : drawn.before;
  const second = drawn?.kind === "diff" ? drawn.after : undefined;

  useEffect(() => {
    const parent = host.current;
    if (parent === null || kind === undefined || first === undefined) return undefined;
    const handler = asks ? (selection: CodeSelection): void => ask.current?.(selection) : undefined;
    return kind === "file" ? mountFile(parent, path, first, handler) : mountDiff(parent, path, first, second ?? "", layout, handler);
  }, [path, kind, first, second, layout, asks]);

  if (content.kind === "loading") return <p className="code-viewer-note muted">Reading {path}…</p>;
  if (content.kind === "failed") return <p className="code-viewer-note code-error">{content.error}</p>;
  if (drawn === undefined) {
    return (
      <p className="code-viewer-note muted">
        {content.kind === "file"
          ? `${path} is ${sideWords(content.side)}, so it is not drawn.`
          : `${path} is not drawn: at the base it is ${sideWords(content.old)}, and now it is ${sideWords(content.now)}.`}
      </p>
    );
  }
  return <div className="code-editor" data-layout={drawn.kind === "diff" ? layout : undefined} ref={host} />;
}

type Drawable = { readonly kind: "file"; readonly text: string } | { readonly kind: "diff"; readonly before: string; readonly after: string };

function drawable(content: ViewerContent): Drawable | undefined {
  if (content.kind === "file") return content.side.kind === "text" ? { kind: "file", text: content.side.text } : undefined;
  if (content.kind === "diff") {
    const before = diffText(content.old);
    const after = diffText(content.now);
    return before === undefined || after === undefined ? undefined : { kind: "diff", before, after };
  }
  return undefined;
}
