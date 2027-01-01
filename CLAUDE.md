# Working in jkb

jkb is a Rust Cargo workspace (crates under `crates/`) building a local-first,
agent-native knowledge base. The full plan lives in `openspec/` (local only, not
committed), one folder per change under `openspec/changes/<name>/`: each holds the
`design.md` for its decisions (the D-series, which runs to D51, plus the per-change
series such as `Dmem` and the branch-records `B`) and a `tasks.md`, the numbered
implementation checklist and the **source of truth for what's done**.

## Current status

- **Done:** Section 1 (workspace + guardrails), Section 2 (`jkb-types`),
  Section 3 (`jkb-core` schema/migrations), Section 4 (`jkb-core` writer-actor +
  all repos + undo/rename/backup + a `prepare_cached`/`RETURNING` perf pass),
  Section 5 (`jkb-embed`: ollama default over `reqwest::blocking`, feature-gated
  `fastembed`, `EmbedderConfig`/`build()` selection; the pure catalog guards
  `ensure_compatible`/`check_version_drift` now live in `jkb-types`, re-exported by
  `jkb-embed`; `V003` adds `embeddings_meta.model_version`),
  Section 6 (`jkb-index`: `trait Indexer` + `Dispatcher`, `VectorIndexer` over
  `sqlite-vec` with the one `unsafe` isolated in `vector.rs` behind `register()`,
  `FtsIndexer` wrapper; vec table + `embeddings_meta` catalog written by
  `ensure_ready`; per-indexer `rebuild`),
  Section 7 (`jkb-ingest`: staged idempotent `Pipeline` — capture (parse→chunk→
  items+edges+blob) in one txn, then a separate resumable embed stage; blake3 blob
  store; text/Markdown/PDF (`pdf-extract`)/HTML (`scraper`) adapters behind
  `SourceAdapter`; URL ingestion via a headless browser (`headless_chrome`, `fetch.rs`)
  → `Pipeline::ingest_url`; non-blocking capture + `index_pending`/`unembedded_count`),
  Section 8 (`jkb-core` query engine: typed `Query` AST + `evaluate()` to one
  parameterized SQL query; quote-aware DSL parser; saved views under `_sys/views`;
  `mount::ambient_namespace` for cwd-scoping),
  Section 9 (`jkb-search`: `Searcher` over `Route::{Vector,Fts,Hybrid}`; query text
  embedded on the caller's thread — the only model call, never inside `db.read`
  which serializes on the writer thread; RRF hybrid fusion; `scope_query` derives
  the structural candidate set from a `Query` via `evaluate`, honoured on every
  route; recall-preserving vector pre-filter — plain KNN unrestricted, exact
  `VectorIndexer::distances_for` (new `vec_distance_cosine` method in `vector.rs`)
  for scopes ≤256, adaptive over-fetch ×2 to a 2048 cap for larger; `SearchHit`
  provenance route/score/distance/namespace-path/source-doc; `get_context(item,n)`
  ±n neighbour chunks by `position`, no re-embed),
  Section 10 (`jkb-core` task DAG — new `task.rs`: `create` (multi-placed, bindable,
  `depends_on` edges), `set_status`/`set_status_str` (the string boundary rejects the
  derived `blocked` + unknown statuses), `set_priority`/`set_due`, `is_blocked`, and
  the `ready(Scope, &[TagPred]) -> Vec<TaskRow>` frontier that reuses §8's `is:ready`
  anti-join via `Query::evaluate` then orders by priority→due; quote-aware quick-add
  parser `parse_quick_add` (`!p<n> @<date> +<ns> #<facet>=<value> ^<uid>`) →
  `NewTask::from_quick_add`, defaults `tasks/inbox`+`managed:`; `TaskStatus` gained
  `as_str`/`is_terminal`/`from_manual_str` in `jkb-types`; `item::id_for_uid` helper),
  Section 11 (`jkb-sync`: `trait SyncSerializer` + `resolve(name)` registry shipping
  `DocumentSerializer` (file ⇄ one item), unknown names rejected; `sync(db, mount_ns)
  -> SyncReport` one-shot reconcile — per-file `write_txn`, direction chosen by
  comparing disk-hash & KB-render-hash vs `last_synced_hash`, honouring
  `sync_mode`/`conflict_policy` (`disk_wins`/`kb_wins`/`manual`); `notify`-based
  `watch` with debounce; new `jkb-core` helpers `item::set_content`/`get_content`,
  `binding::item_for_uri`/`mark_synced`/`synced_uris_under`),
  Section 12 (`jkb-cli`: the `jkb` binary — `clap` derive subcommands `ingest`/`query`/
  `search`/`ns`/`tag`/`mount`/`sync`/`task`/`view`/`undo`/`index`/`doctor`/`mcp`, global
  `--db`/`--json`/`--global`, human+JSON output via `output.rs`, ambient cwd scoping,
  ollama embedder built lazily; `jkb ingest <url>` renders via headless browser),
  Section 13 (`jkb-mcp`: `rmcp` 2.0 stdio MCP server `JkbServer` sharing the CLI's
  `Db`/writer-actor; read tools search/get_context/query/list_views/run_view/task_next
  + audited write tools ingest_path/ingest_url/task_create/task_update; `jkb mcp` →
  `jkb_mcp::run_stdio`; tool bodies are sync fns in `logic.rs`, `server.rs` is the
  `spawn_blocking` async adapter),
  Section 14 (end-to-end verification — `crates/jkb-cli/tests/e2e.rs`: a library-level
  full-flow test (mount+bidi-sync round-trip → ingest → query open-small/due:today →
  search all 3 routes + context → task DAG ready-frontier flip → view → undo) with a
  dim-16 fake embedder, an MCP smoke over `jkb_mcp::logic`, and an idempotency+audit
  test; live URL render is an `#[ignore]` test needing Chrome).
