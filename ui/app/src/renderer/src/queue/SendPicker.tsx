//! Send to…: hand work to a session that is already running, instead of starting a second one on it.
//! A picker of the running sessions (name, repository, what each holds, busy or idle), a note, and
//! Send. jkb records the send, builds the request's text and delivers it (`session.send`); a refusal
//! is shown here in jkb's words, and a send that went is said plainly.

import { useEffect, useState } from "react";

import { decodeSessionSent, decodeSessionSummaries, sessionSendOp, sessionSummaryOp } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { choiceWords, sendChoices, type SendChoice } from "./sendChoices";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);
const time = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/** What a Send to sends: tasks, plan steps or plans, by uid, from one repository. */
export interface SendWork {
  readonly targets: readonly string[];
  readonly what: string;
  readonly repo: string | null;
  /** A session to pick first (an in-flight refusal's "Send to that session"). */
  readonly session?: string;
}

export function SendTo({ work, onDone }: { readonly work: SendWork; readonly onDone: (sent: string | undefined) => void }): React.JSX.Element {
  const [choices, setChoices] = useState<readonly SendChoice[] | string | undefined>(undefined);
  const [picked, setPicked] = useState<string | undefined>(work.session);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [refused, setRefused] = useState<string | undefined>(undefined);
  useEffect(() => {
    let live = true;
    void op(sessionSummaryOp([]))
      .then(decodeSessionSummaries)
      .then((r) => {
        if (live) setChoices(r.ok ? sendChoices(r.value, work.repo, time) : r.error.message);
      });
    return () => {
      live = false;
    };
  }, [work.repo]);
  const send = async (): Promise<void> => {
    if (picked === undefined) return;
    setBusy(true);
    setRefused(undefined);
    // No repository is sent: jkb reads the session's from its own records, and refuses one it has none for.
    const answer = decodeSessionSent(await op(sessionSendOp(picked, work.targets, note)));
    setBusy(false);
    if (!answer.ok) return setRefused(answer.error.message);
    onDone(`Sent ${answer.value.tasks.length === 1 ? "1 task" : `${answer.value.tasks.length} tasks`} to the session. It takes them or declines them.`);
  };
  return (
    <div className="queue-notice send-to" role="dialog" aria-label="Send to a running session">
      <p>
        <Explained text={EXPLAIN.sendTo.what}>Send {work.what} to a running session</Explained>
      </p>
      {choices === undefined ? (
        <p className="muted">Reading the running sessions…</p>
      ) : typeof choices === "string" ? (
        <p className="muted">Cannot read the sessions: {choices}</p>
      ) : choices.length === 0 ? (
        <p className="muted">{EXPLAIN.sendTo.none}</p>
      ) : (
        <ul className="send-to-choices">
          {choices.map((c) => (
            <li key={c.session} data-other-repo={c.otherRepo || undefined} data-unknown-repo={c.unknownRepo || undefined}>
              <label>
                <input type="radio" name="send-to" checked={picked === c.session} onChange={() => setPicked(c.session)} />{" "}
                <span className="send-to-name">{c.name}</span>{" "}
                <Explained text={EXPLAIN.sendTo.choice(c.holds, c.running, c.otherRepo, c.unknownRepo)} className="muted">
                  {choiceWords(c)}
                </Explained>
              </label>
            </li>
          ))}
        </ul>
      )}
      <label className="send-to-note">
        <Explained text={EXPLAIN.sendTo.note}>Note</Explained>
        <textarea value={note} maxLength={2000} rows={2} onChange={(e) => setNote(e.target.value)} />
      </label>
      {refused !== undefined && (
        <p className="queue-refused" role="alert">
          Not sent: {refused}
        </p>
      )}
      <div className="in-flight-actions">
        <button type="button" className="bar-button play-button" disabled={busy || picked === undefined} onClick={() => void send()} aria-description={EXPLAIN.sendTo.send}>
          {busy ? "Sending…" : "Send"}
        </button>
        <button type="button" className="bar-button" onClick={() => onDone(undefined)}>
          Cancel
        </button>
      </div>
    </div>
  );
}
