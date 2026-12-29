//! The activity spool: append-only NDJSON under `~/.jkb/logs/trace/<YYYY-MM-DD>/`, one file per
//! writer process (`<producer>.<pid>.<start_ms>.ndjson`), so no writer ever shares a file and none
//! needs a lock. Appending to one shared file from several processes over the virtiofs bind was
//! never measured to be atomic.
//!
//! **The input is untrusted.** A sandboxed shell can write `~/.jkb/logs`, so [`load`] bounds what it
//! reads (files over [`MAX_FILE_BYTES`] and lines over [`MAX_LINE_BYTES`] are skipped), decodes each
//! line strictly ([`decode_line`]: a line with any field the format does not name is dropped), and
//! counts what it skipped instead of failing. Spans are advisory and gate nothing.
//!
//! **Writes never follow a link.** The harness hook that writes here runs outside the agent's
//! sandbox, and the sandbox can write `~/.jkb`: a link planted at a cursor file, a day directory or
//! the hook's log would turn the hook's write into one the sandbox is denied (a cursor written
//! through a link to `~/.claude/settings.json` replaced that file, in review). So every write goes
//! through a [`Root`], which reaches each file one component at a time with `O_NOFOLLOW`
//! ([`crate::nofollow`]): a link anywhere below the root is refused, and the write with it.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use jkb_types::trace::{
    AgentRun, Body, Common, PoolSample, Proc, Prompt, Record, Step, ToolCall, Turn, Wait,
    RECORD_VERSION,
};
use serde_json::{Map, Value};

/// A spool file larger than this is skipped whole.
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// A line longer than this is skipped.
pub const MAX_LINE_BYTES: usize = 16 * 1024;
/// A string field longer than this drops its line: no field the format names is this long.
const MAX_FIELD_BYTES: usize = 256;
/// Day directories older than this many days are removed by [`prune`] unless told otherwise.
pub const RETAIN_DAYS_DEFAULT: u32 = 30;

const DAY_MS: i64 = 86_400_000;

/// The spool under a home directory: `<home>/.jkb/logs/trace`.
#[must_use]
pub fn dir_under(home: &Path) -> PathBuf {
    home.join(".jkb").join("logs").join("trace")
}

/// A directory written without following a link anywhere below a trusted base: the base is resolved
/// once (its own links are the operator's), and every path under it is walked with `O_NOFOLLOW`.
/// Every write the trace hook makes goes through one, so the rule lives here and not at each call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    dir: PathBuf,
}

impl Root {
    /// `base/under`, where `base` exists and is trusted (a home directory, or a spool named by the
    /// environment) and `under` is a relative path of plain components, created as needed.
    ///
    /// # Errors
    /// `base` cannot be resolved, or `under` is not a plain relative path.
    pub fn new(base: &Path, under: &Path) -> std::io::Result<Self> {
        if !under
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{} is not a plain relative path", under.display()),
            ));
        }
        Ok(Self {
            dir: fs::canonicalize(base)?.join(under),
        })
    }

    /// The spool under a home directory: `<home>/.jkb/logs/trace`, with no link followed below the
    /// home.
    ///
    /// # Errors
    /// The home cannot be resolved.
    pub fn under_home(home: &Path) -> std::io::Result<Self> {
        Self::new(home, Path::new(".jkb/logs/trace"))
    }

    /// The directory, for reads.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// `rel` under the root, refused unless it is plain relative components.
    fn at(&self, rel: &Path) -> std::io::Result<PathBuf> {
        if rel.as_os_str().is_empty()
            || !rel.components().all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{} is not a plain relative path", rel.display()),
            ));
        }
        Ok(self.dir.join(rel))
    }

    /// Append `bytes` to `rel`, creating it and its directories.
    ///
    /// # Errors
    /// A link on the way or at the file, anything but a regular file there, or an I/O failure.
    pub fn append(&self, rel: &Path, bytes: &[u8]) -> std::io::Result<()> {
        crate::nofollow::append(&self.at(rel)?, bytes)
    }

    /// `rel` opened for appending, created with its directories, for a writer that keeps it open
    /// ([`crate::nofollow::open_append`]).
    ///
    /// # Errors
    /// A link on the way or at the file, anything but a regular file there, or an I/O failure.
    pub fn open_append(&self, rel: &Path) -> std::io::Result<std::fs::File> {
        crate::nofollow::open_append(&self.at(rel)?)
    }

    /// Replace `rel` with `bytes`: written to a fresh temporary file beside it (created exclusively,
    /// under a name of its own) and renamed over it.
    ///
    /// # Errors
    /// A link on the way or at the file, or an I/O failure.
    pub fn replace(&self, rel: &Path, bytes: &[u8]) -> std::io::Result<()> {
        crate::nofollow::write(&self.at(rel)?, bytes)
    }

    /// The bytes of `rel`, `None` when it is not there.
    ///
    /// # Errors
    /// A link on the way or at the file, anything but a regular file, or an I/O failure.
    pub fn read(&self, rel: &Path) -> std::io::Result<Option<Vec<u8>>> {
        crate::nofollow::read(&self.at(rel)?)
    }

    /// Move `from` to `to` (both under the root), the entry itself and never what a link names.
    ///
    /// # Errors
    /// A link on either path, `NotFound`, or an I/O failure.
    pub fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        let to = self.at(to)?;
        let (Some(dir), Some(name)) = (to.parent(), to.file_name()) else {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
        };
        crate::nofollow::rename_into(&self.at(from)?, dir, name)
    }

    /// Remove `rel` and everything under it; a link inside is removed, not followed.
    ///
    /// # Errors
    /// A link on the way, or an I/O failure.
    pub fn remove_tree(&self, rel: &Path) -> std::io::Result<()> {
        crate::nofollow::remove_tree(&self.at(rel)?)
    }

    /// The size of `rel`, not following a link at it; `None` when it is not there.
    #[must_use]
    pub fn size(&self, rel: &Path) -> Option<u64> {
        let path = self.at(rel).ok()?;
        fs::symlink_metadata(path)
            .ok()
            .filter(fs::Metadata::is_file)
            .map(|m| m.len())
    }
}

