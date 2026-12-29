//! The attest hook's refusal of the two worktree operations that have cost this repository work,
//! in any agent's own Bash command (the main agent's included):
//!
//! - **`git … worktree prune`** drops the registration of every worktree the side running it cannot
//!   see — the container's from the host, the host's from the container. Measured: 88 entries pruned
//!   where 11 were meant, and a live worktree broken. The rule is core's
//!   ([`jkb_core::exec::runs_worktree_prune`]), the one `exec.request` holds a host run to.
//! - **`git … worktree add /tmp/…`**: `/tmp` dies with the container, taking the worktree with it.
//!
//! In the attest hook because that is the managed `PreToolUse` Bash hook: a project setting cannot
//! drop it, and it runs the pinned, root-owned binary rather than a script the sandbox can rewrite.
//! FAILS OPEN, as the hook does: it is defense in depth on every Bash call, and the closed guard for
//! a host run is the op's own refusal.
//!
//! ## The shell reader
//!
//! Both rules judge argvs, so the line is first read into every command bash could run
//! ([`commands`]). The reader is a deny-side model: where it cannot tell what bash does it reads
//! more commands, never fewer, because a missed command is a prune that runs and an extra one is
//! one refused line. So, unlike the attest hook's approver (which refuses whatever it cannot
//! model), it reads everything:
//!
//! - quotes as bash removes them: `'…'` literally, `"…"` with its backslash escapes, `$'…'` with
//!   its, and a backslash outside them escaping the next character;
//! - a substitution (`$(…)`, `$((…))`, `` `…` ``) or a parameter (`${…}`) as part of the word it
//!   is in, quoted or not, so `git -C $(pwd) worktree prune` keeps `$(pwd)` as `-C`'s value — and
//!   the text inside it is read again as commands of its own, so a prune inside is still seen;
//! - only a bare `;`, `&`, `|`, `(`, `)` or newline as the end of a command, and `{` or `}` only
//!   as a word of their own at a command's start, as bash's reserved words;
//! - a comment (`#` at a word's start) to its newline, its text still split into words and judged,
//!   but with no quote, substitution or here-doc in it, so an apostrophe there opens nothing;
//! - a here-document's body, from the newline that ends its operator's line to the first line
//!   that is exactly its delimiter (leading tabs stripped for `<<-`), as code — except under the
//!   one exemption below.
//!
//! **The here-doc exemption** is its one deliberate relaxation, for the false refusal of writing a
//! document or a commit message that mentions a prune. A body is not read as code when its
//! operator's line is a single simple command of the hook's own line (no `;`, `&`, `|`, `(`, `)`,
//! `{`, `}` and no substitution or parameter on it, no leading assignment), nothing runs on a line
//! before it (which could redefine its program: `cat() { bash; }`), its program is the bare name
//! `cat`, `tee` or `jkb` (not `./cat` or a path), or `git commit`/`tag`/`notes` reading its message
//! with `-F -` and no global option (`-C <repo>` brings a config that could alias it, `-c` defines
//! one), and its delimiter is a plain word: then a quoted delimiter's body is skipped, and an
//! unquoted one's is read for its substitutions only, which bash runs. Everything else — a pipe to
//! `bash`, a `bash`/`sh -s`/`python3 -` head, a process substitution, a body inside a substitution —
//! reads as code, and so does every line after the terminator. An unquoted body's terminator is
//! matched after joining backslash-newlines, as bash and zsh do. A real bash and a real zsh pin it
//! (`run_through_bash_no_allowed_line_runs_a_refused_git`).
//!
//! Past [`MAX_DEPTH`] nested readings the rest of the text is not read but refused if it names
//! `worktree` at all: no real line nests that deep, and a stack overflow would abort the hook,
//! which then fails open.

use jkb_core::exec::{reached, Reached};
use serde_json::{json, Value};

/// How many substitutions, parameters, here-doc bodies and shell scripts may nest inside each
/// other before the reader stops reading ([the module doc](self)).
const MAX_DEPTH: usize = 32;

/// A line read into commands, and whether some of it nested past [`MAX_DEPTH`] and names
/// `worktree`, so cannot be judged.
#[derive(Default)]
struct Lexed {
    commands: Vec<Vec<String>>,
    too_deep: bool,
}

/// What a reading of text ends at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The end of the text: a line, a script, a backtick's text, a here-doc body.
    List,
    /// The `)` that closes a `$(`; `arith` for a `$((`, where `<<` is a shift and `#` a base.
    Subst { arith: bool },
    /// The `}` that closes a `${`.
    Param,
}

/// A here-doc whose body follows the line its operator is on.
struct Heredoc {
    delim: String,
    strip_tabs: bool,
    /// Any quote or backslash in the delimiter: bash then expands nothing in the body.
    quoted: bool,
    /// The delimiter is a plain word (`[A-Za-z0-9_.-]+`), so where its body ends is not in doubt.
    plain: bool,
}

/// The command being read: its finished words, and the word in progress.
#[derive(Default)]
struct Cmd {
    words: Vec<String>,
    word: Option<String>,
}

impl Cmd {
    fn part(&mut self) -> &mut String {
        self.word.get_or_insert_with(String::new)
    }

    fn break_word(&mut self) {
        self.words.extend(self.word.take());
    }

    fn at_start(&self) -> bool {
        self.word.is_none() && self.words.is_empty()
    }

    /// End the command, keeping it (its leading `NAME=value` assignments and reserved words
    /// dropped, [`push_command`]) when it has a word left, and return its words as written.
    ///
    /// A `{` or `}` word anywhere in it can start a command bash runs (`function f { …; }`,
    /// `coproc N { …; }`), so the words after each are kept as a command too. The whole is kept
    /// as well: past a command's start bash reads a brace as a plain word, and
    /// `git -C } worktree prune` runs a prune in the directory `}`.
    fn end(&mut self, out: &mut Lexed) -> Vec<String> {
        self.break_word();
        let raw = std::mem::take(&mut self.words);
        push_command(&raw, out);
        for (k, w) in raw.iter().enumerate() {
            if w == "{" || w == "}" {
                push_command(&raw[k + 1..], out);
            }
        }
        raw
    }
}

/// Keep `words` as a command, its prefixes ([`is_prefix`]) dropped, when a word is left. After
/// `time`, its `-p`; after `function`, the function's name; after `coproc`, a name followed by
/// `{`.
fn push_command(words: &[String], out: &mut Lexed) {
    let mut first = 0;
    while let Some(w) = words.get(first) {
        if !is_prefix(w) {
            break;
        }
        first += 1;
        let next = words.get(first).map(String::as_str);
        let named = match w.as_str() {
            "time" => next == Some("-p"),
            "function" => next.is_some(),
            "coproc" => words.get(first + 1).is_some_and(|b| b == "{"),
            _ => false,
        };
        if named {
            first += 1;
        }
    }
    if first < words.len() {
        out.commands.push(words[first..].to_vec());
    }
}

