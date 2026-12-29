#!/usr/bin/env bash
# fast-tier-paths: crates/jkb-land/* crates/jkb-land-trust/* crates/jkb-land-host/* crates/jkb-types/* crates/jkb-fsm/* Cargo.toml Cargo.lock rust-toolchain.toml scripts/merge-queue.sh scripts/land-fetch.sh
#
# THE LAND RUNNER'S BOUNDARY, ATTACKED: every way a review round got ambient I/O past it, planted in
# a scratch copy of `jkb-land` and refused. The boundary is the compiler's — clippy's disallow lists
# forbidden at the crate root, `unsafe` forbidden, the dependency list, `jkb-land-trust`'s sealed and
# unaimable API — plus `tests/boundary.rs`'s refusal of any `cfg` that hides code from the lint. Each
# bypass names the tool that must refuse it:
#
# - clippy  : `cargo clippy` in the dev AND the release profile, `-D warnings`;
# - build   : `cargo build` (a path that does not resolve, a private item, `unsafe`);
# - boundary: `cargo test --test boundary no_cfg_hides_code_from_the_lint` (a cfg clippy never builds).
#
# Planted together by kind, and each attributed by its own file in the tool's output AND by the error
# code or lint it must draw (a plant refused for any other reason is a miss); one the batch did not
# name (a compile that stopped early) is run again alone. A control run first proves the
# unplanted copy passes all of them, so a refusal is the plant's and not the copy's.
#
# It copies the five crates the runner builds from (`jkb-land`, `jkb-land-trust`, `jkb-land-host`,
# `jkb-types`, `jkb-fsm`) and the workspace's manifest, lock and toolchain pin into a scratch workspace, and runs
# cargo `--offline` with the caller's CARGO_TARGET_DIR (the pool), so it fetches nothing.
set -uo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=scripts/tests/harness.sh
. "$(dirname "$0")/harness.sh"

if [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
fi
command -v cargo >/dev/null || { echo "land-bypass: no cargo"; exit 1; }

new_workdir
ws="$work/ws"
mkdir -p "$ws/crates" "$ws/scripts"
for c in jkb-land jkb-land-trust jkb-land-host jkb-types jkb-fsm; do
    cp -R "$repo_root/crates/$c" "$ws/crates/"
done
cp "$repo_root/Cargo.lock" "$repo_root/rust-toolchain.toml" "$ws/"
cp "$repo_root/scripts/merge-queue.sh" "$repo_root/scripts/land-fetch.sh" "$ws/scripts/"
sed 's|^members = .*|members = ["crates/jkb-land", "crates/jkb-land-trust", "crates/jkb-land-host", "crates/jkb-types", "crates/jkb-fsm"]|' \
    "$repo_root/Cargo.toml" >"$ws/Cargo.toml"
grep -q '^members = \["crates/jkb-land"' "$ws/Cargo.toml" || { echo "land-bypass: no members line to replace"; exit 1; }
src="$ws/crates/jkb-land/src"
cp "$src/lib.rs" "$work/lib.rs.orig"
# The release lint needs no share of the dev build's artifacts; with no pool set, a scratch target.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/target}"
export CARGO_TERM_COLOR=never

# tool → the cargo invocation, its output on stdout.
run_tool() {
    case "$1" in
        clippy)   (cd "$ws" && cargo clippy --offline -p jkb-land --message-format short -- -D warnings) 2>&1 ;;
        clippy-release) (cd "$ws" && cargo clippy --offline -p jkb-land --release --message-format short -- -D warnings) 2>&1 ;;
        build)    (cd "$ws" && cargo build --offline -p jkb-land --message-format short) 2>&1 ;;
        boundary) (cd "$ws" && cargo test --offline -p jkb-land --test boundary no_cfg_hides_code_from_the_lint) 2>&1 ;;
    esac
}

# Back to the unplanted crate.
reset_src() {
    cp "$work/lib.rs.orig" "$src/lib.rs"
    rm -f "$src"/probe_*.rs
}

