//! A repository's forge pin: the operator's statement of which forge repository a `repos/<key>` is
//! (the "coordinator reads forge CI results" design, §1). Following [`crate::protected`].
//!
//! **Origin is evidence, never authority.** The dev container can rewrite a checkout's `origin`, so
//! nothing here takes a [`ForgeId`] from one: the pin is written by [`set`] alone, which the
//! `repo.forge` op runs for the operator alone, and the host's CI poller reads it through [`get`]
//! alone. An `origin` is only a proposal shown beside the pin ([`proposal`]) and a cross-check that
//! can refuse a watch but never redirect one ([`check_origin`]).
//!
//! Kept in the `repos/<key>` namespace's metadata under [`FORGE_KEY`], so a pin is changelogged and
//! undoable like any metadata write, and the repository key is resolved by
//! [`crate::protected::resolve_repo`]: `JKB` reads `jkb`'s pin, never a lookalike namespace's.
//!
//! **A forge move retires the pull request numbers recorded before it.** A number names a pull
//! request within one forge repository, and a new repository's numbers restart at 1, so a re-pin to
//! another numeric id is a move: [`set`] refuses it unless told (`--moved`), and then records a
//! forge epoch under [`EPOCHS_KEY`] in the same write — the transition log's high-water mark. Every
//! reader of a recorded number asks [`pr_epoch`] and [`retires`]; a retired number is shown as the
//! old repository's ([`pr_label`]) and never looked up.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use jkb_types::forge::{github_slug, ForgeId, PinnedForge};
use jkb_types::ItemId;

use crate::{ns, protected, Result, WriteMeta};

/// The metadata key on `repos/<key>` holding the pin.
pub const FORGE_KEY: &str = "forge";

/// The metadata key on `repos/<key>` holding its forge epochs: a list, appended to by
/// [`set`]'s `moved` alone, of the moves to a new forge repository ([`ForgeEpoch`]).
pub const EPOCHS_KEY: &str = "forge_epochs";

/// The pin as stored: private to this module, so the only way from the store to a [`PinnedForge`]
/// is [`get`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    id: String,
    repo_id: u64,
    pinned_by: String,
    pinned_at: String,
}

fn validation(why: impl Into<String>) -> crate::Error {
    jkb_types::Error::Validation(why.into()).into()
}

fn pin_in(metadata: Option<&Value>) -> Option<PinnedForge> {
    let stored: Stored = serde_json::from_value(metadata?.get(FORGE_KEY)?.clone()).ok()?;
    let id = ForgeId::parse(&stored.id).ok()?;
    Some(PinnedForge::new(
        id,
        stored.repo_id,
        stored.pinned_by,
        stored.pinned_at,
    ))
}

/// `repo`'s pin ([`protected::resolve_repo`]: in any ASCII case, the registered repository's), or
/// `None` when it has none. A malformed stored pin reads as none.
///
/// # Errors
/// A malformed or ambiguous repository key; a database error.
pub fn get(conn: &Connection, repo: &str) -> Result<Option<PinnedForge>> {
    let Some(id) = protected::repo_namespace(conn, repo)? else {
        return Ok(None);
    };
    Ok(pin_in(ns::get_metadata(conn, id)?.as_ref()))
}

