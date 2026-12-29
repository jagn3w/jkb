import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import type { CodeListing } from "../../../shared/bridge";
import { changedEntries, statusLetter, treeEntries, type ChangeIndex, type TreeEntry } from "./model";

/** What the tree knows of one directory: being read, its entries, or why it could not be read. */
export type ListingState =
  | { readonly kind: "loading" }
  | { readonly kind: "listed"; readonly listing: CodeListing }
  | { readonly kind: "failed"; readonly error: string };

/** Whether a row opens as a folder: a directory, or a link inside the folder that leads to one. */
export const isFolder = (e: TreeEntry): boolean => e.kind === "dir" || (e.kind === "link" && e.leadsTo === "dir");

/** Whether a row opens in the viewer: a file, a link inside the folder to one, or a deleted file. */
export const isOpenable = (e: TreeEntry): boolean => e.gone || e.kind === "file" || (e.kind === "link" && e.leadsTo === "file");

/**
 * The Code tab's file tree (the Code tab design): the chosen directory's entries, each folder read
 * when it is opened, each changed file carrying its status, and the folders that hold changes marked.
 * With `changedOnly`, the tree is built from the changed files alone, every folder open.
 */
export function CodeTree({
  listings,
  open,
  changes,
  changedOnly,
  selected,
  onToggle,
  onPick,
}: {
  readonly listings: ReadonlyMap<string, ListingState>;
  /** The folders open, by path (`""` is the top, always open). */
  readonly open: ReadonlySet<string>;
  readonly changes: ChangeIndex;
  readonly changedOnly: boolean;
  readonly selected: string | undefined;
  readonly onToggle: (path: string) => void;
  readonly onPick: (entry: TreeEntry) => void;
}): React.JSX.Element {
  const rows: React.JSX.Element[] = [];
  const walk = (dir: string, depth: number): void => {
    let entries: readonly TreeEntry[];
    if (changedOnly) {
      entries = changedEntries(dir, changes);
    } else {
      const state = listings.get(dir);
      if (state === undefined || state.kind === "loading") {
        rows.push(
          <li key={`${dir}/…`} className="code-tree-note muted" style={{ paddingLeft: indent(depth) }}>
            Reading…
          </li>,
        );
        return;
      }
      if (state.kind === "failed") {
        rows.push(
          <li key={`${dir}/!`} className="code-tree-note code-error" style={{ paddingLeft: indent(depth) }}>
            {state.error}
          </li>,
        );
        return;
      }
      entries = treeEntries(dir, state.listing, changes);
      if (state.listing.truncated) {
        rows.push(
          <li key={`${dir}/+`} className="code-tree-note muted" style={{ paddingLeft: indent(depth) }}>
            <Explained text={EXPLAIN.code.dirTruncated}>more not listed</Explained>
          </li>,
        );
      }
    }
    for (const e of entries) {
      const folder = isFolder(e);
      const expanded = folder && (changedOnly || open.has(e.path));
      rows.push(<Row key={e.path} entry={e} depth={depth} expanded={expanded} selected={selected === e.path} onToggle={onToggle} onPick={onPick} />);
      if (expanded) walk(e.path, depth + 1);
    }
  };
  walk("", 0);
  return (
    <ul className="code-tree" role="tree" aria-label="Files">
      {rows.length === 0 && changedOnly ? <li className="code-tree-note muted">No changed files.</li> : rows}
    </ul>
  );
}

const indent = (depth: number): string => `calc(var(--space-2) + ${depth * 14}px)`;

function Row({
  entry: e,
  depth,
  expanded,
  selected,
  onToggle,
  onPick,
}: {
  readonly entry: TreeEntry;
  readonly depth: number;
  readonly expanded: boolean;
  readonly selected: boolean;
  readonly onToggle: (path: string) => void;
  readonly onPick: (entry: TreeEntry) => void;
}): React.JSX.Element {
  const folder = isFolder(e);
  const openable = isOpenable(e);
  const blocked = e.kind === "link" && (e.leadsTo === "outside" || e.leadsTo === "missing");
  return (
    <li role="treeitem" aria-expanded={folder ? expanded : undefined} aria-selected={selected} className="code-tree-item">
      <button
        type="button"
        className="code-tree-row"
        data-selected={selected ? "true" : undefined}
        data-gone={e.gone ? "true" : undefined}
        data-changed={e.change !== undefined || e.holdsChanges ? "true" : undefined}
        data-mask={e.mask === true ? "true" : undefined}
        disabled={!folder && !openable}
        style={{ paddingLeft: indent(depth) }}
        onClick={() => (folder ? onToggle(e.path) : onPick(e))}
      >
        <span className="code-tree-twisty" aria-hidden="true">
          {folder ? (expanded ? "▾" : "▸") : ""}
        </span>
        {e.mask === true ? (
          <Explained text={EXPLAIN.code.mask} focusable={false} className="code-tree-name muted">
            {e.name}
          </Explained>
        ) : (
          <span className="code-tree-name">{e.name}</span>
        )}
        {e.kind === "link" && !blocked && <span className="code-tree-link muted">→</span>}
        {blocked && (
          <Explained text={EXPLAIN.code.link(e.leadsTo === "outside" ? "outside" : "missing")} focusable={false} className="code-tree-link muted">
            {e.leadsTo === "outside" ? "→ outside" : "→ missing"}
          </Explained>
        )}
        {e.holdsChanges && (
          <Explained text={EXPLAIN.code.holdsChanges} focusable={false} mark>
            <span className="code-tree-dot" aria-label="holds changes" />
          </Explained>
        )}
        {e.change !== undefined && (
          <Explained
            text={EXPLAIN.code.status(e.change.status, e.change.oldPath)}
            focusable={false}
            className="code-status"
            data={{ "data-status": statusLetter(e.change.status) }}
          >
            {statusLetter(e.change.status)}
          </Explained>
        )}
      </button>
    </li>
  );
}
