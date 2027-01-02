#!/usr/bin/env python3
"""What each workspace crate's Rust reads outside its own directory, and every form that reaches
the repository root some other way.

Usage: crate-reads.py <repo root> <scanner crates, space-separated> <exempt crates, space-separated>

Prints one line per finding, tab-separated:
  read     <crate> <path>     <path> is read: relative to the root, a directory ending in `/`
  refused  <crate> <file>: <why>

dev-scripts.test.sh case22 runs it: every `read` must be declared in crates/fast-tier-inputs, and
any `refused` fails the case. A crate reaches a file outside its directory in exactly these forms:

  include!/include_str!/include_bytes! of a `../`  resolved against the file's directory (a
  literal, or a concat! of literals)
  repo_file("<path>")                              <path> relative to the repository root
  crates_scan()                                    crates/ itself, in a crate that scans every
                                                   crate (lib.sh's _GATE_SCANS_EVERY_CRATE)
  git_checkout()                                   the crate's directory, to run git in

each helper defined in its one canonical body (`fn repo_file(path: &str) -> PathBuf {
manifest_dir().join("../..").join(path) }` and so on), and `manifest_dir()` defined only as the
run-time CARGO_MANIFEST_DIR. Refused anywhere else: a helper's name used other than in its
canonical definition or a direct call `name(` (an alias, a `use … as`, a function value); a `..`
literal building a path (`.join("..")`, `.join("../x")`, `Path::new("..")`, ...) or bound to a
`const`/`static`/`let`; `.parent()`, `.ancestors()`, `.pop()` or `ParentDir` in a statement that
names a helper or CARGO_MANIFEST_DIR; a bare `manifest_dir()` that is not joined to a literal; a
`"CARGO_MANIFEST_DIR"` string literal anywhere outside `fn manifest_dir()`; a helper defined any
other way; `repo_file` called with anything but a literal; an include*! of anything but a literal
or a concat! of literals; and any `../` literal that climbs above the repository root. A line whose
`//` comment carries `fast-tier-inputs: <reason>` may build a `..` path from a base that is no
crate's, never on a line naming a helper. Any other `../` literal is data, and is counted as a read
of the path it names from the crate's directory, which `cargo test` makes the working directory;
one that names the repository root or crates/ itself (`"../.."`, `"../../crates/"`, `"../../."`)
is refused unless its line is marked, since it is a base a path is built from out of sight. A
literal is a `../` literal after any leading `./` segments are dropped: `"./../.."` is `"../.."`.

What this cannot see, and so does not claim: a path built from `std::env::current_dir()` (the
crate's directory under `cargo test`), from `file!()`, or from `git rev-parse --show-toplevel`; an
environment variable name built up at run time (`format!("{}_{}", "CARGO", "MANIFEST_DIR")`); a
bare `".."`, which stays data (it is every comparison against a parent component), so
`std::fs::read_dir("..")` reaching the sibling crates is not seen; and a climb taken in a later
statement on a value an earlier one bound.

An exempt crate (operator-gated Rust that is not edited here) is read the older way: each `../`
literal against its manifest directory (include_* against its file), and every literal naming a
top-level entry in a file that resolves the root itself. Its reads must still be declared.
"""
import os
import re
import subprocess
import sys


RAW = re.compile(r'b?r(#*)"')
CHAR = re.compile(r"'(\\.|\\u\{[0-9a-fA-F]+\}|[^\\'])'")


