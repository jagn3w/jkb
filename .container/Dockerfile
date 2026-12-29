# Dev container for jkb with Claude Code running unattended (design D49).
#
# TWO LAYERS, NESTED. The container gives kernel-enforced default-deny FILE ACCESS — a host path
# that is not mounted does not exist in here, so Claude Code's in-process tools (Read/Glob/Grep/
# Edit) are bounded by the mount namespace rather than by permission rules, which is the one
# property the rule model cannot express. Claude Code's OWN sandbox then runs nested inside it,
# giving per-command confinement and the egress allowlist. .container/README.md has the
# measurements behind each choice.
#
# NON-ROOT IS LOAD-BEARING, not hygiene. Measured: a root process inside a container cannot create
# a mount/net/pid namespace directly even with seccomp disabled, so bubblewrap — and therefore the
# nested sandbox — works only as a normal user.
FROM mcr.microsoft.com/devcontainers/base:ubuntu-24.04

# --- root: everything that needs privilege, before we drop it -------------------------------
# bubblewrap + socat are what Claude Code's Linux sandbox shells out to; its own dependency error
# names exactly those two. iptables/ipset/dnsutils are for the egress firewall, which is the layer
# that survives if the nested sandbox ever fails to start.
# THE REAPER, SPELLED ONCE. entrypoint.sh execs this to become a PID 1 that reaps; without it
# `sleep infinity` is PID 1, never wait()s, and every orphan reparented to it is a zombie for ever
# (README.md, "The measurements this is built on"). An ENV rather than a literal in two files
# because it is visible BOTH to the `test -x` below, which fails the build if the package stops
# putting it here, AND to the entrypoint process and every `docker exec`, since ENV persists into
# the image config. Two spellings needed a guard to keep them in step; one needs nothing, which is
# what this directory did for /run/jkb-egress-verdict once egress-lib.sh single-sourced it.
ENV JKB_REAPER=/usr/bin/tini

# LINK WITH LLD, NOT GNU ld. Measured 2026-10-01 in this container on arm64, touching
# crates/jkb-cli/tests/sessions.rs and rebuilding `cargo test -p jkb-cli --test sessions --no-run`,
# four alternating runs per linker, best of each: GNU ld 21.2s wall / 7.8s CPU, lld 14.9s wall /
# 6.4s CPU. Taken with two other Claude sessions running, so CPU time is the more reliable figure.
# The lld measured was the toolchain's rust-lld 22.1.2 through its gcc-ld shim; what ships is
# Ubuntu's `lld`, because the shim's path names the toolchain version and an ENV pointing at it
# would break silently at the next rust-toolchain.toml bump. Both triples, because this image is
# built for amd64 too and a flag for the other triple applies to nothing, silently (on x86_64,
# rustc already defaults to its own lld; this makes the container say so rather than rely on it).
# The flag and the package are here together, beside the build-time check below, because a flag
# whose linker is absent fails every link in the container. verify.sh asserts the RESULT — a binary
# cargo links in here carries LLD's .comment stamp — because RUSTFLAGS in a session overrides
# these per-target flags and quietly reverts to GNU ld.
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=lld" \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=lld"

