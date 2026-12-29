#!/usr/bin/env bash
# One-shot setup for jkb on a fresh machine (personal or work).
#
# Idempotent — safe to re-run after `git pull` to refresh everything. It:
#   1. installs the `jkb` binary to ~/.cargo/bin (cargo install)
#   2. scaffolds the standard KB namespace roots (repos/ tasks/ media/ references/ memory/)
#   3. builds + installs the VS Code extension (pnpm; skipped if VS Code/pnpm absent)
#   4. installs + activates the background services (file-sync watcher, worktree reaper, and
#      the jkb serve daemon) as OS services (launchd/systemd)
#   5. installs the repo's git hooks (post-merge, then pre-push) into this repo's .git/hooks —
#      and, when core.hooksPath is set globally (which replaces .git/hooks), a chainer there too
#   6. builds + installs the notifier behind sticky Claude Code notifications, and reports
#      the two things it cannot do for you: the one-time Allow, and the Alerts style
#   7. installs or refreshes the dev container's KIT (~/.local/share/jkb-container-kit), the copy of
#      .container/ and the scripts it runs that the container is started from, so nothing the
#      agent's sandbox can write in the checkout runs outside it (.container/README.md)
#   8. builds + installs Code Factory, the desktop app, from a host-side clean clone of origin/main
#      (~/.local/share/jkb-app/src), never from this checkout: it runs unsandboxed on the host
#      (docs/code-factory.md, D53.3). Skipped when the installed copy is already main's tip.
#
# With JKB_REMOTE set (the dev container) only step 1 runs: the rest belongs to the machine
# that serves the knowledge base.
#
# Flags: --no-extension, --no-service, --no-scaffold, --no-kit, --no-app, --link-memory, --db <path>,
# -h/--help.
#
# --link-memory is opt-in, and deliberately not the default: it writes symlinks under
# ~/.claude/projects so the dev container and the host share one auto-memory store, and this
# script is re-run by the post-merge hook. A `git pull` must not quietly rearrange somebody's
# ~/.claude. See scripts/link-claude-memory.sh.
# Everything is best-effort per step: a missing optional tool warns and continues.
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
# `install_exec` — every file this script installs is written atomically, because the
# post-merge hook runs this script and is itself one of them. See scripts/lib.sh.
# shellcheck source=scripts/lib.sh
. "$repo_root/scripts/lib.sh"
do_extension=1
do_service=1
do_scaffold=1
do_kit=1
do_app=1
link_memory=0
# One state word per section, rendered at the end by `render_setup_summary` in lib.sh. Each
# means what actually happened, not what was attempted: `watcher=running` is set to `failed`
# by every arm that reports a failed or absent activation, not just by a failed write, and
# `scaffold` distinguishes "skipped by flag" from "an existing KB was left untouched" from
# "creating them failed" — a boolean could not, and the summary asserted five roots in two of
# the three.
scaffold_state=created
extension_state=installed
watcher_state=running
serve_state=unchecked
kit_state=installed
app_state=skipped
app_home="$(app_default_home)"
db="${JKB_DB:-$HOME/.jkb/jkb.db}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-extension) do_extension=0 ;;
    --no-service) do_service=0 ;;
    --no-scaffold) do_scaffold=0 ;;
    --no-kit) do_kit=0 ;;
    --no-app) do_app=0 ;;
    --link-memory) link_memory=1 ;;
    --db) shift; db="$1" ;;
    -h|--help)
      # Derived, not a pinned line range: the header grows, and a stale `2,18p` silently
      # truncates the help or prints a line of code as documentation. Both happened here.
      sed -n '2,/^set -/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown flag: $1 (see --help)" >&2; exit 2 ;;
  esac
  shift
done

say() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }
# `warn` comes from lib.sh, which renders the git-hook report and needs it too.