def lex(src):
    """`src` with every comment blanked and every string literal replaced by `"\0<n>"`, and the
    literals' values."""
    out, lits, i, n = [], [], 0, len(src)
    while i < n:
        c = src[i]
        if src.startswith("//", i):
            j = src.find("\n", i)
            i = n if j < 0 else j
            continue
        if src.startswith("/*", i):
            start, depth, i = i, 1, i + 2
            while i < n and depth:
                if src.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif src.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
            out.append(" " + "\n" * src.count("\n", start, i))
            continue
        m = RAW.match(src, i)
        if m and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            close = '"' + m.group(1)
            j = src.find(close, m.end())
            j = n if j < 0 else j
            lits.append(src[m.end():j])
            out.append('"\0%d"' % (len(lits) - 1) + "\n" * lits[-1].count("\n"))
            i = j + len(close)
            continue
        if c == '"' or (c == "b" and src.startswith('b"', i)):
            start = i
            i += 2 if c == "b" else 1
            buf = []
            while i < n and src[i] != '"':
                if src[i] == "\\" and i + 1 < n:
                    nxt = src[i + 1]
                    if nxt == "\n":
                        # A continuation: the newline and the next line's leading whitespace
                        # are not part of the value.
                        i += 2
                        while i < n and src[i] in " \t\r\n":
                            i += 1
                        continue
                    buf.append({"n": "\n", "t": "\t", "\\": "\\", '"': '"', "0": "\0"}.get(nxt, "\\" + nxt))
                    i += 2
                    continue
                buf.append(src[i])
                i += 1
            lits.append("".join(buf))
            out.append('"\0%d"' % (len(lits) - 1) + "\n" * src.count("\n", start, i))
            i += 1
            continue
        if c == "'":
            m = CHAR.match(src, i)
            if m:
                out.append("' '")
                i = m.end()
                continue
        out.append(c)
        i += 1
    return "".join(out), lits


LIT = r'"\0(\d+)"'


def norm(path):
    """`path` with `.` and `..` resolved, or None when it climbs above its start."""
    parts = []
    for p in path.split("/"):
        if p in ("", "."):
            continue
        if p == "..":
            if not parts:
                return None
            parts.pop()
        else:
            parts.append(p)
    return "/".join(parts)


def climbs(v):
    """Whether the literal `v` starts by climbing out of its directory: `..` or `../`, after any
    leading `./` segments (`"./../.."` is `"../.."`, which norm() resolves the same way)."""
    v = re.sub(r"^(?:\./+)+", "", v)
    return v == ".." or v.startswith("../")


def body_of(code, start):
    """The text between the `{` at or after `start` and its matching `}`, and the end."""
    i = code.find("{", start)
    if i < 0:
        return "", start
    depth, j = 0, i
    while j < len(code):
        if code[j] == "{":
            depth += 1
        elif code[j] == "}":
            depth -= 1
            if depth == 0:
                return code[i + 1:j], j + 1
        j += 1
    return code[i + 1:], len(code)


def squash(s):
    return re.sub(r"\s+", "", s)


PREFIX = r"(?:crate::|super::)?"
CANON = {
    "manifest_dir": (r"\(\)->(?:std::path::)?PathBuf$",
                     r"^(?:std::path::)?PathBuf::from\(std::env::var_os\(" + LIT + r"\)\.expect\(" + LIT + r"\),?\)$",
                     lambda g, lits: lits[int(g[0])] == "CARGO_MANIFEST_DIR"),
    "repo_file": (r"\(path:&str\)->(?:std::path::)?PathBuf$",
                  r"^" + PREFIX + r"manifest_dir\(\)\.join\(" + LIT + r"\)\.join\(path\)$",
                  lambda g, lits: lits[int(g[0])] == "../.."),
    "crates_scan": (r"\(\)->(?:std::path::)?PathBuf$",
                    r"^" + PREFIX + r"manifest_dir\(\)\.join\(" + LIT + r"\)$",
                    lambda g, lits: lits[int(g[0])] == ".."),
    "git_checkout": (r"\(\)->(?:std::path::)?PathBuf$",
                     r"^" + PREFIX + r"manifest_dir\(\)$",
                     lambda g, lits: True),
}
HELPER_CALL = r"\b(?:manifest_dir|crates_scan|git_checkout)\(\)|\brepo_file\(|CARGO_MANIFEST_DIR"


