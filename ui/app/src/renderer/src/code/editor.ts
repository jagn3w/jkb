//! The Code tab's CodeMirror (the Code tab design, "One editor"): read-only, coloured by file type,
//! and `@codemirror/merge` for a diff, side by side or as one unified column.
//
// The colours are classes (`classHighlighter`'s `tok-*`), coloured by code.css from the design tokens,
// so light and dark follow the app as every other component does.

import { css } from "@codemirror/lang-css";
import { html } from "@codemirror/lang-html";
import { javascript } from "@codemirror/lang-javascript";
import { json } from "@codemirror/lang-json";
import { markdown } from "@codemirror/lang-markdown";
import { python } from "@codemirror/lang-python";
import { rust } from "@codemirror/lang-rust";
import { sql } from "@codemirror/lang-sql";
import { yaml } from "@codemirror/lang-yaml";
import { StreamLanguage, syntaxHighlighting } from "@codemirror/language";
import { diff } from "@codemirror/legacy-modes/mode/diff";
import { dockerFile } from "@codemirror/legacy-modes/mode/dockerfile";
import { go } from "@codemirror/legacy-modes/mode/go";
import { shell } from "@codemirror/legacy-modes/mode/shell";
import { toml } from "@codemirror/legacy-modes/mode/toml";
import { MergeView, unifiedMergeView } from "@codemirror/merge";
import { EditorState, type Extension } from "@codemirror/state";
import { EditorView, drawSelection, highlightSpecialChars, keymap, lineNumbers } from "@codemirror/view";
import { defaultKeymap } from "@codemirror/commands";
import { classHighlighter } from "@lezer/highlight";

import { languageKey, type DiffLayout, type LanguageKey } from "./model";

const LANGUAGES: Readonly<Record<LanguageKey, () => Extension>> = {
  javascript: () => javascript(),
  jsx: () => javascript({ jsx: true }),
  typescript: () => javascript({ typescript: true }),
  tsx: () => javascript({ typescript: true, jsx: true }),
  rust: () => rust(),
  json: () => json(),
  markdown: () => markdown(),
  css: () => css(),
  html: () => html(),
  python: () => python(),
  yaml: () => yaml(),
  sql: () => sql(),
  shell: () => StreamLanguage.define(shell),
  toml: () => StreamLanguage.define(toml),
  go: () => StreamLanguage.define(go),
  dockerfile: () => StreamLanguage.define(dockerFile),
  diff: () => StreamLanguage.define(diff),
};

/** The language that colours `path`, or nothing to draw it plain. */
export function languageFor(path: string): Extension {
  const key = languageKey(path);
  return key === undefined ? [] : LANGUAGES[key]();
}

/**
 * What every editor in the Code tab is: read-only (the operator reads; agents write), with line
 * numbers, a selection that can be made and copied, and the file type's colours.
 */
function readOnly(path: string, label: string): Extension {
  return [
    lineNumbers(),
    highlightSpecialChars(),
    drawSelection(),
    keymap.of(defaultKeymap),
    syntaxHighlighting(classHighlighter),
    languageFor(path),
    EditorState.readOnly.of(true),
    EditorView.contentAttributes.of({ "aria-label": label, "aria-readonly": "true" }),
  ];
}

/** A file, read-only, in `parent`. Returns what removes it. */
export function mountFile(parent: HTMLElement, path: string, text: string): () => void {
  const view = new EditorView({ parent, state: EditorState.create({ doc: text, extensions: readOnly(path, `${path}, read-only`) }) });
  return () => view.destroy();
}

/** Unchanged stretches longer than this many lines fold, leaving a few lines around each change. */
const COLLAPSE = { margin: 4, minSize: 8 } as const;

/**
 * A file's diff in `parent`: `before` (the base's side) against `after` (the work tree's), side by
 * side or as one unified column. Neither side can be edited, and no chunk can be reverted. Returns
 * what removes it.
 */
export function mountDiff(parent: HTMLElement, path: string, before: string, after: string, layout: DiffLayout): () => void {
  if (layout === "unified") {
    const view = new EditorView({
      parent,
      state: EditorState.create({
        doc: after,
        extensions: [
          readOnly(path, `${path}, changes against the base, read-only`),
          unifiedMergeView({ original: before, mergeControls: false, collapseUnchanged: COLLAPSE }),
        ],
      }),
    });
    return () => view.destroy();
  }
  const merge = new MergeView({
    parent,
    a: { doc: before, extensions: readOnly(path, `${path} at the base, read-only`) },
    b: { doc: after, extensions: readOnly(path, `${path} now, read-only`) },
    collapseUnchanged: COLLAPSE,
  });
  return () => merge.destroy();
}
