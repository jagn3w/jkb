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
import { EditorState, StateField, type Extension } from "@codemirror/state";
import { EditorView, drawSelection, highlightSpecialChars, keymap, lineNumbers, showTooltip, type Tooltip } from "@codemirror/view";
import { defaultKeymap } from "@codemirror/commands";
import { classHighlighter } from "@lezer/highlight";

import { ASK_GLYPH, selectedLines } from "../ask/ask";
import { EXPLAIN } from "../explain";
import { selectionTheme } from "../selectionTheme";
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

/** Text selected in a file or a side of its diff: what *Ask a session…* is about. */
export interface CodeSelection {
  /** `now`: the file as it is in the checkout; `base`: the diff's base side. */
  readonly side: "now" | "base";
  readonly text: string;
  readonly fromLine: number;
  readonly toLine: number;
}

/** What a selection is asked about with; `undefined` offers nothing. */
export type OnAsk = ((selection: CodeSelection) => void) | undefined;

/**
 * *Ask a session…* beside a selection (the Code tab design, "Ask a session about a selection"): one
 * button at the right end of the selection's first line, where the Design document offers its
 * actions. A press keeps the selection and hands it over, with its lines.
 */
export function askOnSelection(side: CodeSelection["side"], onAsk: (selection: CodeSelection) => void): Extension {
  const tooltip = (state: EditorState): Tooltip | null => {
    const sel = state.selection.main;
    if (sel.empty) return null;
    return {
      pos: state.doc.lineAt(sel.from).to,
      above: false,
      create: () => {
        const dom = document.createElement("div");
        dom.className = "cm-selection-actions";
        const button = document.createElement("button");
        button.type = "button";
        button.dataset["action"] = "ask";
        button.textContent = `${ASK_GLYPH} Ask a session…`;
        button.setAttribute("aria-description", EXPLAIN.code.ask);
        // Keep the selection: a press on the button must not move the cursor first.
        button.addEventListener("mousedown", (e) => e.preventDefault());
        button.addEventListener("click", () => {
          onAsk({ side, text: state.doc.sliceString(sel.from, sel.to), ...selectedLines(state.doc, sel.from, sel.to) });
        });
        dom.appendChild(button);
        return { dom };
      },
    };
  };
  const field = StateField.define<Tooltip | null>({
    create: tooltip,
    update: (value, tr) => (tr.docChanged || tr.selection !== undefined ? tooltip(tr.state) : value),
    provide: (f) => showTooltip.from(f),
  });
  // The button's colours come with it, so it reads in light and dark alike.
  return [field, selectionTheme];
}

/**
 * What every editor in the Code tab is: read-only (the operator reads; agents write), with line
 * numbers, a selection that can be made and copied, and the file type's colours.
 */
function readOnly(path: string, label: string, side: CodeSelection["side"], onAsk: OnAsk): Extension {
  return [
    onAsk === undefined ? [] : askOnSelection(side, onAsk),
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
export function mountFile(parent: HTMLElement, path: string, text: string, onAsk?: OnAsk): () => void {
  const view = new EditorView({ parent, state: EditorState.create({ doc: text, extensions: readOnly(path, `${path}, read-only`, "now", onAsk) }) });
  return () => view.destroy();
}

/** Unchanged stretches longer than this many lines fold, leaving a few lines around each change. */
const COLLAPSE = { margin: 4, minSize: 8 } as const;

/**
 * A file's diff in `parent`: `before` (the base's side) against `after` (the work tree's), side by
 * side or as one unified column. Neither side can be edited, and no chunk can be reverted. Returns
 * what removes it. In the unified column only the file as it is now can be selected: the base's
 * removed lines are drawn between its lines, not part of its text.
 */
export function mountDiff(parent: HTMLElement, path: string, before: string, after: string, layout: DiffLayout, onAsk?: OnAsk): () => void {
  if (layout === "unified") {
    const view = new EditorView({
      parent,
      state: EditorState.create({
        doc: after,
        extensions: [
          readOnly(path, `${path}, changes against the base, read-only`, "now", onAsk),
          unifiedMergeView({ original: before, mergeControls: false, collapseUnchanged: COLLAPSE }),
        ],
      }),
    });
    return () => view.destroy();
  }
  const merge = new MergeView({
    parent,
    a: { doc: before, extensions: readOnly(path, `${path} at the base, read-only`, "base", onAsk) },
    b: { doc: after, extensions: readOnly(path, `${path} now, read-only`, "now", onAsk) },
    collapseUnchanged: COLLAPSE,
  });
  return () => merge.destroy();
}