class Crate:
    def __init__(self, root, dirname, entries, scanners):
        self.root, self.dir, self.entries, self.scanners = root, "crates/" + dirname, entries, scanners
        self.dirname = dirname
        self.name = dirname
        try:
            with open(os.path.join(root, self.dir, "Cargo.toml")) as f:
                m = re.search(r'^name\s*=\s*"([^"]+)"', f.read(), re.M)
                if m:
                    self.name = m.group(1)
        except OSError:
            pass
        self.reads, self.refused, self.defines_scan = set(), [], False

    def add_read(self, path, is_dir=False, named=False):
        """Record a read of `path` (relative to the root) when it lies outside this crate. A bare
        `crates` is a read of every crate only when a `repo_file` names it (`named`): as data it
        is the `..` of a comparison."""
        if path is None or path == "" or (path == "crates" and not named):
            return
        top = path.split("/")[0]
        if top == "crates":
            # A crate that scans every crate is tested on every change already.
            if self.name in self.scanners:
                return
            parts = path.split("/")
            if len(parts) > 1 and (parts[1] == self.dirname
                                   or not os.path.isdir(os.path.join(self.root, "crates", parts[1]))):
                return
        elif top not in self.entries:
            return
        if is_dir or os.path.isdir(os.path.join(self.root, path)):
            path = path.rstrip("/") + "/"
        self.reads.add(path)

    def refuse(self, rel, why):
        self.refused.append("%s: %s" % (rel, why))


def read_path(lit):
    """What a root-relative literal names: up to the first character no path holds, the directory
    before a `{` or `*`."""
    m = re.match(r"[A-Za-z0-9_./-]*", lit)
    t = m.group(0)
    cut = lit[len(t):len(t) + 1]
    if cut in ("{", "*"):
        t = t[: t.rfind("/") + 1] if "/" in t else ""
        return norm(t), True
    return norm(t), t.endswith("/")


MARKER = "fast-tier-inputs:"