/// What [`load`] read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    /// Every record, de-duplicated on its natural key, oldest start first.
    pub records: Vec<Record>,
    /// Lines and files it could not read.
    pub skipped: u64,
}

/// `(year, month, day)` of the civil date `days` days after 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Days since 1970-01-01 of a civil date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The spool's day directory name for a Unix-ms time (UTC).
#[must_use]
pub fn day_name(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    format!("{y:04}-{m:02}-{d:02}")
}

/// An RFC 3339 UTC time (`2026-12-10T10:00:05.123Z`, fraction optional) as Unix ms.
#[must_use]
#[allow(clippy::many_single_char_names)] // the fields of a date and a time
pub fn iso_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[10] != b'T' || !s.ends_with('Z') {
        return None;
    }
    let day = day_of_name(&s[..10])?;
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())
            .flatten()
    };
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (h, m, sec) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if h > 23 || m > 59 || sec > 60 {
        return None;
    }
    let frac = &s[19..s.len() - 1];
    let ms = match frac.strip_prefix('.') {
        None if frac.is_empty() => 0,
        Some(f) if !f.is_empty() && f.len() <= 9 && f.bytes().all(|c| c.is_ascii_digit()) => {
            let f3 = format!("{f:0<3}");
            f3[..3].parse::<i64>().ok()?
        }
        _ => return None,
    };
    Some(day * DAY_MS + h * 3_600_000 + m * 60_000 + sec * 1000 + ms)
}

/// The day number of a day directory's name, or `None` for any other name.
fn day_of_name(name: &str) -> Option<i64> {
    let b = name.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |s: &str| -> Option<i64> {
        s.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| s.parse().ok())
            .flatten()
    };
    let (y, m, d) = (num(&name[..4])?, num(&name[5..7])?, num(&name[8..])?);
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days_from_civil(y, m, d))
}

/// A record id from the parts that make it unique: 16 hex digits of their BLAKE3 hash. Deterministic,
/// so a replayed fold writes the same ids.
#[must_use]
pub fn id_for(parts: &[&str]) -> String {
    let mut h = blake3::Hasher::new();
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    h.finalize().to_hex()[..16].to_owned()
}

/// Whether `s` is a record id: 16 lowercase hex digits.
#[must_use]
pub fn is_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// One record as its spool line (no newline), `"v"` first among its keys' sorted order.
///
/// # Errors
/// A serialization error, which a record of these types cannot produce.
pub fn encode(record: &Record) -> serde_json::Result<String> {
    let mut v = serde_json::to_value(record)?;
    if let Value::Object(m) = &mut v {
        m.insert("v".to_owned(), Value::from(RECORD_VERSION));
    }
    serde_json::to_string(&v)
}

fn take_str(m: &mut Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match m.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= MAX_FIELD_BYTES => Ok(Some(s)),
        Some(_) => Err(()),
    }
}

fn take_i64(m: &mut Map<String, Value>, key: &str) -> Result<Option<i64>, ()> {
    match m.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_i64().map(Some).ok_or(()),
        Some(_) => Err(()),
    }
}