- **v1 foundation (Sections 1–14) is COMPLETE and green.**
- **Section 15 (v2 file-sync, D24/D25) is COMPLETE and green.** `jkb-sync`'s
  `SyncSerializer` generalized from a content string to `parse(bytes) -> SyncDoc` /
  `render(&SyncDoc) -> bytes` (`SyncDoc { sections, items, edges }`), split into
  `serializers/{mod,document,tasks}.rs`. Ships the **`tasks` serializer** (one `tasks.md`
  ⇄ many `kind='task'` items): `##` headers → namespaces, prose/legend → `SyncProse` blocks
  stored as namespace `metadata.prose` (**never items** — see [docs/file-sync.md](docs/file-sync.md)),
  checkbox status (`[ ]/[x]/[~]/[-]`), quick-add modifiers (`!p @ #f=v +ns`), `needs:^id`
  → `depends_on`, indentation → `parent_of`, and a **visible trailing `^id`** stable
  identity (minted deterministically when absent; write-back stamps it). The engine
  (`engine.rs`) is journal-driven **three-way** (base blob vs disk vs KB render, never
  disk vs KB): disjoint per-item edits auto-`Merged`, same-item edits → `conflict_policy`;
  a `tasks` parse failure **quarantines** (stash bytes, journal `needs_attention`, keep
  last-good items) instead of erroring; a task removed from the file is `cancelled` +
  detached (`managed:`), never deleted. New `Outcome::{Merged,Quarantined}`. The
  `document` path and its tests are unchanged (one mechanical test rename). See
  `openspec/changes/jkb-v2-file-sync/`.
- Remaining work is the explicitly-deferred items in
  [docs/foundation.md](docs/foundation.md), not a numbered section.
- **Workspace `unsafe_code` is now `deny` (was `forbid`)** so `vector.rs` can carry
  one commented `#[allow(unsafe_code)]` for the `sqlite-vec` FFI registration; every
  other crate is still unsafe-free.
