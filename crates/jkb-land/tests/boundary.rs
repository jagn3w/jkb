//! The runner's boundary, held by the compiler and pinned here so it cannot be loosened quietly:
//!
//! - **what it can reach is its dependency list**, and the lists of the crates it reaches through —
//!   [`the_dependencies_are_the_named_ones`] fails when any of them changes;
//! - **what of std it may not call is `clippy.toml`**, forbidden at the crate root, so no `#[allow]`
//!   in the runner's source compiles ([`the_disallow_lints_are_forbidden_and_configured`]); `unsafe`
//!   is forbidden in both crates, so no FFI reaches a syscall clippy cannot see;
//! - **no code is hidden from that lint** by a `cfg` it does not build: only `test` and
//!   `feature = "testing"` may gate anything ([`no_cfg_hides_code_from_the_lint`]), and check.sh also
//!   lints the two crates in the release profile;
//! - **what the trust base hands out cannot be aimed**: no public item of `jkb-land-trust` takes a
//!   path of the caller's or hands back a std `Command`, `File` or descriptor, but for a short list,
//!   each with its reason ([`the_trust_base_hands_out_nothing_aimable`]);
//! - **the trust base keeps no global state the runner could set**: no static, no thread-local, no
//!   public fn named to install, set or register; the one process-wide change it makes (the
//!   environment) takes the binary's `Host`, and nothing of it hands one out
//!   ([`the_trust_base_keeps_no_global_state_the_runner_could_set`]);
//! - **the `testing` feature never reaches the installed binary**
//!   ([`the_installed_binary_builds_neither_crate_with_testing`]).
//!
//! Clippy resolves every call to the item it names — through an alias, `extern crate … as`, a
//! re-export, a macro, `include!` or `#[path]` — which is why these are the whole check, and why the
//! source scan they replace (spellings matched as text) is gone.

#![allow(clippy::disallowed_methods, clippy::disallowed_types)] // A test reads files; it is not the runner.

use std::collections::BTreeSet;
use std::path::PathBuf;

/// This crate's directory, from the `CARGO_MANIFEST_DIR` `cargo test` sets at run time (never
/// baked in: the build directory is shared across checkouts).
fn manifest_dir() -> PathBuf {
    PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo test sets CARGO_MANIFEST_DIR"),
    )
}

/// A file of the repository, by its path from the repository root: the one way these tests read
/// another crate, so `dev-scripts.test.sh` case22 can hold `crates/fast-tier-inputs` to it.
fn repo_file(path: &str) -> PathBuf {
    manifest_dir().join("../..").join(path)
}

/// Every dependency `manifest` declares, by the name the code uses, of any kind but `dev-`; or why
/// the manifest is refused: a target-specific or build dependency, or a build script.
fn parse_dependencies(manifest: &str) -> Result<BTreeSet<String>, String> {
    let mut deps = BTreeSet::new();
    let mut section = String::new();
    for line in manifest.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(h) = line.strip_prefix('[') {
            h.trim_end_matches(']').trim().clone_into(&mut section);
            if section.starts_with("target")
                || section.starts_with("build-dependencies")
                || section.starts_with("patch")
                || section == "lib"
            {
                return Err(format!("[{section}]"));
            }
            if let Some(name) = section.strip_prefix("dependencies.") {
                deps.insert(name.trim_matches('"').to_owned());
            }
            continue;
        }
        if section == "package" && line.starts_with("build") {
            return Err("a build script".to_owned());
        }
        if section == "dependencies" {
            let key = line
                .split(['=', '.'])
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"');
            deps.insert(key.to_owned());
        }
    }
    Ok(deps)
}