/// Every string anywhere in a body's fields is bounded, so a forged line cannot smuggle text in a
/// field the format names.
fn strings_bounded(v: &Value) -> bool {
    match v {
        Value::String(s) => s.len() <= MAX_FIELD_BYTES,
        Value::Array(a) => a.len() <= 64 && a.iter().all(strings_bounded),
        Value::Object(o) => o.values().all(strings_bounded),
        _ => true,
    }
}

/// One spool line, decoded strictly: the version must be [`RECORD_VERSION`], the id and any parent
/// ids, the times ordered, and no field may be one the format does not name. `None` for anything
/// else.
#[must_use]
pub fn decode_line(line: &str) -> Option<Record> {
    if line.len() > MAX_LINE_BYTES {
        return None;
    }
    let Ok(Value::Object(mut m)) = serde_json::from_str::<Value>(line) else {
        return None;
    };
    if m.remove("v")?.as_u64()? != u64::from(RECORD_VERSION) {
        return None;
    }
    let Value::String(kind) = m.remove("kind")? else {
        return None;
    };
    let common = (|| -> Result<Common, ()> {
        Ok(Common {
            id: take_str(&mut m, "id")?.ok_or(())?,
            parent: take_str(&mut m, "parent")?,
            harness: take_str(&mut m, "harness")?,
            session: take_str(&mut m, "session")?,
            agent_id: take_str(&mut m, "agent_id")?,
            exec_request: take_i64(&mut m, "exec_request")?,
            start_ms: take_i64(&mut m, "start_ms")?.ok_or(())?,
            end_ms: take_i64(&mut m, "end_ms")?,
            source: take_str(&mut m, "source")?,
        })
    })()
    .ok()?;
    if !is_id(&common.id)
        || common.parent.as_deref().is_some_and(|p| !is_id(p))
        || common.end_ms.is_some_and(|e| e < common.start_ms)
        || common.start_ms < 0
    {
        return None;
    }
    let rest = Value::Object(m);
    if !strings_bounded(&rest) {
        return None;
    }
    let body = match kind.as_str() {
        "turn" => Body::Turn(serde_json::from_value::<Turn>(rest).ok()?),
        "tool" => Body::Tool(serde_json::from_value::<ToolCall>(rest).ok()?),
        "prompt" => Body::Prompt(serde_json::from_value::<Prompt>(rest).ok()?),
        "agent" => Body::Agent(serde_json::from_value::<AgentRun>(rest).ok()?),
        "proc" => Body::Proc(Box::new(serde_json::from_value::<Proc>(rest).ok()?)),
        "step" => Body::Step(serde_json::from_value::<Step>(rest).ok()?),
        "pool" => Body::Pool(serde_json::from_value::<PoolSample>(rest).ok()?),
        "wait" => Body::Wait(serde_json::from_value::<Wait>(rest).ok()?),
        _ => return None,
    };
    Some(Record { common, body })
}

/// The key records are de-duplicated on: a feed's natural key where it has one, so a replayed fold
/// is harmless; the record id otherwise.
fn natural_key(r: &Record) -> (u8, String, String, String) {
    let s = r.common.session.clone().unwrap_or_default();
    let a = r.common.agent_id.clone().unwrap_or_default();
    match &r.body {
        Body::Turn(t) => (0, s, a, t.request_id.clone()),
        Body::Tool(t) => (1, s, a, t.tool_use_id.clone()),
        Body::Agent(_) => (2, s, a, String::new()),
        Body::Prompt(_) => (3, s, a, r.common.start_ms.to_string()),
        Body::Proc(_) | Body::Step(_) | Body::Pool(_) | Body::Wait(_) => {
            (4, String::new(), String::new(), r.common.id.clone())
        }
    }
}

/// Merge `new` into `kept`, both with one natural key: an `otel` turn beats a log-derived one; an
/// agent run spans both; otherwise the one that reaches further wins.
fn merge(kept: &mut Record, new: Record) {
    match (&mut kept.body, &new.body) {
        (Body::Turn(_), Body::Turn(_)) => {
            let otel = |r: &Record| r.common.source.as_deref() == Some("otel");
            if otel(&new) && !otel(kept) {
                *kept = new;
            } else if otel(&new) == otel(kept) {
                // Two folds of one request (its lines straddled a fold): the earliest start, the
                // latest end, and the later reading's tokens, which are complete.
                let start = kept.common.start_ms.min(new.common.start_ms);
                if new.end_or_start() >= kept.end_or_start() {
                    *kept = new;
                }
                kept.common.start_ms = start;
            }
        }
        (Body::Agent(k), Body::Agent(n)) => {
            if k.agent_type.is_none() {
                k.agent_type.clone_from(&n.agent_type);
            }
            kept.common.start_ms = kept.common.start_ms.min(new.common.start_ms);
            kept.common.end_ms = match (kept.common.end_ms, new.common.end_ms) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
        }
        _ => {
            if new.end_or_start() > kept.end_or_start() {
                *kept = new;
            }
        }
    }
}

