//! The colours of a selection's actions (the column of buttons the Design document and the Code tab
//! draw beside a selection), and of the Code tab's selected text, from the app's tokens.
//
// CodeMirror's base theme paints every `.cm-tooltip` a light grey with a grey border, scoped under
// its light-theme class, so it outranks a plain stylesheet rule of the same specificity, and the app
// never tells CodeMirror it is dark. In dark mode that left light ink on a light ground. An editor
// theme is scoped under the editor's own class and mounted after the base theme, so these rules win
// in both modes; tokens.css gives each token its light and dark value. Layout stays in design.css.

import { EditorView } from "@codemirror/view";

/** The rules, kept as data so a test can read them. */
export const SELECTION_THEME_SPEC = {
  ".cm-tooltip:has(.cm-selection-actions)": {
    border: "0",
    backgroundColor: "transparent",
    color: "var(--ink)",
  },
  ".cm-selection-actions": {
    backgroundColor: "var(--bg)",
    color: "var(--ink)",
    border: "var(--hairline-width) solid var(--hairline-strong)",
  },
  ".cm-selection-actions button": {
    color: "var(--ink)",
    backgroundColor: "transparent",
  },
  ".cm-selection-actions button:hover": {
    backgroundColor: "var(--surface-hover)",
  },
  ".cm-selection-actions button[data-action='approve']": {
    color: "var(--accent-approved)",
  },
  ".cm-selection-actions button:disabled:hover": {
    backgroundColor: "transparent",
  },
  ".cm-selection-note": {
    color: "var(--ink-muted)",
  },
} as const;

/** The editor theme every editor that offers a selection's actions carries. */
export const selectionTheme = EditorView.theme(SELECTION_THEME_SPEC);

/**
 * The colour of selected text in the Code tab's editors, kept apart from `SELECTION_THEME_SPEC`
 * because the Design document keeps its own.
 *
 * CodeMirror's base theme paints a focused selection a pale lavender under its light-theme class
 * (`&light.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground`: five class-level
 * selectors), and the app never tells CodeMirror it is dark, so in dark mode light ink sat on it. The
 * focused rule here names the editor's class beside the theme's, six, so it outranks the base by
 * specificity rather than by mount order. The unfocused one ties the base's two and wins by being
 * mounted after it, as every editor theme is.
 */
export const CODE_SELECTION_THEME_SPEC = {
  "&.cm-editor.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground": {
    background: "var(--terminal-selection)",
  },
  "& .cm-selectionBackground": {
    background: "var(--terminal-selection)",
  },
} as const;

/** The editor theme every Code editor carries, whether or not it offers *Ask a session…*. */
export const codeSelectionTheme = EditorView.theme(CODE_SELECTION_THEME_SPEC);