RUN apt-get update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        bubblewrap socat ripgrep jq tini lld \
        build-essential pkg-config libssl-dev ca-certificates curl git \
        iptables ipset dnsutils \
    && curl -fsSL https://deb.nodesource.com/setup_22.x | bash - \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq nodejs \
    && corepack enable \
    # If the package ever stops putting it where JKB_REAPER says, the container would fail to
    # start at all, with the cause one exec deep -- so it fails the BUILD instead, the way the
    # sudoers `visudo -c` check does.
    && test -x "$JKB_REAPER" \
    # ...and the same for the linker the CARGO_TARGET_*_RUSTFLAGS above name: gcc's -fuse-ld=lld
    # looks for `ld.lld` on PATH, so a package that stops providing it fails the build here rather
    # than every link in the container.
    && ld.lld --version \
    && rm -rf /var/lib/apt/lists/*

# --- sibling-repo toolchain: Ruby + PostgreSQL (for a sibling Rails repository) ------------------
# This container serves every repo under ~/repos, and nothing can be installed into it at runtime:
# root is unreachable and egress is allowlisted. So a sibling's toolchain is baked in HERE, where
# the build has ordinary egress. README.md, "Sibling-repo toolchains", has how to use it.
#
# ON BY DEFAULT, OFF IN CI. `run.sh --build` takes the default, so the container you attach to has
# it. CI passes JKB_WITH_RUBY=0: a from-source Ruby compile and two more build-time hosts
# (github.com/rbenv, cache.ruby-lang.org) are a cost and an outage surface that jkb's own container
# job gains nothing from. Nothing the CI job verifies is touched by this layer: it adds root-owned
# files under /opt and root-owned links in /usr/local/bin, and changes no directory's ownership.
#
# PINNED, not "latest in the series": a cached layer's RUN text never changes, so a floating
# version would give a Mac that built last month a different Ruby from a fresh build today, and
# nothing would record which. Bundler is Ruby's own default gem, so the Ruby pin pins it too. Rails
# is deliberately NOT installed globally: a project's Gemfile.lock owns its gem versions, including
# the one `rails new` runs from (README.md has the bootstrap).
#
# Three placement choices, one reason each:
#  - ROOT-OWNED under /opt: the agent can run the interpreter but not replace it. Gems go in
#    BUNDLE_PATH (below), never in /opt.
#  - OUTSIDE $HOME: the nested sandbox denies reads of ~ except an allowlist, so a Ruby under
#    ~/.local/share/mise (the usual mise layout) could not even be executed from the agent's Bash.
#  - LINKED INTO /usr/local/bin rather than put on ENV PATH: a Claude Code session can inherit a
#    PATH that never saw this image's ENV (observed 2026-09-18: a session whose PATH was the Mac
#    host's, while every other image ENV, JKB_NS_MARKER included, did arrive), and /usr/local/bin
#    is on every PATH, that one included. Only the named executables are linked; a project's own
#    come from `bundle exec` or its binstubs.
#    CAUSE FOUND 2026-10-02, corrected here rather than rewritten: this was recorded as unexplained
#    harness behaviour, and it was not. The repo's .claude/settings.local.json carried an
#    `"env": {"PATH": "/Users/<user>/.cargo/bin:..."}` block written for the Mac. Claude Code puts
#    settings `env` into every session, and that file is in the checkout the host shares, so the
#    Mac's PATH replaced this image's in container sessions. Only PATH was replaced because only PATH
#    was in that block, which is why every other ENV arrived. Deleting the block restored the
#    image's PATH (measured by another session). verify.sh and check-config.sh now refuse a settings
#    `env` that names any variable this image or containerEnv sets. The linking still stands: it
#    costs nothing and survives a PATH replaced by any other route.
#
# The distro's `postgresql` would create a root-managed `main` cluster that nothing here can start
# (starting a service needs root), so it is suppressed and each user runs their own with pg_ctl.
# `install -d`, not `mkdir -p`: check-config.sh reads every `RUN mkdir -p` as a volume pre-create.
ARG JKB_WITH_RUBY=1
ARG JKB_RUBY_VERSION=3.4.13
ARG JKB_RUBY_BUILD_TAG=v20261226
RUN if [ "$JKB_WITH_RUBY" != 1 ]; then echo "JKB_WITH_RUBY=$JKB_WITH_RUBY: no Ruby/Postgres layer"; exit 0; fi \
    && install -d /etc/postgresql-common/createcluster.d \
    && printf 'create_main_cluster = false\n' > /etc/postgresql-common/createcluster.d/no-main.conf \
    && apt-get update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        autoconf bison libyaml-dev libpq-dev libffi-dev zlib1g-dev libreadline-dev libgmp-dev \
        libjemalloc2 postgresql postgresql-client \
    && git clone --quiet --depth 1 --branch "$JKB_RUBY_BUILD_TAG" \
         https://github.com/rbenv/ruby-build.git /tmp/ruby-build \
    && /tmp/ruby-build/bin/ruby-build "$JKB_RUBY_VERSION" "/opt/ruby-$JKB_RUBY_VERSION" \
    && ln -s "/opt/ruby-$JKB_RUBY_VERSION" /opt/ruby \
    # `ln -s` without -f: a name that already exists in /usr/local/bin fails the build rather than
    # silently shadowing whatever was there.
    && for exe in ruby gem bundle bundler irb; do ln -s "/opt/ruby/bin/$exe" /usr/local/bin/; done \
    && pg_bin="$(ls -d /usr/lib/postgresql/*/bin | sort -V | tail -n 1)" \
    && ln -s "$pg_bin/pg_ctl" "$pg_bin/initdb" "$pg_bin/postgres" /usr/local/bin/ \
    && /usr/local/bin/ruby -v && /usr/local/bin/bundle -v && /usr/local/bin/pg_ctl --version \
    && rm -rf /tmp/ruby-build /var/lib/apt/lists/*

# WHERE GEMS GO: container-local, never the project directory. ~/repos is a bind mount from the
# Mac, so a `vendor/bundle` there would put Linux-built native extensions (pg, bootsnap) and a
# `.bundle/config` where the host's own `bundle` reads them -- the same reason CARGO_TARGET_DIR
# keeps target/ off the bind. ~/.cache is in the sandbox posture's allowRead AND allowWrite, so the
# agent's Bash can install there. BUNDLE_USER_HOME moves Bundler's own cache and config off ~, which
# the sandbox cannot read. Image ENV does reach sessions (only PATH was seen replaced). Not a volume:
# a rebuild re-runs `bundle install`, which is minutes, against a lockfile, so nothing is lost.
ENV BUNDLE_PATH=/home/vscode/.cache/bundle \
    BUNDLE_USER_HOME=/home/vscode/.cache/bundle-home