/// [`parse_dependencies`] of the workspace crate in `dir`, which has no build script.
fn dependencies(dir: &std::path::Path) -> BTreeSet<String> {
    let krate = dir.file_name().unwrap_or_default().to_string_lossy();
    assert!(
        !dir.join("build.rs").exists(),
        "{krate} has a build script: code that runs at build time, outside every check here"
    );
    parse_dependencies(&std::fs::read_to_string(dir.join("Cargo.toml")).unwrap())
        .unwrap_or_else(|e| panic!("{krate} declares {e}, which this test does not hold"))
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn the_dependencies_are_the_named_ones() {
    // The runner: no daemon client, no database, no network, no raw syscalls — those are `jkb-cli`'s
    // (the `Daemon` it implements) and `jkb-land-trust`'s (every open and spawn).
    assert_eq!(
        dependencies(&repo_file("crates/jkb-land")),
        set(&[
            "anyhow",
            "jkb-land-trust",
            "jkb-types",
            "serde",
            "serde_json"
        ])
    );
    // The trust base: the one crate the runner reaches that opens and spawns. It reaches the host's
    // crate for the `Host` token its host-only constructors ask for and the admissions lookup; the
    // runner does not (above), so it can name neither.
    assert_eq!(
        dependencies(&repo_file("crates/jkb-land-trust")),
        set(&["anyhow", "jkb-land-host", "jkb-types", "rustix"])
    );
    // The host's crate: std alone.
    assert_eq!(dependencies(&repo_file("crates/jkb-land-host")), set(&[]));
    // The vocabulary the runner shares with the daemon: pure, and so is everything it reaches.
    // `serde_json` is the harness seam's (adapter-owned JSON values); the runner names it already.
    assert_eq!(
        dependencies(&repo_file("crates/jkb-types")),
        set(&["blake3", "jkb-fsm", "serde", "serde_json", "thiserror"])
    );
    assert_eq!(dependencies(&repo_file("crates/jkb-fsm")), set(&[]));
}

#[test]
fn the_reader_sees_every_kind_of_dependency() {
    let read = parse_dependencies(
        "[package]\nname = \"probe\"\n\n[dependencies]\nanyhow = \"1\"\nrusqlite.workspace = true\n\
         \"jkb-core\" = { path = \"x\" } # a comment\n\n[dependencies.jkb-daemon]\npath = \"y\"\n\n\
         [dev-dependencies]\ntempfile = \"3\"\n",
    );
    assert_eq!(
        read,
        Ok(set(&["anyhow", "jkb-core", "jkb-daemon", "rusqlite"]))
    );
    for refused in [
        "[target.'cfg(unix)'.dependencies]\nrustix = \"1\"\n",
        "[build-dependencies]\ncc = \"1\"\n",
        "[package]\nbuild = \"gen.rs\"\n",
        "[patch.crates-io]\nserde = { path = \"x\" }\n",
    ] {
        assert!(parse_dependencies(refused).is_err(), "{refused}");
    }
}

#[test]
fn the_disallow_lints_are_forbidden_and_configured() {
    let lib = std::fs::read_to_string(repo_file("crates/jkb-land/src/lib.rs")).unwrap();
    assert!(
        lib.contains("#![forbid(clippy::disallowed_methods, clippy::disallowed_types)]"),
        "jkb-land's root no longer forbids the two lints: an `#[allow]` in the runner would compile"
    );
    for (krate, lib) in [
        ("jkb-land", repo_file("crates/jkb-land/src/lib.rs")),
        (
            "jkb-land-trust",
            repo_file("crates/jkb-land-trust/src/lib.rs"),
        ),
    ] {
        let root = std::fs::read_to_string(lib).unwrap();
        assert!(
            root.contains("#![forbid(unsafe_code)]"),
            "{krate}'s root no longer forbids `unsafe`: an `extern` block reaches any syscall"
        );
    }
    let conf = std::fs::read_to_string(repo_file("crates/jkb-land/clippy.toml")).unwrap();
    for needed in [
        "\"std::fs::read\"",
        "\"std::fs::read_to_string\"",
        "\"std::fs::write\"",
        "\"std::fs::File::open\"",
        "\"std::fs::OpenOptions::open\"",
        "\"std::path::Path::exists\"",
        "\"std::os::unix::fs::symlink\"",
        "\"std::process::Command::new\"",
        "\"std::fs::File\"",
        "\"std::fs::OpenOptions\"",
        "\"std::fs::DirBuilder\"",
        "\"std::process::Command\"",
        "\"std::net::TcpStream\"",
        "\"std::os::unix::net::UnixStream\"",
        "\"std::net::ToSocketAddrs::to_socket_addrs\"",
        "\"std::net::ToSocketAddrs\"",
        "\"std::net::TcpListener\"",
        "\"std::env::set_var\"",
        "\"std::env::remove_var\"",
        "\"std::env::var\"",
        "\"std::env::var_os\"",
        "\"std::env::vars\"",
        "\"std::env::vars_os\"",
        "\"std::env::home_dir\"",
        "\"std::include\"",
        "\"std::include_str\"",
        "\"std::include_bytes\"",
    ] {
        assert!(
            conf.contains(needed),
            "clippy.toml no longer refuses {needed}"
        );
    }
}

/// Every `.rs` file under `dir`.
fn sources(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    out.sort();
    assert!(!out.is_empty(), "no sources under {}", dir.display());
    out
}

// ---- no cfg hides code from the lint ---------------------------------------------------------------

/// Whether a `cfg` predicate uses only `test` and `feature = "testing"`, under `any`/`all`. `not` is
/// refused: `not(test)` and `not(feature = "testing")` are code no test build compiles. Anything that
/// does not parse as a predicate — a macro's `$p`, a stray token — is refused.
fn allowed_predicate(tokens: proc_macro2::TokenStream) -> bool {
    fn meta_ok(m: &syn::Meta) -> bool {
        match m {
            syn::Meta::Path(p) => p.is_ident("test"),
            syn::Meta::NameValue(nv) => {
                nv.path.is_ident("feature")
                    && matches!(&nv.value, syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(s), ..
                    }) if s.value() == "testing")
            }
            syn::Meta::List(l) => {
                (l.path.is_ident("any") || l.path.is_ident("all"))
                    && l.parse_args_with(
                        syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                    )
                    .is_ok_and(|args| args.iter().all(meta_ok))
            }
        }
    }
    syn::parse2::<syn::Meta>(tokens).is_ok_and(|m| meta_ok(&m))
}

