import { useCallback, useEffect, useState } from "react";

import { decodeOnboardStatus, onboardOps, sessionDesign, setupMissing, type OnboardStatus } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { useTerminals } from "../terminal/TerminalProvider";
import { onboardSpec, registerRepoDesigner, setupRequest } from "./onboard";

/** The checklist's line names, in plain words; a check this app does not know shows its own name. */
const LABELS: Readonly<Record<string, string>> = {
  repo: "Known to jkb",
  task_files: "Task checklists",
  triage_step: "Inbox for new work",
  overview: "Overview design",
  proposed: "Awaiting your approval",
  sources: "Documents drafted from",
  inbox: "Work in the inbox",
  legacy_partition: "Tasks in an older place",
  unplanned: "Tasks outside any milestone",
  gate: "Landing check",
  repo_changes: "Repository points at jkb",
  strategy: "How tasks run",
};

const STATE_WORDS: Readonly<Record<string, string>> = {
  done: "done",
  missing: "missing",
  attention: "look",
  info: "info",
  unknown: "unknown",
};

type Loaded = { readonly kind: "loading" } | { readonly kind: "read"; readonly status: OnboardStatus } | { readonly kind: "failed"; readonly error: string };

/**
 * *Onboard* on a repository (the repo-onboarding design): its onboarding checklist, read from
 * `onboard.status`; the setup, asked for as a run request the operator runs; and the drafting
 * session, started in the container and registered first as a designer of the repository's designs,
 * so it writes them and nothing else. The operator types neither a role nor a prompt: the prompt is
 * `jkb onboard prompt`'s. Escape closes it.
 */
export function OnboardDialog({ repo, hostRepos, onClose }: { readonly repo: string; readonly hostRepos: string; readonly onClose: () => void }): React.JSX.Element {
  const terminals = useTerminals();
  const [loaded, setLoaded] = useState<Loaded>({ kind: "loading" });
  const [note, setNote] = useState<string | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [generation, setGeneration] = useState(0);

  useEffect(() => {
    let live = true;
    setLoaded({ kind: "loading" });
    // Asked by the folder name as listed: `onboard.status` keys it by the one rule the CLI keys a
    // checkout by (`jkb_core::onboard::repo_key`), so `MyApp` reads the repo set up as `myapp`. The
    // key it answers (`status.repo`) is what the designer registration names.
    window.jkb.op(onboardOps.status(repo)).then(
      (o) => {
        if (!live) return;
        const s = decodeOnboardStatus(o);
        setLoaded(s.ok ? { kind: "read", status: s.value } : { kind: "failed", error: s.error.message });
      },
      (e: unknown) => live && setLoaded({ kind: "failed", error: String(e) }),
    );
    return () => {
      live = false;
    };
  }, [repo, generation]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (e.key !== "Escape" && e.key !== "Esc") return;
      e.preventDefault();
      e.stopPropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  const askSetup = useCallback(async () => {
    setBusy(true);
    try {
      const answer = await window.jkb.op(setupRequest(repo, hostRepos));
      if (!answer.ok) {
        setNote(`The setup was not asked for: ${answer.error.message}`);
        return;
      }
      const id = (answer.value["request"] as { id?: unknown } | undefined)?.id;
      setNote(`Asked for the setup${typeof id === "string" ? ` as ${id}` : ""}. Run it in Requests, then press Refresh.`);
    } finally {
      setBusy(false);
    }
  }, [repo, hostRepos]);

  const draft = useCallback(
    async (status: OnboardStatus) => {
      const roots = terminals.roots;
      if (roots === undefined) {
        setNote("The terminal is not ready yet.");
        return;
      }
      setBusy(true);
      try {
        const uuid = crypto.randomUUID();
        const refused = await registerRepoDesigner(window.jkb.op, uuid, status.repo);
        if (refused !== undefined) {
          setNote(refused);
          return;
        }
        terminals.open(onboardSpec(repo, sessionDesign(status), roots, uuid), "pane");
        onClose();
      } finally {
        setBusy(false);
      }
    },
    [terminals, repo, onClose],
  );

  const status = loaded.kind === "read" ? loaded.status : undefined;
  const waiting = status === undefined || setupMissing(status);

  return (
    <div className="confirm-backdrop">
      <div className="ask-dialog onboard-dialog" role="dialog" aria-modal="true" aria-labelledby="onboard-title">
        <p id="onboard-title" className="confirm-title">
          Onboard {repo}
        </p>
        {loaded.kind === "loading" && <p className="confirm-detail muted">Reading the checklist…</p>}
        {loaded.kind === "failed" && (
          <p className="ask-problem" role="alert">
            The checklist could not be read: {loaded.error}
          </p>
        )}
        {status !== undefined && (
          <ul className="onboard-checks">
            {status.checks.map((c) => (
              <li key={c.name} className="onboard-check" data-state={c.state}>
                <Explained text={EXPLAIN.onboard.state(c.state)} className="onboard-state">
                  {STATE_WORDS[c.state] ?? c.state}
                </Explained>
                <Explained text={EXPLAIN.onboard.check(c.name)} className="onboard-name">
                  {LABELS[c.name] ?? c.name}
                </Explained>
                <span className="onboard-detail muted">{c.detail}</span>
              </li>
            ))}
          </ul>
        )}
        {note !== undefined && (
          <p className="confirm-detail" role="status">
            {note}
          </p>
        )}
        {status !== undefined && waiting && <p className="confirm-detail muted">{EXPLAIN.onboard.draftWaits}</p>}
        <div className="confirm-buttons">
          <button type="button" className="bar-button" onClick={onClose}>
            Close
          </button>
          <button type="button" className="bar-button" disabled={busy} onClick={() => setGeneration((g) => g + 1)} aria-description={EXPLAIN.onboard.refresh}>
            Refresh
          </button>
          <button
            type="button"
            className="bar-button"
            disabled={busy || status === undefined || !setupMissing(status)}
            onClick={() => void askSetup()}
            aria-description={EXPLAIN.onboard.setup}
          >
            Ask for the setup
          </button>
          <button
            type="button"
            className="bar-button"
            data-kind="keep"
            disabled={busy || waiting}
            onClick={() => status !== undefined && void draft(status)}
            aria-description={EXPLAIN.onboard.draft}
          >
            Start the drafting session
          </button>
        </div>
      </div>
    </div>
  );
}