# ONE pnpm STORE, ON THE SAME MOUNT AS EVERY WORKTREE, so pnpm hard-links packages into each
# worktree's node_modules instead of copying them. Measured 2026-12-19: with the store in the
# container's writable layer (pnpm's default, ~/.local/share/pnpm/store), a file in an agent
# worktree's ui/node_modules/.pnpm had link count 1 -- 146 worktrees each held their own 331 MB copy
# -- because pnpm's import falls back from clone to hard link to copy across filesystems. On the
# virtiofs repos mount `ln` makes a real hard link and `cp --reflink` fails (EXDEV), so a store on
# that mount is the one that links. Container-only: the host's pnpm keeps its own store, and the
# Code Factory app's clean-clone build is unaffected. pnpm 11.17 reads this spelling from the
# environment (measured: `pnpm store path` answered /home/vscode/repos/.pnpm-store/v11; the
# `npm_config_store_dir` spelling was ignored). verify.sh asserts `pnpm store path` lands under it.
ENV pnpm_config_store_dir=/home/vscode/repos/.pnpm-store

# The firewall script is installed INTO THE IMAGE, root-owned, and sudoers grants exactly that one
# path. It must never be run from the mounted workspace: a script the agent can edit, that the
# agent can also sudo, is a root shell with extra steps.
COPY --chown=root:root init-firewall.sh /usr/local/bin/init-firewall.sh
# The entrypoint is root-owned for the same reason and by the same argument: it is what raises the
# firewall on every start, so an agent able to rewrite it could simply not raise it.
COPY --chown=root:root entrypoint.sh /usr/local/bin/entrypoint.sh
# The live-chain probe and the library both scripts source. Root-owned by the same argument: the
# probe is what the boot decision is made on, and the library is what the raise sources as root —
# either one writable by `vscode` would be a root shell with extra steps. The library is sourced
# from `$(dirname "$0")`, which is why it sits in /usr/local/bin beside its two callers rather than
# in a lib directory: one install location, resolving the same way here and in the repo.
COPY --chown=root:root egress-status.sh /usr/local/bin/egress-status.sh
COPY --chown=root:root egress-lib.sh    /usr/local/bin/egress-lib.sh
RUN chown root:root /usr/local /usr/local/bin /usr/local/share /usr/local/bin/init-firewall.sh \
                    /usr/local/bin/entrypoint.sh /usr/local/bin/egress-status.sh \
                    /usr/local/bin/egress-lib.sh \
    # Owned explicitly, not inherited. Everything here rests on `vscode` being unable to replace
    # the script sudo runs as root, or the allowlist snapshot beside it — and unlink/replace is
    # governed by the DIRECTORY, not the file mode. Debian-derived images have historically
    # shipped /usr/local as `root:staff` group-writable, the base tag floats, and a feature could
    # add the user to a group at any time. Same shape as the blanket-sudo grant: an inherited
    # property nothing in this repo stated. verify.sh asserts the result at runtime.
    && chmod 0755 /usr/local /usr/local/bin /usr/local/share \
    && chmod 0755 /usr/local/bin/init-firewall.sh /usr/local/bin/entrypoint.sh \
                  /usr/local/bin/egress-status.sh \
    # IN THE IMAGE it is only ever sourced, so it needs no exec bit, and not having one is a small
    # statement that it is never a command anybody runs as root by name. (In the repo it does carry
    # one, because ./scripts/check.sh runs its --self-test directly.)
    && chmod 0644 /usr/local/bin/egress-lib.sh \
    && printf 'vscode ALL=(root) NOPASSWD: /usr/local/bin/init-firewall.sh ""\n' > /etc/sudoers.d/init-firewall \
    && chmod 0440 /etc/sudoers.d/init-firewall \
    # THE SECOND GRANT, and it is read-only (D51.1). The boot decision asks the kernel what the
    # filter chains hold, and only root can read them — so the entrypoint (which runs as `vscode`)
    # needs this. egress-status.sh only inspects and prints: it must never install, flush or modify
    # a rule, so a grant to run it is not a grant to change the boundary. Pinned to NO ARGUMENTS by
    # the same rule as the firewall's, because a command naming no argument accepts every argument.
    && printf 'vscode ALL=(root) NOPASSWD: /usr/local/bin/egress-status.sh ""\n' > /etc/sudoers.d/egress-status \
    && chmod 0440 /etc/sudoers.d/egress-status \
    # ...and the grant above means nothing while THIS file exists. The devcontainers base image
    # ships /etc/sudoers.d/vscode containing `vscode ALL=(root) NOPASSWD:ALL`, so the agent could
    # already run anything as root: flush the firewall, delete the allowlist snapshot, rewrite the
    # script above, or just `sudo -i`. Every root-ownership protection in this design — and the
    # sentence three lines up about a root shell with extra steps — was decorative until this line.
    # Found by running `sudo -n -l` inside the container; nothing static would have shown it.
    && rm -f /etc/sudoers.d/vscode \
    # A malformed sudoers file locks sudo out entirely, which would break the firewall at every
    # start. Fail the BUILD instead.
    && visudo -c >/dev/null

# THE NAMESPACE-IDENTITY MARKER, spelled once for the same reason JKB_REAPER is. entrypoint.sh
# records the container's own pid and mount namespace ids here as its last act before handing over,
# and verify.sh compares its OWN against them -- which is how that file tells "this container" from
# a nested sandbox whose fresh /proc makes every assertion answer about bwrap instead. An ENV
# because the path is needed at BUILD (the directory below must exist and be owned by the user who
# writes it) and by TWO processes at runtime, and ENV persists into the image config so it reaches
# both, `docker exec` included. A literal in three files is the duplication this directory deletes
# rather than guards (README.md, "The reaper path is single-sourced").
ENV JKB_NS_MARKER=/run/jkb/ns