/// Every attribute and macro of a file, judged: a `cfg` or `cfg_attr` whose predicate is not allowed
/// (attributes inside a `cfg_attr` judged too), any `#[path]`, any `include!`-family macro, and the
/// same attributes written inside any macro's tokens (a `macro_rules!` body, a `vec![…]`).
#[derive(Default)]
struct CfgJudge {
    found: Vec<String>,
}

impl CfgJudge {
    fn judge_meta(&mut self, meta: &syn::Meta) {
        let path = meta.path();
        if [
            "link",
            "no_mangle",
            "export_name",
            "link_section",
            "used",
            "link_name",
        ]
        .iter()
        .any(|a| path.is_ident(a))
        {
            self.found.push(format!(
                "#[{}]: the runner links nothing and exports no symbol (no FFI, no interposition)",
                path.to_token_stream()
            ));
        } else if path.is_ident("path") {
            self.found
                .push("#[path]: a module's file is the one rustc finds by its name".to_owned());
        } else if path.is_ident("cfg") {
            match meta {
                syn::Meta::List(l) if allowed_predicate(l.tokens.clone()) => {}
                syn::Meta::List(l) => self.found.push(format!("cfg({})", l.tokens)),
                _ => self.found.push("cfg without a predicate".to_owned()),
            }
        } else if path.is_ident("cfg_attr") {
            let syn::Meta::List(l) = meta else {
                self.found.push("cfg_attr without a list".to_owned());
                return;
            };
            let parsed = l.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            );
            let Ok(parts) = parsed else {
                self.found
                    .push(format!("cfg_attr({}) does not parse", l.tokens));
                return;
            };
            let mut it = parts.iter();
            match it.next() {
                Some(pred) if allowed_predicate(pred.to_token_stream()) => {}
                _ => self.found.push(format!("cfg_attr({})", l.tokens)),
            }
            for inner in it {
                self.judge_meta(inner);
            }
        }
    }

    /// Attributes written as tokens inside a macro: `#` (`!`)? `[ … ]`, at any depth; and an
    /// `extern "ABI" { … }` block.
    fn judge_tokens(&mut self, tokens: proc_macro2::TokenStream) {
        use proc_macro2::TokenTree;
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        for w in trees.windows(3) {
            if let (TokenTree::Ident(e), TokenTree::Literal(_), TokenTree::Group(g)) =
                (&w[0], &w[1], &w[2])
            {
                if e == "extern" && g.delimiter() == proc_macro2::Delimiter::Brace {
                    self.found
                        .push("an extern block, inside a macro".to_owned());
                }
            }
        }
        for (i, t) in trees.iter().enumerate() {
            if let TokenTree::Group(g) = t {
                let after_hash = match i {
                    0 => false,
                    _ => {
                        matches!(&trees[i - 1], TokenTree::Punct(p) if p.as_char() == '#')
                            || (i >= 2
                                && matches!(&trees[i - 1], TokenTree::Punct(p) if p.as_char() == '!')
                                && matches!(&trees[i - 2], TokenTree::Punct(p) if p.as_char() == '#'))
                    }
                };
                if after_hash && g.delimiter() == proc_macro2::Delimiter::Bracket {
                    if let Ok(m) = syn::parse2::<syn::Meta>(g.stream()) {
                        self.judge_meta(&m);
                    } else {
                        let first = g.stream().into_iter().next().map(|t| t.to_string());
                        if matches!(first.as_deref(), Some("cfg" | "cfg_attr" | "path")) {
                            self.found.push(format!("#[{}] does not parse", g.stream()));
                        }
                    }
                }
                self.judge_tokens(g.stream());
            }
        }
    }
}

use quote::ToTokens as _;

impl<'ast> syn::visit::Visit<'ast> for CfgJudge {
    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        self.judge_meta(&attr.meta);
        syn::visit::visit_attribute(self, attr);
    }

    fn visit_item_foreign_mod(&mut self, m: &'ast syn::ItemForeignMod) {
        self.found
            .push("an extern block: the runner declares no foreign function".to_owned());
        syn::visit::visit_item_foreign_mod(self, m);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if let Some(last) = mac.path.segments.last() {
            let name = last.ident.to_string();
            if matches!(name.as_str(), "include" | "include_str" | "include_bytes") {
                self.found.push(format!(
                    "{name}!: code or data from a file the lint does not read"
                ));
            }
        }
        self.judge_tokens(mac.tokens.clone());
        syn::visit::visit_macro(self, mac);
    }
}

/// What [`CfgJudge`] refuses in `source`, or that it does not parse.
fn hidden_code(source: &str) -> Vec<String> {
    match syn::parse_file(source) {
        Ok(file) => {
            let mut j = CfgJudge::default();
            syn::visit::Visit::visit_file(&mut j, &file);
            j.found
        }
        Err(e) => vec![format!("does not parse as Rust: {e}")],
    }
}