/// Pin `repo` to `forge`, the repository the forge numbers `repo_id`, as `pinned_by` — or, with
/// `None`, clear the pin. Merges into the namespace's metadata, as [`protected::set`] does. Answers
/// the pin as it now stands. Run only by the `repo.forge` op, which is the operator's.
///
/// **A pin whose `repo_id` changes is a forge move**, and pull request numbers restart in the new
/// repository. So a re-pin to another `repo_id` is refused unless `moved` says so, and `moved`
/// appends a [`ForgeEpoch`] under [`EPOCHS_KEY`] in this same metadata write: every transition
/// recorded so far names the earlier repository's pull requests. `moved` is refused for a re-pin to
/// the same `repo_id` (a rename is not a move) and for a clear, and allowed with no pin stored (the
/// numbers recorded so far are another repository's). A clear keeps the epochs: they are facts
/// about the recorded numbers, not about the pin. `jkb undo` of the moving write takes back the pin
/// and the epoch together.
///
/// # Errors
/// A malformed key; a refused move as above; a database error.
pub fn set(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    forge: Option<(ForgeId, u64)>,
    moved: bool,
    pinned_by: &str,
) -> Result<Option<PinnedForge>> {
    let id = protected::ensure_repo_namespace(conn, meta, repo)?;
    let mut metadata = ns::get_metadata(conn, id)?.unwrap_or_else(|| json!({}));
    if !metadata.is_object() {
        metadata = json!({});
    }
    let before = pin_in(Some(&metadata));
    let Some(obj) = metadata.as_object_mut() else {
        return Err(validation("a namespace's metadata is an object"));
    };
    match forge {
        None => {
            if moved {
                return Err(validation(
                    "a forge move names the repository moved to: pass --moved with --set",
                ));
            }
            if obj.remove(FORGE_KEY).is_none() {
                return Ok(None);
            }
        }
        Some((forge, repo_id)) => {
            let changed = before.as_ref().is_some_and(|p| p.repo_id() != repo_id);
            if changed && !moved {
                let old = before.as_ref().map_or(0, PinnedForge::repo_id);
                return Err(validation(format!(
                    "{forge} is another repository than the pin's (GitHub id {old}, now \
                     {repo_id}): its pull request numbers restart, so a recorded number would \
                     name another pull request there. If the repository moved, pass --moved"
                )));
            }
            if moved && !changed && before.is_some() {
                return Err(validation(format!(
                    "{forge} is the repository already pinned (GitHub id {repo_id}): renaming \
                     a repository is not a move, so drop --moved"
                )));
            }
            let at: String =
                conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |r| {
                    r.get(0)
                })?;
            if moved {
                let hwm: i64 = conn.query_row(
                    "SELECT coalesce(max(id), 0) FROM task_transitions",
                    [],
                    |r| r.get(0),
                )?;
                let epoch = StoredEpoch {
                    transitions_hwm: hwm,
                    from: before.as_ref().map(|p| p.id().to_string()),
                    from_repo_id: before.as_ref().map(PinnedForge::repo_id),
                    to: forge.to_string(),
                    to_repo_id: repo_id,
                    moved_at: at.clone(),
                    moved_by: pinned_by.to_owned(),
                };
                let value = serde_json::to_value(&epoch)
                    .map_err(|e| validation(format!("cannot store the forge epoch: {e}")))?;
                let list = obj
                    .entry(EPOCHS_KEY.to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                match list.as_array_mut() {
                    Some(a) => a.push(value),
                    // A malformed list already retires every number; keep it as it is (it is
                    // evidence), and refuse rather than replace it.
                    None => {
                        return Err(validation(format!(
                            "the stored {EPOCHS_KEY} is not a list, so another epoch cannot be \
                             appended to it: every recorded pull request number is already \
                             retired"
                        )))
                    }
                }
            }
            let stored = Stored {
                id: forge.to_string(),
                repo_id,
                pinned_by: pinned_by.to_owned(),
                pinned_at: at,
            };
            let value = serde_json::to_value(&stored)
                .map_err(|e| validation(format!("cannot store the pin: {e}")))?;
            obj.insert(FORGE_KEY.to_owned(), value);
        }
    }
    ns::set_metadata(conn, meta, id, &metadata)?;
    Ok(pin_in(Some(&metadata)))
}

// ---- forge epochs --------------------------------------------------------------------------------

/// One forge move as stored: private, so the store is read only through [`epochs`] and
/// [`pr_epoch`], which fail closed on an entry that does not parse.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEpoch {
    transitions_hwm: i64,
    from: Option<String>,
    from_repo_id: Option<u64>,
    to: String,
    to_repo_id: u64,
    moved_at: String,
    moved_by: String,
}

/// One forge move, as a display shows it: transitions with an id at or below `transitions_hwm`
/// name the earlier repository's pull requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeEpoch {
    /// The transition log's high-water mark at the move.
    pub transitions_hwm: i64,
    /// The pin it replaced (`github:<owner>/<name>`), if one was stored.
    pub from: Option<String>,
    /// That pin's numeric id.
    pub from_repo_id: Option<u64>,
    /// The repository moved to.
    pub to: String,
    /// Its numeric id.
    pub to_repo_id: u64,
    /// When.
    pub moved_at: String,
    /// Who.
    pub moved_by: String,
}

/// A repository's forge epochs as stored, in the order they were recorded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Epochs {
    /// The entries that parse.
    pub list: Vec<ForgeEpoch>,
    /// Whether any entry (or the list itself) does not parse: then every recorded number is
    /// retired ([`MALFORMED_EPOCH`]).
    pub malformed: bool,
}

