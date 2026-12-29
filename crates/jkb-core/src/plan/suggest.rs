//! Steering a task to the plan step it belongs to: a deterministic lexical scorer over the text the
//! store already holds, with no model call anywhere in it.
//!
//! The rule it replaces — *file a task under the step of the work that surfaced it* — was followed
//! literally and drifted: most new tasks went under one step because it was the step of whatever
//! surfaced them, and a step stopped grouping related work. [`suggest_steps`] answers instead which
//! steps a task's words and the files it names best match.
//!
//! **How "right step" is judged.** Each candidate step gets a document built from `items.content`
//! (no design CRDT is rendered): its own text (weight 3), its plan's and its design's titles (weight
//! 2), and the titles and bodies of the [`DOC_TASKS`] oldest tasks filed directly under it, of any
//! status (weight 1) — the work a step was founded with describes it better than what drifted in
//! later. Terms are lowercased runs of `[a-z0-9_-]` of three characters or more, less a fixed English
//! stopword list; paths (`crates/jkb-cli/src/doctor.rs`, `doctor.rs`, `crates/jkb-cli`) are extracted
//! too, whole, by file name and by crate, at three times their weight. A step scores
//! `Σ idf(t) · w(t) / (1 + ln(terms in its document))` over the terms it shares with the query, with
//! `idf = ln(1 + N/df)` over the candidates and `w` the larger of the term's weight in the document
//! and in the query. Ties break by uid, so the answer is a pure function of the store and the text.
//!
//! **Candidates** are the steps of the repo's designs, less triage steps, steps of archived plans,
//! and steps of retired designs. Steps already at [`plan::SPRINT_OPEN_CAP`] are scored but
//! never ranked — filed into they would only refuse, and suggested they would keep attracting the
//! work that filled them — and the best few are answered apart ([`Suggestions::full`]), so a task
//! whose area is full is told to add a sprint to that milestone instead of being sent elsewhere.
//!
//! It is a read: served on the daemon's reader connection, never on the writer thread. Measured on a
//! synthetic store the size of the real one (233 steps, 3,560 tasks, release build, a loaded machine;
//! `task::cap_tests::step_cap_cost`): 26 ms a call, against a 50 ms target. The first cut read each
//! step's open count and founding tasks with a query apiece and tokenized into a sorted map
//! allocating every term, and took 191 ms; one grouped count, one windowed read of every step's
//! founding tasks, and terms sliced from one lowercased copy of each text brought it to 26.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::Connection;

use jkb_types::ItemId;

use crate::design::{KIND, STEP_KIND};
use crate::plan::{self, Named, SPRINT_OPEN_CAP};
use crate::{item, Result};

/// How many matches a caller that names no limit is given.
pub const DEFAULT_LIMIT: usize = 3;
/// The most matches one answer holds.
pub const MAX_LIMIT: usize = 10;
/// How many of a step's tasks — the oldest, by item id — build its document.
pub const DOC_TASKS: usize = 30;
/// The most matched terms one match names.
pub const MAX_MATCHED: usize = 8;

const W_STEP: f64 = 3.0;
const W_TITLE: f64 = 2.0;
const W_TASK: f64 = 1.0;
const W_QUERY: f64 = 1.0;
const PATH_FACTOR: f64 = 3.0;

/// The file extensions a path term ends in.
const PATH_EXTENSIONS: &[&str] = &["rs", "md", "sh", "ts", "tsx", "json", "sql", "toml"];