#[test]
fn no_cfg_hides_code_from_the_lint() {
    let mut found = Vec::new();
    for f in sources(&repo_file("crates/jkb-land/src")) {
        for h in hidden_code(&std::fs::read_to_string(&f).unwrap()) {
            found.push(format!("{}: {h}", f.display()));
        }
    }
    assert!(
        found.is_empty(),
        "code the lint may not build or see (only `test` and `feature = \"testing\"` may gate code \
         in the runner; no #[path], no include!, no extern block, no exported or linked symbol): \
         {found:#?}"
    );
}

#[test]
fn the_cfg_reader_refuses_every_hiding_predicate() {
    for bad in [
        "#[cfg(not(clippy))] fn f() {}",
        "#[cfg(not(debug_assertions))] fn f() {}",
        "#[cfg_attr(not(clippy), path = \"x.rs\")] mod m;",
        "#[cfg(any(test, clippy))] fn f() {}",
        "#[cfg(not(test))] fn f() {}",
        "#[cfg(not(feature = \"testing\"))] fn f() {}",
        "#[cfg(target_os = \"macos\")] fn f() {}",
        "#[cfg ( unix )] fn f() {}",
        "#[cfg_attr(test, cfg(not(clippy)))] fn f() {}",
        "#[cfg_attr(test, path = \"x.rs\")] mod m;",
        "#[path = \"x.rs\"] mod m;",
        "macro_rules! h { ($p:meta) => { #[cfg($p)] fn f() {} } }",
        "macro_rules! h { () => { #[cfg(not(clippy))] fn f() {} } }",
        "fn f() { let v = vec![#[cfg(not(clippy))] 1]; }",
        "mod m { #![cfg(not(clippy))] }",
        "fn f() { #[cfg(not(clippy))] let x = 1; }",
        "struct S { #[cfg(not(clippy))] x: u8 }",
        "include!(\"x.rs\");",
        "fn f() { let _ = include_str!(\"/etc/passwd\"); }",
        // The line reader's desyncs: a quote in a char literal, raw and byte strings, nested block
        // comments. Each hides nothing from a parser.
        "const Q: char = '\"'; // \"\n#[cfg(not(clippy))] fn f() {}",
        "const R: &str = r\"\\\"; #[cfg(not(clippy))] fn f() {}",
        "const R: &str = r#\"\"# \"#; #[cfg(not(clippy))] fn f() {}",
        "const B: &[u8] = b\"\\\"//\"; #[cfg(not(clippy))] fn f() {}",
        "/* /* */ #[cfg(test)] */ #[cfg(not(clippy))] fn f() {}",
        "fn f( {",
        // FFI and symbols: nothing the lint can see would be called.
        "#[no_mangle] pub extern \"C\" fn open() -> i32 { 0 }",
        "#[export_name = \"open\"] pub fn f() {}",
        "#[link(name = \"x\")] extern \"C\" {}",
        "extern \"C\" { fn getpid() -> i32; }",
        "#[link_section = \".init_array\"] static S: u8 = 0;",
        "#[used] static S: u8 = 0;",
        "macro_rules! m { () => { extern \"C\" { fn f(); } } }",
        "macro_rules! m { () => { #[no_mangle] fn f() {} } }",
    ] {
        assert!(!hidden_code(bad).is_empty(), "let through: {bad}");
    }
    for good in [
        "#[cfg(test)] mod t;",
        "#[cfg(feature = \"testing\")] fn f() {}",
        "#[cfg(any(test, feature = \"testing\"))] fn f() {}",
        "#[cfg_attr(test, derive(Debug))] struct S;",
        "const Q: char = '\"'; #[cfg(test)] fn f() {}",
        "fn f() -> bool { cfg!(debug_assertions) }",
    ] {
        assert!(
            hidden_code(good).is_empty(),
            "refused: {good}: {:?}",
            hidden_code(good)
        );
    }
}

// ---- the trust base hands out nothing aimable ------------------------------------------------------