/// Fold decoded records into one de-duplicated list, oldest start first.
#[must_use]
pub fn dedup(records: impl IntoIterator<Item = Record>) -> Vec<Record> {
    let mut at: HashMap<(u8, String, String, String), usize> = HashMap::new();
    let mut out: Vec<Record> = Vec::new();
    for r in records {
        let key = natural_key(&r);
        if let Some(&i) = at.get(&key) {
            merge(&mut out[i], r);
        } else {
            at.insert(key, out.len());
            out.push(r);
        }
    }
    out.sort_by(|a, b| (a.common.start_ms, &a.common.id).cmp(&(b.common.start_ms, &b.common.id)));
    out
}

/// Decode a file's lines into `out`, counting each it skips.
fn read_file(path: &Path, out: &mut Vec<Record>, skipped: &mut u64) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        *skipped += 1;
        return;
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        *skipped += 1;
        return;
    }
    let Ok(bytes) = fs::read(path) else {
        *skipped += 1;
        return;
    };
    for line in bytes.split(|&b| b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match std::str::from_utf8(line).ok().and_then(decode_line) {
            Some(r) => out.push(r),
            None => *skipped += 1,
        }
    }
}

/// Every record in the spool at `dir` whose time overlaps `[since_ms, until_ms]`, de-duplicated.
/// Never fails: a missing spool is an empty one, and what cannot be read is counted in `skipped`.
#[must_use]
pub fn load(dir: &Path, since_ms: i64, until_ms: i64) -> Loaded {
    let mut raw = Vec::new();
    let mut skipped = 0;
    // A writer's file is named for the day it STARTED, so a record from today can sit in
    // yesterday's directory: one day earlier is read too.
    let first = since_ms.div_euclid(DAY_MS) - 1;
    let last = until_ms.div_euclid(DAY_MS);
    let Ok(days) = fs::read_dir(dir) else {
        return Loaded::default();
    };
    let mut day_dirs: Vec<(i64, PathBuf)> = days
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let day = day_of_name(&name)?;
            (first..=last).contains(&day).then(|| (day, e.path()))
        })
        .collect();
    day_dirs.sort();
    for (_, d) in day_dirs {
        if !fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()) {
            skipped += 1;
            continue;
        }
        let Ok(files) = fs::read_dir(&d) else {
            skipped += 1;
            continue;
        };
        let mut files: Vec<PathBuf> = files
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "ndjson"))
            .collect();
        files.sort();
        for f in files {
            read_file(&f, &mut raw, &mut skipped);
        }
    }
    raw.retain(|r| r.common.start_ms <= until_ms && r.end_or_start() >= since_ms);
    Loaded {
        records: dedup(raw),
        skipped,
    }
}

/// Append `records` to a new file of this writer's under the day directory for `now_ms`:
/// `<root>/<day>/<producer>.<pid>.<now_ms>.ndjson`, through the [`Root`], so never through a link.
/// Writes nothing for no records.
///
/// # Errors
/// A link on the way, or an I/O error creating the directory or writing the file.
pub fn append(root: &Root, producer: &str, now_ms: i64, records: &[Record]) -> std::io::Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let mut text = String::new();
    for r in records {
        let line = encode(r).map_err(std::io::Error::other)?;
        text.push_str(&line);
        text.push('\n');
    }
    let rel = Path::new(&day_name(now_ms))
        .join(format!("{producer}.{}.{now_ms}.ndjson", std::process::id()));
    root.append(&rel, text.as_bytes())
}

/// Remove the day directories more than `retain_days` days older than `now_ms`'s day. Only names
/// that are days are touched. Returns how many it removed.
#[must_use]
pub fn prune(root: &Root, now_ms: i64, retain_days: u32) -> usize {
    let cutoff = now_ms.div_euclid(DAY_MS) - i64::from(retain_days);
    let Ok(days) = fs::read_dir(root.path()) else {
        return 0;
    };
    let mut removed = 0;
    for e in days.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(day) = day_of_name(&name) else {
            continue;
        };
        // Removed through the root, so a link at the root, or at the day, is refused: a listing
        // through a planted link names another directory's entries.
        if day < cutoff
            && fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_dir())
            && root.remove_tree(Path::new(&name)).is_ok()
        {
            removed += 1;
        }
    }
    removed
}