/// Words too common to say what a task is about. Fixed, so a score never depends on anything but
/// the store and the text.
const STOPWORDS: &[&str] = &[
    "about", "above", "after", "again", "against", "all", "also", "and", "any", "are", "because",
    "been", "before", "being", "below", "between", "both", "but", "can", "could", "did", "does",
    "doing", "done", "down", "during", "each", "else", "even", "every", "few", "for", "from",
    "further", "had", "has", "have", "having", "her", "here", "hers", "him", "his", "how", "into",
    "its", "itself", "just", "may", "more", "most", "much", "must", "need", "needs", "not", "now",
    "off", "once", "one", "only", "other", "our", "ours", "out", "over", "own", "same", "she",
    "should", "since", "some", "such", "than", "that", "the", "their", "theirs", "them", "then",
    "there", "these", "they", "this", "those", "through", "too", "under", "until", "use", "used",
    "uses", "using", "very", "was", "way", "were", "what", "when", "where", "whether", "which",
    "while", "who", "whom", "why", "will", "with", "within", "without", "would", "yet", "you",
    "your", "yours",
];

/// A plan step a task's text matches, best first.
#[derive(Debug, Clone, PartialEq)]
pub struct StepMatch {
    /// The step's uid.
    pub uid: String,
    /// The step's text.
    pub text: String,
    /// The plan it is a step of.
    pub plan: Named,
    /// The design that plan belongs to.
    pub design: Named,
    /// How many open tasks are filed directly under it ([`plan::open_tasks_of_step`]).
    pub open: usize,
    /// Its score: higher is a better match, and only the order means anything.
    pub score: f64,
    /// The shared terms that scored, largest contribution first: why it was suggested.
    pub matched: Vec<String>,
}

/// How many of the best-matching **full** sprints an answer names beside the ranked list.
pub const FULL_LIMIT: usize = 3;

/// What [`suggest_steps`] answers: the ranked steps a task may be filed under, and apart from them
/// the full ones its text matches best.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Suggestions {
    /// The steps the text best matches, best first: never a full step, which would only refuse.
    pub steps: Vec<StepMatch>,
    /// The best [`FULL_LIMIT`] steps at [`SPRINT_OPEN_CAP`] that the text matches (any positive
    /// score), best first. Never filed into; what names the remedy when the area the text belongs
    /// to is full — add a sprint to the top one's milestone — rather than letting the ranked list
    /// suggest unrelated sprints, which is the drift the cap is against.
    pub full: Vec<StepMatch>,
}

/// The steps `text` best matches, at most `limit` of them (capped at [`MAX_LIMIT`]), best first:
/// those of repo `repo`'s designs, or of every repo's with `None`, and beside them the best full
/// ones ([`Suggestions::full`]). Only steps sharing a term with the text are answered, so a text
/// sharing nothing is suggested nothing.
///
/// # Errors
/// A database error.
pub fn suggest_steps(
    conn: &Connection,
    repo: Option<&str>,
    text: &str,
    limit: usize,
) -> Result<Suggestions> {
    suggest(conn, repo, text, limit, None)
}

/// [`suggest_steps`] for the existing task `task` — its title and body — leaving the step it is
/// already under out of the candidates: where it might be re-homed to.
///
/// # Errors
/// A database error.
pub fn suggest_for_task(
    conn: &Connection,
    repo: Option<&str>,
    task: ItemId,
    limit: usize,
) -> Result<Suggestions> {
    let text = item::get(conn, task)?
        .and_then(|m| m.content)
        .unwrap_or_default();
    let own = plan::step_of(conn, task)?;
    suggest(conn, repo, &text, limit, own)
}

/// The query's terms with their weights, sorted, so a score sums in the same order every time.
type Terms = BTreeMap<String, f64>;
/// A document's terms with their weights: only looked up, and counted.
type DocTerms = HashMap<String, f64>;

struct Candidate {
    uid: String,
    text: String,
    plan: Named,
    design: Named,
    open: usize,
    terms: DocTerms,
    /// At [`SPRINT_OPEN_CAP`]: scored for [`Suggestions::full`], never ranked.
    full: bool,
}