/// The public items of `jkb-land-trust` that take or hand out a path, a std `Command`, `File` or a
/// descriptor — each a capability someone could aim, and each here for a reason that says why it
/// cannot be. `(file, item, reason)`; an item is `fn`, `Type::method`, `Struct.field` or
/// `Enum::Variant`. Items only a test build has (`test` or `feature = "testing"`) need no entry.
const AIMABLE_ALLOWED: &[(&str, &str, &str)] = &[
    (
        "trust.rs",
        "Trusted::check",
        "the trust check itself: a path it accepts is not agent-writable and lies under a trusted \
         root, and its `Policy` is the image's (private fields, a sealed `Meta`); what can then be \
         read or written there is the runner's uid's, which owns none of it",
    ),
    (
        "trust.rs",
        "Trusted::path",
        "hands back a `Trusted`'s own path, already checked",
    ),
    (
        "trust.rs",
        "RepoFd::worktree",
        "only a worktree the repository registers both ways, opened as the repository is",
    ),
    (
        "trust.rs",
        "RepoFd::path",
        "hands back the repository's own path",
    ),
    (
        "trust.rs",
        "Untrusted.path",
        "an error, naming the path it refused",
    ),
    (
        "jail.rs",
        "installed_bwraps",
        "hands back which of the fixed `BWRAP` paths exist",
    ),
    (
        "jail.rs",
        "image_roots",
        "hands back the image's two constants",
    ),
    (
        "jail.rs",
        "Bind::Tmpfs",
        "an empty tmpfs inside a jail's own mount namespace: it binds nothing of the host, and only \
         this crate's plans build a jail",
    ),
    (
        "jail.rs",
        "Bind::Dir",
        "an empty directory made inside a jail tmpfs: it binds nothing of the host",
    ),
];

/// The banned type names in a public item's signature.
const AIMABLE: &[&str] = &[
    "Path", "PathBuf", "Command", "File", "OwnedFd", "RawFd", "OsStr", "OsString",
];

/// Whether `tokens` names one of [`AIMABLE`] as an identifier, at any depth.
fn aimable(tokens: proc_macro2::TokenStream) -> bool {
    tokens.into_iter().any(|t| match t {
        proc_macro2::TokenTree::Ident(i) => AIMABLE.contains(&i.to_string().as_str()),
        proc_macro2::TokenTree::Group(g) => aimable(g.stream()),
        _ => false,
    })
}

/// Whether `attrs` confine an item to test builds.
fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg")
            && matches!(&a.meta, syn::Meta::List(l) if {
                let s = l.tokens.to_string();
                s == "test" || s.contains("feature = \"testing\"")
            })
    })
}

fn public(v: &syn::Visibility) -> bool {
    matches!(v, syn::Visibility::Public(_))
}

/// Every public item of a file with an aimable signature: `(name, signature)`.
fn aimable_items(file: &syn::File) -> Vec<(String, String)> {
    items_of(&file.items)
}

/// [`aimable_items`] of `items`, and of every public inline module among them — a private module's
/// `pub` items are unnameable outside it unless re-exported, and a re-export (`pub use`) is refused
/// below unless it names a test-only module.
fn items_of(items: &[syn::Item]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for item in items {
        match item {
            syn::Item::Mod(m) if public(&m.vis) && !test_only(&m.attrs) => {
                if let Some((_, inner)) = &m.content {
                    out.extend(items_of(inner));
                }
            }
            syn::Item::Use(u) if public(&u.vis) && !test_only(&u.attrs) => {
                let text = u.tree.to_token_stream().to_string();
                if text.contains("fs_meta") || text.contains("sealed") {
                    out.push(("pub use".to_owned(), text));
                }
            }
            _ => {}
        }
    }
    out.extend(file_items(items));
    out
}

fn file_items(items: &[syn::Item]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut check = |name: String, tokens: proc_macro2::TokenStream| {
        if aimable(tokens.clone()) {
            out.push((name, tokens.to_string()));
        }
    };
    for item in items {
        match item {
            syn::Item::Fn(f) if public(&f.vis) && !test_only(&f.attrs) => {
                check(f.sig.ident.to_string(), f.sig.to_token_stream());
            }
            syn::Item::Struct(s) if public(&s.vis) && !test_only(&s.attrs) => {
                for (n, field) in s.fields.iter().enumerate() {
                    if public(&field.vis) {
                        let name = field
                            .ident
                            .as_ref()
                            .map_or_else(|| n.to_string(), ToString::to_string);
                        check(format!("{}.{name}", s.ident), field.ty.to_token_stream());
                    }
                }
            }
            syn::Item::Enum(e) if public(&e.vis) && !test_only(&e.attrs) => {
                for v in &e.variants {
                    if !test_only(&v.attrs) {
                        check(
                            format!("{}::{}", e.ident, v.ident),
                            v.fields.to_token_stream(),
                        );
                    }
                }
            }
            syn::Item::Impl(i) if i.trait_.is_none() && !test_only(&i.attrs) => {
                let ty = i.self_ty.to_token_stream().to_string();
                for it in &i.items {
                    if let syn::ImplItem::Fn(f) = it {
                        if public(&f.vis) && !test_only(&f.attrs) {
                            check(format!("{ty}::{}", f.sig.ident), f.sig.to_token_stream());
                        }
                    }
                }
            }
            syn::Item::Trait(t) if public(&t.vis) => {
                for it in &t.items {
                    if let syn::TraitItem::Fn(f) = it {
                        check(
                            format!("{}::{}", t.ident, f.sig.ident),
                            f.sig.to_token_stream(),
                        );
                    }
                }
            }
            syn::Item::Type(t) if public(&t.vis) => {
                check(t.ident.to_string(), t.ty.to_token_stream());
            }
            syn::Item::Const(c) if public(&c.vis) => {
                check(c.ident.to_string(), c.ty.to_token_stream());
            }
            syn::Item::Static(s) if public(&s.vis) => {
                check(s.ident.to_string(), s.ty.to_token_stream());
            }
            _ => {}
        }
    }
    out
}