/// The epoch a malformed entry reads as: every recorded number is retired. Failing closed costs one
/// rediscovery by branch; failing open could close the wrong task.
pub const MALFORMED_EPOCH: i64 = i64::MAX;

fn epochs_in(metadata: Option<&Value>) -> Epochs {
    let Some(raw) = metadata.and_then(|m| m.get(EPOCHS_KEY)) else {
        return Epochs::default();
    };
    let Some(items) = raw.as_array() else {
        return Epochs {
            list: Vec::new(),
            malformed: true,
        };
    };
    let mut out = Epochs::default();
    for item in items {
        match serde_json::from_value::<StoredEpoch>(item.clone()) {
            Ok(e) => out.list.push(ForgeEpoch {
                transitions_hwm: e.transitions_hwm,
                from: e.from,
                from_repo_id: e.from_repo_id,
                to: e.to,
                to_repo_id: e.to_repo_id,
                moved_at: e.moved_at,
                moved_by: e.moved_by,
            }),
            Err(_) => out.malformed = true,
        }
    }
    out
}

impl Epochs {
    /// The newest high-water mark: [`MALFORMED_EPOCH`] when anything is malformed, `None` with no
    /// epoch at all.
    #[must_use]
    pub fn newest(&self) -> Option<i64> {
        if self.malformed {
            Some(MALFORMED_EPOCH)
        } else {
            self.list.iter().map(|e| e.transitions_hwm).max()
        }
    }
}

/// `repo`'s forge epochs ([`protected::resolve_repo`]: in any ASCII case).
///
/// # Errors
/// A malformed or ambiguous repository key; a database error.
pub fn epochs(conn: &Connection, repo: &str) -> Result<Epochs> {
    let Some(id) = protected::repo_namespace(conn, repo)? else {
        return Ok(Epochs::default());
    };
    Ok(epochs_in(ns::get_metadata(conn, id)?.as_ref()))
}

/// Every `repos/<key>` that records a forge epoch, with its newest high-water mark
/// ([`Epochs::newest`]). Empty on a database that never moved a repository, which lets a reader
/// skip the epoch altogether.
///
/// # Errors
/// A database error.
pub fn standing_epochs(conn: &Connection) -> Result<Vec<(String, i64)>> {
    let mut out = Vec::new();
    for (id, path) in ns::children(conn, "repos")? {
        let Some(key) = path.strip_prefix("repos/") else {
            continue;
        };
        if let Some(hwm) = epochs_in(ns::get_metadata(conn, id)?.as_ref()).newest() {
            out.push((key.to_owned(), hwm));
        }
    }
    Ok(out)
}

/// The forge epoch of `task`: the newest over the repositories its `repo=` facets name, matched
/// ignoring ASCII case (the [`protected::resolve_repo`] rule; a key is stored as it resolved).
/// A task with no `repo=` facet takes the newest epoch of any repository: never closing on a wrong
/// number is worth one rediscovery by branch. `None` when no epoch applies.
///
/// # Errors
/// A database error.
pub fn pr_epoch(conn: &Connection, task: ItemId) -> Result<Option<i64>> {
    pr_epoch_in(conn, &standing_epochs(conn)?, task)
}

/// [`pr_epoch`] over [`standing_epochs`] already read, for a reader of many tasks.
///
/// # Errors
/// A database error.
pub fn pr_epoch_in(
    conn: &Connection,
    standing: &[(String, i64)],
    task: ItemId,
) -> Result<Option<i64>> {
    if standing.is_empty() {
        return Ok(None);
    }
    Ok(epoch_for(standing, &repos_of(conn, task)?))
}

/// The `repo=` facet values of `task`.
fn repos_of(conn: &Connection, task: ItemId) -> Result<Vec<String>> {
    Ok(crate::tag::applications(conn, task)?
        .into_iter()
        .filter_map(|(f, v)| (f == crate::location::FACET_REPO).then_some(v))
        .collect())
}

/// [`pr_epoch`] over epochs and facets already in hand.
fn epoch_for(standing: &[(String, i64)], repos: &[String]) -> Option<i64> {
    standing
        .iter()
        .filter(|(key, _)| repos.is_empty() || repos.iter().any(|r| r.eq_ignore_ascii_case(key)))
        .map(|(_, hwm)| *hwm)
        .max()
}