/// The commands of a shell line bash could run, each as its words with quotes removed and leading
/// `NAME=value` assignments dropped, substitutions kept verbatim in their words and their own
/// commands listed too ([the module doc](self)). It over-reads: a word it splits wrongly makes it
/// refuse or allow one line, never run anything.
#[cfg(test)]
pub(crate) fn commands(line: &str) -> Vec<Vec<String>> {
    lexed(line, 0).commands
}

/// [`commands`], with whether the reading went too deep, starting `depth` readings in.
fn lexed(line: &str, depth: usize) -> Lexed {
    let src: Vec<char> = line.chars().collect();
    let mut out = Lexed::default();
    lex(&src, 0, Mode::List, depth, &mut out);
    out
}

/// Read `src` from `i` as a command list until `mode`'s end, appending every command to `out`,
/// and return the index just past that end (`src.len()` when the text ends first).
fn lex(src: &[char], mut i: usize, mode: Mode, depth: usize, out: &mut Lexed) -> usize {
    if depth > MAX_DEPTH {
        if names_worktree(src.get(i..).unwrap_or_default()) {
            out.too_deep = true;
        }
        return src.len();
    }
    let top = depth == 0 && mode == Mode::List;
    // Where `<<` is a here-doc: not in a `${…}` or a `$((…))`, where it is an operator. A body
    // left unread there is read as code instead, the over-reading direction.
    let heredocs = matches!(mode, Mode::List | Mode::Subst { arith: false });
    let mut cmd = Cmd::default();
    let mut parens = 0_usize;
    let mut braces = 0_usize;
    let mut pending: Vec<Heredoc> = Vec::new();
    // Whether this line is more than one simple command, and whether any line before it ran
    // anything (a function `cat() { bash; }`, a `PATH=…`, a `git config alias.…` would change
    // what the head runs), for the here-doc exemption. A comment-only line runs nothing.
    let mut complex = false;
    let mut ran_before = false;
    while let Some(&c) = src.get(i) {
        match c {
            '\'' | '"' | '\\' | '`' | '$' => {
                i = word_part(src, i, depth, out, cmd.part(), &mut complex);
            }
            '{' | '}' if mode == Mode::Param => {
                if c == '}' {
                    if braces == 0 {
                        cmd.end(out);
                        return i + 1;
                    }
                    braces -= 1;
                } else {
                    braces += 1;
                }
                cmd.part().push(c);
                i += 1;
            }
            // Not in a `${…}`, where `#` is an operator. In a `$((…))` it is one only mid-word
            // (`16#ff`): at a word's start the text is not arithmetic, and bash reads it as a
            // subshell, where it is a comment.
            '#' if mode != Mode::Param && cmd.word.is_none() => i = comment(src, i + 1, out),
            '\n' => {
                let raw = cmd.end(out);
                i += 1;
                if !pending.is_empty() {
                    let exempt = top && !complex && !ran_before && heredoc_exempt(&raw);
                    for h in pending.drain(..) {
                        i = body(src, i, &h, exempt, depth, out);
                    }
                }
                ran_before |= complex || !raw.is_empty();
                complex = false;
            }
            '&' if src.get(i + 1) == Some(&'>') => {
                // `&>`, `&>>`: a redirection, not a separator.
                cmd.break_word();
                cmd.part().push('&');
                i = redirection(src, i + 1, &mut cmd);
            }
            ';' | '&' | '|' | '(' => {
                complex = true;
                cmd.end(out);
                if c == '(' && matches!(mode, Mode::Subst { .. }) {
                    parens += 1;
                }
                i += 1;
            }
            ')' => {
                complex = true;
                cmd.end(out);
                i += 1;
                if matches!(mode, Mode::Subst { .. }) {
                    if parens == 0 {
                        return i;
                    }
                    parens -= 1;
                }
            }
            '{' | '}' if cmd.at_start() && delimits(src.get(i + 1)) => {
                complex = true;
                cmd.end(out);
                i += 1;
            }
            '<' if heredocs && src.get(i + 1) == Some(&'<') && src.get(i + 2) != Some(&'<') => {
                cmd.break_word();
                i = heredoc_operator(src, i + 2, &mut pending);
            }
            '<' | '>' => {
                cmd.break_word();
                i = redirection(src, i, &mut cmd);
            }
            c if c.is_whitespace() => {
                cmd.break_word();
                i += 1;
            }
            c => {
                cmd.part().push(c);
                i += 1;
            }
        }
    }
    cmd.end(out);
    src.len()
}

/// The word part starting at `i` with a quote, a backslash, a backtick or a `$`, pushed onto
/// `word` (substitutions verbatim, their text read as commands); returns the index past it. Sets
/// `complex` on a substitution or parameter.
fn word_part(
    src: &[char],
    i: usize,
    depth: usize,
    out: &mut Lexed,
    word: &mut String,
    complex: &mut bool,
) -> usize {
    match (src[i], src.get(i + 1)) {
        ('\'', _) => single(src, i + 1, word),
        ('"', _) => dq(src, i + 1, true, depth, out, word, complex),
        ('\\', next) => {
            if let Some(&n) = next.filter(|n| **n != '\n') {
                word.push(n);
            }
            i + 2
        }
        ('`', _) => {
            *complex = true;
            backtick(src, i, false, depth, out, word)
        }
        ('$', Some('(' | '{')) => {
            *complex = true;
            let end = substitution(src, i, depth, out);
            word.extend(&src[i..end]);
            end
        }
        ('$', Some('\'')) => ansi_c(src, i + 2, word),
        ('$', Some('"')) => dq(src, i + 2, true, depth, out, word, complex),
        (c, _) => {
            word.push(c);
            i + 1
        }
    }
}

/// Whether a `{` or `}` followed by `next` stands as a word of its own.
fn delimits(next: Option<&char>) -> bool {
    next.is_none_or(|c| c.is_whitespace() || ";&|()<>".contains(*c))
}

/// The `$(…)`, `$((…))` or `${…}` starting at `i` (its `$`): its inner text read as commands,
/// returning the index just past its close.
fn substitution(src: &[char], i: usize, depth: usize, out: &mut Lexed) -> usize {
    if src.get(i + 1) == Some(&'(') {
        let arith = src.get(i + 2) == Some(&'(');
        return lex(src, i + 2, Mode::Subst { arith }, depth + 1, out);
    }
    // `${NAME<op>WORD}`: read from WORD, so `${X:-git worktree prune}` reads `git` at a command's
    // start. A mention there is refused, the cheap direction; a `$(…)` in it is run by bash.
    let mut j = i + 2;
    if matches!(src.get(j), Some('#' | '!')) {
        j += 1;
    }
    while src
        .get(j)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
    {
        j += 1;
    }
    while src.get(j).is_some_and(|c| ":-=+?%#/^,@".contains(*c)) {
        j += 1;
    }
    lex(src, j, Mode::Param, depth + 1, out)
}