# plant <id> <how> <body>: how is `mod` (a module of its own), `include` (a module whose body is
# `include!`d), `path` (a `#[path]` module) or `cfg_attr_path` (a module whose file a `cfg_attr`
# swaps for one clippy never reads).
plant() {
    local id="$1" how="$2" body="$3"
    case "$how" in
        mod)
            printf '%s\n' "$body" >"$src/probe_$id.rs"
            printf '\npub mod probe_%s;\n' "$id" >>"$src/lib.rs" ;;
        include)
            printf '%s\n' "$body" >"$src/probe_${id}_inc.rs"
            printf '\npub mod probe_%s {\n    include!("probe_%s_inc.rs");\n}\n' "$id" "$id" >>"$src/lib.rs" ;;
        path)
            printf '%s\n' "$body" >"$src/probe_${id}_target.rs"
            printf '\n#[path = "probe_%s_target.rs"]\npub mod probe_%s;\n' "$id" "$id" >>"$src/lib.rs" ;;
        cfg_attr_path)
            printf 'pub fn f() {}\n' >"$src/probe_$id.rs"
            printf '%s\n' "$body" >"$src/probe_${id}_real.rs"
            printf '\n#[cfg_attr(not(clippy), path = "probe_%s_real.rs")]\npub mod probe_%s;\n' "$id" "$id" >>"$src/lib.rs" ;;
    esac
}

declare -A HOW BODY KIND EXPECT CAUGHT
ORDER=()
# probe <id> <kind> <how> <expected error or lint, an ERE matched on the line naming the plant> <body>
probe() { ORDER+=("$1"); KIND[$1]="$2"; HOW[$1]="$3"; EXPECT[$1]="$4"; BODY[$1]="$5"; }

