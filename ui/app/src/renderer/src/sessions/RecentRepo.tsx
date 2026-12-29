//! The repository of the most recently active session, shared between the tabs: the Sessions tab
//! already reads every session's row and summary, so it publishes it here, and the Tasks tab's
//! Repository picker opens on it when nothing was picked in this window. No read of its own.

import { createContext, useContext, useState } from "react";

import type { SessionCard, SessionRow } from "@jkb/core";

const Published = createContext<string | undefined>(undefined);
/** Apart from the value, so the tab that publishes is not drawn again by its own publishing. */
const Publish = createContext<(repo: string | undefined) => void>(() => undefined);

export function RecentRepoProvider({ children }: { readonly children: React.ReactNode }): React.JSX.Element {
  const [repo, setRepo] = useState<string | undefined>(undefined);
  return (
    <Publish.Provider value={setRepo}>
      <Published.Provider value={repo}>{children}</Published.Provider>
    </Publish.Provider>
  );
}

/** The repository last published: the most recently active session's. */
export function useRecentRepo(): string | undefined {
  return useContext(Published);
}

/** What the Sessions tab publishes it with. */
export function usePublishRecentRepo(): (repo: string | undefined) => void {
  return useContext(Publish);
}

/**
 * The repository of the most recently active session among `rows`: live sessions first, then the
 * most recently seen, the first whose summary names a repository. Pure.
 */
export function recentRepo(rows: readonly Pick<SessionRow, "session" | "live" | "seenAt">[], cards: ReadonlyMap<string, Pick<SessionCard, "repo">>): string | undefined {
  const sorted = [...rows].sort((a, b) => Number(b.live) - Number(a.live) || (b.seenAt ?? 0) - (a.seenAt ?? 0));
  for (const r of sorted) {
    const repo = cards.get(r.session)?.repo;
    if (repo !== null && repo !== undefined && repo !== "") return repo;
  }
  return undefined;
}