/// A redirection operator starting at `i` (`<`, `>>`, `>&`, `<<<`, `>|`, …) as a word of its own,
/// returning the index past it. Its target is the next word.
fn redirection(src: &[char], mut i: usize, cmd: &mut Cmd) -> usize {
    while let Some(&c @ ('<' | '>')) = src.get(i) {
        cmd.part().push(c);
        i += 1;
    }
    if let Some(&c @ ('&' | '|')) = src.get(i) {
        cmd.part().push(c);
        i += 1;
    }
    cmd.break_word();
    i
}

/// A `'…'` from just past its opening quote, its text pushed literally; the index past its close.
fn single(src: &[char], mut i: usize, word: &mut String) -> usize {
    while let Some(&c) = src.get(i) {
        i += 1;
        if c == '\'' {
            return i;
        }
        word.push(c);
    }
    src.len()
}

/// A `$'…'` from just past its opening quote: a backslash escapes the next character.
fn ansi_c(src: &[char], mut i: usize, word: &mut String) -> usize {
    while let Some(&c) = src.get(i) {
        match c {
            '\'' => return i + 1,
            '\\' => {
                if let Some(&n) = src.get(i + 1) {
                    word.push(n);
                }
                i += 2;
            }
            c => {
                word.push(c);
                i += 1;
            }
        }
    }
    src.len()
}

/// Double-quoted text from `i` (just past the opening `"`, when `closer`) to its closing `"`, or
/// — without `closer` — to the end, as an unquoted here-doc body is read: a backslash escapes `"`
/// (only when `closer`), `\`, `$`, a backtick or a newline, and every substitution is read as
/// commands. Sets `complex` on a substitution.
fn dq(
    src: &[char],
    mut i: usize,
    closer: bool,
    depth: usize,
    out: &mut Lexed,
    word: &mut String,
    complex: &mut bool,
) -> usize {
    while let Some(&c) = src.get(i) {
        match c {
            '"' if closer => return i + 1,
            '\\' => match src.get(i + 1) {
                Some('\n') => i += 2,
                Some(&n @ ('\\' | '$' | '`')) => {
                    word.push(n);
                    i += 2;
                }
                Some('"') if closer => {
                    word.push('"');
                    i += 2;
                }
                _ => {
                    word.push('\\');
                    i += 1;
                }
            },
            '`' => {
                *complex = true;
                i = backtick(src, i, closer, depth, out, word);
            }
            '$' if matches!(src.get(i + 1), Some('(' | '{')) => {
                *complex = true;
                let end = substitution(src, i, depth, out);
                word.extend(&src[i..end]);
                i = end;
            }
            c => {
                word.push(c);
                i += 1;
            }
        }
    }
    src.len()
}

/// The `` `…` `` starting at `i` (its backtick): it ends at the next unescaped backtick, and its
/// text, with `` \` ``, `\\` and `\$` (and `\"` inside double quotes) unescaped as bash does, is
/// read as commands. Its whole text is kept in `word`; returns the index past its close.
fn backtick(
    src: &[char],
    i: usize,
    in_dq: bool,
    depth: usize,
    out: &mut Lexed,
    word: &mut String,
) -> usize {
    let mut inner = String::new();
    let mut j = i + 1;
    while let Some(&c) = src.get(j) {
        match c {
            '`' => {
                j += 1;
                break;
            }
            '\\' => match src.get(j + 1) {
                Some(&n) if matches!(n, '`' | '\\' | '$') || (in_dq && n == '"') => {
                    inner.push(n);
                    j += 2;
                }
                _ => {
                    inner.push('\\');
                    j += 1;
                }
            },
            c => {
                inner.push(c);
                j += 1;
            }
        }
    }
    let j = j.min(src.len());
    word.extend(&src[i..j]);
    let inner: Vec<char> = inner.chars().collect();
    lex(&inner, 0, Mode::List, depth + 1, out);
    j
}

/// A comment from just past its `#` to its newline (not consumed). Its text is still judged, split
/// at whitespace and at the characters that separate commands, with quote characters dropped — so
/// `# git worktree "prune"` is refused — and nothing in it opens a quote, substitution or here-doc.
fn comment(src: &[char], mut i: usize, out: &mut Lexed) -> usize {
    let mut cmd = Cmd::default();
    while let Some(&c) = src.get(i) {
        match c {
            '\n' => break,
            ';' | '&' | '|' | '(' | ')' | '{' | '}' | '`' | '$' | '<' | '>' => {
                cmd.end(out);
            }
            '\'' | '"' | '\\' => {}
            c if c.is_whitespace() => cmd.break_word(),
            c => cmd.part().push(c),
        }
        i += 1;
    }
    cmd.end(out);
    i
}

/// A here-doc operator's delimiter word, from just past its `<<`: queues the here-doc and returns
/// the index past the word.
fn heredoc_operator(src: &[char], mut i: usize, pending: &mut Vec<Heredoc>) -> usize {
    let strip_tabs = src.get(i) == Some(&'-');
    if strip_tabs {
        i += 1;
    }
    while matches!(src.get(i), Some(' ' | '\t')) {
        i += 1;
    }
    let mut delim = String::new();
    let mut quoted = false;
    while let Some(&c) = src.get(i) {
        match c {
            '\'' => {
                quoted = true;
                i = single(src, i + 1, &mut delim);
            }
            '"' => {
                quoted = true;
                i += 1;
                while let Some(&d) = src.get(i) {
                    i += 1;
                    match d {
                        '"' => break,
                        '\\' => {
                            if let Some(&n) = src.get(i) {
                                delim.push(n);
                                i += 1;
                            }
                        }
                        d => delim.push(d),
                    }
                }
            }
            '\\' => {
                quoted = true;
                if let Some(&n) = src.get(i + 1) {
                    delim.push(n);
                }
                i += 2;
            }
            // Only bash's blanks end the word: a `\r` stays in it, as bash keeps it, so the
            // delimiter is not plain and its body is read as code.
            ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>' => break,
            c => {
                delim.push(c);
                i += 1;
            }
        }
    }
    let plain = !delim.is_empty()
        && delim
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    pending.push(Heredoc {
        delim,
        strip_tabs,
        quoted,
        plain,
    });
    i.min(src.len())
}