- **`Db::write_txn`/`read` gained generic `write_txn_with`/`read_with`** variants
  (closure error type `E: From<jkb_core::Error>`) so `jkb-ingest` can `?` across
  `jkb_core` + `jkb_index` errors inside one transaction. `rusqlite` is now a single
  `[workspace.dependencies]` pin (all crates use `{ workspace = true }`).
- **Next (deferred, not a section; full detail in [docs/foundation.md](docs/foundation.md)):** the per-file serializer override
  (`bindings.serializer`) is now **wired** (Section 15 reads it in `engine::resolve_serializer`);
  still deferred are the `spec` serializer (OpenSpec `spec.md` ⇄ requirement items),
  remote *bindings* (`https://`/`git://`), and an optional MCP `sync_status` tool. Live
  smokes needing external resources — `jkb search` vector/hybrid (ollama) and `jkb ingest
  <url>` (Chrome) — remain `#[ignore]` tests.
- **Section 17 (fleet hardening, D27) is COMPLETE and green** — the agent-claim model
  (`jkb-core/src/claim.rs`, migration `V005`), the full CLI mutate surface + `doctor`/`task`
  reclaim, the no-raw-sqlite hook, the four-state lifecycle (`needs_review` no longer
  unblocks), and the SCHEDULER-groups + REVIEWER + deterministic-merge-queue swarm pipeline.
  See `openspec/changes/jkb-fleet-hardening/` and [docs/foundation.md](docs/foundation.md).