#[test]
fn the_trust_base_hands_out_nothing_aimable() {
    let dir = repo_file("crates/jkb-land-trust/src");
    let mut found = Vec::new();
    let mut used = BTreeSet::new();
    for f in sources(&dir) {
        let rel = f.strip_prefix(&dir).unwrap().display().to_string();
        if rel.contains("tests") {
            continue;
        }
        let file = syn::parse_file(&std::fs::read_to_string(&f).unwrap())
            .unwrap_or_else(|e| panic!("{rel} does not parse: {e}"));
        for (name, sig) in aimable_items(&file) {
            match AIMABLE_ALLOWED
                .iter()
                .find(|(f, i, _)| *f == rel && *i == name)
            {
                Some(&(f, i, _)) => {
                    used.insert((f, i));
                }
                None => found.push(format!("{rel}: {name}: {sig}")),
            }
        }
    }
    assert!(
        found.is_empty(),
        "public items of jkb-land-trust that take a caller's path or hand out a Command, File or \
         descriptor, and are not on AIMABLE_ALLOWED with a reason: {found:#?}"
    );
    let stale: Vec<_> = AIMABLE_ALLOWED
        .iter()
        .filter(|(f, i, _)| !used.contains(&(*f, *i)))
        .collect();
    assert!(
        stale.is_empty(),
        "AIMABLE_ALLOWED names items that are gone: {stale:#?}"
    );
}

#[test]
fn the_aimable_reader_sees_through_what_fooled_the_line_reader() {
    let file = syn::parse_file(
        "const Q: char = '\"'; // \"\n\
         pub fn open(p: &std::path::Path) {}\n\
         pub struct S { pub at: PathBuf, private: File }\n\
         pub enum E { A(std::process::Command), B { fd: OwnedFd } }\n\
         impl S { pub fn file(&self) -> std::fs::File { todo!() } fn hidden(&self, _: &Path) {} }\n\
         #[cfg(feature = \"testing\")] pub fn for_tests(_: &Path) {}",
    )
    .unwrap();
    let names: Vec<String> = aimable_items(&file).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        ["open", "S.at", "E::A", "E::B", "S::file"],
        "{names:?}"
    );
}

