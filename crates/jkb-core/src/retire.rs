//! Retiring a serializer: unbind every mount and binding that still names one in
//! [`crate::mount::RETIRED_SERIALIZERS`], leaving everything those mounts brought into jkb as it is.
//!
//! [`plan`] is read-only and is what `jkb doctor` lists; [`apply`] computes the same plan inside its
//! own transaction and writes it, which is `jkb doctor --fix`. The only change to an item is its
//! binding, `file://…` becoming `managed:` — its content, status, priority, due date, metadata,
//! claim, tags, placements, edges and containment are never touched — and no file on disk is
//! opened. Every write goes through a changelogged repository, so the whole retirement is one
//! transaction `jkb undo` puts back.
//!
//! **Everything is selected before anything is written**, because [`crate::binding::serializer_for`]
//! consults the very mounts and journal rows being removed.
//!
//! - **M**, the mounts: every mount whose serializer is retired.
//! - **R**, the items: every item with a `file://` binding that a retired serializer owns — its
//!   own override, its file's journal row or its covering mount names one, or it is a `#<local
//!   id>` line (only a multi-item serializer writes those) in a file a mount in M covers — and
//!   every item whose file a mount in M covers and no other mount does (a `document` override
//!   inside a retired mount, which would otherwise stay bound to a file nothing syncs).
//! - **J**, the journal rows: every row a retired serializer produced, and every row for a file of
//!   an item in R.
//! - **S**, the namespace keys: on every namespace at or under a mount in M, the keys only sync
//!   wrote (`sync_section`, `header_line`, the legacy `prose` and `layout`, and `position` beside a
//!   section key). Every other key, `type` included, is kept.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use jkb_types::{ItemId, NamespaceId};

use crate::store::WriteMeta;
use crate::{binding, item, mount, ns, sync_state, Result};

/// A mount the retirement removes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredMount {
    /// The mount's namespace path.
    pub namespace: String,
    /// Its backing uri.
    pub backing_uri: String,
    /// How many journal rows under it the retirement deletes.
    pub files: usize,
    /// How many of those are flagged (not `ok`).
    pub flagged: usize,
    /// How many items bound under it become `managed:`.
    pub items: usize,
}

/// A binding whose own serializer override is retired, outside every retired mount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredBinding {
    /// The bound item's uid.
    pub uid: String,
    /// Its binding uri.
    pub uri: String,
}

/// What a retirement changes (or, from [`apply`], changed).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retirement {
    /// The retired serializer name(s), comma-separated.
    pub serializer: String,
    /// The mounts it removes, by namespace path.
    pub mounts: Vec<RetiredMount>,
    /// The overrides outside those mounts it detaches.
    pub overrides: Vec<RetiredBinding>,
    /// How many items become `managed:` in all.
    pub items: usize,
    /// How many of those carry parked `needs:^id`s ([`item::UNRESOLVED_NEEDS`]), which stay on the
    /// item as they are.
    pub parked_needs: usize,
}

impl Retirement {
    /// Whether there is nothing to retire.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty() && self.overrides.is_empty() && self.items == 0
    }
}

/// What [`apply`] writes, selected in full before the first write.
struct Selection {
    mounts: Vec<(NamespaceId, String, mount::Mount)>,
    items: Vec<ItemId>,
    journal: Vec<String>,
    namespaces: Vec<(NamespaceId, Value)>,
    summary: Retirement,
}

/// The metadata keys only file sync writes on a namespace.
const SYNC_KEYS: &[&str] = &["sync_section", "header_line", "prose", "layout"];

/// What retiring every retired serializer would change. Writes nothing.
///
/// # Errors
/// Returns an error if a read fails.
pub fn plan(conn: &Connection) -> Result<Retirement> {
    Ok(select(conn)?.summary)
}

/// Retire every retired serializer, in the caller's transaction, and return what was changed —
/// exactly what [`plan`] would have said beforehand.
///
/// # Errors
/// Returns an error if a read, a write or a changelog append fails.
pub fn apply(conn: &Connection, meta: &WriteMeta) -> Result<Retirement> {
    let selection = select(conn)?;
    for &id in &selection.items {
        binding::set(conn, meta, id, "managed:", None, None)?;
    }
    for uri in &selection.journal {
        sync_state::delete(conn, meta, uri)?;
    }
    for (id, metadata) in &selection.namespaces {
        ns::set_metadata(conn, meta, *id, metadata)?;
    }
    for (id, _, _) in &selection.mounts {
        mount::remove(conn, meta, *id)?;
    }
    Ok(selection.summary)
}

/// A `file://` mount's directory, without a trailing slash.
fn dir_of(m: &mount::Mount) -> Option<&str> {
    m.backing_uri
        .strip_prefix("file://")
        .map(|d| d.trim_end_matches('/'))
}

/// Whether a name is a retired serializer's.
fn is_retired(name: Option<&str>) -> bool {
    name.and_then(mount::retired).is_some()
}