# Created root-owned and handed to vscode, because entrypoint.sh runs as vscode and /run is root's.
# A named volume whose mount point does not exist in the image is created root-owned (D49); the
# same rule applies to a directory a non-root process must write.
#
# THE MARKER IS AGENT-WRITABLE, AND THAT IS STATED RATHER THAN DESIGNED AWAY. vscode owns it, so a
# session inside can forge it. Forging it can only produce a REFUSAL for anyone genuinely in the
# container's namespaces (their ids will not match the forged ones); the only false pass it buys is
# for a run inside the same sandbox as the forger -- an agent lying to its own verifier, which no
# file ownership prevents. Routing it through the sudoers-granted root scripts would add a third
# root-writable path to protect a fact ownership cannot protect anyway.
RUN mkdir -p "$(dirname "$JKB_NS_MARKER")" && chown vscode:vscode "$(dirname "$JKB_NS_MARKER")"

# THE HARNESS'S OWN RULES, WHERE THE MODEL CANNOT REACH THEM (design D52.9, P1). Claude Code reads
# managed settings from this root-owned path, and nothing a session writes can override them. They
# add, for every session in this container: the attestation hook that tells jkb serve which agent
# made each `jkb` call, the workflow Stop hook, the transcript hook below (which keeps every tool
# away from other sessions' transcripts -- a live tool call's ticket is written there), and deny
# rules keeping the model's in-process tools (which the Bash sandbox does not confine) away from
# the container credential and from the files that configure the harness itself -- a hook, an
# agent definition or an MCP server it could add would run unsandboxed.
COPY --chown=root:root managed-settings.json /etc/claude-code/managed-settings.json
RUN chmod 0644 /etc/claude-code/managed-settings.json
# The transcript deny is a HOOK, not a permissions rule; .container/README.md ("The transcript deny
# is a hook") has why and the measurements. Root-owned and 0755 for the same reason
# pin-jkb-hook.sh is: it is the thing that confines the agent, so the agent must not rewrite it.
COPY --chown=root:root deny-transcripts.sh /usr/local/bin/deny-transcripts.sh
RUN chmod 0755 /usr/local/bin/deny-transcripts.sh
# The binary the managed hooks run, root-owned, where nothing in the sandbox can replace it (D52.9):
# pin-jkb-hook.sh copies setup's build there, run through sudo — which a sandboxed tool call cannot.
COPY --chown=root:root pin-jkb-hook.sh /usr/local/bin/pin-jkb-hook.sh
# The same binary, as the run-request forwarder: entrypoint.sh's supervise loop runs
# `$JKB_HOOK_BIN exec forward` outside the sandbox, with the credential readable, so it must be this
# root-owned copy (check-config.sh holds the two to one path). An ENV, spelled once, for the reason
# JKB_REAPER is: the entrypoint and verify.sh both need it, and ENV reaches both.
ENV JKB_HOOK_BIN=/usr/local/lib/jkb-hook/jkb
RUN chmod 0755 /usr/local/bin/pin-jkb-hook.sh \
    && install -d -o root -g root -m 0755 /usr/local/lib/jkb-hook \
    && printf 'vscode ALL=(root) NOPASSWD: /usr/local/bin/pin-jkb-hook.sh ""\n' > /etc/sudoers.d/pin-jkb-hook \
    && chmod 0440 /etc/sudoers.d/pin-jkb-hook \
    && visudo -c >/dev/null

# The mount points of the narrowed ~/.jkb binds and of the credential (D52.8), owned by the container
# user: docker creates a missing mount point root-owned, and ~/.jkb itself is no longer a bind — the
# operator's database and root token do not exist in here at all.
RUN mkdir -p /home/vscode/.jkb/claude-memory /home/vscode/.jkb/logs /home/vscode/.jkb-container \
    && chown -R vscode:vscode /home/vscode/.jkb /home/vscode/.jkb-container

# GIT TRUSTS THE REPOS BIND, and only it. A `--target container` run request (a `docker exec`, outside
# the agent's sandbox, which supplies its own grants on git's command line) failed every git command
# with "detected dubious ownership" (exec-98), though there is no second user under ~/repos: the owner
# git sees on the bind is a property of the mount. In the SYSTEM config, root-owned, so every way into
# the container gets it and nothing in a session can widen it. Not `*`: volumes, /tmp and ~/.cargo keep
# git's check. .container/README.md ("Git trusts the repos bind") has the measurements and the
# alternatives; check-config.sh pins the value, verify.sh the running container.
RUN git config --system --add safe.directory '/home/vscode/repos/*' && chmod 0644 /etc/gitconfig