/// `cargo tree` of what `cargo install --path crates/jkb-cli` builds: normal dependencies only, with
/// the features each is built with. The `testing` launchers must not be among them — resolver 2 turns
/// a dev-dependency's features on only for the targets that need dev-dependencies (tests), never for
/// a plain build of the binary.
#[test]
fn the_installed_binary_builds_neither_crate_with_testing() {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = std::process::Command::new(cargo)
        .current_dir(repo_file("crates/jkb-cli"))
        .args([
            "tree",
            "--offline",
            "-p",
            "jkb-cli",
            "-e",
            "normal,features",
            "--prefix",
            "none",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "cargo tree: {out:?}");
    let tree = String::from_utf8_lossy(&out.stdout);
    assert!(
        tree.lines().any(|l| l.starts_with("jkb-land-trust ")),
        "the tree names no jkb-land-trust, so it is not the binary's: {tree}"
    );
    let testing: Vec<_> = tree
        .lines()
        .filter(|l| l.starts_with("jkb-land") && l.contains("feature \"testing\""))
        .collect();
    assert!(
        testing.is_empty(),
        "the installed binary would build the land runner with its test launchers: {testing:?}"
    );
    // ...and the reader sees the feature where it is on: jkb-cli's tests.
    let dev =
        std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .current_dir(repo_file("crates/jkb-cli"))
            .args([
                "tree",
                "--offline",
                "-p",
                "jkb-cli",
                "-e",
                "normal,dev,features",
                "--prefix",
                "none",
            ])
            .output()
            .unwrap();
    assert!(
        String::from_utf8_lossy(&dev.stdout)
            .lines()
            .any(|l| l.starts_with("jkb-land") && l.contains("feature \"testing\"")),
        "cargo tree does not show the testing feature even where it is on: the check reads nothing"
    );
}

// ---- no secret or identity input is nameable from the runner ---------------------------------------

/// What a secret or a host-identity input looks like in a name: the container credential, a token or
/// grant, the daemon's address, the namespace marker.
const SECRET_NAMES: &[&str] = &[
    "credential",
    "token",
    "secret",
    "grant",
    "password",
    "marker",
];

/// What one looks like in a constant's value: the credential's directory, the daemon's variables, the
/// marker's path.
const SECRET_VALUES: &[&str] = &[
    ".jkb-container",
    "JKB_REMOTE",
    "JKB_AGENT_TOKEN",
    "JKB_ATTEST",
    "/run/jkb/ns",
];

/// Every public fn, const and static of `items` (and of public inline modules) whose name or value
/// looks like a secret or identity input.
fn secret_items(items: &[syn::Item], out: &mut Vec<String>) {
    // By whole `_`-separated segment (`acl_grants_write` is no grant), or the one two-word name.
    let named = |n: &str| {
        let n = n.to_ascii_lowercase();
        n.contains("daemon_url") || n.split('_').any(|seg| SECRET_NAMES.contains(&seg))
    };
    let valued = |e: &syn::Expr| {
        let t = e.to_token_stream().to_string();
        SECRET_VALUES.iter().any(|s| t.contains(s))
    };
    for item in items {
        match item {
            syn::Item::Fn(f) if public(&f.vis) && named(&f.sig.ident.to_string()) => {
                out.push(format!("fn {}", f.sig.ident));
            }
            syn::Item::Const(c)
                if public(&c.vis) && (named(&c.ident.to_string()) || valued(&c.expr)) =>
            {
                out.push(format!("const {}", c.ident));
            }
            syn::Item::Static(st)
                if public(&st.vis) && (named(&st.ident.to_string()) || valued(&st.expr)) =>
            {
                out.push(format!("static {}", st.ident));
            }
            syn::Item::Impl(i) => {
                for it in &i.items {
                    if let syn::ImplItem::Fn(f) = it {
                        if public(&f.vis) && named(&f.sig.ident.to_string()) {
                            out.push(format!("fn {}", f.sig.ident));
                        }
                    }
                }
            }
            syn::Item::Mod(m) if public(&m.vis) => {
                if let Some((_, inner)) = &m.content {
                    secret_items(inner, out);
                }
            }
            _ => {}
        }
    }
}

/// The class, not the instance: the runner process holds the container credential, the daemon's
/// address and a client built from them, and its environment may hold a token or a grant. None of it
/// is the runner's to name. The trust base exposes no item that reads, names or returns one (a private
/// constant for the credential probe, whose answer is an exit status, is all it keeps); the runner's
/// own sources name none of their values; and reading the environment at all is refused by
/// `clippy.toml` (held above). The binary reads them (`jkb-cli`'s `exec_cli::land_runner`).
#[test]
fn no_secret_or_identity_input_is_nameable_from_the_runner() {
    let mut found = Vec::new();
    for f in sources(&repo_file("crates/jkb-land-trust/src")) {
        if f.to_string_lossy().contains("tests") {
            continue;
        }
        let file = syn::parse_file(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let mut here = Vec::new();
        secret_items(&file.items, &mut here);
        found.extend(here.into_iter().map(|h| format!("{}: {h}", f.display())));
    }
    for f in sources(&repo_file("crates/jkb-land/src")) {
        let text = std::fs::read_to_string(&f).unwrap();
        for v in SECRET_VALUES {
            if text.contains(v) {
                found.push(format!("{} names {v}", f.display()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "a secret or identity input is nameable from the runner: {found:#?}"
    );
}

#[test]
fn the_secret_reader_sees_a_reader_a_constant_and_a_nested_one() {
    let file = syn::parse_file(
        "pub fn read_credential() -> String { String::new() }\n\
         pub const PATH: &str = \"/home/vscode/.jkb-container/credential\";\n\
         const PRIVATE: &str = \"/home/vscode/.jkb-container/credential\";\n\
         pub struct S; impl S { pub fn daemon_url(&self) {} }\n\
         pub mod m { pub static GRANT_TOKEN: &str = \"\"; }\n\
         pub fn harmless() {}",
    )
    .unwrap();
    let mut out = Vec::new();
    secret_items(&file.items, &mut out);
    assert_eq!(
        out,
        [
            "fn read_credential",
            "const PATH",
            "fn daemon_url",
            "static GRANT_TOKEN"
        ],
        "{out:?}"
    );
}

// ---- no global state the runner could set ----------------------------------------------------------

/// A public fn named for setting global state: by whole `_`-separated segment.
const INSTALLER_NAMES: &[&str] = &[
    "install", "set", "register", "init", "global", "override", "replace", "swap",
];

/// The std calls that change the whole process: only a fn that takes the binary's `Host` may make one.
const PROCESS_WIDE: &[&str] = &[
    "set_var",
    "remove_var",
    "set_current_dir",
    "set_hook",
    "set_umask",
];

/// What [`global_state`] finds in one file of the trust base.
#[derive(Default)]
struct GlobalState {
    found: Vec<String>,
    /// The signature of the fn being walked, and whether it is test-only.
    in_fn: Vec<(String, String)>,
}

impl GlobalState {
    fn enter_fn(&mut self, vis: &syn::Visibility, sig: &syn::Signature) {
        let name = sig.ident.to_string();
        let sig_text = sig.to_token_stream().to_string();
        if public(vis) {
            let lower = name.to_ascii_lowercase();
            if lower.split('_').any(|seg| INSTALLER_NAMES.contains(&seg)) {
                self.found
                    .push(format!("pub fn {name}: named to set global state"));
            }
            let out = sig.output.to_token_stream().to_string();
            if out
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| w == "Host")
            {
                self.found.push(format!("pub fn {name}: hands out a Host"));
            }
        }
        self.in_fn.push((name, sig_text));
    }
}

impl<'ast> syn::visit::Visit<'ast> for GlobalState {
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        if test_only(&f.attrs) {
            return;
        }
        self.enter_fn(&f.vis, &f.sig);
        syn::visit::visit_item_fn(self, f);
        self.in_fn.pop();
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if test_only(&f.attrs) {
            return;
        }
        self.enter_fn(&f.vis, &f.sig);
        syn::visit::visit_impl_item_fn(self, f);
        self.in_fn.pop();
    }
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if !test_only(&m.attrs) {
            syn::visit::visit_item_mod(self, m);
        }
    }
    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if !test_only(&i.attrs) {
            syn::visit::visit_item_impl(self, i);
        }
    }
    fn visit_item_static(&mut self, st: &'ast syn::ItemStatic) {
        if !test_only(&st.attrs) {
            self.found.push(format!("static {}", st.ident));
        }
    }
    fn visit_item_macro(&mut self, m: &'ast syn::ItemMacro) {
        if !test_only(&m.attrs) {
            syn::visit::visit_item_macro(self, m);
        }
    }
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if m.path
            .segments
            .last()
            .is_some_and(|s| s.ident == "thread_local")
        {
            self.found.push("thread_local!".to_owned());
        }
        syn::visit::visit_macro(self, m);
    }
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        if public(&u.vis)
            && u.tree
                .to_token_stream()
                .to_string()
                .contains("jkb_land_host")
        {
            self.found.push(format!(
                "pub use {}: re-exports the host's crate",
                u.tree.to_token_stream()
            ));
        }
    }
    fn visit_path(&mut self, p: &'ast syn::Path) {
        if let Some(last) = p.segments.last() {
            let name = last.ident.to_string();
            if PROCESS_WIDE.contains(&name.as_str()) {
                let takes_host = self.in_fn.last().is_some_and(|(_, sig)| {
                    sig.split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|w| w == "Host")
                });
                if !takes_host {
                    let within = self.in_fn.last().map_or("<item>", |(n, _)| n.as_str());
                    self.found.push(format!(
                        "{within} calls {name} without taking the binary's Host"
                    ));
                }
            }
        }
        syn::visit::visit_path(self, p);
    }
}

