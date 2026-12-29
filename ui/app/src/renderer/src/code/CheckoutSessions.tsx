//! The sessions that name a checkout by its task, shared between the tabs: the Sessions tab already
//! reads every session's directory and summary, so it publishes them here, and the Code tab's picker
//! names an agent's copy by the task a session in it works on. No read of its own: nothing here asks
//! the daemon or main for anything.

import { createContext, useContext, useState } from "react";

import type { CheckoutSession } from "./model";

const Published = createContext<readonly CheckoutSession[]>([]);
/** Apart from the list, so the tab that publishes is not drawn again by its own publishing. */
const Publish = createContext<(sessions: readonly CheckoutSession[]) => void>(() => undefined);

export function CheckoutSessionsProvider({ children }: { readonly children: React.ReactNode }): React.JSX.Element {
  const [sessions, setSessions] = useState<readonly CheckoutSession[]>([]);
  return (
    <Publish.Provider value={setSessions}>
      <Published.Provider value={sessions}>{children}</Published.Provider>
    </Publish.Provider>
  );
}

/** The sessions last published, by checkout (host spelling). */
export function useCheckoutSessions(): readonly CheckoutSession[] {
  return useContext(Published);
}

/** What the Sessions tab publishes its sessions with. */
export function usePublishCheckoutSessions(): (sessions: readonly CheckoutSession[]) => void {
  return useContext(Publish);
}
