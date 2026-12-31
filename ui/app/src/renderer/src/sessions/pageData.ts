//! What the Decisions, Agents and Settings pages read for themselves: the strategies listing (the
//! host's until this page's own read answers, so a version defined since is the one shown) and the
//! role table (static, read once for the window).

import { useEffect, useState } from "react";

import { decodeRoles, decodeStrategies, planOps, workflowOps, type OperatorKind, type RolesView, type Strategies } from "@jkb/core";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/**
 * The strategies listing, read once for the window: the app default's name (what a session with no
 * strategy of its own runs), each strategy's newest version, which the header compares a task's
 * version against, and the operator decision kinds in words, which "waiting on you" explains with.
 */
let strategiesRead: Promise<Strategies | undefined> | undefined;
export function readStrategies(): Promise<Strategies | undefined> {
  strategiesRead ??= op(planOps.strategies()).then((r) => {
    const d = decodeStrategies(r);
    if (!d.ok) strategiesRead = undefined;
    return d.ok ? d.value : undefined;
  });
  return strategiesRead;
}

/**
 * The operator decision kinds the strategies listing serves (`operator_kinds`), each with what it
 * means, from the window's one read of it; `undefined` until it answers, or when it cannot be read.
 */
export function useOperatorKinds(): readonly OperatorKind[] | undefined {
  const [kinds, setKinds] = useState<readonly OperatorKind[] | undefined>(undefined);
  useEffect(() => {
    let live = true;
    void readStrategies().then((s) => {
      if (live) setKinds(s?.operator_kinds);
    });
    return () => {
      live = false;
    };
  }, []);
  return kinds;
}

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