/// The index of the mount in `dirs` that covers `path` most closely.
fn closest(dirs: &[Option<&str>], path: &Path) -> Option<usize> {
    dirs.iter()
        .enumerate()
        .filter_map(|(i, d)| d.filter(|d| path.starts_with(d)).map(|d| (d.len(), i)))
        .max()
        .map(|(_, i)| i)
}

#[allow(clippy::too_many_lines)]
fn select(conn: &Connection) -> Result<Selection> {
    let names: Vec<&str> = mount::RETIRED_SERIALIZERS.iter().map(|r| r.name).collect();
    let mut retired_mounts = Vec::new();
    let mut other_dirs: Vec<String> = Vec::new();
    for (path, m) in mount::all(conn)? {
        if mount::retired(&m.serializer).is_some() {
            if let Some(id) = ns::get(conn, &path)? {
                retired_mounts.push((id, path, m));
            }
        } else if let Some(dir) = dir_of(&m) {
            other_dirs.push(dir.to_owned());
        }
    }
    let dirs: Vec<Option<&str>> = retired_mounts.iter().map(|(_, _, m)| dir_of(m)).collect();
    let covered_elsewhere = |path: &Path| other_dirs.iter().any(|d| path.starts_with(d));

    // R, with the file each item is bound to.
    let mut items: Vec<ItemId> = Vec::new();
    let mut files: BTreeSet<String> = BTreeSet::new();
    let mut overrides = Vec::new();
    let mut per_mount_items = vec![0usize; retired_mounts.len()];
    let bound: Vec<(i64, String, Option<String>)> = conn
        .prepare_cached(
            "SELECT item_id, uri, serializer FROM bindings WHERE uri GLOB 'file://*'
             ORDER BY item_id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (raw_id, uri, own) in bound {
        let id = ItemId::new(raw_id);
        let Some(file) = binding::file_of(conn, &uri)? else {
            continue;
        };
        let path = Path::new(&file);
        let under = closest(&dirs, path);
        let fragment = uri.strip_prefix("file://") != Some(file.as_str());
        let journal = sync_state::get(conn, &format!("file://{file}"))?;
        let retired = is_retired(own.as_deref())
            || is_retired(binding::serializer_for(conn, id)?.as_deref())
            || (fragment
                && (under.is_some()
                    || is_retired(journal.as_ref().map(|j| j.serializer.as_str()))))
            || (under.is_some() && !covered_elsewhere(path));
        if !retired {
            continue;
        }
        items.push(id);
        files.insert(format!("file://{file}"));
        match under {
            Some(i) => per_mount_items[i] += 1,
            None if is_retired(own.as_deref()) => overrides.push(RetiredBinding {
                uid: item::get(conn, id)?.map(|m| m.uid).unwrap_or_default(),
                uri,
            }),
            None => {}
        }
    }

    // J.
    let mut journal: BTreeSet<String> = BTreeSet::new();
    let mut per_mount_files = vec![(0usize, 0usize); retired_mounts.len()];
    for row in sync_state::all(conn)? {
        if !is_retired(Some(&row.serializer)) && !files.contains(&row.uri) {
            continue;
        }
        if let Some(i) = row
            .uri
            .strip_prefix("file://")
            .and_then(|p| closest(&dirs, Path::new(p)))
        {
            per_mount_files[i].0 += 1;
            if row.status != "ok" {
                per_mount_files[i].1 += 1;
            }
        }
        journal.insert(row.uri);
    }

    // S.
    let mut namespaces: BTreeMap<NamespaceId, Value> = BTreeMap::new();
    for (_, path, _) in &retired_mounts {
        for (id, _) in ns::subtree(conn, path)? {
            let Some(mut md) = ns::get_metadata(conn, id)? else {
                continue;
            };
            let Some(map) = md.as_object_mut() else {
                continue;
            };
            let section = map.contains_key("sync_section") || map.contains_key("header_line");
            let mut changed = false;
            for key in SYNC_KEYS {
                changed |= map.remove(*key).is_some();
            }
            if section {
                changed |= map.remove("position").is_some();
            }
            if changed {
                namespaces.insert(id, md);
            }
        }
    }

    let mut parked_needs = 0;
    for &id in &items {
        if !item::unresolved_needs(conn, id)?.is_empty() {
            parked_needs += 1;
        }
    }
    let summary = Retirement {
        serializer: names.join(", "),
        mounts: retired_mounts
            .iter()
            .enumerate()
            .map(|(i, (_, path, m))| RetiredMount {
                namespace: path.clone(),
                backing_uri: m.backing_uri.clone(),
                files: per_mount_files[i].0,
                flagged: per_mount_files[i].1,
                items: per_mount_items[i],
            })
            .collect(),
        overrides,
        items: items.len(),
        parked_needs,
    };
    Ok(Selection {
        mounts: retired_mounts,
        items,
        journal: journal.into_iter().collect(),
        namespaces: namespaces.into_iter().collect(),
        summary,
    })
}

#[cfg(test)]
#[path = "retire_tests.rs"]
mod tests;