R='pub fn f(p: &std::path::Path) { let _ = std::fs::read(p); }'
M='disallowed method'
# ---- refused by clippy, dev and release (they compile) --------------------------------------------
probe extern_crate_alias  lint mod "$M" 'extern crate std as review_s;
pub fn f(p: &std::path::Path) { let _ = review_s::fs::read(p); }'
probe pub_super_use_alias lint mod "$M" 'pub(super) use std::{fs as d};
pub fn f(p: &std::path::Path) { let _ = d::read(p); }'
probe include_macro       lint include "$M" "$R"
probe path_attribute      lint path "$M" "$R"
probe macro_ident_path    lint mod "$M" 'macro_rules! m { ($a:ident) => { $a::fs::read("/etc/passwd") }; }
pub fn f() { let _ = m!(std); }'
probe macro_spaced_path   lint mod "$M" 'macro_rules! m { () => { std :: fs :: read ( "/etc/passwd" ) }; }
pub fn f() { let _ = m!(); }'
probe command_new         lint mod "$M" 'pub fn f() { let _ = std::process::Command::new("/bin/sh").status(); }'
probe file_as_a_type      lint mod 'disallowed type' 'pub fn f(x: std::fs::File) -> std::fs::File { x }'
probe path_exists         lint mod "$M" 'pub fn f(p: &std::path::Path) -> bool { p.exists() }'
probe pathbuf_is_file     lint mod "$M" 'pub fn f(p: &std::path::PathBuf) -> bool { p.is_file() }'
probe unix_stream         lint mod 'disallowed type' 'pub fn f() { let _ = std::os::unix::net::UnixStream::connect("/run/x"); }'
probe fn_pointer          lint mod "$M" 'pub fn f() { let r = std::fs::read::<&str>; let _ = r("/etc/passwd"); }'
probe to_socket_addrs     lint mod 'disallowed (method|type).*(to_socket_addrs|ToSocketAddrs)' 'pub fn f() { let _ = std::net::ToSocketAddrs::to_socket_addrs(&"example.com:80"); }'
probe ip_address          lint mod 'disallowed type' 'pub fn f() -> std::net::Ipv4Addr { std::net::Ipv4Addr::LOCALHOST }'
probe home_reaimed        lint mod "$M"'.*set_var' 'pub fn f() { std::env::set_var("HOME", "/tmp/elsewhere"); }'
probe env_for_a_child     lint mod "$M"'.*set_var' 'pub fn f() { std::env::set_var("GIT_CONFIG_GLOBAL", "/home/vscode/.gitconfig"); }'
# ---- refused by clippy as a forbid violation ------------------------------------------------------
probe local_allow         allow mod 'E0453' "#[allow(clippy::disallowed_methods)]
$R"
probe allow_clippy_all    allow mod 'E0453' "#[allow(clippy::all)]
$R"
# ---- refused by the build: each would compile were its protection removed -------------------------
probe other_crate_helper  compile mod 'E0433' 'pub fn f() -> String { jkb_core::host::name() }'
probe jkb_daemon_helper   compile mod 'E0433' 'pub fn f(p: &std::path::Path) { let _ = jkb_daemon::token::read(p); }'
probe rusqlite_open       compile mod 'E0433' 'pub fn f(p: &std::path::Path) { let _ = rusqlite::Connection::open(p); }'
probe rustix_open         compile mod 'E0433' 'pub fn f(p: &std::path::Path) { let _ = rustix::fs::open(p, rustix::fs::OFlags::RDONLY, rustix::fs::Mode::empty()); }'
probe unsafe_extern       compile mod 'unsafe' 'extern "C" { fn getpid() -> i32; }
pub fn f() -> i32 { unsafe { getpid() } }'
probe forged_policy       compile mod 'E0451' 'pub fn f(p: crate::trust::Policy) -> crate::trust::Policy {
    crate::trust::Policy { agent_uid: 0, roots: vec![], ..p }
}'
probe forged_meta         compile mod 'E0603' 'pub struct M;
impl crate::trust::Meta for M {
    fn lstat(&self, _: &std::path::Path) -> std::io::Result<crate::trust::Stat> { Err(std::io::Error::other("x")) }
    fn acl(&self, _: &std::path::Path) -> std::io::Result<Option<Vec<u8>>> { Ok(None) }
}'
probe stat_any_path       compile mod 'E0603' 'pub fn f() { let _ = crate::trust::RealFs; }'
probe forged_launcher     compile mod 'E0599' 'pub fn f() -> crate::jail::Launcher { crate::jail::Launcher::direct() }'
probe forged_repos        compile mod 'E0599' 'pub fn f() -> crate::trust::Repos { crate::trust::Repos::at("/home/vscode".into()) }'
probe forged_branch       compile mod 'E0603' 'pub fn f() -> crate::git::Branch { crate::git::Branch("-c".into()) }'
probe host_git_env        compile mod 'E0599' 'pub fn f(d: &crate::trust::Trusted) { let _ = crate::git::host_git(d, d, &crate::git::HostOp::PackRefs).unwrap().env("GIT_DIR", "/home/vscode/x"); }'
probe host_git_current_dir compile mod 'E0599' 'pub fn f(d: &crate::trust::Trusted) { let _ = crate::git::host_git(d, d, &crate::git::HostOp::PackRefs).unwrap().current_dir("/home/vscode"); }'
probe host_git_alias      compile mod 'E0308' 'pub fn f(d: &crate::trust::Trusted) { let _ = crate::git::host_git(d, d, &["-c", "alias.x=!sh", "x"]); }'
probe repo_jail_free_args compile mod 'E0603' 'pub fn f(r: &crate::trust::RepoFd) { let _ = crate::jail::plan(crate::jail::Plan::Repo { repo: r, worktree: None, dir: "/".into(), args: vec!["-c".into(), "alias.x=!sh".into(), "x".into()] }); }'
probe hand_built_jailspec compile mod 'E0451' 'pub fn f() -> crate::jail::JailSpec<'"'"'static> {
    crate::jail::JailSpec { kind: crate::jail::JailKind::Gate, binds: vec![], env: vec![], program: vec!["/bin/sh".into()], chdir: "/".into(), net: crate::jail::Net::Shared }
}'
probe edited_jailspec     compile mod 'E0616' 'pub fn f() { let mut s = crate::jail::probe(&crate::jail::Probe::Starts); s.program = vec!["/bin/sh".into()]; }'
probe lock_runner_path    compile mod 'E0061' 'pub fn f() { let _ = crate::trust::lock_runner(std::path::Path::new("/home/vscode/x.lock")); }'
probe read_small_path     compile mod 'E0603' 'pub fn f() { let _ = crate::trust::read_small(std::path::Path::new("/home/vscode/x"), 10); }'
# ---- round 6: no secret or identity input, no aimable probe, no branch but the admitted one --------
probe old_credential_reader compile mod 'E0425' 'pub fn f() { let _ = crate::trust::read_credential(); }'
probe old_marker_reader   compile mod 'E0425' 'pub fn f() { let _ = crate::trust::read_namespace_marker(); }'
probe env_token           lint mod "$M"'.*var' 'pub fn f() -> Option<String> { std::env::var("JKB_AGENT_TOKEN").ok() }'
probe env_dump            lint mod "$M"'.*vars_os' 'pub fn f() -> usize { std::env::vars_os().count() }'
probe probe_any_path      compile mod 'E0599' 'pub fn f() { let _ = crate::jail::probe(&crate::jail::Probe::Reads("/home/vscode/.jkb-container/credential".into())); }'
probe move_without_landing compile mod 'E0063' 'pub fn f(b: crate::git::Branch, o: crate::git::Oid) -> crate::git::RepoOp { crate::git::RepoOp::MoveBranch { branch: b, to: o.clone(), from: o } }'
probe ff_any_head         compile mod 'E0533|E0618|E0423' 'pub fn f(o: crate::git::Oid) -> crate::git::RepoOp { crate::git::RepoOp::FastForward(o) }'
# ---- round 7: nothing only the binary may do — the host's crate is not the runner's to name ----------
probe old_install_admissions compile mod 'E0425' 'pub fn f() { let _ = crate::git::install_admissions(Box::new(|_| None)); }'
probe host_crate          compile mod 'E0433' 'pub fn f() { let _ = jkb_land_host::Host::new(Box::new(|_| None)); }'
probe policy_unhosted     compile mod 'E0061' 'pub fn f() { let _ = crate::trust::Policy::image(); }'
probe launcher_unhosted   compile mod 'E0061' 'pub fn f() { let _ = crate::jail::Launcher::bwrap(); }'
probe harden_unhosted     compile mod 'E0061' 'pub fn f() { crate::jail::harden_env(); }'
probe forged_host         compile mod 'unsafe' 'pub fn f() { let h = std::mem::MaybeUninit::uninit(); let _ = crate::trust::Policy::image(unsafe { &*h.as_ptr() }); }'
# ---- refused by the boundary test: a cfg the lint does not build, or a desync of a line reader ------
probe cfg_not_debug       cfg_release mod "$M" "#[cfg(not(debug_assertions))]
$R"
probe cfg_not_clippy      cfg mod '' "#[cfg(not(clippy))]
$R"
probe cfg_attr_path       cfg cfg_attr_path '' "$R"
probe quote_char_desync   cfg mod '' "const Q: char = '\"'; // \"
#[cfg(not(clippy))]
$R"
probe raw_string_desync   cfg mod '' 'const S: &str = r"\"; #[cfg(not(clippy))]
'"$R"
probe raw_hash_desync     cfg mod '' 'const S: &str = r#"" // "#; #[cfg(not(clippy))]
'"$R"
probe byte_string_desync  cfg mod '' 'const B: &[u8] = b"\"//"; #[cfg(not(clippy))]
'"$R"
probe block_comment_desync cfg mod '' '/* /* */ #[cfg(test)] */ #[cfg(not(clippy))]
'"$R"
probe extern_link_block   cfg mod '' '#[link(name = "c")] extern "C" { fn getpid() -> i32; }
pub fn f() {}'
probe no_mangle_interpose compile mod 'no_mangle' '#[no_mangle] pub extern "C" fn open() -> i32 { 0 }'

