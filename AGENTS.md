# Driving jkb from an agent

jkb is a local knowledge base modelled as a **virtual filesystem**: logical namespaces are
directories, items are files, and typed edges + tags cross-cut them. Everything an agent
needs is on the `jkb` CLI — reads, writes, search — and every mutation is audited and
undoable. Run `jkb guide` for this cheat-sheet inline, or `jkb <cmd> --help` for any command.

## Conventions (rely on these)

- **`--json`** — every read command emits machine-readable JSON. Parse that, not the human
  text. Pair it with the command, e.g. `jkb --json find --kind task`.
- **`--global`** — ignore the cwd-based *ambient* namespace scope and act over the whole KB.
  Without it, listing/search commands default to the namespace mounted at your current
  directory (or everything, if the cwd isn't under a mount).
- **Exit codes** — `jkb grep` exits **1 when nothing matched** (0 = found), so it composes in
  shell `if`/`&&`. Looking up a missing uid errors (nonzero). Otherwise success is 0.
- **Namespaces** — the fixed top-level layout is `repos/<repo>/…` (a repo's own content),
  plus `tasks/`, `media/`, `references/`, `memory/`, `_sys/`. Paths use `/`; `ns:foo/**`
  in the DSL matches a subtree.

## Orient (read-only)

| Command | What it gives you |
|---|---|
| `jkb tree [path]` | A recursive map of a subtree (folders + per-folder item counts) in one call. Start here. |
| `jkb ls [path] [-l -R -t -a]` | A namespace's direct children; `-l` long, `-R` recursive, `-t` by-time, `-a` include done/cancelled. |
| `jkb recent [path]` | The most-recently-updated items — what changed lately. |
| `jkb find [path] --kind K --tag f=v --status S` | Structured (typed) item search; compiles to the query DSL. |
| `jkb grep <pattern> [path] [-i -l -c]` | Literal-substring content search; `uid:line:text`; exit 1 on no match. |
| `jkb query "<DSL>"` | Full query DSL: `kind: tag: status: resolution: phase: ns: is:ready is:frontier is:tombstone is:unplanned priority<= due<= …` (negate with `-tag:f=v` / `-kind:k` / `-phase:p`; `phase:` is the workflow phase, a comma list matches any). `--count` for a total. |
| `jkb search "<terms>" --route hybrid` | Ranked vector/FTS retrieval (needs a running embedder). |

**grep vs find vs search:** use `find`/`query` when you know the *kind/tag/status* (structured,
exact); `grep` for a *literal string* in content; `search` for *fuzzy/semantic* ranking.

## Read one item

- `jkb cat <uid>` — the raw body to stdout (pipe it; no metadata, no truncation).
- `jkb stat <uid>` — compact metadata (kind, namespace, tags, timestamps), no body.
- `jkb item show <uid>` — metadata + a bounded body preview.

## Tasks

- `jkb task add "text !p1 @2026-07-15 +ns #facet=value"` — quick-add (priority / due / place / tag).
- `jkb task next [DSL]` — the ready frontier (unblocked tasks, by priority then due).
- `jkb task show <uid>` — the full task body.
- `jkb task set <uid> --status open|in_progress|needs_review|done|cancelled` (`blocked` is derived,
  never set).

## Working tasks in parallel (a session is a git worktree)

Several tasks can be worked at once without sharing a checkout. Each session has its own
worktree and branch, and its task is claimed, so nothing else — another terminal, a swarm
run — starts the same one.

- `jkb task work <uid> [--onto <branch>]` — open (or return to) the task's session. Work and
  **commit** inside the worktree it prints, and nowhere else. Running it twice returns the
  same session. `--onto` names the **staging branch** its work lands on; omit it and jkb
  joins the batch already in flight, or cuts one from trunk.
- `jkb task land <uid>` — rebase the session onto its target branch, run the repo's gate, and
  on green mark the task done and **archive** the session — moved to `.jkb/archive`, never
  deleted here. Landing is serial, so a red gate means *your* branch broke the integrated
  result. From inside a session it completes but leaves the worktree: a session may not unlink
  its own `.claude` policy files, so `jkb task reap` finishes the disposal from anywhere else.
- `jkb task abandon <uid>` — drop the session; the task reopens unless it already finished
  or another live worker holds its claim (the branch is kept).
- `jkb task sessions` — what is in flight, with uncommitted work and commits ahead.
- `jkb task reap` — archive the worktrees landings could not move, and delete archives older
  than 30 days. The watcher service runs it; `jkb doctor` reports what is outstanding.
- `jkb task gate ["<cmd>"]` — the command that verifies a landing here (remembered per repo).
- `jkb staging ls [--all]` — the staging branches in this repo and what is landing on each:
  every task's state (`implementing` / `review` / `landed` / `dropped`), its commits, and
  whether its review left anything must-fix open. A staging branch is the same thing
  `/jkb-task-swarm` calls its integration branch, and both paths show up here. `dropped` is a
  cancelled task that was on the branch — the opposite outcome to `landed`, never folded into it.
- `jkb task review record --findings <ns>` — record that a review ran against the current
  branch. `/jkb-review` does this for you; `jkb task land` requires it.
- `jkb task review file --findings <ns> --clean` — file a review round that found nothing, with
  no result file to write (a reviewer's, never the author's); record it as above.

**Recording where a task is being worked.** `jkb task work` does this for you; do it explicitly
only when the branch was made some other way (a swarm run, a branch you cut by hand).

- `jkb task start <uid> [--branch B] [--onto S]` — claim the task and record, in one write, the
  branch, the repo, and the branch it lands on. Prefer it to tagging `branch=` by hand.
- `jkb task tag set <uid> <facet>=<value>` — make `<value>` the facet's **only** value. `add` is
  additive and stays that way (an open-ended facet legitimately holds several values); `set` is
  for the single-answer ones, `repo=` being the one left. A second value there is a
  contradiction, and a reader collapsing the multi-map picks one at random.
- `onto=` is **refused** by `tag add`/`tag set` and by `#onto=` in quick-add, and says so: where a
  branch lands is recorded as a label on the task's transition history, by `task work --onto` /
  `task start --onto`, so a facet of that name reaches no reader.
- **No verb takes a commit id**, and none needs one. Where a branch was cut is not stored at all
  any more (D48): it existed only to make a commit-graph inference answerable, and that inference
  is gone.

**Why is this task here?** `jkb task why <uid>` prints the task's lifecycle history — every
transition, who applied it, the branch and land target recorded with it, and the evidence each
guard fired on. It is the first thing to run when a task is stuck.

**Auto-close is proved, never inferred.** `jkb task close-merged` closes a task on either of two
proofs: a landing **jkb itself recorded** (`jkb task land`, or the merge queue's `jkb task
landed`), consulted first, and otherwise its **pull request having merged** — `jkb task pr <uid>
[number]` records or discovers the number, and after that the branch name is never consulted,
because a pull request number is minted by GitHub and never reused. The recorded landing is the
only proof a locally-grafted branch has, since no pull request exists for it.

Either proof is **spent** once the task has been put back to work since: reopen a landed task and
it stays open, rather than being closed again by the next `git pull` on the strength of the
landing you reopened it from. Anything it cannot prove is *held with the reason printed*: no
number recorded, no `gh` installed, no network, or a branch name that matches two pull requests.
A missed close costs one command; a wrong one buries work still in flight.

**Landing is review-gated.** `jkb task land` refuses a task with no recorded review, or whose
review left a must-fix finding open — anything at `priority <= 1`, so `!p0` blocks as well as
`!p1` (concerns and nits never block). Fix or `jkb task set <uid> --status cancelled` each one,
then land. The newest review round must itself have found no must-fix — fixing a round's findings
is not a review of the fix, so run another round. `--no-review` (operator only) overrides and
records a visible waiver in the task's review record (`jkb task show` prints it).

If you are working *inside* a session, landing is the human's call: commit your work and say
so. Do not mark the task done, and do not merge or rebase onto the target yourself.

## Recover a previous version

File sync stores the bytes of **every version it settles**, and blobs are never deleted — so
a bad write that already landed on disk is recoverable.

- `jkb history <path>` — that file's settled versions, newest first.
- `jkb blob ls --contains "<a line you remember>"` — find the version that still has it.
- `jkb blob cat <hash>` — its raw bytes to stdout; pipe to a file or `diff`.

## Follow the graph

`jkb related <uid> [--edge <type>] [--depth N] [--direction out|in|both]` walks the typed
edges out from an item. Use it when an item's own body doesn't tell you enough: what it
depends on, what killed it, what it answers, what was derived from it.

## Investigations (long-running work with durable state)

An **investigation** is a typed namespace under `memory/…` holding a graph of units —
hypotheses, experiments, observations, dead ends. It exists so work survives past one
context: you can pick up an investigation you have never seen and know where it stands.

**Orienting, in this order.** Do not skip step 2.

| Step | Command | Why |
|---|---|---|
| 1 | `jkb inv digest <ns>` | The state digest: all three buckets + whether the goal is met. |
| 2 | `jkb inv tombstones <ns>` | Dead ends **and what killed each**. This is what stops you re-treading. |
| 3 | `jkb inv frontier <ns>` | Live, unblocked units, ranked. Pick your work here. |

Then, before you start on a unit: `jkb inv retread <uid>` (has anything near this already
been ruled out?) and `jkb related <uid>` (how does it connect to the goal?).

**Recording what you learn.** Every write is audited and undoable.

- `jkb inv verbs <ns>` — the strategy's verbs. This is the normal way to add units; the verb
  creates the right kind of unit and links the right edge for you.
- `jkb inv do <ns> <verb> "text" [--on <uid>] [--weight N] [--tag f=v]`
- `jkb inv evidence <uid>` — the signed `supports` − `contradicts` balance for a unit.
- `jkb inv link <src> <edge> <dst>` — an edge no verb covers.
- `jkb inv resolve <uid> <resolution>` — `unresolved` / `success` / `dead_end` / `superseded`
  / `abandoned`.

**The one rule that matters: never delete a dead end.** Resolve it `dead_end` and link what
killed it (`refutes`, `rules_out`). A dead end with no edge saying *why* teaches the next
agent nothing; a deleted one costs them the day it took you to rule it out.

Starting one: `jkb inv ls` lists your investigations and their strategy types (with none yet,
it lists the available types instead);
`jkb inv new <type> <name> --goal "…"` creates one (homed under `memory/<repo>/<name>`
inside a repo). `jkb inv digest` again at the end of a session so the next agent lands on
current state.

## Write (audited + undoable)

- `jkb item edit <uid> [--append] <text>` — replace or append an item's content.
- `jkb item rm <uid>` — delete an item and its cascade (placements, edges, tags, binding).
  `jkb undo` restores all of it. Refuses investigation memory (a `dead_end`/`superseded`
  tombstone, or a unit an edge records as killed) and synced-file items sync would recreate;
  `--force` overrides.
- `jkb task tag add <uid> facet=value` — apply a tag (additive); `jkb task tag set` replaces the
  facet's other values. Neither can set `onto=` — see *Recording where a task is being worked*
  above. `jkb task depend <uid> <dep-uid>` — add a
  dependency edge.
- `jkb undo` — revert the last change (yours or another agent's).

Prefer structured reads (`find`/`query`) over scraping text, always add `--json`, and scope
with a path (or lean on the ambient cwd namespace) so results stay small and relevant.