/// How every display names a recorded pull request: `PR #5`, or `PR #5 (old repository)` for one
/// recorded before a forge move ([`retires`]), which no display may link.
#[must_use]
pub fn pr_label(number: i64, old_repository: bool) -> String {
    if old_repository {
        format!("PR #{number} (old repository)")
    } else {
        format!("PR #{number}")
    }
}

/// Whether the transition with id `transition_id` is retired by `epoch` ([`pr_epoch`]): recorded at
/// or before the move, so its pull request number names the earlier repository's pull request.
/// **The one comparison**: every reader of a recorded number calls it, never `<=` inline.
#[must_use]
pub fn retires(epoch: Option<i64>, transition_id: i64) -> bool {
    epoch.is_some_and(|e| transition_id <= e)
}

/// What `origin` proposes: the GitHub repository its URL names. Shown to the operator as "proposed
/// from origin, not confirmed"; no watch, URL or token is ever chosen by it.
#[must_use]
pub fn proposal(origin: Option<&str>) -> Option<ForgeId> {
    origin.and_then(github_slug)
}

/// The host of a remote URL, without any user info, for a refusal to name: never the whole URL,
/// which can carry a credential.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    // `git@github.com:o/n` has no scheme: its host ends at the `:`.
    let host = host.split(':').next().unwrap_or_default();
    if host.is_empty() {
        "an unnamed host".to_owned()
    } else {
        host.to_ascii_lowercase()
    }
}