# --- 1. jkb binary -----------------------------------------------------------
# Re-running this after `git pull` is the supported way to refresh the binary — the
# jkb.db is global across branches/worktrees, so a newer branch's migration can lock
# an older binary out; `--force` always reinstalls from the current checkout so you
# never run a stale binary against a migrated DB.
say "install jkb binary"
# shellcheck disable=SC1090
[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"
if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo not found. Install Rust via https://rustup.rs then re-run." >&2
  exit 1
fi
# What was installed before, so remote mode below can tell a rebuild that changed the binary from
# one that did not (a pull touching only scripts/ rebuilds byte for byte the same jkb).
# Braced, so a first run with no jkb yet is quiet: the redirection fails before a trailing 2>
# on cksum itself would apply.
jkb_before="$({ cksum < "${CARGO_HOME:-$HOME/.cargo}/bin/jkb"; } 2>/dev/null || true)"
# --force so a re-run always refreshes from the current checkout; --locked for reproducibility.
# IN THE CONTAINER (JKB_REMOTE set), --offline FIRST: the egress firewall blocks index.crates.io, so
# the post-merge rebuild failed refreshing the index while every dependency sat in the registry
# cache (2026-10-03, reported by another session). Online only if offline fails -- a cold cache at
# first create, before the firewall is up.
if [ -n "${JKB_REMOTE:-}" ]; then
  # THE BUILD POOL'S GUARD, as every cargo wrapper takes it (scripts/cargo-pool.sh): in the dev
  # container `cargo install` builds into CARGO_TARGET_DIR, a shared pool, so it must hold the pool's
  # lock shared like any build, or an over-budget pool could be cleaned under it. Also the free-space
  # floor. A no-op outside the container. JKB_TARGET_POOL=off: the install builds in the image's
  # default, `~/.cargo/target`, never in an agent's pool, whose lease it would take (cargo-env.sh,
  # item 4).
  # shellcheck source=scripts/cargo-pool.sh
  . "$repo_root/scripts/cargo-pool.sh" || { echo "error: cannot read scripts/cargo-pool.sh" >&2; exit 1; }
  JKB_TARGET_POOL=off jkb_target_guard || exit 1
  (cd "$repo_root" && { cargo install --offline --path crates/jkb-cli --locked --force \
      || cargo install --path crates/jkb-cli --locked --force; })
else
  (cd "$repo_root" && cargo install --path crates/jkb-cli --locked --force)
fi

# The binary lands in $CARGO_HOME/bin; make sure that's reachable for the rest of this run.
cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
export PATH="$cargo_bin:$PATH"
if ! command -v jkb >/dev/null 2>&1; then
  echo "error: jkb not on PATH after install (expected in $cargo_bin)." >&2
  exit 1
fi
echo "installed: $(command -v jkb) ($(jkb --version))"

# --- remote mode: the dev container stops here --------------------------------
# JKB_REMOTE means this jkb reaches a knowledge base served from another machine: the dev
# container, reaching the host's `jkb serve`. `.container/container.json` is the only thing that
# sets it today. A second kind of remote client would need its own answer for the git-hooks step
# at least, since only the container has run.sh copying the host's hooks in.
# The steps below belong to the machine that holds the database, with two exceptions handled here.
# The scaffold and the notification topic go through `ns mk` and `--db`, which remote mode refuses.
# The services have no service manager in a container. The git hooks are the host's, and
# .container/run.sh copies them in, read-only, where a chainer install here would fail on them.
# The notifier is a Mac app. The exceptions: `--link-memory` is valid in here and is honoured, and
# the VS Code extension has a container counterpart, the explorer .container/install-extensions.sh
# builds, which is named rather than rebuilt (it needs the attached VS Code's CLI).
# Decided HERE and not in post-merge, so that setup.sh run by hand in the container gets the same
# answer as the hook does (a rule the caller has to remember is the defect this repo keeps finding).
if [ -n "${JKB_REMOTE:-}" ]; then
  say "remote mode (JKB_REMOTE=$JKB_REMOTE) — the binary is what belongs here"
  if [ "$link_memory" -eq 1 ]; then
    "$repo_root/scripts/link-claude-memory.sh" || warn "some repos could not be linked (see above)"
  fi
  echo "  • skipped: KB scaffold, services, git hooks, notification topic, notifier. The machine"
  echo "    serving the knowledge base owns them; run setup.sh there. In the dev container,"
  echo "    .container/run.sh mirrors that machine's git hooks."
  # The ROOT-OWNED mirror's copy, as verify.sh and the README name it: the checkout's is agent-writable.
  echo "  • the container's explorer extension is not rebuilt: after a pull that touches ui/, run"
  echo "    /usr/local/lib/jkb-container/.container/install-extensions.sh from the repo, in an attached terminal."
  # SAID WHEN THE BINARY CHANGED, because nothing else will say it: this rebuilt the client, not
  # the host's jkb or its `jkb serve`, and there is no version handshake between them. The checkout
  # is SHARED (the container mounts ~/repos), so a `git pull` on the host then finds nothing to
  # merge and its post-merge never fires: the host has to run setup.sh by hand. Not said for a
  # rebuild that produced the same bytes, since a warning on every pull is one nobody reads. The
  # opposite direction predates this and still exists: a pull on the host leaves this client old.
  # Both are what the client/daemon version check is for
  # (task:jkb-client-and-jkb-serve-have-no-18d662f006f023a8).
  # CONDITIONAL, because this side cannot know the other's build. A rebuild here that only catches
  # up with a host that already rebuilt changes the binary too, and "the host is behind" was then
  # false (round 5). Knowing it takes the version check, not a guess.
  if [ "$({ cksum < "$cargo_bin/jkb"; } 2>/dev/null || true)" != "$jkb_before" ]; then
    warn "this jkb changed. If the machine serving the knowledge base has not been rebuilt from this"
    warn "commit, it and its jkb serve are older than this client: run ./scripts/setup.sh there (a"
    warn "git pull there finds nothing to merge in the shared checkout, so its post-merge will not)."
  fi
  # ...and the host-installed artifacts a pull can change WITHOUT changing the binary: the repo's
  # hooks (post-merge and pre-push), in the shared .git. Only the host's setup.sh installs them (the
  # git-hooks step is skipped here), and the host's own pull finds nothing to merge, so after a pull
  # here that touches only a hook, both sides run the old one until the host runs setup.sh. Round 6
  # found the binary-only check silent there. One warning per hook; see lib.sh.
  warn_stale_installed_hooks "$repo_root"
  exit 0
fi

# --- 2. scaffold the KB ------------------------------------------------------
# ONLY on a fresh machine: if a KB already exists we leave it completely untouched
# (never mutate an existing knowledge base on setup — it may hold real data on a
# shared/cloud-synced path). The DB + migrations are created on first open; `_sys/`
# comes from the migrations, these are the reserved semantic roots (design D32).
if [ "$do_scaffold" -eq 0 ]; then
  scaffold_state=skipped
  warn "skipping KB scaffold (--no-scaffold)"
elif [ -f "$db" ]; then
  scaffold_state=untouched
  say "existing KB detected ($db) — left untouched"
else
  say "scaffold KB namespaces ($db)"
  # Wrapped for the same reason as the two steps below it. THE RULE, stated where it can be
  # checked against the file: everything after the binary is non-fatal, because the git-hooks
  # section is what installs the hook that re-runs this script after a later pull — a machine
  # that dies before it never installs the hook, and no `git pull` will then repair that. The
  # binary itself is the one hard precondition and is deliberately still fatal: every step
  # after it needs `jkb`, so skipping the hook section is the accepted cost there, and a
  # machine whose `cargo install` fails has nothing working to repair anyway. On the
  # unattended pull path the hook is already installed from an earlier run, so it survives.
  if mkdir -p "$(dirname "$db")" && jkb --db "$db" ns mk repos tasks media references memory; then :; else
    scaffold_state=failed
    warn "could not scaffold the KB at $db — continuing to the git hooks."
  fi
fi

# --- 2b. roles: the dev container's credential and the worker agent types (design D52) --------
# The container reaches jkb serve with its own credential — a coordinator grant, its ceiling — never
# the daemon's root token, which stays on this host. `--keep-live` keeps one that still resolves:
# rotating on every run (this script runs after every pull) would revoke every worker grant minted
# from it mid-task. Rotate deliberately with `jkb role rotate-container --write`.
#
# The agent types a coordinator spawns its workers as, mapped to their roles, so a harness-attested
# call from one holds that role and nothing more (D52.9). Idempotent. An operator's own mapping of
# the same type is overwritten; map a different type name to keep a custom one. `jkb-designer`,
# `jkb-implementer`, `jkb-reviewer` and `jkb-systemic-reviewer` are the types `jkb commands install`
# writes and the coordinators start. And `workflow-subagent` is cleared: it was the stopgap that gave
# every Claude Workflow agent the coordinator role, and coordinator sessions replaced those
# workflows, so an agent reporting it now holds no role at all. The bare `designer`, `implementer`,
# `reviewer` and `systemic-reviewer` are cleared for the same reason: the prefixed types replace
# them, and a repository's own agent of any of those bare names would otherwise attest with that
# role.
#
# Non-fatal, by this script's rule: the git hooks below must still be installed.
setup_roles() {
  jkb --db "$db" role rotate-container --write --keep-live || return 1
  local t
  jkb --db "$db" role map jkb-designer designer || return 1
  jkb --db "$db" role map jkb-implementer implementer || return 1
  jkb --db "$db" role map jkb-reviewer reviewer || return 1
  jkb --db "$db" role map jkb-systemic-reviewer systemic_reviewer || return 1
  jkb --db "$db" role map jkb-investigator investigator || return 1
  jkb --db "$db" role map jkb-advocate advocate || return 1
  jkb --db "$db" role map jkb-judge judge || return 1
  for t in designer implementer reviewer systemic-reviewer investigator advocate judge workflow-subagent; do
    jkb --db "$db" role map "$t" --clear || return 1
  done
}
say "roles: the container credential and the worker agent types"
if setup_roles; then :; else
  warn "could not set up roles — the dev container cannot reach jkb serve without its credential (re-run, or: jkb role rotate-container --write)."
fi

# --- 2c. jkb's own land profile -----------------------------------------------
# This checkout is jkb's, so its landings run jkb's own merge queue: the `jkb` land profile (`jkb repo
# land-profile`, the "land any stack" design). An absent profile means the same, so this only records
# it, explicitly, when none is stored: a profile the operator stored is never overwritten, and a
# stored one that does not parse is left for the operator to see. Non-fatal, by this script's rule.
setup_land_profile() {
  local shown
  shown="$(jkb --db "$db" --json repo land-profile jkb)" || return 1
  case "$shown" in *'"profile":null'*) ;; *) return 0 ;; esac
  case "$shown" in *'"problem":null'*) ;; *) return 0 ;; esac
  jkb --db "$db" repo land-profile jkb --kind jkb >/dev/null
}
say "land profile: jkb's landings run jkb's own queue"
if setup_land_profile; then :; else
  warn "could not record jkb's land profile (an absent one means the same; re-run, or: jkb repo land-profile jkb --kind jkb)."