/// What of one trust-base source sets global state the runner could reach.
fn global_state(source: &str) -> Vec<String> {
    let file = syn::parse_file(source).unwrap();
    let mut v = GlobalState::default();
    syn::visit::Visit::visit_file(&mut v, &file);
    v.found
}

/// The class behind `install_admissions` and `read_credential`: a public item of the trust base that
/// only the binary should call is one the runner can call. So the trust base holds no global state at
/// all — the admissions lookup and the `Host` token live in `jkb-land-host`, which the runner does not
/// depend on — and its one process-wide change, the hardened environment, takes the `Host`.
#[test]
fn the_trust_base_keeps_no_global_state_the_runner_could_set() {
    let dir = repo_file("crates/jkb-land-trust/src");
    let mut found = Vec::new();
    for f in sources(&dir) {
        let rel = f.strip_prefix(&dir).unwrap().display().to_string();
        if rel.contains("tests") {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        found.extend(
            global_state(&text)
                .into_iter()
                .map(|g| format!("{rel}: {g}")),
        );
    }
    assert!(
        found.is_empty(),
        "the trust base keeps global state the runner could set: {found:#?}"
    );
}

#[test]
fn the_global_state_reader_sees_each_shape() {
    let found = global_state(
        "pub fn install_admissions(_: u8) {}\n\
         static ADMISSIONS: u8 = 0;\n\
         thread_local! { static T: u8 = 0; }\n\
         pub use jkb_land_host::Host;\n\
         pub struct S; impl S { pub fn set_lookup(&self) {} pub fn token() -> Host { todo!() } }\n\
         fn sneaky() { std::env::set_var(\"PATH\", \"/x\"); }\n\
         pub fn harden(_h: &Host) { std::env::set_var(\"PATH\", \"/x\"); }\n\
         fn nested() { static INNER: u8 = 0; thread_local! { static U: u8 = 0; } }\n\
         #[cfg(test)] fn test_set() { std::env::set_var(\"A\", \"b\"); }\n\
         pub fn installed_bwraps() {}",
    );
    assert_eq!(
        found,
        [
            "pub fn install_admissions: named to set global state",
            "static ADMISSIONS",
            "thread_local!",
            "pub use jkb_land_host :: Host: re-exports the host's crate",
            "pub fn set_lookup: named to set global state",
            "pub fn token: hands out a Host",
            "sneaky calls set_var without taking the binary's Host",
            "static INNER",
            "thread_local!",
        ],
        "{found:#?}"
    );
}