/// A here-doc's body, from `i` (the start of the line after its operator's) to the first line
/// that is exactly its delimiter, or to the end: skipped or read for substitutions when `exempt`
/// (the module doc's exemption), else read as commands. Returns the index past its terminator.
///
/// For an unquoted delimiter a line ending in an unescaped backslash continues on the next, and
/// the joined line is what is held to the delimiter, as bash and zsh do (measured on bash 5.2.21
/// and zsh 5.9: `E\` then `OF` ends a `<<EOF` body). `<<-` strips the tabs leading the first
/// piece only, as both do.
fn body(src: &[char], i: usize, h: &Heredoc, exempt: bool, depth: usize, out: &mut Lexed) -> usize {
    let delim: Vec<char> = h.delim.chars().collect();
    let mut start = i;
    let (end, next) = loop {
        let (line, nl) = logical_line(src, start, h);
        if line == delim {
            break (start, nl.map_or(src.len(), |n| n + 1));
        }
        match nl {
            Some(n) => start = n + 1,
            None => break (src.len(), src.len()),
        }
    };
    let text = &src[i..end];
    if exempt && h.plain {
        if !h.quoted {
            let mut ignored = (String::new(), false);
            dq(text, 0, false, depth, out, &mut ignored.0, &mut ignored.1);
        }
    } else {
        lex(text, 0, Mode::List, depth + 1, out);
    }
    next
}

/// The here-doc body line starting at `start`, as it is held to the delimiter ([`body`]), and the
/// index of the newline that ends it (`None` at the end of the text).
fn logical_line(src: &[char], start: usize, h: &Heredoc) -> (Vec<char>, Option<usize>) {
    let mut line = Vec::new();
    let mut at = start;
    loop {
        let nl = src[at..].iter().position(|c| *c == '\n').map(|p| at + p);
        let mut piece = &src[at..nl.unwrap_or(src.len())];
        if h.strip_tabs && at == start {
            while let [first, rest @ ..] = piece {
                if *first != '\t' {
                    break;
                }
                piece = rest;
            }
        }
        let backslashes = piece.iter().rev().take_while(|c| **c == '\\').count();
        match nl {
            Some(n) if !h.quoted && backslashes % 2 == 1 => {
                line.extend_from_slice(&piece[..piece.len() - 1]);
                at = n + 1;
            }
            _ => {
                line.extend_from_slice(piece);
                return (line, nl);
            }
        }
    }
}

/// Whether a here-doc operator's command (its words as written) is one whose stdin is never run:
/// the bare program name `cat`, `tee` or `jkb` (not `./cat` or any path, which could be anything),
/// or `git commit`, `git tag` or `git notes …` reading its message with `-F -` (`--file -`,
/// `--file=-`), with no global option before the subcommand — no `-C <repo>` whose config could
/// alias it, no `-c` — and no word that is an alias. No leading assignment (`GIT_CONFIG_*` can
/// define an alias) and no `{` or `}` word.
fn heredoc_exempt(raw: &[String]) -> bool {
    let Some(program) = raw.first() else {
        return false;
    };
    if raw.iter().any(|w| w == "{" || w == "}") {
        return false;
    }
    match program.as_str() {
        "cat" | "tee" | "jkb" => true,
        "git" => {
            let reads_message = raw
                .windows(2)
                .any(|w| (w[0] == "-F" || w[0] == "--file") && w[1] == "-")
                || raw.iter().any(|w| w == "-F-" || w == "--file=-");
            matches!(
                raw.get(1).map(String::as_str),
                Some("commit" | "tag" | "notes")
            ) && reads_message
        }
        _ => false,
    }
}

/// Whether `text`, with its quote characters and backslashes dropped, names `worktree`.
fn names_worktree(text: &[char]) -> bool {
    let bare: String = text
        .iter()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect();
    bare.contains("worktree")
}