fi

# --- the dev container's kit ------------------------------------------------
# A pull is where you review what an agent changed, and this script runs after one (post-merge), so
# this is where the kit is refreshed: it COPIES .container/ and the scripts it runs out of the
# checkout, which agents can write, into the kit's home under ~/.local/share, which none can
# (.container/lib.sh's DC_KIT_HOME says where and why). The kit's run.sh is then
# what starts the container. Wrapped like the steps around it: a failure here must not end the run.
# ONE KIT, FROM THE MAIN CHECKOUT. A linked worktree is a task branch: post-merge fires there on a
# `git merge main`, and refreshing from it pointed the shared kit at an unlanded branch, then at a
# directory `jkb task land` deleted (review round 10). Whether this is a linked worktree is
# kit_decision's answer (is_linked_worktree's three: yes, no, git would not say); main_checkout_of
# only names the main checkout in the message.
kit_main="$(main_checkout_of "$repo_root" 2>/dev/null)" || kit_main=""
kit_how=skip; [ "$do_kit" -eq 1 ] && kit_how="$(kit_decision "$repo_root")"
if [ "$kit_how" = worktree ]; then
  kit_state=worktree
  warn "not refreshing the dev container kit from a linked worktree; it follows the main checkout ($kit_main)"
elif [ "$kit_how" = undecided ]; then
  kit_state=undecided
  warn "not refreshing the dev container kit: git would not say whether $repo_root is a linked worktree, and refreshing from a task branch points the shared kit at unlanded code. Run .container/run.sh --install-kit from the main checkout."