def scan_file(crate, path, code, lits, raw):
    rel = os.path.relpath(path, crate.root)
    fdir = os.path.dirname(rel)
    used = set()
    lines = code.split("\n")
    # A line whose comment carries the marker and a reason builds a `..` path on purpose, from a
    # base that is no crate directory (a temporary one, in a traversal test).
    marked = set()
    for n, line in enumerate(raw.split("\n")):
        at = line.find("//")
        if at < 0 or MARKER not in line[at:]:
            continue
        if not line[at:].split(MARKER, 1)[1].strip():
            crate.refuse(rel, "line %d: a `%s` marker gives no reason" % (n + 1, MARKER))
        elif n < len(lines) and re.search(HELPER_CALL, lines[n]):
            crate.refuse(rel, "line %d: a `%s` marker on a line that names a crate or "
                              "repository path" % (n + 1, MARKER))
        else:
            marked.add(n)

    # The helper definitions: canonical, then blanked out of what the other checks read.
    for m in list(re.finditer(r"\bfn\s+(manifest_dir|repo_file|crates_scan|git_checkout)\b", code)):
        name = m.group(1)
        sig = squash(code[m.end():code.find("{", m.end())])
        body, end = body_of(code, m.end())
        sig_re, body_re, check = CANON[name]
        bm = re.match(body_re, squash(body))
        if not re.search(sig_re, sig) or not bm or not check(bm.groups(), lits):
            crate.refuse(rel, "`fn %s` is not its canonical definition, so what it reaches is not "
                              "known" % name)
        if name == "crates_scan":
            crate.defines_scan = True
            if crate.name not in crate.scanners:
                crate.refuse(rel, "defines crates_scan(), but is not in _GATE_SCANS_EVERY_CRATE")
        for g in re.findall(LIT, body):
            used.add(int(g))
        code = code[: m.start()] + re.sub(r"[^\n]", " ", code[m.start():end]) + code[end:]

    # A helper's name is followed by a direct call, or it is an alias or a function value whose
    # use this cannot follow. (The canonical definitions are blanked above.)
    for m in re.finditer(r"\b(manifest_dir|repo_file|crates_scan|git_checkout)\b", code):
        if not re.match(r"\s*\(", code[m.end():m.end() + 20]):
            crate.refuse(rel, "names %s other than in a direct call `%s(`: an alias or a function "
                              "value hides what it reaches" % (m.group(1), m.group(1)))

    # No CARGO_MANIFEST_DIR literal outside fn manifest_dir(): a const or a variable holding the
    # name would read the crate directory out of sight.
    for k, v in enumerate(lits):
        if v.strip() == "CARGO_MANIFEST_DIR" and k not in used:
            crate.refuse(rel, "names CARGO_MANIFEST_DIR outside fn manifest_dir()")

    # Compile-time reads: include!/include_str!/include_bytes! (a literal, or a concat! of
    # literals) and a module's #[path], against the file.
    for m in re.finditer(r"\binclude(?:_str|_bytes)?!\s*\(\s*|#\[\s*path\s*=\s*", code):
        rest = code[m.end():]
        one = re.match(LIT, rest)
        cat = re.match(r"concat!\s*\(\s*((?:" + LIT + r"\s*,?\s*)+)\)", rest)
        if one:
            ks = [int(one.group(1))]
        elif cat:
            ks = [int(g) for g in re.findall(LIT, cat.group(1))]
        else:
            crate.refuse(rel, "includes something other than a literal or a concat! of literals")
            continue
        used.update(ks)
        v = "".join(lits[k] for k in ks)
        p = norm(fdir + "/" + v)
        if p is None:
            crate.refuse(rel, "includes %r, which climbs above the repository root" % v)
            continue
        crate.add_read(p)

    for m in re.finditer(r"\brepo_file\s*\(\s*(" + LIT + r")?", code):
        if not m.group(1):
            crate.refuse(rel, "repo_file() called with something other than a string literal")
            continue
        k = int(m.group(2))
        used.add(k)
        p, is_dir = read_path(lits[k])
        if not p:
            crate.refuse(rel, "repo_file(%r) names no path in the repository" % lits[k])
            continue
        crate.add_read(p, is_dir, named=True)

    for m in re.finditer(r"(?:\bvar_os|\bvar|\benv!|\boption_env!)\s*\(\s*" + LIT, code):
        if lits[int(m.group(1))] == "CARGO_MANIFEST_DIR":
            crate.refuse(rel, "reads CARGO_MANIFEST_DIR outside fn manifest_dir()")

    for m in re.finditer(r"\bmanifest_dir\(\)", code):
        if not re.match(r"\s*\.join\(\s*" + LIT, code[m.end():m.end() + 40]):
            crate.refuse(rel, "uses manifest_dir() other than joined to a string literal: name "
                              "the use (git_checkout(), crates_scan()) or read through repo_file()")

    for stmt in code.split(";"):
        if not re.search(HELPER_CALL, stmt):
            continue
        if re.search(r"\.(?:parent|ancestors|pop)\s*\(\s*\)|\bParentDir\b", stmt):
            crate.refuse(rel, "climbs with .parent()/.ancestors()/.pop()/ParentDir from a crate "
                              "directory: read through repo_file() instead")

    for m in re.finditer(LIT, code):
        k = int(m.group(1))
        v = lits[k]
        if k in used or not climbs(v):
            continue
        before = code[max(0, m.start() - 40):m.start()]
        line = code.count("\n", 0, m.start())
        if line in marked:
            pass
        elif re.search(r"(?:\.join|::new|::from|\.push|\.with_file_name|\.set_file_name)\s*\(\s*&?\s*$",
                     before):
            crate.refuse(rel, "builds a path from the literal %r: read through repo_file()" % v)
            continue
        elif re.search(r"(?:\bconst|\bstatic|\blet)\b[^;=]*=\s*&?\s*$", before):
            crate.refuse(rel, "binds the literal %r, which can build a path out of sight" % v)
            continue
        # Data, or a path read relative to the working directory, which `cargo test` sets to the
        # crate's: a read of what it names from there. One that climbs above the root is no path
        # in the repository, and nothing a change can name: refused rather than dropped.
        p = norm(crate.dir + "/" + v)
        if p is None:
            crate.refuse(rel, "the literal %r climbs above the repository root" % v)
            continue
        # One naming the root or crates/ itself is a base a path is built from at run time
        # (`current_dir("../..")`, `git -C ../..`), which names no file a change could: refused,
        # unless its line is marked. A bare `..` is the crates directory as data (a comparison).
        if v != ".." and p in ("", "crates") and line not in marked:
            crate.refuse(rel, "the literal %r names the repository root or crates/ itself, a base "
                              "this cannot follow: read through repo_file()" % v)
            continue
        crate.add_read(p)