# ONE GIT ON EVERY PATH. The base image ships git 2.51.1 at /usr/local/bin and apt's `git` above puts
# 2.43.0 at /usr/bin. Claude Code spawns git with its own PATH, /usr/bin:/bin, so it got 2.43, which
# refuses this repo's `extensions.relativeWorktrees` (git 2.48+, set by the host's git), and its
# worktree creation failed "Could not read the repository git config to neutralize filter drivers"
# (measured 2026-11-29, README "One git on every path"). The distro binary is diverted, not deleted,
# so apt still owns its files; the probe fails the BUILD if the base image stops shipping a git that
# reads such a repo, rather than every agent worktree.
RUN test -x /usr/local/bin/git \
    && dpkg-divert --local --rename --add /usr/bin/git \
    && ln -s /usr/local/bin/git /usr/bin/git \
    && probe="$(mktemp -d)" \
    && /usr/bin/git init -q "$probe" \
    && /usr/bin/git -C "$probe" config core.repositoryformatversion 1 \
    && /usr/bin/git -C "$probe" config extensions.relativeWorktrees true \
    && env -i PATH=/usr/bin:/bin git -C "$probe" config --local --list >/dev/null \
    && rm -rf "$probe"

# --- the land gate: a second user, its area, and a toolchain no agent can write -------------------
# THE LAND RUNNER'S TRUST BASE (README.md, "The land runner"). Every process an agent starts in here
# is uid `vscode`, and the harness's in-process file tools are not confined by the Bash sandbox, so a
# directory `vscode` owns is agent-writable whatever the sandbox's lists say. The land gate's verdict
# must come from code no agent can rewrite, so it runs as a SECOND uid, `jkb-land` — a system user
# with no shell, no sudo and no group but its own — over an area only it writes, with a toolchain root
# owns. The runner (uid `vscode`, holding the credential) starts it through one sudoers rule naming
# exactly its arguments; an agent's Bash cannot use it (the sandbox sets no_new_privs, the reason
# pin-jkb-hook.sh is safe) and the in-process tools cannot exec.
#
# EVERY GATE TOOL IS INSTALLED HERE, AT BUILD, and nothing is fetched when a gate runs: the egress
# firewall gains no host for it, and a version bump is an image rebuild. The Rust pin must equal
# rust-toolchain.toml's channel (check-config.sh holds the two together); a head naming another is
# refused by the gate, naming the rebuild, never ejected. rustup-init is a pinned release (the
# versioned archive URL) checked against the SHA-256 pinned here for each architecture, never against
# a checksum fetched from the host that serves the binary; rustup then checks every component against
# the channel manifest. Both pins are the values rustup publishes for 1.29.3 (the aarch64 one also
# equals the binary installed in the dev container); a missing or wrong pin fails the build, and there
# is no fallback to a fetched sum (README.md, "The land runner").
ARG JKB_LAND_RUST=1.96.1
ARG JKB_RUSTUP_VERSION=1.29.3
ARG JKB_RUSTUP_INIT_SHA256_AARCH64=9f608c142e0e38a78957d0661ba1dfaf0b6fb37184cfaa4b9a0aa57af6184282
ARG JKB_RUSTUP_INIT_SHA256_X86_64=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
RUN useradd --system --user-group --no-create-home --home-dir /var/lib/jkb-land/home \
        --shell /usr/sbin/nologin jkb-land \
    && [ "$(id -nG jkb-land)" = jkb-land ] \
    && install -d -o root -g root -m 0755 /opt/jkb-land \
    && arch="$(uname -m)" && triple="$arch-unknown-linux-gnu" \
    && dl="$(mktemp -d)" \
    && case "$arch" in \
         aarch64) r_sum="$JKB_RUSTUP_INIT_SHA256_AARCH64" ;; \
         x86_64)  r_sum="$JKB_RUSTUP_INIT_SHA256_X86_64" ;; \
         *) echo "no rustup-init pin for $arch" >&2; exit 1 ;; \
       esac \
    && r_url="https://static.rust-lang.org/rustup/archive/$JKB_RUSTUP_VERSION/$triple/rustup-init" \
    && curl --proto '=https' --tlsv1.2 -sSf -o "$dl/rustup-init" "$r_url" \
    && case "$r_sum" in *[!0-9a-f]*|"") echo "rustup-init pin for $arch is not a SHA-256: [$r_sum]" >&2; exit 1 ;; esac \
    && [ "${#r_sum}" -eq 64 ] \
    && echo "$r_sum  $dl/rustup-init" | sha256sum -c - \
    && chmod 0755 "$dl/rustup-init" \
    && RUSTUP_HOME=/opt/jkb-land/rustup CARGO_HOME=/opt/jkb-land/cargo "$dl/rustup-init" -y -q \
         --no-modify-path --profile minimal --default-toolchain "$JKB_LAND_RUST" \
         -c rustfmt -c clippy \
    && rm -rf "$dl" \
    && chown -R root:root /opt/jkb-land && chmod -R go-w /opt/jkb-land \
    # The land runner's single-instance lock: a regular file in a root-owned directory, so no agent can
    # replace it with a link or a FIFO (the runner opens it O_NOFOLLOW|O_NONBLOCK and refuses
    # anything but a regular file). `vscode` owns the file, to lock it, never the directory.
    && install -d -o root -g root -m 0755 /run/jkb-land \
    && install -o vscode -g vscode -m 0644 /dev/null /run/jkb-land/exec-land.lock \
    && test -d "/opt/jkb-land/rustup/toolchains/$JKB_LAND_RUST-$triple" \
    && RUSTUP_HOME=/opt/jkb-land/rustup /opt/jkb-land/cargo/bin/rustc --version \
         | grep -qF "rustc $JKB_LAND_RUST " \
    # The REPO jail binds the real repository by descriptor (`--bind-fd`, bubblewrap 0.5+): a
    # bubblewrap without it would fail every landing at its first git, so it fails the build here.
    && bwrap --help 2>&1 | grep -q -- '--bind-fd' \
    # THE FOURTH GRANT, and the only one not to root: `vscode` may start exactly the pinned binary's
    # `exec land-gate` as `jkb-land`, with no other argument; everything else reaches it on stdin and
    # is validated there as untrusted.
    && printf 'vscode ALL=(jkb-land) NOPASSWD: /usr/local/lib/jkb-hook/jkb exec land-gate\n' > /etc/sudoers.d/land-gate \
    && chmod 0440 /etc/sudoers.d/land-gate \
    && visudo -c >/dev/null