elif [ "$kit_how" = install ]; then
  say "dev container kit (what the container is started from)"
  if kit_out="$("$repo_root/.container/run.sh" --install-kit 2>&1)"; then
    printf '%s\n' "$kit_out"
    case "$kit_out" in *"already matches"*) kit_state=unchanged ;; *) kit_state=installed ;; esac
  else
    printf '%s\n' "$kit_out" >&2
    kit_state=failed
    warn "could not install the dev container kit — continuing."
  fi
else
  kit_state=skipped
  warn "skipping the dev container kit (--no-kit)"
fi

# --- Code Factory, the desktop app (D53.3) ------------------------------------
# NOT built from this checkout, which agents can write: the app runs unsandboxed on the host. The
# clean clone under ~/.local/share/jkb-app is moved to origin/main, THE CLONE'S build-app.sh
# builds and stages it and its install-app.sh swaps it in — and while the app is running, nothing is
# built or swapped (lib.sh's install_app). Wrapped like every step after the binary.
if [ "$do_app" -eq 1 ]; then
  say "Code Factory desktop app (built from origin/main, not from this checkout)"
  install_app "$repo_root" "$app_home"
  if [ "$app_state" = failed ]; then warn "could not install Code Factory — continuing."; fi
else
  warn "skipping the Code Factory app (--no-app)"
