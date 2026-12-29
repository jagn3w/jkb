//! What a run request's output is held to, shared by the daemon that records it and the land runner
//! that streams it: how much is kept and sent at once, and how text from a program is made safe to
//! show. Pure: no file, process or network.

use std::fmt::Write as _;

pub mod land;

/// The most output a row keeps: the last 256 KiB. The full output goes to the log at `log_path`.
pub const MAX_TAIL_BYTES: usize = 256 * 1024;

/// The largest output chunk one `exec.output` call publishes. Its base64 must fit a queue payload
/// (64 KiB) with the JSON around it: 47 KiB encodes to 64,172 bytes.
pub const MAX_CHUNK_BYTES: usize = 47 * 1024;

/// `text` as it may be shown to a terminal or a model: every control character (C0, DEL, C1) — the
/// newline and the tab too unless `keep_lines` — and every bidi or invisible formatting character, as
/// `\u{…}`, so a program's output cannot move a cursor, forge a line or reorder what is read.
#[must_use]
pub fn escape(text: &str, keep_lines: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let invisible = matches!(
            c,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        );
        let kept = keep_lines && (c == '\n' || c == '\t');
        if (c.is_control() && !kept) || invisible {
            let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}