fn suggest(
    conn: &Connection,
    repo: Option<&str>,
    text: &str,
    limit: usize,
    exclude: Option<ItemId>,
) -> Result<Suggestions> {
    let limit = limit.min(MAX_LIMIT);
    let mut query = Terms::new();
    add_terms(&mut query, text, W_QUERY);
    if limit == 0 || query.is_empty() {
        return Ok(Suggestions::default());
    }
    let candidates = candidates(conn, repo, exclude)?;
    // Document frequency over the steps that may be ranked, for the query's terms only: the full
    // ones are scored against the same numbers, so naming them changes no ranked score.
    let mut df: HashMap<&str, usize> = HashMap::new();
    for c in candidates.iter().filter(|c| !c.full) {
        for t in query.keys() {
            if c.terms.contains_key(t) {
                *df.entry(t.as_str()).or_default() += 1;
            }
        }
    }
    #[allow(clippy::cast_precision_loss)] // a candidate count, far below 2^52
    let n = candidates.iter().filter(|c| !c.full).count().max(1) as f64;
    let mut scored: Vec<StepMatch> = Vec::new();
    let mut full: Vec<StepMatch> = Vec::new();
    for c in candidates {
        let mut shared: Vec<(f64, String)> = Vec::new();
        // In the query's (sorted) order, so the sum is the same every time.
        for (t, wq) in &query {
            let Some(wd) = c.terms.get(t) else {
                continue;
            };
            #[allow(clippy::cast_precision_loss)]
            let df = df.get(t.as_str()).copied().unwrap_or(1).max(1) as f64;
            let idf = (1.0 + n / df).ln();
            shared.push((idf * wd.max(*wq), t.clone()));
        }
        if shared.is_empty() {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        let len = c.terms.len().max(1) as f64;
        let score = shared.iter().map(|(s, _)| s).sum::<f64>() / (1.0 + len.ln());
        if score <= 0.0 || !score.is_finite() {
            continue;
        }
        shared.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let into = if c.full { &mut full } else { &mut scored };
        into.push(StepMatch {
            uid: c.uid,
            text: c.text,
            plan: c.plan,
            design: c.design,
            open: c.open,
            score,
            matched: shared
                .into_iter()
                .take(MAX_MATCHED)
                .map(|(_, t)| t)
                .collect(),
        });
    }
    let best_first =
        |a: &StepMatch, b: &StepMatch| b.score.total_cmp(&a.score).then_with(|| a.uid.cmp(&b.uid));
    scored.sort_by(best_first);
    scored.truncate(limit);
    full.sort_by(best_first);
    full.truncate(FULL_LIMIT);
    Ok(Suggestions {
        steps: scored,
        full,
    })
}

/// Every step that may be suggested, with its document, in uid order.
fn candidates(
    conn: &Connection,
    repo: Option<&str>,
    exclude: Option<ItemId>,
) -> Result<Vec<Candidate>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT s.id, s.uid, COALESCE(s.content, ''),
                p.id, p.uid, COALESCE(p.content, ''),
                d.id, d.uid, COALESCE(d.content, '')
           FROM items s
           JOIN containment cs ON cs.child_item_id = s.id
           JOIN items p ON p.id = cs.parent_item_id AND p.kind = '{plan_kind}'
           JOIN containment cp ON cp.child_item_id = p.id
           JOIN items d ON d.id = cp.parent_item_id AND d.kind = '{KIND}'
          WHERE s.kind = '{STEP_KIND}'
          ORDER BY s.uid",
        plan_kind = plan::PLAN_KIND,
    ))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                ItemId::new(r.get(3)?),
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                ItemId::new(r.get(6)?),
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let prefix = repo.map(|r| format!("{}/{r}", crate::design::ROOT));
    // Every step's open count and founding tasks in one query each, rather than two per step.
    let open_of = open_counts(conn)?;
    let mut founding = founding_tasks(conn)?;
    let mut in_repo: HashMap<ItemId, bool> = HashMap::new();
    let mut archived: HashMap<ItemId, bool> = HashMap::new();
    let mut retired: HashMap<ItemId, bool> = HashMap::new();
    let mut out = Vec::new();
    for (id, uid, text, plan_id, plan_uid, plan_text, design_id, design_uid, design_text) in rows {
        if Some(id) == exclude || plan::is_triage_step_uid(&uid) {
            continue;
        }
        if let Some(prefix) = &prefix {
            let keep = if let Some(k) = in_repo.get(&design_id) {
                *k
            } else {
                let k = item::primary_namespace(conn, design_id)?
                    .is_some_and(|n| n == *prefix || n.starts_with(&format!("{prefix}/")));
                in_repo.insert(design_id, k);
                k
            };
            if !keep {
                continue;
            }
        }
        let open = open_of.get(&id).copied().unwrap_or(0);
        let full = open >= SPRINT_OPEN_CAP;
        let is_archived = if let Some(a) = archived.get(&plan_id) {
            *a
        } else {
            let a = plan_archived(conn, plan_id)?;
            archived.insert(plan_id, a);
            a
        };
        // Retirement is the design's (or an enclosing one's), so asked once per design.
        let is_retired = if let Some(r) = retired.get(&design_id) {
            *r
        } else {
            let r = plan::retired_design_of_step(conn, id)?.is_some();
            retired.insert(design_id, r);
            r
        };
        if is_archived || is_retired {
            continue;
        }
        let mut terms = DocTerms::new();
        add_terms(&mut terms, &text, W_STEP);
        add_terms(&mut terms, &plan_text, W_TITLE);
        add_terms(&mut terms, &design_text, W_TITLE);
        for content in founding.remove(&id).unwrap_or_default() {
            add_terms(&mut terms, &content, W_TASK);
        }
        out.push(Candidate {
            uid,
            text,
            plan: Named {
                uid: plan_uid,
                text: plan_text,
            },
            design: Named {
                uid: design_uid,
                text: design_text,
            },
            open,
            terms,
            full,
        });
    }
    Ok(out)
}