fi

# --- 3. VS Code extension ----------------------------------------------------
if [ "$do_extension" -eq 1 ]; then
  say "build + install VS Code extension"
  if "$repo_root/scripts/install-extension.sh"; then :; else
    extension_state=failed
    warn "extension install skipped/failed (VS Code or pnpm missing?) — continuing."
  fi
else
  extension_state=skipped
  warn "skipping VS Code extension (--no-extension)"
fi

# --- 4. file-sync watcher service -------------------------------------------
if [ "$do_service" -eq 1 ]; then
  say "install + activate background services (file sync, worktree reaper, jkb serve)"
  # Wrapped, like the extension step above it. A bare statement under `set -euo pipefail`
  # ends the script here — so a unit that could not be written (an uncreatable
  # ~/.config/systemd/user, a full disk, no HOME in the post-merge hook's environment) took
  # the git-hook section below with it, and the repo kept whatever stale or missing
  # post-merge hook it had. The hooks are the one section a partial setup must still reach.
  # The activation lives in lib.sh (`activate_services`) so a test can run it against stub
  # service managers — see scripts/tests/services.test.sh.
  if jkb --db "$db" service install; then
    activate_services "$db"
  else
    # A distinct variable, not `do_service=0`: that is the flag, and reusing it would make the
    # summary below report a failure as "--no-service" — the user's choice, which it was not.
    watcher_state=failed
    serve_state=unchecked
    warn "could not write the service units — continuing to the git hooks."
  fi
else
  watcher_state=skipped
  serve_state=skipped
  warn "skipping watcher service (--no-service)"
fi

# --- git hooks -----------------------------------------------------------------------
# Install the repo-local hooks, post-merge then pre-push. post-merge (design D34.5) re-runs
# setup.sh and closes branch-completed tasks after a pull; pre-push refuses to publish history
# that does not descend from the public root (it ships unarmed, and is silent until armed).
#
# The wrinkle: `core.hooksPath` set globally REPLACES .git/hooks entirely, so a repo-local
# hook is silently dead when one is configured. That is the same failure class as a build
# that "passes" without type-checking, so we detect it and install a chainer into the global
# directory rather than quietly doing nothing.
say "installing git hooks"
# The loop, the installer and its rendering all live in lib.sh. Leaving any of them inline drew
# the seam one level too low: nothing runs setup.sh, so its arms were reachable from no test, and
# two review findings lived in them with the gate green. A missing source warns per hook.
install_repo_hooks "$repo_root"

# --- shared claude memory (opt-in) -------------------------------------------
# Only when asked. This writes under ~/.claude/projects, and setup.sh is what the post-merge hook
# re-runs after a `git pull` — jkb does not rearrange other people's configuration behind them.
if [ "$link_memory" -eq 1 ]; then
  "$repo_root/scripts/link-claude-memory.sh" || warn "some repos could not be linked (see above)"
fi