/// Cross-check `pin` against the host checkout's `origin`: a different repository (ignoring case), a
/// missing origin, or one not on GitHub each refuse, naming only the URL's host. A mismatch can only
/// refuse, never redirect.
///
/// # Errors
/// The refusal's reason.
pub fn check_origin(pin: &PinnedForge, origin: Option<&str>) -> std::result::Result<(), String> {
    let Some(url) = origin else {
        return Err(format!(
            "the host checkout has no origin to cross-check {} against",
            pin.id()
        ));
    };
    match github_slug(url) {
        None => Err(format!(
            "the host checkout's origin is not a GitHub repository (it is on {}), so it cannot \
             confirm the pin {}",
            host_of(url),
            pin.id()
        )),
        Some(id) if id != *pin.id() => Err(format!(
            "the host checkout's origin (on {}) names another repository than the pin {}: \
             re-pin, or fix the origin",
            host_of(url),
            pin.id()
        )),
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    fn pin(db: &Db, repo: &str, id: &str, n: u64) -> Option<PinnedForge> {
        try_pin(db, repo, id, n, false).unwrap()
    }

    fn try_pin(db: &Db, repo: &str, id: &str, n: u64, moved: bool) -> Result<Option<PinnedForge>> {
        let (repo, id) = (repo.to_owned(), id.to_owned());
        db.write_txn("t", move |c, m| {
            set(
                c,
                m,
                &repo,
                Some((ForgeId::parse(&id).unwrap(), n)),
                moved,
                "operator",
            )
        })
    }

    /// A task in `repo` (its `repo=` facet, when given) with `prs` recorded, one note each.
    fn a_task_with_prs(db: &Db, uid: &str, repo: Option<&str>, prs: &[i64]) -> ItemId {
        let (uid, repo, prs) = (uid.to_owned(), repo.map(str::to_owned), prs.to_vec());
        db.write_txn("t", move |c, m| {
            let id = crate::task::create(
                c,
                m,
                &crate::task::NewTask::new(&uid, "T", crate::task::Under::inbox_of("t")),
            )?;
            if let Some(r) = &repo {
                crate::tag::apply(c, m, id, crate::location::FACET_REPO, r)?;
            }
            for n in prs {
                crate::transition::note(
                    c,
                    m,
                    id,
                    &crate::lifecycle::TaskFacts::default(),
                    &crate::transition::Labels {
                        pr_number: Some(n),
                        ..crate::transition::Labels::default()
                    },
                )?;
            }
            Ok(id)
        })
        .unwrap()
    }

    fn max_transition(db: &Db) -> i64 {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT coalesce(max(id), 0) FROM task_transitions",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    }

    fn landing_of(db: &Db, id: ItemId) -> crate::transition::Landing {
        db.read(move |c| crate::transition::landing(c, id)).unwrap()
    }

    #[test]
    fn a_first_pin_records_an_epoch_only_when_moved() {
        let db = Db::open_in_memory().unwrap();
        a_task_with_prs(&db, "task:a", Some("jkb"), &[5]);
        pin(&db, "jkb", "github:o/r", 42);
        assert_eq!(db.read(|c| epochs(c, "jkb")).unwrap(), Epochs::default());
        assert!(db.read(|c| standing_epochs(c)).unwrap().is_empty());

        let db = Db::open_in_memory().unwrap();
        a_task_with_prs(&db, "task:a", Some("jkb"), &[5]);
        let hwm = max_transition(&db);
        assert!(hwm > 0);
        try_pin(&db, "jkb", "github:o/r", 42, true).unwrap();
        let e = db.read(|c| epochs(c, "JKB")).unwrap();
        assert!(!e.malformed);
        assert_eq!(e.list.len(), 1);
        assert_eq!(e.list[0].transitions_hwm, hwm);
        assert_eq!(
            (e.list[0].from.as_deref(), e.list[0].from_repo_id),
            (None, None)
        );
        assert_eq!(
            (e.list[0].to.as_str(), e.list[0].to_repo_id),
            ("github:o/r", 42)
        );
        assert_eq!(e.list[0].moved_by, "operator");
        assert_eq!(
            db.read(|c| standing_epochs(c)).unwrap(),
            [("jkb".to_owned(), hwm)]
        );
    }

    #[test]
    fn a_re_pin_is_a_move_exactly_when_the_repo_id_changes() {
        let db = Db::open_in_memory().unwrap();
        pin(&db, "jkb", "github:o/r", 42);
        // The same repository, renamed: not a move.
        let e = try_pin(&db, "jkb", "github:o/renamed", 42, true).unwrap_err();
        assert!(e.to_string().contains("not a move"), "{e}");
        pin(&db, "jkb", "github:o/renamed", 42);
        // Another repository, unannounced: refused, and nothing changed.
        let e = try_pin(&db, "jkb", "github:o/r", 43, false).unwrap_err();
        assert!(e.to_string().contains("--moved"), "{e}");
        assert_eq!(db.read(|c| get(c, "jkb")).unwrap().unwrap().repo_id(), 42);
        // Announced: a first epoch, then a second.
        a_task_with_prs(&db, "task:a", Some("jkb"), &[5]);
        try_pin(&db, "jkb", "github:o/r", 43, true).unwrap();
        a_task_with_prs(&db, "task:b", Some("jkb"), &[6]);
        try_pin(&db, "jkb", "github:o/r", 44, true).unwrap();
        let e = db.read(|c| epochs(c, "jkb")).unwrap();
        assert_eq!(e.list.len(), 2);
        assert_eq!(e.list[0].from_repo_id, Some(42));
        assert_eq!(e.list[1].from_repo_id, Some(43));
        assert!(e.list[0].transitions_hwm < e.list[1].transitions_hwm);
        assert_eq!(e.newest(), Some(e.list[1].transitions_hwm));
        // A move is never a clear.
        let e = db
            .write_txn("t", |c, m| set(c, m, "jkb", None, true, "operator"))
            .unwrap_err();
        assert!(e.to_string().contains("--set"), "{e}");
    }

    #[test]
    fn a_clear_keeps_the_epochs() {
        let db = Db::open_in_memory().unwrap();
        let id = a_task_with_prs(&db, "task:a", Some("jkb"), &[5]);
        try_pin(&db, "jkb", "github:o/r", 42, true).unwrap();
        db.write_txn("t", |c, m| set(c, m, "jkb", None, false, "operator"))
            .unwrap();
        assert_eq!(db.read(|c| get(c, "jkb")).unwrap(), None);
        assert_eq!(db.read(|c| epochs(c, "jkb")).unwrap().list.len(), 1);
        assert_eq!(landing_of(&db, id).pr_number(), None);
    }

    /// `jkb undo` of the moving `--set` takes back the pin and the epoch together, and lookups see
    /// the old number again: the remedy for a mistaken move.
    #[test]
    fn undo_of_a_move_restores_the_pin_and_the_numbers() {
        let db = Db::open_in_memory().unwrap();
        let id = a_task_with_prs(&db, "task:a", Some("jkb"), &[5]);
        pin(&db, "jkb", "github:o/r", 42);
        let txn = db
            .write_txn("t", |c, m| {
                set(
                    c,
                    m,
                    "jkb",
                    Some((ForgeId::parse("github:o/r").unwrap(), 43)),
                    true,
                    "operator",
                )?;
                Ok(m.txn_id)
            })
            .unwrap();
        assert_eq!(landing_of(&db, id).pr_number(), None);
        db.write_txn("t", move |c, m| crate::undo::undo(c, m, txn))
            .unwrap();
        assert_eq!(db.read(|c| get(c, "jkb")).unwrap().unwrap().repo_id(), 42);
        assert_eq!(db.read(|c| epochs(c, "jkb")).unwrap(), Epochs::default());
        assert_eq!(landing_of(&db, id).pr_number(), Some(5));
        assert_eq!(landing_of(&db, id).shown_pr(), Some((5, false)));
    }

    /// A stored epoch that does not parse retires every recorded number: failing closed costs one
    /// rediscovery, failing open could close the wrong task.
    #[test]
    fn a_malformed_epoch_retires_every_number() {
        for bad in [
            json!("not a list"),
            json!([{ "transitions_hwm": 1 }]),
            json!([{ "transitions_hwm": 1, "from": null, "from_repo_id": null, "to": "github:o/r",
                     "to_repo_id": 1, "moved_at": "t", "moved_by": "o", "extra": 1 }]),
        ] {
            let db = Db::open_in_memory().unwrap();
            let id = a_task_with_prs(&db, "task:a", Some("jkb"), &[5]);
            db.write_txn("t", move |c, m| {
                let ns_id = protected::ensure_repo_namespace(c, m, "jkb")?;
                ns::set_metadata(c, m, ns_id, &json!({ EPOCHS_KEY: bad }))
            })
            .unwrap();
            // Recorded after the malformed entry, and still retired.
            a_task_with_prs(&db, "task:b", Some("jkb"), &[6]);
            let e = db.read(|c| epochs(c, "jkb")).unwrap();
            assert!(e.malformed);
            assert_eq!(e.newest(), Some(MALFORMED_EPOCH));
            assert_eq!(landing_of(&db, id).pr_number(), None);
            assert_eq!(landing_of(&db, id).shown_pr(), Some((5, true)));
        }
    }

    fn record_pr(db: &Db, id: ItemId, n: i64) {
        db.write_txn("t", move |c, m| {
            crate::transition::note(
                c,
                m,
                id,
                &crate::lifecycle::TaskFacts::default(),
                &crate::transition::Labels {
                    pr_number: Some(n),
                    ..crate::transition::Labels::default()
                },
            )
        })
        .unwrap();
    }

    fn move_forge(db: &Db, repo: &str, repo_id: u64) {
        try_pin(db, repo, &format!("github:o/{repo}"), repo_id, true).unwrap();
    }

    /// A number recorded before the move is shown as the old repository's and looked up nowhere; one
    /// recorded after it is the task's again.
    #[test]
    fn a_landing_ignores_a_number_recorded_before_the_move() {
        let db = Db::open_in_memory().unwrap();
        let id = a_task_with_prs(&db, "task:a", Some("jkb"), &[5]);
        move_forge(&db, "jkb", 2);
        let l = landing_of(&db, id);
        assert_eq!(l.pr_number(), None);
        assert_eq!(l.shown_pr(), Some((5, true)));
        record_pr(&db, id, 7);
        let l = landing_of(&db, id);
        assert_eq!(l.pr_number(), Some(7));
        assert_eq!(l.shown_pr(), Some((7, false)));
    }

    /// The facet is matched ignoring ASCII case; a task of another repository is untouched, and one
    /// with no `repo=` facet is retired by any repository's move.
    #[test]
    fn the_epoch_follows_the_task_s_repository() {
        let db = Db::open_in_memory().unwrap();
        let upper = a_task_with_prs(&db, "task:upper", Some("JKB"), &[5]);
        let other = a_task_with_prs(&db, "task:other", Some("other"), &[6]);
        let loose = a_task_with_prs(&db, "task:loose", None, &[8]);
        move_forge(&db, "jkb", 2);
        assert_eq!(landing_of(&db, upper).shown_pr(), Some((5, true)));
        assert_eq!(landing_of(&db, other).shown_pr(), Some((6, false)));
        assert_eq!(landing_of(&db, loose).shown_pr(), Some((8, true)));
        let many = db
            .read(move |c| crate::transition::newest_pr_many(c, &[upper, other, loose]))
            .unwrap();
        assert_eq!(many.len(), 1);
        assert_eq!(many.get(&other), Some(&6));
    }

    /// A recorded *no pull request* answer from before the move was about the earlier repository.
    #[test]
    fn a_no_pull_request_answer_before_the_move_is_retired() {
        let db = Db::open_in_memory().unwrap();
        let id = a_task_with_prs(&db, "task:a", Some("jkb"), &[]);
        let absent = |db: &Db| {
            db.write_txn("t", move |c, m| {
                crate::transition::no_pull_request(
                    c,
                    m,
                    id,
                    &crate::lifecycle::TaskFacts::default(),
                    "feat",
                    Some("aa"),
                )
            })
            .unwrap();
        };
        absent(&db);
        assert!(landing_of(&db, id).pr_absent().is_some());
        move_forge(&db, "jkb", 2);
        assert!(landing_of(&db, id).pr_absent().is_none());
        absent(&db);
        assert!(landing_of(&db, id).pr_absent().is_some());
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

        /// `newest_pr_many` over random histories: with no epoch (the fast path) and with an
        /// unrelated repository's (the per-task path) it is each task's newest number; with the
        /// tasks' own epoch at a random cut, each task's newest number recorded after it.
        #[test]
        fn newest_pr_many_is_the_newest_unretired_number(
            history in proptest::collection::vec((0usize..3, proptest::option::of(1i64..50)), 0..14),
            cut in 0usize..15,
        ) {
            let db = Db::open_in_memory().unwrap();
            let tasks: Vec<ItemId> = (0..3)
                .map(|i| a_task_with_prs(&db, &format!("task:t{i}"), Some("jkb"), &[]))
                .collect();
            let newest = |rows: &[(usize, Option<i64>)]| {
                let mut out = std::collections::HashMap::new();
                for (t, pr) in rows {
                    if let Some(n) = pr {
                        out.insert(tasks[*t], *n);
                    }
                }
                out
            };
            let read = |db: &Db| {
                let ts = tasks.clone();
                db.read(move |c| crate::transition::newest_pr_many(c, &ts)).unwrap()
            };
            let cut = cut.min(history.len());
            let record = |db: &Db, rows: &[(usize, Option<i64>)]| {
                for (t, pr) in rows {
                    let id = tasks[*t];
                    let labels = crate::transition::Labels {
                        pr_number: *pr,
                        branch: Some("b".to_owned()),
                        ..crate::transition::Labels::default()
                    };
                    db.write_txn("t", move |c, m| {
                        crate::transition::note(
                            c, m, id, &crate::lifecycle::TaskFacts::default(), &labels,
                        )
                    })
                    .unwrap();
                }
            };
            record(&db, &history[..cut]);
            proptest::prop_assert_eq!(read(&db), newest(&history[..cut]));
            move_forge(&db, "other", 9);
            record(&db, &history[cut..]);
            proptest::prop_assert_eq!(read(&db), newest(&history));
            move_forge(&db, "jkb", 2);
            proptest::prop_assert!(read(&db).is_empty());
            // Recorded after the move: those, and only those, count.
            record(&db, &history[cut..]);
            proptest::prop_assert_eq!(read(&db), newest(&history[cut..]));
        }
    }

    #[test]
    fn retires_is_at_or_before_the_epoch() {
        assert!(!retires(None, 1));
        assert!(retires(Some(5), 4));
        assert!(retires(Some(5), 5));
        assert!(!retires(Some(5), 6));
        assert_eq!(pr_label(5, false), "PR #5");
        assert_eq!(pr_label(5, true), "PR #5 (old repository)");
    }

    #[test]
    fn a_pin_is_kept_beside_the_other_metadata_and_cleared() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| protected::set(c, m, "jkb", "release", true))
            .unwrap();
        let p = pin(&db, "jkb", "github:o/r", 42).unwrap();
        assert_eq!(p.id().to_string(), "github:o/r");
        assert_eq!(p.repo_id(), 42);
        assert_eq!(p.pinned_by(), "operator");
        db.read(move |c| {
            assert_eq!(get(c, "jkb")?.unwrap(), p);
            assert_eq!(get(c, "JKB")?.unwrap(), p, "a case variant reads the pin");
            assert_eq!(protected::protected(c, "jkb")?, ["release"]);
            Ok(())
        })
        .unwrap();
        let cleared = db
            .write_txn("t", |c, m| set(c, m, "JKB", None, false, "operator"))
            .unwrap();
        assert_eq!(cleared, None);
        db.read(|c| {
            assert_eq!(get(c, "jkb")?, None);
            assert!(
                ns::get(c, "repos/JKB")?.is_none(),
                "no case-variant namespace"
            );
            assert_eq!(protected::protected(c, "jkb")?, ["release"]);
            Ok(())
        })
        .unwrap();
    }

    /// A lookalike namespace's pin is never read: two spellings of one key are ambiguous and
    /// refused, rather than either read.
    #[test]
    fn a_lookalike_namespace_s_pin_is_never_read() {
        let db = Db::open_in_memory().unwrap();
        pin(&db, "jkb", "github:o/r", 42);
        db.write_txn("t", |c, m| {
            let id = ns::ensure(c, m, "repos/JKB")?;
            ns::set_metadata(
                c,
                m,
                id,
                &json!({ FORGE_KEY: { "id": "github:evil/r", "repo_id": 7,
                    "pinned_by": "x", "pinned_at": "t" } }),
            )
        })
        .unwrap();
        db.read(|c| {
            for spelling in ["jkb", "JKB", "jKb"] {
                assert!(get(c, spelling).is_err(), "{spelling}");
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_malformed_stored_pin_reads_as_none() {
        let db = Db::open_in_memory().unwrap();
        for bad in [
            json!({ FORGE_KEY: "github:o/r" }),
            json!({ FORGE_KEY: { "id": "github:o/r.git", "repo_id": 1, "pinned_by": "o",
                "pinned_at": "t" } }),
            json!({ FORGE_KEY: { "id": "github:o/r", "pinned_by": "o", "pinned_at": "t" } }),
        ] {
            db.write_txn("t", move |c, m| {
                let id = ns::ensure(c, m, "repos/r")?;
                ns::set_metadata(c, m, id, &bad)
            })
            .unwrap();
            assert_eq!(db.read(|c| get(c, "r")).unwrap(), None);
        }
    }

    #[test]
    fn the_origin_check_refuses_naming_only_the_host() {
        let p = PinnedForge::new(
            ForgeId::parse("github:o/r").unwrap(),
            1,
            "operator".into(),
            "t".into(),
        );
        assert!(check_origin(&p, Some("git@github.com:O/R.git")).is_ok());
        assert!(check_origin(&p, Some("HTTPS://github.com/o/r")).is_ok());
        let missing = check_origin(&p, None).unwrap_err();
        assert!(missing.contains("no origin"), "{missing}");
        for (url, host) in [
            ("https://user:s3cret@gitlab.com/o/r", "gitlab.com"),
            ("https://user:s3cret@github.com/o/other", "github.com"),
            ("git@github.com:o/other.git", "github.com"),
        ] {
            let e = check_origin(&p, Some(url)).unwrap_err();
            assert!(e.contains(host), "{e}");
            assert!(!e.contains("s3cret") && !e.contains("user"), "{e}");
            assert!(!e.contains(url), "{e}");
        }
        assert_eq!(
            proposal(Some("git@github.com:o/r.git")).map(|i| i.to_string()),
            Some("github:o/r".to_owned())
        );
        assert_eq!(proposal(Some("https://gitlab.com/o/r")), None);
        assert_eq!(proposal(None), None);
    }

    /// The one enforceable half of "a `ForgeId` alone cannot reach the poller": `PinnedForge::new`
    /// is called only here, after the store read, and in `jkb-types`' own tests. The rest rests on
    /// the `repo.forge` op being the operator's.
    #[test]
    fn only_this_module_builds_a_pinned_forge() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n == "target") {
                        continue;
                    }
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&crate::manifest_dir().join(".."), &mut files);
        assert!(files.len() > 50, "the walk is broken");
        let needle = format!("{}::new(", "PinnedForge");
        let allowed = [
            std::path::Path::new("jkb-core/src/repo_forge.rs"),
            std::path::Path::new("jkb-types/src/forge.rs"),
        ];
        let callers: Vec<_> = files
            .iter()
            .filter(|f| !allowed.iter().any(|a| f.ends_with(a)))
            .filter(|f| std::fs::read_to_string(f).unwrap().contains(&needle))
            .collect();
        assert!(
            callers.is_empty(),
            "a pin is built only from the store, by `repo_forge`: {callers:?}"
        );
    }
}