/// A plan every one of whose steps has tasks, all terminal: by the count `archived` reads.
fn plan_archived(conn: &Connection, plan_id: ItemId) -> Result<bool> {
    let steps: Vec<i64> = conn
        .prepare_cached(&format!(
            "SELECT i.id FROM containment c JOIN items i ON i.id = c.child_item_id
              WHERE c.parent_item_id = ?1 AND i.kind = '{STEP_KIND}'"
        ))?
        .query_map([plan_id.get()], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if steps.is_empty() {
        return Ok(false);
    }
    for step in steps {
        if !plan::step_tasks(conn, ItemId::new(step))?.finished() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Every plan step's open-task count, by the rule [`plan::open_tasks_of_step`] counts one step's: its
/// direct children of kind `task`, not terminal. One grouped query.
fn open_counts(conn: &Connection) -> Result<HashMap<ItemId, usize>> {
    let rows = conn
        .prepare_cached(&format!(
            "SELECT c.parent_item_id, COUNT(*) FROM containment c
               JOIN items s ON s.id = c.parent_item_id AND s.kind = '{STEP_KIND}'
               JOIN items i ON i.id = c.child_item_id
              WHERE i.kind = 'task' AND {not_terminal}
              GROUP BY c.parent_item_id",
            not_terminal = jkb_types::sql_not_terminal!("i.status"),
        ))?
        .query_map([], |r| {
            Ok((
                ItemId::new(r.get(0)?),
                usize::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Every plan step's founding tasks: the contents of the [`DOC_TASKS`] oldest (by item id) filed
/// directly under it, of any status. One windowed query.
fn founding_tasks(conn: &Connection) -> Result<HashMap<ItemId, Vec<String>>> {
    let limit = i64::try_from(DOC_TASKS).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT parent, content FROM (
             SELECT c.parent_item_id AS parent, COALESCE(i.content, '') AS content,
                    ROW_NUMBER() OVER (PARTITION BY c.parent_item_id ORDER BY i.id) AS n
               FROM containment c
               JOIN items s ON s.id = c.parent_item_id AND s.kind = '{STEP_KIND}'
               JOIN items i ON i.id = c.child_item_id
              WHERE i.kind = 'task')
          WHERE n <= ?1 ORDER BY parent, n"
    ))?;
    let mut out: HashMap<ItemId, Vec<String>> = HashMap::new();
    let rows = stmt.query_map([limit], |r| {
        Ok((ItemId::new(r.get(0)?), r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (step, content) = row?;
        out.entry(step).or_default().push(content);
    }
    Ok(out)
}

/// Where terms are collected: the query's sorted map, or a document's hash map. A term met twice
/// keeps the larger weight; the string is allocated only when the term is new.
trait TermSink {
    fn put(&mut self, term: &str, weight: f64);
}

impl TermSink for Terms {
    fn put(&mut self, term: &str, weight: f64) {
        match self.get_mut(term) {
            Some(w) => *w = w.max(weight),
            None => {
                self.insert(term.to_owned(), weight);
            }
        }
    }
}

impl TermSink for DocTerms {
    fn put(&mut self, term: &str, weight: f64) {
        match self.get_mut(term) {
            Some(w) => *w = w.max(weight),
            None => {
                self.insert(term.to_owned(), weight);
            }
        }
    }
}

/// Add `text`'s terms to `terms` at `weight`: its words, and its paths at [`PATH_FACTOR`] times.
/// The text is lowercased once, and every term is a slice of it.
fn add_terms(terms: &mut impl TermSink, text: &str, weight: f64) {
    let lower = text.to_lowercase();
    for word in word_terms(&lower) {
        terms.put(word, weight);
    }
    for path in path_terms(&lower) {
        terms.put(path, weight * PATH_FACTOR);
    }
}

/// The word terms of lowercased `lower`: runs of `[a-z0-9_-]`, trimmed of `-`/`_` at either end, of
/// three characters or more, not stopwords.
fn word_terms(lower: &str) -> impl Iterator<Item = &str> {
    lower
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'))
        .map(|w| w.trim_matches(|c| c == '-' || c == '_'))
        .filter(|w| w.len() >= 3 && STOPWORDS.binary_search(w).is_err())
}

/// The path terms of lowercased `lower`: each path-like run (`[\w./-]+` ending in one of
/// [`PATH_EXTENSIONS`], or naming `crates/<name>`), whole, by its file name, and by its crate.
fn path_terms(lower: &str) -> impl Iterator<Item = &str> {
    lower
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '-')))
        .flat_map(|run| {
            let run = run.trim_end_matches(['.', '/']);
            let run = run.strip_prefix("./").unwrap_or(run);
            let file = run.rsplit('/').next().unwrap_or(run);
            let has_ext = file
                .rsplit_once('.')
                .is_some_and(|(stem, ext)| !stem.is_empty() && PATH_EXTENSIONS.contains(&ext));
            let krate = run.find("crates/").and_then(|at| {
                let start = at + "crates/".len();
                let name = run[start..].split('/').next().unwrap_or("");
                (!name.is_empty()).then(|| &run[at..start + name.len()])
            });
            let (whole, file) = if has_ext {
                (Some(run), Some(file))
            } else {
                (None, None)
            };
            whole.into_iter().chain(file).chain(krate)
        })
}

/// The word terms of `text` ([`add_terms`]'s), as a set.
#[must_use]
pub fn words(text: &str) -> BTreeSet<String> {
    word_terms(&text.to_lowercase())
        .map(str::to_owned)
        .collect()
}

/// The path terms of `text` ([`add_terms`]'s), as a set.
#[must_use]
pub fn paths(text: &str) -> BTreeSet<String> {
    path_terms(&text.to_lowercase())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
#[path = "suggest_tests.rs"]
mod tests;