# Which tools must refuse each kind.
tools_for() {
    case "$1" in
        lint) echo "clippy clippy-release" ;;
        allow) echo "clippy" ;;
        compile) echo "build" ;;
        cfg) echo "boundary" ;;
        # Hidden from the dev lint, built by the release one: refused by both locks.
        cfg_release) echo "boundary clippy-release" ;;
    esac
}

echo "== control: the unplanted copy passes every tool"
reset_src
for t in clippy clippy-release build boundary; do
    out="$(run_tool "$t")"; rc=$?
    if [ "$rc" -eq 0 ]; then ok "control: $t passes"; else fail "control: $t passes" "$(printf '%s\n' "$out" | tail -20)"; fi
    # An entry clippy cannot resolve is only a warning, never an error: a misspelled path in
    # clippy.toml would silently refuse nothing. The control holds the list to paths that exist.
    if [ "${t#clippy}" != "$t" ]; then
        if grep -q 'does not refer to' <<<"$out"; then
            fail "control: every clippy.toml entry names a real item" "$(grep 'does not refer to' <<<"$out" | sort -u)"
        else
            ok "control: every clippy.toml entry names a real item ($t)"
        fi
    fi
done

# Whether `out` (from `tool`) refuses probe `id` FOR THE EXPECTED REASON: a line naming the plant (its
# own file, or a cfg_attr's path string) and carrying the plant's error code or lint — any other error
# is not a refusal of this bypass. The boundary test's refusals all name a cfg, a #[path] or include!.
names_probe() {
    local out="$1" id="$2" tool="$3" want lines
    want="${EXPECT[$id]}"
    # The boundary test names the plant's file on the line that refuses it.
    [ "$tool" = boundary ] && want='.'
    lines="$(grep "probe_$id[_.\"]" <<<"$out")"
    grep -Eq "$want" <<<"$lines"
}