# The land area's mount point (the `jkb-land` named volume), owned by the gate's user: a volume seeds
# its owner from the image directory (D49), and only `jkb-land` writes it.
RUN mkdir -p /var/lib/jkb-land \
    && chown jkb-land:jkb-land /var/lib/jkb-land && chmod 0755 /var/lib/jkb-land

# --- the landing gate's display: Electron, Xvfb and pnpm, baked in --------------------------------
# The gate's ui half (scripts/ui-gate.sh) runs the Electron smokes REQUIRED, so Electron, a virtual
# display and the repository's pnpm are part of the image: root-owned under /opt/jkb-land, where nothing
# in the sandbox can replace them, and checksum-pinned. Nothing is fetched when a gate runs and the
# egress firewall gains no host: Electron's release zip comes from GitHub releases, which the running
# container cannot reach, so it is fetched HERE, at build, where egress is ordinary (as for the VS Code
# extensions and ruby-build). Its SHA-256 is the release's own, as listed in the `checksums.json` of
# the `electron` npm tarball whose sha512 the lockfile pins; each pnpm's tarball is checked against the
# npm registry's sha512 integrity. A bump is an edit here and to the lockfile (check-config.sh holds the
# versions to ui/pnpm-lock.yaml and ui/package.json) plus a rebuild. The build fails if the zip's
# checksum differs, if `ldd` finds a library missing for the `electron` binary, or if either version is
# not the pin.
#
# EVERY pnpm IN JKB_LAND_PNPMS, one directory per version (`/opt/jkb-land/pnpm/<v>`, its `bin/pnpm`
# a link to the entry its package.json's `bin.pnpm` names — `bin/pnpm.cjs` in 10.33.2, `bin/pnpm.mjs`
# in 11.17.0, measured from the registry tarballs 2026-12-26): a `command` land profile's head pins
# its pnpm (`packageManager`),
# and the land gate puts exactly that version's `bin/` first on PATH, never reached by pnpm
# switching itself (measured 2026-12-26: pnpm 11's self-switch offline refused on a later run, "its
# npm registry signature could not be verified"), and pnpm's store is versioned per major. jkb's own,
# JKB_PNPM_VERSION, is one of them, and is what /usr/local/bin/pnpm names for agents and jkb's gate.
# JKB_LAND_PNPM_INTEGRITY holds one `<version>=<sha512 integrity>` per version, the registry's
# `dist.integrity`; a version with none fails the build.
ARG JKB_ELECTRON_VERSION=44.5.1
ARG JKB_ELECTRON_SHA256_ARM64=ee1790d743af1abd6a7e3971589dcd8635b58dab51ca1359123ba5216ce3a453
ARG JKB_ELECTRON_SHA256_X64=5bcd217611d6843ececd6c9e9c1fcd1da3ab066c43d8b1a9e4b44689a1fba6f5
ARG JKB_PNPM_VERSION=11.17.0
ARG JKB_LAND_PNPMS="10.33.2 11.17.0"
ARG JKB_LAND_PNPM_INTEGRITY="10.33.2=sha512-qQ+vb+6rca1sblf5Tg/hoS9dzCLNdU20CulZPraj4LaxLjVAIYuzeuCDQEsfLObbKkEh6XmCm0r/lLmfSdoc+A== 11.17.0=sha512-zKPOozKtJUu4QUX5ZtGfSHlhUhA0b8kseaBH8joNezzKPDeS8AdrofGDHSd++88KkRmzGppg7Kf7PWIx8zHvcg=="
# Spelled once, for the reason JKB_REAPER is: the smokes' harness, ui-gate.sh and verify.sh read it, and
# the land gate's jail names the same file (jail.rs's ELECTRON_IN_TOOLCHAIN; check-config.sh holds the
# two together).
ENV JKB_ELECTRON_BINARY=/opt/jkb-land/electron/dist/electron
RUN apt-get update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        xvfb xauth fonts-dejavu-core unzip \
        libnss3 libgtk-3-0t64 libgbm1 libasound2t64 libxss1 libxkbcommon0 libxcomposite1 \
        libxdamage1 libxrandr2 libxfixes3 libdrm2 libatk-bridge2.0-0t64 libcups2t64 \
    && case "$(uname -m)" in \
         aarch64) e_arch=arm64; e_sum="$JKB_ELECTRON_SHA256_ARM64" ;; \
         x86_64)  e_arch=x64;   e_sum="$JKB_ELECTRON_SHA256_X64" ;; \
         *) echo "no Electron pin for $(uname -m)" >&2; exit 1 ;; \
       esac \
    && dl="$(mktemp -d)" && zip="electron-v$JKB_ELECTRON_VERSION-linux-$e_arch.zip" \
    && curl --proto '=https' --tlsv1.2 -fsSL -o "$dl/$zip" \
         "https://github.com/electron/electron/releases/download/v$JKB_ELECTRON_VERSION/$zip" \
    && echo "$e_sum  $dl/$zip" | sha256sum -c - \
    && install -d -o root -g root -m 0755 /opt/jkb-land/electron/dist \
    && unzip -q "$dl/$zip" -d /opt/jkb-land/electron/dist \
    && [ "$(sed 's/^v//' /opt/jkb-land/electron/dist/version)" = "$JKB_ELECTRON_VERSION" ] \
    && ! ldd "$JKB_ELECTRON_BINARY" | grep -q 'not found' \
    && case " $JKB_LAND_PNPMS " in *" $JKB_PNPM_VERSION "*) ;; *) echo "JKB_PNPM_VERSION $JKB_PNPM_VERSION is not in JKB_LAND_PNPMS" >&2; exit 1 ;; esac \
    && install -d -o root -g root -m 0755 /opt/jkb-land/pnpm \
    && for v in $JKB_LAND_PNPMS; do \
         integrity="$(printf '%s\n' $JKB_LAND_PNPM_INTEGRITY | sed -n "s/^$v=//p")" \
         && case "$integrity" in sha512-*) ;; *) echo "no sha512 integrity for pnpm $v" >&2; exit 1 ;; esac \
         && curl --proto '=https' --tlsv1.2 -fsSL -o "$dl/pnpm-$v.tgz" \
              "https://registry.npmjs.org/pnpm/-/pnpm-$v.tgz" \
         && [ "sha512-$(openssl dgst -sha512 -binary "$dl/pnpm-$v.tgz" | base64 -w0)" = "$integrity" ] \
         && install -d -o root -g root -m 0755 "/opt/jkb-land/pnpm/$v" \
         && tar -xzf "$dl/pnpm-$v.tgz" -C "/opt/jkb-land/pnpm/$v" --strip-components=1 \
         && entry="$(node -p 'require(process.argv[1]).bin.pnpm' "/opt/jkb-land/pnpm/$v/package.json")" \
         && case "$entry" in bin/pnpm.cjs|bin/pnpm.mjs) ;; *) echo "pnpm $v names an unexpected entry [$entry]" >&2; exit 1 ;; esac \
         && ln -s "${entry#bin/}" "/opt/jkb-land/pnpm/$v/bin/pnpm" \
         && [ "$("/opt/jkb-land/pnpm/$v/bin/pnpm" --version)" = "$v" ] \
         || exit 1; \
       done \
    && ln -s "/opt/jkb-land/pnpm/$JKB_PNPM_VERSION/bin/pnpm" /usr/local/bin/pnpm \
    && [ "$(/usr/local/bin/pnpm --version)" = "$JKB_PNPM_VERSION" ] \
    && rm -rf "$dl" /var/lib/apt/lists/* \
    && chown -R root:root /opt/jkb-land/electron /opt/jkb-land/pnpm \
    && chmod -R go-w /opt/jkb-land/electron /opt/jkb-land/pnpm \
    && test -x /usr/bin/Xvfb && test -x /usr/bin/xauth

# --- the land gate's other stacks: Ruby and Node.js per version ----------------------------------
# A `command` land profile (`jkb repo land-profile`, the "land any stack" design) gates a repository
# by its own stored gate, offline, with the Ruby, Node.js and pnpm its head pins
# (`.ruby-version`, `mise.toml`, `package.json`'s `packageManager`). The gate resolves each pin to
# `/opt/jkb-land/<tool>/<version>/bin` by LISTING these directories, and refuses a head pinning one
# the image lacks (125, nothing ran), naming the list to add it to: a bump is an edit here and a
# rebuild, as for Rust. Both Rubies and both Nodes the measured repositories pin are baked in
# (monorepo: Ruby 3.4.13, Node 20; a sibling Rails repository: Ruby 3.4.10, Node 22), root-owned,
# nothing fetched when a gate runs. The agents' own /opt/ruby and /usr/bin/node stay as they are.
#  - Ruby: ruby-build at the pinned JKB_RUBY_BUILD_TAG, which checks each release tarball against the
#    sha256 its definition carries; compiled into its own prefix, so nothing under it names another.
#    Only with JKB_WITH_RUBY=1 (its build dependencies are that layer's); CI's image carries none.
#  - Node.js: the nodejs.org linux tarballs, each checked against the SHA-256 written in
#    JKB_LAND_NODE_SHA256 (`<version>-<arm64|x64>=<sha256>`, the values of the release's signed
#    SHASUMS256.txt, as its release post on nodejs.org prints them); a version or architecture with
#    none fails the build, and there is no fallback to a fetched sum.
ARG JKB_LAND_RUBIES="3.4.10 3.4.13"
ARG JKB_LAND_NODES="20.20.2 22.23.5"
ARG JKB_LAND_NODE_SHA256="20.20.2-arm64=73093db209e4e9e09dd7d15a47aeaab1b74833830df03efa5f942a1122c5fa71 20.20.2-x64=df770b2a6f130ed8627c9782c988fda9669fa23898329a61a871e32f965e007d 22.23.5-arm64=2babb9eb5264860d540849f4b064a6fbdebcdc323657d9d382ce23d313fd5e09 22.23.5-x64=cdeb8670a0c81f51b4dc4ac61919f9b1ad917b304bf8221eb939570663d240f8"
RUN case "$(uname -m)" in \
         aarch64) n_arch=arm64 ;; \
         x86_64)  n_arch=x64 ;; \
         *) echo "no Node.js pin for $(uname -m)" >&2; exit 1 ;; \
       esac \
    && dl="$(mktemp -d)" \
    && install -d -o root -g root -m 0755 /opt/jkb-land/node /opt/jkb-land/ruby \
    && for v in $JKB_LAND_NODES; do \
         sum="$(printf '%s\n' $JKB_LAND_NODE_SHA256 | sed -n "s/^$v-$n_arch=//p")" \
         && case "$sum" in *[!0-9a-f]*|"") echo "no SHA-256 for Node.js $v ($n_arch)" >&2; exit 1 ;; esac \
         && [ "${#sum}" -eq 64 ] \
         && tarball="node-v$v-linux-$n_arch.tar.xz" \
         && curl --proto '=https' --tlsv1.2 -fsSL -o "$dl/$tarball" "https://nodejs.org/dist/v$v/$tarball" \
         && echo "$sum  $dl/$tarball" | sha256sum -c - \
         && install -d -o root -g root -m 0755 "/opt/jkb-land/node/$v" \
         && tar -xJf "$dl/$tarball" -C "/opt/jkb-land/node/$v" --strip-components=1 --no-same-owner \
         && [ "$("/opt/jkb-land/node/$v/bin/node" --version)" = "v$v" ] \
         || exit 1; \
       done \
    && if [ "$JKB_WITH_RUBY" = 1 ]; then \
         git clone --quiet --depth 1 --branch "$JKB_RUBY_BUILD_TAG" \
              https://github.com/rbenv/ruby-build.git "$dl/ruby-build" \
         && for v in $JKB_LAND_RUBIES; do \
              "$dl/ruby-build/bin/ruby-build" "$v" "/opt/jkb-land/ruby/$v" \
              && "/opt/jkb-land/ruby/$v/bin/ruby" -v | grep -qF "ruby $v" \
              && "/opt/jkb-land/ruby/$v/bin/bundle" -v \
              || exit 1; \
            done; \
       else echo "JKB_WITH_RUBY=$JKB_WITH_RUBY: no land Rubies"; fi \
    && rm -rf "$dl" \
    && chown -R root:root /opt/jkb-land/node /opt/jkb-land/ruby /opt/jkb-land/pnpm \
    && chmod -R go-w /opt/jkb-land/node /opt/jkb-land/ruby /opt/jkb-land/pnpm

# --- non-root from here on ------------------------------------------------------------------
USER vscode
ENV PATH=/home/vscode/.local/bin:/home/vscode/.cargo/bin:$PATH

# `--default-toolchain none` so rustup installs whatever rust-toolchain.toml pins on first use,
# rather than baking a version here that will silently drift from the file.
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --no-modify-path --default-toolchain none

RUN curl -fsSL https://claude.ai/install.sh | bash

# Every path that receives a named VOLUME must exist in the image first, owned by this user.
# Docker seeds a fresh volume from the image directory at that path — and when there is no such
# directory it creates the volume root-owned, so the container user cannot write it and the first
# build dies with EACCES several minutes in. Cheap to create, expensive to debug.
RUN mkdir -p /home/vscode/.cargo/target \
             /home/vscode/.cargo/registry \
             /home/vscode/.claude-state \
             /home/vscode/.claude

# --- VS Code extensions, fetched HERE rather than at connect time ----------------------------
# A build has ordinary egress; the running container does not. Measured on a real "Reopen in
# Container": VS Code starts installing extensions ~1s before setup.sh raises the egress firewall,
# the downloads land just after it is up, and both failed with ECONNREFUSED — non-fatally, so the
# container came up with neither installed and nothing gated on it. Fetching at build time needs
# no widening of the posture's allowedDomains. setup.sh installs these from disk; verify.sh
# asserts the result. See fetch-extensions.sh for why the CDN was not allowlisted instead.
#
# Deliberately the LAST thing in the file: it copies container.json, which changes often, and
# nothing above it should be rebuilt when it does.
COPY --chown=vscode:vscode lib.sh container.json fetch-extensions.sh /home/vscode/.container-build/
RUN /home/vscode/.container-build/fetch-extensions.sh /home/vscode/.vsix

# Where an attached VS Code terminal lands by default. `/workspaces` was Dev Containers' own
# convention and nothing puts anything there now.
WORKDIR /home/vscode/repos

# The egress firewall is raised HERE, by the container itself, so that `docker start` and Docker
# Desktop's start button get it too — not only `run.sh`. See entrypoint.sh for why the two failure
# modes are answered differently.
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
