//! What the Decisions, Agents and Settings pages read for themselves: the strategies listing (the
//! host's until this page's own read answers, so a version defined since is the one shown) and the
//! role table (static, read once for the window).

import { useEffect, useState } from "react";

import { decodeRoles, decodeStrategies, planOps, workflowOps, type RolesView, type Strategies } from "@jkb/core";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** The role table (who-grants-whom), read once for the window: it is static. */
let rolesRead: Promise<RolesView | undefined> | undefined;
function readRoles(): Promise<RolesView | undefined> {
  rolesRead ??= op(workflowOps.roles()).then((r) => {
    const d = decodeRoles(r);
    if (!d.ok) rolesRead = undefined;
    return d.ok ? d.value : undefined;
  });
  return rolesRead;
}

/** The role table, once read; `undefined` until then, or when it cannot be read. */
export function useRoles(): RolesView | undefined {
  const [roles, setRoles] = useState<RolesView | undefined>(undefined);
  useEffect(() => {
    let live = true;
    void readRoles().then((r) => {
      if (live) setRoles(r);
    });
    return () => {
      live = false;
    };
  }, []);
  return roles;
}

/**
 * The strategies listing: read on opening, the host's (`host`) until it answers. `reread` reads it
 * again (after a strategy was saved, a newer version may have been defined meanwhile).
 */
export function useStrategies(host: Strategies | undefined): {
  readonly listing: Strategies | undefined;
  readonly error: string | undefined;
  readonly reread: () => void;
} {
  const [read, setRead] = useState<Strategies | undefined>(undefined);
  const [error, setError] = useState<string | undefined>(undefined);
  const [asked, setAsked] = useState(0);
  useEffect(() => {
    let live = true;
    void op(planOps.strategies()).then((r) => {
      const d = decodeStrategies(r);
      if (!live) return;
      if (d.ok) {
        setRead(d.value);
        setError(undefined);
      } else setError(d.error.message);
    });
    return () => {
      live = false;
    };
  }, [asked]);
  return { listing: read ?? host, error, reread: () => setAsked((n) => n + 1) };
}