- **Roles, RBAC and task workflows (D52) — built on `task/rbac-and-task-transitions`.** New crate
  `jkb-rbac` (RBAC as checkable tables); `jkb-core` `roles.rs` (roles, hashed grant tokens, the
  agent-type map), `workflow/` (one phase set, graphs as `jkb-fsm` tables; a strategy = graph +
  permission toggles + attributes; presets `design-reviewed` (default), `coordinated`,
  `autonomous`), `reviews.rs` (V023: the land gate's review facts moved **out of tags**); `jkb-api`
  `rbac.rs` authorizes every op at the one dispatch; `jkb serve` authenticates role tokens and
  per-tool-call harness tickets; `jkb role`/`jkb workflow`/`jkb attest hook`. The land gate now
  also needs a clean **last** review round. The host no longer runs container-written code: jkb's
  git audits each repo's own config against an allowlist and runs hooks-off, and the land gate runs
  in the container. The dev container binds only `~/.jkb/{claude-memory,logs}`, a read-only
  credential, and read-only `.git/config`/`hooks` per repo; its harness rules are managed settings
  in the image. Full record: [docs/task-lifecycle.md](docs/task-lifecycle.md) (D52) and
  [.container/README.md](.container/README.md).
- **590 tests** green across the workspace (+2 `#[ignore]`: live-ollama, live-URL — both need an
  external service). `./scripts/check.sh` prints the per-binary breakdown; a count copied here
  goes stale within a pass, so treat this as an order of magnitude. `clippy -D warnings` clean
  (also `--features fastembed`). Dev scripts all self-source `~/.cargo/env`, so run them
  directly — no `source ~/.cargo/env &&` prefix — and all but `check.sh` and `fix.sh` pass their
  arguments through: `build.sh`, `test.sh` (which, given arguments, skips doctests unless one of them is
  `--doc`, so none runs in the shared build pool), `clippy.sh`, `test-count.sh`, `inspect-dep.sh` (read a
  dep's extracted registry source). `./scripts/fix.sh [--base <ref>]` is rustfmt (write) then the
  fast tier, and refuses any other argument. **`check.sh` passes nothing to
  cargo**: it takes `--fast [--base <ref>]` or nothing (see Build / verify) and **refuses any other
  argument** with exit 2 — it used to ignore them, so `./scripts/check.sh -p jkb-core` silently ran
  the whole gate. `check.sh` was missing from the pass-through list AND from the self-sourcing
  behaviour — it called `cargo` without sourcing the toolchain, so in any non-interactive shell
  the gate this file tells you to run before every commit exited 127 at its first cargo line and
  nothing after the shell-syntax step ran. Pinned by `scripts/tests/dev-scripts.test.sh`.
- **Fresh-machine setup:** `./scripts/setup.sh` is the one-shot, idempotent installer —
  `cargo install`s the `jkb` binary, scaffolds the standard KB roots via `jkb ns mk repos
  tasks media references memory`, builds+installs the VS Code extension (`install-extension.sh`),
  installs+activates the file-sync watcher service (launchd/systemd), and installs the dev container's
  **kit** (`~/.local/share/jkb-container-kit/kit`, via `.container/run.sh --install-kit`). Start the
  container with `~/.local/share/jkb-container-kit/kit/.container/run.sh` (`run.sh --kit-path` prints
  the kit's directory), never with the checkout's `run.sh`, which refuses: everything that runs outside the agent's
  sandbox comes from the kit (`.container/README.md`, "Everything unsandboxed runs from the kit").
  The same rule installs the Code Factory app: built by a clean clone of `origin/main`
  (`~/.local/share/jkb-app/src`, its own `scripts/build-app.sh`), never this checkout, and updated from
  its menu (docs/code-factory.md, D53.3).
  Flags: `--no-extension`/`--no-service`/`--no-scaffold`/`--no-kit`/`--no-app`/`--db`. `jkb ns mk <path>…` creates namespaces
  idempotently (the only way to make an empty namespace; others arise from placements/mounts).
- Per-task status (with `[~]` partials and inline notes) is in
  `openspec/changes/jkb-v1-foundation/tasks.md` (v1) and
  `openspec/changes/jkb-v2-file-sync/tasks.md` (Section 15). Keep them updated as you go.

## Architecture in one breath

The source of truth is a `SQLite`-backed **virtual filesystem**: logical
namespaces + items + typed edges + tags, with two-axis addressing (logical
namespace vs `managed:`/`file://` binding). Vector (`sqlite-vec`) and keyword
(FTS5) search are **derived, rebuildable indexes** behind `trait Indexer`. The
same item+edge substrate powers the task DAG, file sync (pluggable serializers),
and the MCP server. See `openspec/changes/jkb-v1-foundation/design.md`.

## Ways of working (non-negotiable)

- **No unsafe**, with exactly one exception. `unsafe_code = "deny"` is set
  workspace-wide; the *only* `#[allow(unsafe_code)]` is the `sqlite-vec` FFI
  registration in `jkb-index`'s `vector.rs` (`register()`). Do not add others.
- **Lints are gates.** clippy `pedantic` is on; `./scripts/check.sh` runs
  `fmt --check`, `clippy -D warnings`, the `scripts/tests/*.test.sh` shell tests, tests,
  and `cargo deny`. Keep it green.
- **Errors:** `thiserror` in libraries, `anyhow` at the binary edge. No
  `unwrap`/`expect` outside tests.
- **IDs are newtypes** so `ItemId`/`NamespaceId` can't be crossed.
- **SQL is always parameterized.** Never string-interpolate values.
- **No raw `sqlite3` against a jkb db** (mirrors the no-raw-cargo rule). The `jkb`
  CLI covers every read/write an agent needs — reads (`task show`/`next`, `query`,
  `search`), edits (`task set`/`edit`/`tag`/`depend`/`undepend`/`place`/`bind`/`claim`/
  `release`/`reclaim`), `undo`, `doctor --fix` — each routed through the audited
  writer-actor + changelog + undo. A PreToolUse hook (`.claude/hooks/block-raw-sqlite.sh`,
  fail-open) denies `sqlite3` targeting `jkb.db`/`$JKB_DB`/`~/.jkb/…`. Scripts under
  `./scripts/` may read the DB directly (the sanctioned path).
- **Writes go through the single writer-actor**; core is synchronous, async only
  at the edges (ollama HTTP, file-watching, MCP).
- **Indexes are derived** — anything in an index must be rebuildable from the VFS.
- **The repo is public; `scripts/scrub-scan.sh` guards personal identifiers, and the pre-push hook
  scans every push (`jkb scrub pre-push`); `jkb repo scrub` adds an advisory scan at landing.** Keep
  your own values in `~/.jkb/scrub-denylist`, never in the repo.
- **Plans are sprint-sized.** The hierarchy is design (or goal) > **milestone** (jkb's `plan`, a
  goal several sprints serve) > **sprint** (jkb's `step`: an ordered, finishable batch toward the
  milestone) > task. A sprint holds about 5 to 10 open tasks, and jkb refuses the 11th without
  `--over-cap <why>`; use one sprint unless the work has a real order. When a sprint fills, add the
  next sprint to the same milestone (`jkb design milestone sprint <milestone> <text>`, or cut it
  with `jkb design milestone split <sprint> <text> --move <uid>…`), never a new milestone for the
  same goal and never a catch-all sprint. Uids, item kinds and `--json` keys keep the older words
  (`plan:`/`step:`, `place.step.uid`), and `jkb design plan` still works as an alias.
- **Every task you file names its sprint.** `jkb task add … --under <sprint>`: file under `jkb task
  suggest-sprint "<title>"`'s best match; the sprint of the work that surfaced it (`jkb task show
  <uid>` prints `milestone:` with the sprint uid) only when that is the match; else this repo's
  triage sprint, `step:inbox@jkb`, which the operator triages. It is not a parking place. A full
  sprint's refusal names the sprints the task matches and the milestone to add a sprint to, and
  `jkb doctor` lists the oversized ones.
  `--backlog` sets the home, not the sprint, so it goes with `--under <sprint>`. Workers never
  file: they report `FOLLOW-UP` lines to their coordinator.
- **Tests:** unit + integration + `proptest` for load-bearing invariants.
- **Self-review before the reviewer, and reach high confidence first.** `/review` costs one to
  four agents per round. Run its step 0 — did every edit land, does each comment match its code, can each guard fire, who else implements this
  rule, does any test cover this mode, does every call site pass the new argument, did you
  actually run it — then the fast tier, `./scripts/check.sh --fast --base <integration branch>`, and only then start the review. **A doubt you can name is a test to
  write, not a line in the reviewer's focus argument** — the focus is for perspectives you lack,
  and a finding that merely confirms a doubt you already held is a review spent on work you owed
  it. **Anything short of high confidence is a blocker, not a disclosure**: what you are unsure of is exactly what to
  test, and the reviewer's budget must not be spent rediscovering a gap you could already name. `staging-workflow` needed 41 passes, and a large share of
  the findings were self-catchable. **A rule every call site must remember is the defect** — the
  four vector sweeps, the seven layout guards, the retry debt, the write-seam snapshot were all
  one shape. Put it in the callee, a type, or the schema instead.

## Implementation conventions (follow for consistency)

- **Repos are plain functions over `&Connection`** (e.g.
  `jkb_core::item::upsert(conn, meta, &item)`), composed inside
  `db.write_txn("actor", |conn, meta| …)` (one atomic transaction with a fresh
  `txn_id`) or `db.read(|conn| …)`. `Db` (in `store.rs`) is the only public
  handle; it clones cheaply and routes all access through one writer thread.
- **Mutations require `&WriteMeta`**, which only exists inside `write_txn` — this
  funnels every write through a transaction.
- **SQL uses `conn.prepare_cached(sql)`** (not `execute`/`prepare`) so statements
  compile once and are reused across the long-lived writer connection. To get a
  new-or-existing row id in one statement, use
  `INSERT … ON CONFLICT(…) DO UPDATE SET <no-op> RETURNING id|rowid`.
- **Changelog on every mutation**, and the op is **derived, never chosen** (D47).
  A row-writing mutation calls
  `changelog::upsert(conn, meta, Entity::Foo, entity_id, before, after)` — it records
  `insert` when `before` is `None` and `update` otherwise. `changelog::append` takes
  an op for everything else (`delete`, `claim`, `release`, …) and **refuses `insert`
  outright**. `Entity` is a closed enum, so `entity_type` cannot be a typo'd table.
  `entity_id` is the row's rowid wherever the inverse is keyed by one.
  `undo::INVERSES` covers ~20 `(op, table)` pairs and **refuses** anything it does
  not, so a gap is a named refusal rather than an unrelated transaction being
  reverted instead.
- **A before-state must be able to restore something.** `changelog::write` calls
  `undo::check_restorable` on every entry: the before-state must be a non-empty
  object naming only real columns of the table, and for a **`delete`** it must name
  **every** column — an unnamed column would come back as its default. Checked
  against the live schema, so adding a column makes every deleter of that table fail
  at its next write until the column is logged.
- **Enums** in `jkb_types` carry `as_str()` returning the snake_case DB string
  (matches their serde form). IDs: `.new(i64)` / `.get() -> i64`.
- **Migrations:** add `V00N__<name>.sql` under `crates/jkb-core/src/migrations/`
  (refinery embeds them at compile time). Virtual tables (vec0/FTS5) are
  **additive** — never `ALTER` a populated one. `rusqlite` is pinned **once** in
  `[workspace.dependencies]` (0.41, `bundled`) and every SQLite-touching crate uses
  `rusqlite = { workspace = true }`; 0.41 matches refinery **0.10** so they share one
  `libsqlite3-sys`. Don't add a per-crate version — desyncing reintroduces the
  `links = "sqlite3"` conflict.
- **Lints gotchas:** `clippy::doc_markdown` fires on bare code identifiers and
  `SQLite` in doc comments — backtick them. Every public fn returning `Result`
  needs a `# Errors` doc. Only macro-generated modules get
  `#[allow(clippy::pedantic)]` (see `migrate.rs`).
- **`sqlite-vec` (done in Section 6).** All of it — the SQL and the one `unsafe`
  FFI registration — lives in `jkb-index/src/vector.rs` (per D9). Workspace lint is
  `unsafe_code = "deny"` with a single scoped `#[allow(unsafe_code)]` there.
  **Extension setup is a core-owned seam** (D15: core owns connection/extension
  setup): `jkb_core::ExtensionRegistrar = fn()`, and you open with
  `Db::open_with(path, &[jkb_index::register])` (or `open_in_memory_with`) — core
  sequences the registration before opening the connection. `jkb-index` provides the
  `sqlite-vec` `register()`; it does **not** depend on `jkb-core`. This mirrors the
  `Embedder` seam (trait in `jkb-types`, impls in `jkb-embed`). The `vec_items_<dim>`
  table is created dynamically by `VectorIndexer::ensure_ready` (not a migration).
  `rusqlite` is pinned once in `[workspace.dependencies]` (all crates use
  `{ workspace = true }`) so there is one `libsqlite3-sys`.

## Build / verify

Raw `cargo build|test|clippy|fmt|check` is denied by a PreToolUse hook
(`.claude/hooks/block-raw-cargo.sh`) — go through the wrappers, which self-source
`~/.cargo/env` (rustup installs the pinned 1.96.1 toolchain) and pass args through.

```sh
./scripts/build.sh
./scripts/test.sh                                # e.g. ./scripts/test.sh -p jkb-core
./scripts/check.sh --fast --base <integration>   # the fast pre-review check
./scripts/check.sh                               # the full gate
```

`check.sh` has two tiers, and who runs which is settled:

- **The fast tier, `./scripts/check.sh --fast --base <integration branch>`**, is this repository's
  fast pre-review check. An implementer runs it before reporting ready and after each fix round;
  a reviewer runs the same command on the branch. Run it in the foreground (600000 ms timeout).
  It checks what the change since the merge-base with `--base` (default `$JKB_CHECK_BASE`, else
  `main`) can reach: shell syntax, rustfmt, default-features clippy and the tests (no doctests) of
  the affected crates, every crate depending on them and jkb-core (whose tests scan every crate),
  the jkb build and the generated-docs check, the shell suites whose `# fast-tier-paths:` header
  matches, and the ui and container steps only when what they read changed. Crate tests read files
  outside `crates/` (`.claude/commands`, `scripts/setup.sh`, `AGENTS.md`, `ui/` fixtures), so any
  change outside `crates/` except under `docs/`, `.github/` or `macos/` tests every crate. It
  prints the crates it covered and why.
- **The full gate, `./scripts/check.sh`**, is `jkb task land`'s and CI's (in its own jobs):
  everything, including `clippy --all-features`, doctests (their own step), `cargo deny` and the
  ui. The operator does not run it before a PR: the staging branch is brought up to date with main
  and pushed, and the pull request's CI decides. The merge queue runs its own gate (build, every
  test including doctests, every shell suite) for a `local` session's landing. A `ci` session's
  landing reuses the fast-tier run recorded on its head (`jkb check run`) and runs no gate when
  there is one, else the fast tier. Implementers and reviewers do not run the full gate.

Both tiers run **every** step and end with a summary of each (PASS, FAIL or SKIP, with its time),
exiting 1 if any step failed: a failing step no longer hides the ones after it. A skip names its
reason (`cargo-deny` not installed, pnpm not found, no crate affected). Any argument other than
`--fast`, `--base <ref>` and `--help` is refused with exit 2. `--all-features` pulls `ort-sys`,
which downloads a prebuilt binary, so in a network-restricted sandbox the full gate's clippy step
fails; the steps after it still run and report, and you say which step you could not cover rather
than reporting the gate as green. Update `tasks.md` checkboxes (`[x]` done, `[~]` partial +
inline note, `[ ]` todo) as each item lands.

## Where the rest lives

This file is loaded into **every** session, so it holds only what every session needs: the
status above, the architecture, the non-negotiables, the conventions, and how to build. The
rest of the project's decision record lives beside it and is read **on demand** — open the one
whose subject you are about to touch. Each is written the same way: what was decided, what it
cost to learn, and which alternatives were rejected and why.

These nine files are **generated from jkb designs** (`designs/jkb`, shown in Code Factory's Design
tab): each starts with a header naming its design, and holds only that design's approved text. **Edit
the design, never the file** — `jkb design edit`, approval, then `jkb design export --all` — and
`jkb design export --check` (in `check.sh` and CI) fails on a hand-edited file. The designs carry no
D-numbers, so a `D<N>` cited in code is a pointer into the retired openspec record (still on disk
under `openspec/changes/`), not into these files.

| Read this | Before you touch | Why it exists |
|---|---|---|
| [docs/foundation.md](docs/foundation.md) | a crate you need to orient in; `jkb-core`'s store, changelog, undo and migrations; `jkb-index`/`jkb-embed`/`jkb-search`; CI and the dev scripts | The SQLite substrate, the crate layout, the ways of working, the CI gate, and what the store guarantees (ids never reused, vectors die with their items, changelog vs undo). Its reference section on finished subsystems is the *last* place to check, never the first: if another row names your file, that row governs. |
| [docs/namespaces.md](docs/namespaces.md) | namespace layout and moves, typed namespaces, task homing, `jkb inv` and `memory/` | The global layout, typed roots, where tasks live, and investigations. |
| [docs/file-sync.md](docs/file-sync.md) | `jkb-sync`, mounts and serializers | Serializers, the three-way merge, one file per namespace, prose kept as namespace metadata (never items), and the file-sync data-loss cluster. |
| [docs/task-lifecycle.md](docs/task-lifecycle.md) | `jkb task *`, `jkb staging *`, `crates/jkb-fsm`, `crates/jkb-cli/src/{gitrepo,session,repo,archive,pr}.rs`, `scripts/merge-queue.sh` | Subtasks and containment, per-task worktree sessions, staging branches, the checkable state machine and transition log, review-gated landing. |
| [docs/agents-and-roles.md](docs/agents-and-roles.md) | the swarm and code review (`.claude/commands/{task-swarm,review}.md` and the coordinator and worker templates in `crates/jkb-core/src/workflow/agents.json`), `jkb role *`, `jkb workflow *`, `jkb attest`, `crates/jkb-rbac`, `crates/jkb-core/src/{roles,reviews,claim}.rs`, `crates/jkb-core/src/workflow/`, `crates/jkb-api/src/rbac.rs`, `crates/jkb-cli/src/{git_audit,rbac_cli}.rs` | How agents take, build and review work (claims, scheduler, reviewer, merge queue, the composable code reviewer, the design gate) and who may do what (roles, grant tokens, workflow strategies, harness attestation, hooks-off git). |
| [docs/sandbox-and-container.md](docs/sandbox-and-container.md) | `scripts/auto-mode*`, and the boundary questions about `.container/` | The unattended-agent boundary, the container nested inside it, the egress firewall and its verdict, and how the container is verified. The container's OWN internals are in [.container/README.md](.container/README.md), and that is the file which grows when `.container/` changes. |
| [docs/daemon-and-messaging.md](docs/daemon-and-messaging.md) | `crates/jkb-core/src/mq.rs`, `crates/jkb-api`, `crates/jkb-daemon` (`jkb serve`), `jkb mq` and remote mode, `.claude/hooks/notify-sticky.sh`, `crates/jkb-{cli,core}/src/notify.rs`, `crates/jkb-core/src/claude_session.rs`, `macos/notifier/` | Who may open `jkb.db`, the daemon and its typed ops, remote mode, the message queue and its `jkb mq subscribe` NDJSON protocol, the session registry, and sticky notifications. |
| [docs/code-factory.md](docs/code-factory.md) | `ui/`, the `design.*` ops and `jkb design`, `workflow_agents`, any app built on jkb | The Code Factory desktop app and the explorer before it: apps are clients of the op set, the installed-copy trust rule, designs as CRDT documents with span states, plans, export, and the migration that produced this table. |
| [docs/git-hooks-installer.md](docs/git-hooks-installer.md) | `scripts/lib.sh`, `scripts/setup.sh`, `scripts/hooks/post-merge`, `scripts/tests/*.test.sh`, and the repository-selection scrub in `gitrepo.rs`/`pr.rs`/`session.rs` | The longest defect cluster in the repo: at least twenty-eight review rounds on one installer, and nearly every lesson generalizes. |

Some rules about this set, because a split decision record fails in predictable ways:

- **A file can appear in two rows, and then both govern.** `gitrepo.rs` is the clearest case:
  its merge-detection and branch-ref rules are in `task-lifecycle.md`, its repository-selection
  scrub is in `git-hooks-installer.md`. The rows name the *subject*, not an owner — read the row
  whose subject you are changing.
- **A decision is recorded in exactly one of these files.** If a change spans two subjects,
  write it where the *code* lives and cross-reference from the other, rather than describing it
  twice — two copies of a rule is the defect this whole record keeps rediscovering.
- **One member of the set does not live under `docs/`.** `.container/README.md` is the container's
  own record and is governed by the same rules as the rows above. It is called out because the
  table was written when the row named `.container/` outright, and trunk then recorded thirteen
  commits of container decisions — the PID-1 reaper, the namespace-identity discriminator, the
  mount list as the security boundary — in the README rather than in
  `docs/sandbox-and-container.md`. The README was
  right and the row was wrong: a reader who follows a row to a file that has not moved in a month
  concludes the record is dead, which is worse than no row at all.
- **Correct in place, and keep the diagnosis.** When a decision is reversed, mark it superseded
  and say what measurement reversed it (see D46's heading, or the `dispatch=transient` reversal
  in the hooks doc). The wrong turning is usually worth more than the destination.
- **A claim about behaviour carries its measurement.** "Measured on git 2.51.1", "reproduced
  against real SQLite", "verified by disabling the guard". A claim with no method behind it has
  twice been wrong in this record, in the direction that cost the most.