# --- notifications -------------------------------------------------------------------
# `.claude/hooks/notify-sticky.sh` makes Claude Code's "needs your permission" notification stay
# on screen and withdraws it when you answer. The hook tells `jkb serve`, whose notification machine
# sends posts and withdrawals on a queue topic (design r3.2 N1); on macOS `jkb-notifier serve`
# consumes it. Withdrawing needs a notifier we own (macos/notifier, on Apple's UserNotifications
# framework), so this builds it — no third-party binary, no download.
#
# The TOPIC is created on every platform: a producer never creates one, and the hook in a Linux dev
# container still reaches a Mac's daemon. Nothing fills it where nobody consumes — the machine sends
# only to a topic with a consumer group. Its groups are the notifier's (`macos-notifier`, only on a
# Mac) and Code Factory's (`code-factory`, while the app reads it, D53.9); setup reports on the
# notifier's own group by name (`report_notifier`).
say "notification topic"
provision_notify_topic "$db"
[ "$notify_topic_state" = ready ] && echo "  • $notify_topic ready"
#
# The two things this CANNOT do for you are reported rather than assumed, because a hook that
# posts nothing, or posts self-hiding banners, looks exactly like a broken hook:
#   - authorization is a one-time user grant, and the prompt dies with the process that raised it,
#     so it must be requested interactively rather than in passing here;
#   - the sticky "Alerts" style is a per-app setting no API can set.
notifier_state=not-macos
notifier_pid=""
if [ "$(uname -s)" = "Darwin" ]; then
  say "sticky notifications"
  # "Did this build succeed" and "what notifier is installed, in what state" are separate
  # questions, and only the second is worth reporting. They used to be fused: a failed build
  # asserted that notifications would auto-hide — untrue whenever a working bundle is already
  # installed, which is the usual case, since build-notifier.sh bails at its `swiftc` guard before
  # touching the existing one — and it suppressed the two manual-step instructions, so a machine
  # that really was unauthorized was told nothing.
  #
  build_notifier "$repo_root/scripts/build-notifier.sh" "$db" "$do_service" \
    || warn "could not rebuild the notifier (any existing one is untouched)"

  # Asked about the binary the AGENT runs (`--notifier-path`), not whichever bundle `--find-notifier`
  # would pick: the agent is what displays, and a second bundle elsewhere is not.
  nb=$(bash "$repo_root/.claude/hooks/notify-sticky.sh" --notifier-path 2>/dev/null || true)
  state=$([ -x "$nb" ] && "$nb" status 2>/dev/null || true)
  if [ ! -x "$nb" ]; then
    warn "no notifier installed at $nb — permission notifications will not be shown"
  else
    case "$state" in
      *authorization=authorized*) ;;
      *) warn "not yet allowed to notify — run once and click Allow:"
         echo "      '$nb' authorize" ;;
    esac
    case "$state" in
      *alert-style=alert*) ;;
      *) echo "  • for STICKY notifications, set: System Settings > Notifications >"
         echo "    jkb Notifier > Alerts  (banners auto-hide; only Alerts waits for you)" ;;
    esac
  fi
  report_notifier "$db" "$notify_topic_state" "$notify_topic" \
    "$(bash "$repo_root/scripts/build-notifier.sh" --agent-label)" "$do_service"
fi

say "setup complete"
# The report, rendered by lib.sh so the arms are reachable from a test. Inline, this block
# produced a finding in three consecutive review rounds and every one of them was invisible to
# a green gate. `< <(…)`, not a pipe: a process substitution's status is never checked, so
# nothing here can fail the script at its last statement.
render_setup_summary < <(
  printf 'jkb=%s\n' "$(command -v jkb)"
  printf 'database=%s\n' "$db"
  printf 'scaffold=%s %s\n' "$scaffold_state" "$db"
  printf 'extension=%s\n' "$extension_state"
  printf 'watcher=%s\n' "$watcher_state"
  printf 'serve=%s\n' "$serve_state"
  printf 'kit=%s %s\n' "$kit_state" "$("$repo_root/.container/run.sh" --kit-path 2>/dev/null || echo '(unknown)')"
  printf 'app=%s %s\n' "$app_state" "$(app_default_dest "$(uname -s)" "$(app_account_home)" "$app_home")"
  printf 'topic=%s %s\n' "$notify_topic_state" "$notify_topic"
  printf 'notifier=%s %s\n' "$notifier_state" "${notifier_pid:-}"
)