def scan_exempt(crate, path, code, lits):
    rel = os.path.relpath(path, crate.root)
    fdir = os.path.dirname(rel)
    root_reader = False
    for m in re.finditer(r"(\binclude_(?:str|bytes)!\s*\(\s*)?" + LIT, code):
        v = lits[int(m.group(2))]
        if not climbs(v):
            continue
        base = fdir if m.group(1) else crate.dir
        p = norm(base + "/" + v)
        if p == "":
            root_reader = True
        else:
            crate.add_read(p)
    if root_reader:
        for v in lits:
            if v.split("/")[0] in crate.entries:
                p, is_dir = read_path(v)
                crate.add_read(p, is_dir)


def top_entries(root):
    """The root's top-level entries a change can name, less crates/ and .git. In a git work tree
    whose top is `root`, those holding a tracked file or an untracked one the repository does not
    ignore: an ignored entry is never in a diff, so nothing the fast tier selects from, and counting
    it made the check depend on the machine. A default cargo build leaves an ignored `target/` at
    the root (CI's checkout; the dev container builds outside the checkout), and the exempt crate's
    `at("target")` then read as a read of it. Anywhere else (the planted workspaces of
    dev-scripts.test.sh case22, no repository of their own), every entry on disk."""
    on_disk = {e for e in os.listdir(root) if e not in ("crates", ".git")}
    git = ["git", "-C", root]
    try:
        top = subprocess.run(git + ["rev-parse", "--show-toplevel"], capture_output=True,
                             text=True, check=True).stdout.strip()
        if os.path.realpath(top) != os.path.realpath(root):
            return on_disk
        listed = subprocess.run(git + ["ls-files", "-z", "--cached", "--others",
                                       "--exclude-standard"],
                                capture_output=True, check=True).stdout
    except (OSError, subprocess.CalledProcessError):
        return on_disk
    named = {p.split(b"/")[0].decode("utf-8", "replace") for p in listed.split(b"\0") if p}
    return on_disk & named


def main():
    root, scanners, exempt = sys.argv[1], set(sys.argv[2].split()), set(sys.argv[3].split())
    entries = top_entries(root)
    for dirname in sorted(os.listdir(os.path.join(root, "crates"))):
        cdir = os.path.join(root, "crates", dirname)
        if not os.path.isfile(os.path.join(cdir, "Cargo.toml")):
            continue
        crate = Crate(root, dirname, entries, scanners)
        for base, dirs, files in os.walk(cdir):
            dirs[:] = sorted(d for d in dirs if d != "target")
            for f in sorted(files):
                if not f.endswith(".rs"):
                    continue
                path = os.path.join(base, f)
                with open(path, encoding="utf-8", errors="replace") as fh:
                    raw = fh.read()
                code, lits = lex(raw)
                if crate.name in exempt:
                    scan_exempt(crate, path, code, lits)
                else:
                    scan_file(crate, path, code, lits, raw)
        if crate.name in scanners and not crate.defines_scan and crate.name not in exempt:
            crate.refused.append("is in _GATE_SCANS_EVERY_CRATE but defines no crates_scan()")
        for r in sorted(crate.reads):
            print("read\t%s\t%s" % (crate.name, r))
        for r in crate.refused:
            print("refused\t%s\t%s" % (crate.name, r))


if __name__ == "__main__":
    main()