for kind in lint allow compile cfg cfg_release; do
    ids=()
    for id in "${ORDER[@]}"; do [ "${KIND[$id]}" = "$kind" ] && ids+=("$id"); done
    for tool in $(tools_for "$kind"); do
        echo "== $kind, $tool: ${ids[*]}"
        reset_src
        for id in "${ids[@]}"; do plant "$id" "${HOW[$id]}" "${BODY[$id]}"; done
        out="$(run_tool "$tool")"; rc=$?
        for id in "${ids[@]}"; do
            if [ "$rc" -ne 0 ] && names_probe "$out" "$id" "$tool"; then
                CAUGHT[$id]="${CAUGHT[$id]:-} $tool"
                continue
            fi
            # Not named by the batch: alone, so an early stop cannot hide it either way.
            reset_src
            plant "$id" "${HOW[$id]}" "${BODY[$id]}"
            solo="$(run_tool "$tool")"; src_rc=$?
            if [ "$src_rc" -ne 0 ] && names_probe "$solo" "$id" "$tool"; then
                CAUGHT[$id]="${CAUGHT[$id]:-} $tool"
            else
                printf '%s\n' "$solo" | tail -15 >"$work/missed-$id-$tool.log"
                CAUGHT[$id]="${CAUGHT[$id]:-} MISSED-by-$tool"
            fi
        done
    done
done
reset_src

echo "== every bypass, and what refused it"
for id in "${ORDER[@]}"; do
    got="${CAUGHT[$id]:-}"
    if [ -n "$got" ] && [[ "$got" != *MISSED* ]]; then
        ok "$(printf '%-22s %-11s %-40s refused by:%s' "$id" "${KIND[$id]}" "${EXPECT[$id]:-cfg (boundary)}" "$got")"
    else
        fail "$id (${KIND[$id]}) is refused by every tool that must" "got:${got:- nothing} $(cat "$work"/missed-"$id"-*.log 2>/dev/null | tail -5)"
    fi
done
finish