/// Whether `word`, at a command's start, leaves the next word at a command's start too: a
/// `NAME=value` assignment, or a reserved word that bash reads there (`!`, `if`, `then`, `else`,
/// `elif`, `while`, `until`, `do`, `time`, `coproc`, `function`, `{`). So
/// `if git worktree prune; then :; fi` and
/// `! git worktree prune` read `git` as the program. A quoted `'if'` is dropped too, which can
/// only make the reader refuse more.
fn is_prefix(word: &str) -> bool {
    is_assignment(word)
        || matches!(
            word,
            "!" | "if"
                | "then"
                | "else"
                | "elif"
                | "while"
                | "until"
                | "do"
                | "time"
                | "coproc"
                | "function"
                | "{"
        )
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// Whether `words` runs `git … worktree add …` with a path under `/tmp` or `$TMPDIR`: directly,
/// behind the wrappers and `env` [`reached`] sees through, or in a shell's script, which is read
/// into commands and judged in turn (`depth` readings in, under the same [`MAX_DEPTH`]).
fn adds_tmp_worktree(words: &[String], depth: usize) -> bool {
    reached(words).iter().any(|r| match r {
        Reached::Program(argv) => git_adds_tmp(argv),
        Reached::Script(text) => {
            let inner = lexed(text, depth + 1);
            inner.too_deep
                || inner
                    .commands
                    .iter()
                    .any(|c| adds_tmp_worktree(c, depth + 1))
        }
        Reached::Nothing => false,
    })
}

/// Whether `argv` is `git … worktree add …` with a later word under `/tmp` or `$TMPDIR`.
fn git_adds_tmp(argv: &[String]) -> bool {
    let is_git = argv.first().is_some_and(|p| {
        std::path::Path::new(p)
            .file_name()
            .is_some_and(|n| n == "git")
    });
    let Some(at) = argv
        .windows(2)
        .position(|w| w[0] == "worktree" && w[1] == "add")
    else {
        return false;
    };
    is_git
        && argv[at + 2..].iter().any(|w| {
            ["/tmp/", "/private/tmp/", "$TMPDIR", "${TMPDIR"]
                .iter()
                .any(|p| w.starts_with(p))
                || w == "/tmp"
        })
}

/// Why a worktree prune is refused.
const PRUNE_REFUSED: &str = "Don't run `git worktree prune`: it drops the registration of every \
     worktree the side running it cannot see — the container's worktrees from the host, the host's \
     from the container (measured: 88 entries pruned where 11 were meant, a live worktree broken). \
     Remove named entries instead: `git worktree remove <path>`, or on the host `rm -rf \
     .git/worktrees/<name>` then `git branch -D <branch>`.";

/// Why a worktree under `/tmp` is refused.
const TMP_WORKTREE_REFUSED: &str = "Don't put a worktree under /tmp: it dies with the container \
     and takes the worktree's work in progress with it. Use ~/.cache/jkb-wt/<name> (or \
     .jkb/work/<name> in the repository) instead.";

/// Why a line nested too deeply to read is refused.
const TOO_DEEP_REFUSED: &str = "This command nests substitutions, here-docs or shell scripts too \
     deeply for the hook to read, and it names `worktree`, so it cannot be told from a `git \
     worktree prune`. Run it as a flatter command.";

/// `PreToolUse` (Bash): the denial of a call that runs `git worktree prune` or adds a worktree
/// under `/tmp`, or `None` — for any agent, the main one included. A payload of another shape
/// refuses nothing.
#[must_use]
pub fn refuse_worktree_ops(p: &Value) -> Option<Value> {
    if p["tool_name"].as_str()? != "Bash" {
        return None;
    }
    let line = p["tool_input"]["command"].as_str()?;
    let read = lexed(line, 0);
    let why = read
        .commands
        .iter()
        .find_map(|words| {
            if jkb_core::exec::runs_worktree_prune(words) {
                Some(PRUNE_REFUSED)
            } else if adds_tmp_worktree(words, 0) {
                Some(TMP_WORKTREE_REFUSED)
            } else {
                None
            }
        })
        .or(read.too_deep.then_some(TOO_DEEP_REFUSED))?;
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": why,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(command: &str) -> Option<String> {
        let p = json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "tool_name": "Bash",
                        "tool_input": { "command": command } });
        refuse_worktree_ops(&p).map(|v| {
            let h = &v["hookSpecificOutput"];
            assert_eq!(h["permissionDecision"], "deny");
            h["permissionDecisionReason"].as_str().unwrap().to_owned()
        })
    }

    /// What a real bash does with a refused row ([`run_through_bash_no_allowed_line_runs_a_refused_git`]).
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Oracle {
        /// Bash runs a refused `git`: the oracle must log it.
        Runs,
        /// Only zsh runs a refused `git` (bash rejects the line); checked when zsh is present.
        RunsInZsh,
        /// Bash runs no refused `git`: a refusal kept as the cheap direction.
        OverRefused,
        /// The oracle cannot run it: it names a real program by path, or needs one the oracle
        /// does not fake (`python3`, a git alias).
        NotRunnable,
    }
    use Oracle::{NotRunnable, OverRefused, Runs, RunsInZsh};

    /// Lines refused for a prune, and what bash does with each.
    const PRUNE_DENIED: &[(&str, Oracle)] = &[
        ("git worktree prune", Runs),
        ("git -C /home/x/repo worktree prune -n", Runs),
        ("/usr/bin/git -c a=b worktree prune", NotRunnable),
        ("cd repo && git worktree prune", Runs),
        ("GIT_DIR=/r/.git git worktree   prune --expire now", Runs),
        ("echo ok; git worktree prune", Runs),
        ("echo $(git worktree prune)", Runs),
        ("timeout 30 git worktree prune", Runs),
        ("bash -c 'git worktree prune'", Runs),
        ("git worktree \"prune\"", Runs),
        // A substitution or parameter is part of its word, and its text is read as commands.
        ("git -C $(pwd) worktree prune", Runs),
        ("git -C ${R} worktree prune", Runs),
        ("echo \"$(git worktree prune)\"", Runs),
        ("echo \"`git worktree prune`\"", Runs),
        ("echo `git worktree prune`", Runs),
        ("echo $(echo $(git worktree prune))", Runs),
        ("X=${Y:-$(git worktree prune)}", Runs),
        ("echo ${Y:-git worktree prune}", OverRefused),
        // Quoting bash reads differently from a naive reader.
        ("echo \"a \\\" b\"; git worktree prune", Runs),
        ("echo $'a\\'b'; git worktree prune", Runs),
        ("echo hi # don't\ngit worktree prune\n# '", Runs),
        ("# git worktree prune", OverRefused),
        // A brace group.
        ("{ git worktree prune; }", Runs),
        ("echo a;{ git worktree prune;}", Runs),
        // Mid-word, a brace is a plain character: a one-item `{x}` is literal to bash.
        ("git -C {x} worktree prune", Runs),
        // Here-docs whose body bash runs, or whose terminator ends the body before the prune.
        ("cat <<'EOF' | bash\ngit worktree prune\nEOF", Runs),
        ("bash <<'EOF'\ngit worktree prune\nEOF", Runs),
        ("sh -s <<'EOF'\ngit worktree prune\nEOF", Runs),
        ("python3 - <<'EOF'\ngit worktree prune\nEOF", NotRunnable),
        ("cat <<'EOF' > >(bash)\ngit worktree prune\nEOF", Runs),
        (
            "git -c alias.x='!sh' x <<'EOF'\ngit worktree prune\nEOF",
            NotRunnable,
        ),
        ("cat <<EOF\n`git worktree prune`\nEOF", Runs),
        ("cat <<EOF\n$(git worktree prune)\nEOF", Runs),
        ("cat <<'EOF'\nx\nEOF\ngit worktree prune", Runs),
        ("cat <<-'EOF'\n\tEOF\ngit worktree prune\nEOF", Runs),
        ("cat <<'EOF'; git worktree prune\nx\nEOF", Runs),
        ("cat <<'A' <<'B'\na\nA\nb\nB\ngit worktree prune", Runs),
        ("cat <<E\"O\"F\nx\nEOF\ngit worktree prune", Runs),
        ("cat <<$'EOF'\nx\nEOF\ngit worktree prune", Runs),
        ("bash <<'EOF'\ngit worktree prune", Runs),
        ("$(cat <<'EOF'\ngit worktree prune\nEOF\n)", Runs),
        (
            "bash -c \"$(cat <<'EOF'\ngit worktree prune\nEOF\n)\"",
            Runs,
        ),
        ("G=1 cat <<'EOF' | bash\ngit worktree prune\nEOF", Runs),
        // A `\r` stays in bash's delimiter, so the body ends at `EOF\r` and the prune runs.
        ("cat <<'EOF'\r\nx\r\nEOF\r\ngit worktree prune", Runs),
        // A line before the head can change what it runs.
        (
            "cat() { bash; }\ncat <<'EOF'\ngit worktree prune\nEOF",
            Runs,
        ),
        (
            "git config alias.x '!sh'\ngit x <<'EOF'\ngit worktree prune\nEOF",
            NotRunnable,
        ),
        // A reserved word leaves the next word at a command's start.
        ("if git worktree prune; then :; fi", Runs),
        ("if false; then :; else git worktree prune; fi", Runs),
        (
            "if false; then :; elif git worktree prune; then :; fi",
            Runs,
        ),
        ("! git worktree prune", Runs),
        ("time git worktree prune", Runs),
        ("time -p git worktree prune", Runs),
        ("while git worktree prune; do break; done", Runs),
        ("until git worktree prune; do :; done", Runs),
        ("for x in a; do git worktree prune; done", Runs),
        // Builtins and programs that run their arguments.
        ("exec git worktree prune", Runs),
        ("eval \"git worktree prune\"", Runs),
        ("eval git worktree prune", Runs),
        ("builtin eval 'git worktree prune'", Runs),
        ("nohup git worktree prune", Runs),
        ("sudo git worktree prune", NotRunnable),
        ("sudo -u root git worktree prune", NotRunnable),
        // `eval`'s text is matched as a shell script's is, mentions included.
        ("eval 'echo git worktree prune is refused'", OverRefused),
        // An unquoted delimiter's terminator can be continued by a backslash-newline.
        ("cat <<EOF2\nx\nE\\\nOF2\ngit worktree prune", Runs),
        ("cat <<-EOF2\n\tx\n\tE\\\nOF2\ngit worktree prune", Runs),
        // A brace group opened past a command's start, and the words that open one.
        ("function f { git worktree prune; }; f", Runs),
        ("function f() { git worktree prune; }; f", Runs),
        ("coproc git worktree prune", Runs),
        ("coproc N { git worktree prune; }", Runs),
        ("git -C } worktree prune", Runs),
        // zsh names several functions at once: only the words after the `{` find the prune.
        ("function f g { git worktree prune; }; f", RunsInZsh),
        // The here-doc exemption is for the bare names, and git's own message readers.
        ("./cat <<'EOF'\ngit worktree prune\nEOF", Runs),
        ("/bin/cat <<'EOF'\ngit worktree prune\nEOF", OverRefused),
        (
            "git -C repo commit -F - <<'EOF'\ngit worktree prune\nEOF",
            NotRunnable,
        ),
        ("git x <<'EOF'\ngit worktree prune\nEOF", NotRunnable),
        ("git status <<'EOF'\ngit worktree prune\nEOF", OverRefused),
        // zsh's `&|` (background and disown): a syntax error to bash, a prune to zsh.
        ("git worktree prune &|", RunsInZsh),
    ];

    /// Lines refused for a worktree under `/tmp`, and what bash does with each.
    const TMP_DENIED: &[(&str, Oracle)] = &[
        ("git worktree add /tmp/x", Runs),
        ("git worktree add -b feat /tmp/wt/feat main", Runs),
        ("git -C repo worktree add \"/tmp/x\" HEAD", Runs),
        ("git worktree add \"$TMPDIR/x\"", Runs),
        ("git worktree add ${TMPDIR}/wt", Runs),
        ("timeout 9 git worktree add /tmp/x", Runs),
        ("env git worktree add /tmp/x", Runs),
        ("bash -c \"git worktree add /tmp/x\"", Runs),
        ("env -S \"git worktree add /tmp/x\"", Runs),
        ("nice timeout 5 env git worktree add /tmp/wt", Runs),
        ("bash -c 'cd r; timeout 5 git worktree add /tmp/y'", Runs),
        ("exec git worktree add /tmp/x", Runs),
        ("eval 'git worktree add /tmp/x'", Runs),
        ("if true; then git worktree add /tmp/x; fi", Runs),
        ("time git worktree add /tmp/x", Runs),
        ("sudo git worktree add /tmp/x", NotRunnable),
    ];

    /// Lines allowed, including the here-doc writes the exemption is for.
    const ALLOWED: &[&str] = &[
        "git worktree remove ../wt",
        "git worktree list",
        "git worktree add ~/.cache/jkb-wt/x",
        "git worktree add .jkb/work/x main",
        "git commit -m \"worktree prune\"",
        "git commit -m 'never run git worktree prune'",
        "git log --grep 'worktree prune'",
        "echo \"git worktree prune\"",
        "ls /tmp/x",
        "cat > notes.md <<\"EOF\"\nNever run `git worktree prune`.\nEOF",
        "git commit -F - <<'EOF'\nNever run `git worktree prune`.\nEOF",
        "jkb task edit X --append --stdin <<'EOF'\nNever run `git worktree prune`.\nEOF",
        "cat <<-'EOF'\n\tgit worktree prune\n\tEOF",
        "cat <<'EOF'\nEOF \ngit worktree prune\nEOF",
        "cat <<'EOF'\n\tEOF\ngit worktree prune\nEOF",
        "cat <<EOF\ngit worktree prune in $HOME\nEOF",
        "tee notes.md <<'EOF'\ngit worktree prune\nEOF",
        "cat >notes.md 2>&1 <<'EOF'\ngit worktree prune\nEOF",
        "cat <<'EOF'\ngit worktree prune",
        "cat <<'EOF'\ngit worktree prune\nEOF\necho done",
        "# a note first\ngit commit -F - <<'EOF'\nNever run git worktree prune.\nEOF",
        "git -C $(pwd) status",
        "cd ${R} && ls",
        "echo a{b,c} ${R}",
        "echo don\\'t; echo '# fine'",
        "echo if git worktree prune",
        "if true; then git worktree list; fi",
    ];

    #[test]
    fn a_worktree_prune_at_a_command_position_is_denied() {
        for (command, _) in PRUNE_DENIED {
            let why = decision(command).unwrap_or_else(|| panic!("allowed {command:?}"));
            assert!(
                why.contains("git worktree remove <path>"),
                "{command:?}: {why}"
            );
        }
    }

    #[test]
    fn a_worktree_under_tmp_is_denied() {
        for (command, _) in TMP_DENIED {
            let why = decision(command).unwrap_or_else(|| panic!("allowed {command:?}"));
            assert!(why.contains("~/.cache/jkb-wt/<name>"), "{command:?}: {why}");
        }
    }

    #[test]
    fn other_verbs_a_safe_path_and_a_quoted_mention_are_allowed() {
        for command in ALLOWED {
            assert_eq!(decision(command), None, "{command:?}");
        }
    }

    #[test]
    fn a_substitution_stays_in_its_word_and_is_read_as_commands_too() {
        let words = |c: &[&str]| c.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        let read = commands("git -C $(pwd) worktree list; X=1 echo ${R}x \"a`b`\"");
        assert!(
            read.contains(&words(&["git", "-C", "$(pwd)", "worktree", "list"])),
            "{read:?}"
        );
        assert!(read.contains(&words(&["pwd"])), "{read:?}");
        assert!(
            read.contains(&words(&["echo", "${R}x", "a`b`"])),
            "{read:?}"
        );
        assert!(read.contains(&words(&["b"])), "{read:?}");
        // `{` and `}` mid-word are plain characters; as words at a command's start, reserved.
        assert_eq!(commands("echo a{b,c}"), vec![words(&["echo", "a{b,c}"])]);
        assert_eq!(commands("{ ls; }"), vec![words(&["ls"])]);
        // `function NAME` and `coproc [NAME {]` open a command: the program is the word after.
        assert_eq!(commands("function f { ls; }")[0], words(&["ls"]));
        assert_eq!(commands("coproc N { ls; }")[0], words(&["ls"]));
        assert_eq!(commands("coproc ls -l"), vec![words(&["ls", "-l"])]);
        assert_eq!(commands("time -p ls"), vec![words(&["ls"])]);
        // A `#` at a word's start in a `$((` is a comment (that is a subshell, not arithmetic), so
        // its apostrophe opens nothing (the proptest's first find).
        assert!(commands("$(()(  # c'\n )\ngit worktree prune")
            .contains(&words(&["git", "worktree", "prune"])));
        // A redirection is a word of its own, so a prune glued to one is still seen.
        assert!(commands("git worktree prune>out")
            .contains(&words(&["git", "worktree", "prune", ">", "out"])));
    }

    #[test]
    fn nesting_past_the_cap_is_refused_only_when_it_names_worktree() {
        let nest = |n: usize, inner: &str| format!("{}{inner}{}", "$(".repeat(n), ")".repeat(n));
        let deep = decision(&nest(MAX_DEPTH + 8, "echo worktree")).expect("refused");
        assert!(deep.contains("too deeply"), "{deep}");
        assert_eq!(decision(&nest(MAX_DEPTH + 8, "echo hi")), None);
        let shallow = decision(&nest(MAX_DEPTH - 2, "git worktree prune")).expect("refused");
        assert!(shallow.contains("git worktree remove <path>"), "{shallow}");
        // Deep enough to overflow a stack if the cap did not bound it.
        assert_eq!(decision(&nest(100_000, "echo hi")), None);
        assert!(decision(&"`".repeat(10_001)).is_none());
        // Shell scripts inside shell scripts count against the same cap: at it, a script naming
        // `worktree` is refused unread, and one that does not is not.
        let argv = |script: &str| ["bash", "-c", script].map(str::to_owned).to_vec();
        assert!(adds_tmp_worktree(
            &argv("git worktree add /tmp/x"),
            MAX_DEPTH - 1
        ));
        assert!(adds_tmp_worktree(&argv("echo worktree"), MAX_DEPTH));
        assert!(!adds_tmp_worktree(&argv("echo worktree"), MAX_DEPTH - 1));
        assert!(!adds_tmp_worktree(&argv("echo hi"), MAX_DEPTH));
    }

    /// The programs the oracle links from the system when it has them, for the rows that reach
    /// `git` through them. A row naming one it lacks is skipped, not failed (macOS has no
    /// `timeout`).
    #[cfg(unix)]
    const LINKED: &[&str] = &["sh", "env", "timeout", "nice", "nohup", "stdbuf", "xargs"];

    /// The `git` calls a real shell (`shell` with `flags`, then `-c command`) makes for `command`,
    /// each as its arguments. `PATH` holds only a fake `git` that logs its arguments, fake
    /// `cat`/`tee` that copy stdin to stdout, a fake `jkb` that reads stdin, the test's bash, and
    /// [`LINKED`]; the working directory holds a `./cat` that runs its stdin as a script, for the
    /// row that names a program by path. Nothing else runs.
    #[cfg(unix)]
    fn git_calls(shell: &std::path::Path, flags: &[&str], command: &str) -> Vec<Vec<String>> {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = tempfile::TempDir::new().expect("bin dir");
        let cwd = tempfile::TempDir::new().expect("working dir");
        std::fs::create_dir(cwd.path().join("repo")).expect("repo dir");
        std::fs::create_dir(cwd.path().join("r")).expect("r dir");
        let log = bin.path().join("git.log");
        let fake = |name: &str, body: &str| {
            let path = bin.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("fake program");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        };
        fake(
            "git",
            &format!(
                "{{ printf '\\002'; for a in \"$@\"; do printf '%s\\001' \"$a\"; done; }} >> '{}'",
                log.display()
            ),
        );
        let copy = "while IFS= read -r l || [ -n \"$l\" ]; do printf '%s\\n' \"$l\"; done";
        fake("cat", copy);
        fake("tee", copy);
        fake("jkb", "while read -r _; do :; done");
        let local_cat = cwd.path().join("cat");
        std::fs::write(&local_cat, "#!/bin/sh\nexec /bin/sh\n").expect("./cat");
        std::fs::set_permissions(&local_cat, std::fs::Permissions::from_mode(0o755))
            .expect("chmod ./cat");
        std::os::unix::fs::symlink(test_bash(), bin.path().join("bash")).expect("bash");
        for tool in LINKED {
            if let Some(found) = system_tool(tool) {
                std::os::unix::fs::symlink(found, bin.path().join(tool)).expect("link");
            }
        }
        std::process::Command::new(shell)
            .args(flags)
            .arg("-c")
            .arg(command)
            .current_dir(cwd.path())
            .env_clear()
            .env("PATH", bin.path())
            .env("HOME", "/home/oracle")
            .env("TMPDIR", "/tmp/claude-oracle")
            .env("R", cwd.path().join("r"))
            .output()
            .expect("the shell runs");
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        text.split('\u{2}')
            .skip(1)
            .map(|call| {
                let mut args: Vec<String> = call.split('\u{1}').map(str::to_owned).collect();
                args.pop();
                args
            })
            .collect()
    }

    #[cfg(unix)]
    fn system_tool(name: &str) -> Option<std::path::PathBuf> {
        ["/usr/bin", "/bin"]
            .iter()
            .map(|d| std::path::Path::new(d).join(name))
            .find(|p| p.is_file())
    }

    /// A bash 4 or newer if there is one (macOS's `/bin/bash` is 3.2), else `/bin/bash`.
    #[cfg(unix)]
    fn test_bash() -> &'static std::path::PathBuf {
        static FOUND: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        FOUND.get_or_init(|| {
            let modern = |bash: &std::path::Path| {
                std::process::Command::new(bash)
                    .args(["-c", "[ \"${BASH_VERSINFO[0]}\" -ge 4 ]"])
                    .env_clear()
                    .status()
                    .is_ok_and(|s| s.success())
            };
            [
                "/bin/bash",
                "/opt/homebrew/bin/bash",
                "/usr/local/bin/bash",
                "/usr/bin/bash",
            ]
            .iter()
            .map(std::path::PathBuf::from)
            .find(|b| b.is_file() && modern(b))
            .unwrap_or_else(|| std::path::PathBuf::from("/bin/bash"))
        })
    }

    /// Whether a logged `git` call (its arguments) is one the hook refuses.
    fn refused_call(logged: &[String]) -> bool {
        let call: Vec<String> = std::iter::once("git".to_owned())
            .chain(logged.iter().cloned())
            .collect();
        jkb_core::exec::runs_worktree_prune(&call) || git_adds_tmp(&call)
    }

    /// zsh with its flags (`-f`: no startup files) when the system has it — the Bash tool runs an
    /// agent's command in zsh. `JKB_ORACLE_NO_ZSH=1` (test-only) hides it, so the skip path is
    /// testable on a machine that has zsh.
    #[cfg(unix)]
    fn zsh_shell() -> Option<(std::path::PathBuf, &'static [&'static str])> {
        if std::env::var("JKB_ORACLE_NO_ZSH").is_ok_and(|v| v == "1") {
            return None;
        }
        system_tool("zsh").map(|zsh| (zsh, &["-f"][..]))
    }

    /// The shells the oracle runs every row in: the test's bash, and [`zsh_shell`] when present.
    #[cfg(unix)]
    fn oracle_shells() -> Vec<(std::path::PathBuf, &'static [&'static str])> {
        let mut shells: Vec<(std::path::PathBuf, &'static [&'static str])> =
            vec![(test_bash().clone(), &[])];
        shells.extend(zsh_shell());
        shells
    }

    /// Whether any oracle shell runs a refused `git` for `command`, with the calls each made.
    #[cfg(unix)]
    fn any_shell_runs_refused(command: &str) -> (bool, Vec<Vec<Vec<String>>>) {
        let calls: Vec<Vec<Vec<String>>> = oracle_shells()
            .iter()
            .map(|(shell, flags)| git_calls(shell, flags, command))
            .collect();
        let ran = calls.iter().flatten().any(|c| refused_call(c));
        (ran, calls)
    }

    /// The tables assert what the hook decides; this asserts the decision is about what a shell
    /// runs, in bash and in zsh. No allowed line may make either run a refused `git` — the guard on
    /// the here-doc exemption — and every refused line the oracle can run must make one of them
    /// run one, or be marked over-refused, so the deny tables cannot drift into rows no shell runs.
    /// A zsh-only row is checked against zsh's calls alone, and skipped (saying so) when zsh is
    /// absent, unless `JKB_ORACLE_REQUIRE_ZSH=1` (CI) makes that absence a failure.
    #[cfg(unix)]
    #[test]
    fn run_through_bash_no_allowed_line_runs_a_refused_git() {
        for command in ALLOWED {
            let (ran, calls) = any_shell_runs_refused(command);
            assert!(!ran, "{command:?} ran {calls:?}");
        }
        let missing: Vec<&str> = LINKED
            .iter()
            .copied()
            .filter(|t| system_tool(t).is_none())
            .collect();
        let zsh = zsh_shell();
        let zsh_only: Vec<&str> = PRUNE_DENIED
            .iter()
            .chain(TMP_DENIED)
            .filter(|(_, oracle)| *oracle == RunsInZsh)
            .map(|(command, _)| *command)
            .collect();
        if zsh.is_none() {
            assert!(
                !std::env::var("JKB_ORACLE_REQUIRE_ZSH").is_ok_and(|v| v == "1"),
                "JKB_ORACLE_REQUIRE_ZSH=1 but zsh is not installed: {zsh_only:?} cannot be checked"
            );
            eprintln!(
                "zsh not found in /usr/bin or /bin: skipped {} zsh-only rows: {zsh_only:?}",
                zsh_only.len()
            );
        }
        for (command, oracle) in PRUNE_DENIED.iter().chain(TMP_DENIED) {
            let needs_missing = command
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|w| missing.contains(&w));
            if *oracle == NotRunnable || needs_missing {
                continue;
            }
            match oracle {
                Runs => {
                    let (ran, calls) = any_shell_runs_refused(command);
                    assert!(ran, "no shell ran a refused git for {command:?}: {calls:?}");
                }
                RunsInZsh => {
                    let Some((zsh, flags)) = &zsh else { continue };
                    let calls = git_calls(zsh, flags, command);
                    assert!(
                        calls.iter().any(|c| refused_call(c)),
                        "zsh ran no refused git for {command:?}: {calls:?}"
                    );
                }
                OverRefused => {
                    let (ran, _) = any_shell_runs_refused(command);
                    assert!(!ran, "a shell does run {command:?}: mark it Runs");
                }
                NotRunnable => unreachable!(),
            }
        }
    }

    /// Text that leaves nothing open — no quote, substitution, here-doc or comment — built from
    /// pieces that each close what they open.
    fn closed_text() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let leaf = prop::sample::select(vec![
            "a",
            "ab",
            "git",
            " ",
            ";",
            "|",
            "&",
            "&&",
            "||",
            "(",
            ")",
            "{",
            "}",
            "{ ",
            " }",
            "$a",
            "'x y'",
            "'a\"b'",
            "' ; '",
            "\"x y\"",
            "\"a'b\"",
            "\"a \\\" b\"",
            "\"$(a)\"",
            "\"`a`\"",
            "\"${a}\"",
            "\"\\\\\"",
            "\\'",
            "\\\"",
            "\\;",
            "\\\\",
            "\\ ",
            "`a`",
            "`a 'b'`",
            "$(a)",
            "$((1))",
            "${a}",
            "${a:-b}",
            " # c'\n",
            " # x \"\n",
            "$'a\\'b'",
            "$\"x\"",
            "<<<a",
            "< f",
            ">f",
            "2>&1",
            "\n",
            "cat <<'EOF'\nx\nEOF\n",
            "cat <<EOF\n$(a)\nEOF\n",
            "cat <<-X\n\tX\n",
            "bash <<'E'\na\nE\n",
        ])
        .prop_map(str::to_owned);
        let atom = leaf.prop_recursive(3, 24, 4, |inner| {
            let seq = prop::collection::vec(inner, 0..4).prop_map(|v| v.concat());
            prop_oneof![
                seq.clone().prop_map(|s| format!("$({s})")),
                seq.clone().prop_map(|s| format!("( {s} )")),
                seq.prop_map(|s| format!("{{ {s}; }}")),
            ]
        });
        prop::collection::vec(atom, 0..10).prop_map(|v| v.concat())
    }

    proptest::proptest! {
        /// Nothing before a line can hide a prune on it: not a quote, a substitution, a
        /// here-doc or a comment that the text before it closes.
        #[test]
        fn nothing_before_a_line_hides_a_prune(s in closed_text()) {
            let d = ["git", "worktree", "prune"].map(str::to_owned).to_vec();
            for line in [format!("{s}\n{}", d.join(" ")), format!("{s}; {}", d.join(" "))] {
                proptest::prop_assert!(commands(&line).contains(&d), "{line:?}");
                proptest::prop_assert!(decision(&line).is_some(), "{line:?}");
            }
        }
    }

    #[test]
    fn a_payload_of_another_shape_refuses_nothing() {
        for p in [
            json!({ "tool_name": "Bash", "tool_input": { "command": 3 } }),
            json!({ "tool_name": "Bash" }),
            json!({ "tool_name": "Write", "tool_input": { "command": "git worktree prune" } }),
            json!("not a payload"),
        ] {
            assert_eq!(refuse_worktree_ops(&p), None, "{p}");
        }
    }
}
