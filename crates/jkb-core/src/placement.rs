//! Placement repository: the many-to-many link between items and namespaces.
//!
//! An item may be placed under many namespaces (design D3) — e.g. a task under
//! both its `tasks/…` home and a `repos/…` mirror.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use jkb_types::{ItemId, NamespaceId, PlacementRole};

use crate::changelog::{Entity, Op};
use crate::store::WriteMeta;
use crate::{changelog, Result};

/// Place `item` under `namespace` with the given `role` and `position`. Idempotent
/// on `(item, namespace, role)`: re-placing updates the position.
///
/// This is the **writer boundary** for a typed namespace's contract (design D33.2): it is
/// the single choke point through which an item enters a namespace, so
/// [`crate::nstype::check_placement`] runs here and the guarantee holds for every writer —
/// the task repo, the sync engine, the ingest pipeline — not only for the engine that
/// happens to know the namespace is typed. Untyped namespaces are unaffected.
///
/// # Errors
/// Returns a validation error if the namespace's type does not accept the item's kind;
/// otherwise an error if a statement or the changelog append fails.
pub fn place(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    namespace: NamespaceId,
    role: PlacementRole,
    position: i64,
) -> Result<()> {
    crate::nstype::check_placement(&crate::Conn::of(conn, meta), item, namespace)?;
    // Whether this placement already existed, read before the upsert. The sync engine re-places
    // every mirror on every `apply_doc`, so logging that as an insert had `jkb undo` of an
    // ordinary file sync unplace mirrors that long predated it.
    let existing: Option<i64> = conn
        .prepare_cached(
            "SELECT position FROM placements
              WHERE item_id = ?1 AND namespace_id = ?2 AND role = ?3",
        )?
        .query_row(params![item.get(), namespace.get(), role.as_str()], |row| {
            row.get(0)
        })
        .optional()?;
    let rowid: i64 = conn
        .prepare_cached(
            "INSERT INTO placements (item_id, namespace_id, role, position)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(item_id, namespace_id, role) DO UPDATE SET position = excluded.position
             RETURNING id",
        )?
        .query_row(
            params![item.get(), namespace.get(), role.as_str(), position],
            |row| row.get(0),
        )?;
    let after = json!({
        "item_id": item.get(),
        "namespace_id": namespace.get(),
        "role": role.as_str(),
        "position": position,
    });
    changelog::upsert(
        conn,
        meta,
        Entity::PLACEMENTS,
        &rowid.to_string(),
        existing
            .map(|position| {
                json!({
                    "item_id": item.get(),
                    "namespace_id": namespace.get(),
                    "role": role.as_str(),
                    "position": position,
                })
            })
            .as_ref(),
        Some(&after),
    )?;
    Ok(())
}

/// Make `namespace` the item's **sole** primary placement at `position`: any existing
/// primary under a *different* namespace is removed (each recorded in the changelog)
/// before the new primary is placed. Used by file sync when an item moves between
/// sections, so an item never ends up with two primary homes.
///
/// # Errors
/// Returns an error if a statement or the changelog append fails.
pub fn set_primary(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    namespace: NamespaceId,
    position: i64,
) -> Result<()> {
    let stale: Vec<(i64, i64, i64, String)> = {
        // The WHOLE row, not just the key: `undo` puts a deleted placement back from exactly the
        // columns recorded here, and one restored without its `position` or `metadata` is a
        // different placement in the same slot. That includes `id` (V029): restored under its own
        // id, the row is still the one every older entry keyed by that id names.
        let mut stmt = conn.prepare_cached(
            "SELECT id, namespace_id, position, metadata FROM placements
             WHERE item_id = ?1 AND role = 'primary' AND namespace_id != ?2",
        )?;
        let rows = stmt.query_map([item.get(), namespace.get()], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (rowid, old_ns, old_position, old_metadata) in stale {
        conn.prepare_cached("DELETE FROM placements WHERE id = ?1")?
            .execute([rowid])?;
        changelog::append(
            conn,
            meta,
            Op::Delete,
            Entity::PLACEMENTS,
            &rowid.to_string(),
            Some(&json!({
                "id": rowid,
                "item_id": item.get(),
                "namespace_id": old_ns,
                "role": "primary",
                "position": old_position,
                "metadata": old_metadata,
            })),
            None,
        )?;
    }
    place(
        conn,
        meta,
        item,
        namespace,
        PlacementRole::Primary,
        position,
    )
}

/// Remove any **reference** (mirror) placement of `item` under `namespace`, recording each
/// removal in the changelog. The primary home is left untouched — re-home with
/// [`set_primary`] instead. Idempotent: removing a mirror that isn't there is a no-op.
/// Returns the number of placements removed. This is the inverse of [`place`] with
/// [`PlacementRole::Reference`].
///
/// # Errors
/// Returns an error if a statement or the changelog append fails.
pub fn unplace(
    conn: &Connection,
    meta: &WriteMeta,
    item: ItemId,
    namespace: NamespaceId,
) -> Result<usize> {
    let rows: Vec<(i64, i64, String)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT id, position, metadata FROM placements
             WHERE item_id = ?1 AND namespace_id = ?2 AND role = 'reference'",
        )?;
        let rows = stmt.query_map([item.get(), namespace.get()], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (rowid, position, metadata) in &rows {
        conn.prepare_cached("DELETE FROM placements WHERE id = ?1")?
            .execute([rowid])?;
        changelog::append(
            conn,
            meta,
            Op::Delete,
            Entity::PLACEMENTS,
            &rowid.to_string(),
            // The whole row — see `set_primary`.
            Some(&json!({
                "id": rowid,
                "item_id": item.get(),
                "namespace_id": namespace.get(),
                "role": "reference",
                "position": position,
                "metadata": metadata,
            })),
            None,
        )?;
    }
    Ok(rows.len())
}

/// The items placed **directly** in `namespace` — those not contained by another item, aside from
/// a kind whose children are listed where they are placed (a plan step,
/// [`crate::extension::KindSpec::children_listed_in_namespace`]) — ordered by position.
///
/// Distinct from [`items_in`], which returns everything placed in the namespace including
/// contained nodes. Both answer their own question correctly: a subtask *is* in `tasks/jkb`
/// (which is why `ns:tasks/**` scoping finds it), but it is *listed* under its container,
/// not beside it. A plan step is the exception: every task's top is filed under one
/// ([`crate::task::create`]), and a step is placed in no namespace, so a task contained only by a
/// step is listed where it is placed — otherwise no top-level task would be listed anywhere.
///
/// # Errors
/// Returns an error if the query fails.
pub fn items_directly_in(conn: &crate::Conn<'_>, namespace: NamespaceId) -> Result<Vec<ItemId>> {
    let mut stmt = conn.prepare_cached(
        "SELECT p.item_id FROM placements p
          WHERE p.namespace_id = ?1
            AND NOT EXISTS (SELECT 1 FROM containment c JOIN items k ON k.id = c.parent_item_id
                             WHERE c.child_item_id = p.item_id
                               AND k.kind NOT IN (SELECT value FROM json_each(?2)))
          ORDER BY p.position, p.item_id",
    )?;
    let listing: Vec<String> = conn
        .registry()
        .kinds_listing_children()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let rows = stmt.query_map(
        rusqlite::params![namespace.get(), crate::sql::json_strings(&listing)],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(rows
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(ItemId::new)
        .collect())
}

/// The items directly placed under `namespace`, optionally filtered by `role`,
/// ordered by position.
///
/// # Errors
/// Returns an error if the query fails.
pub fn items_in(
    conn: &Connection,
    namespace: NamespaceId,
    role: Option<PlacementRole>,
) -> Result<Vec<ItemId>> {
    let mut out = Vec::new();
    if let Some(role) = role {
        let mut stmt = conn.prepare_cached(
            "SELECT item_id FROM placements
             WHERE namespace_id = ?1 AND role = ?2 ORDER BY position, item_id",
        )?;
        let rows = stmt.query_map(params![namespace.get(), role.as_str()], |r| {
            r.get::<_, i64>(0)
        })?;
        for row in rows {
            out.push(ItemId::new(row?));
        }
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT item_id FROM placements WHERE namespace_id = ?1 ORDER BY position, item_id",
        )?;
        let rows = stmt.query_map([namespace.get()], |r| r.get::<_, i64>(0))?;
        for row in rows {
            out.push(ItemId::new(row?));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{items_in, place, set_primary};
    use crate::item::{upsert, NewItem};
    use crate::{ns, Db, WriteMeta};
    use jkb_types::{ItemId, PlacementRole};
    use rusqlite::Connection;

    /// A bare note, placed nowhere: the substrate these tests place, with no domain's creation
    /// rules.
    fn bare(conn: &Connection, meta: &WriteMeta, uid: &str) -> crate::Result<ItemId> {
        upsert(
            conn,
            meta,
            &NewItem {
                uid: uid.to_owned(),
                kind: "note".to_owned(),
                content: None,
                content_hash: None,
                mime: None,
            },
        )
    }

    #[test]
    fn one_item_resolves_under_multiple_namespaces() {
        let db = Db::open_in_memory().unwrap();
        let (task_id, home, mirror) = db
            .write_txn("t", |conn, meta| {
                let home = ns::ensure(conn, meta, "docs/inbox")?;
                let mirror = ns::ensure(conn, meta, "repos/monorepo/backend")?;
                let task_id = bare(conn, meta, "note:1")?;
                set_primary(conn, meta, task_id, home, 0)?;
                place(conn, meta, task_id, mirror, PlacementRole::Reference, 0)?;
                Ok((task_id, home, mirror))
            })
            .unwrap();

        let in_home = db.read(move |conn| items_in(conn, home, None)).unwrap();
        let in_mirror = db.read(move |conn| items_in(conn, mirror, None)).unwrap();
        assert_eq!(in_home, vec![task_id]);
        assert_eq!(in_mirror, vec![task_id]);
    }

    #[test]
    fn set_primary_moves_the_sole_primary_and_audits() {
        let db = Db::open_in_memory().unwrap();
        let (item, a, b) = db
            .write_txn("t", |conn, meta| {
                let a = ns::ensure(conn, meta, "docs/a")?;
                let b = ns::ensure(conn, meta, "docs/b")?;
                let item = upsert(
                    conn,
                    meta,
                    &NewItem {
                        uid: "i".to_owned(),
                        kind: "note".to_owned(),
                        content: None,
                        content_hash: None,
                        mime: None,
                    },
                )?;
                set_primary(conn, meta, item, a, 0)?;
                Ok((item, a, b))
            })
            .unwrap();
        assert_eq!(
            db.read(move |conn| items_in(conn, a, None)).unwrap(),
            vec![item]
        );

        // Re-home to b: the primary under a is removed, leaving exactly one primary.
        db.write_txn("t", move |conn, meta| set_primary(conn, meta, item, b, 0))
            .unwrap();
        assert!(db
            .read(move |conn| items_in(conn, a, None))
            .unwrap()
            .is_empty());
        assert_eq!(
            db.read(move |conn| items_in(conn, b, None)).unwrap(),
            vec![item]
        );

        // The removal was recorded in the changelog (audit convention).
        let deletes: i64 = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT count(*) FROM changelog WHERE entity_type = 'placements' AND op = 'delete'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(deletes, 1);
    }

    #[test]
    fn unplace_removes_only_the_reference_mirror() {
        use super::unplace;
        let db = Db::open_in_memory().unwrap();
        let (item, home, mirror) = db
            .write_txn("t", |conn, meta| {
                let home = ns::ensure(conn, meta, "docs/jkb/.backlog")?;
                let mirror = ns::ensure(conn, meta, ".backlog")?;
                let item = bare(conn, meta, "note:i")?;
                set_primary(conn, meta, item, home, 0)?;
                place(conn, meta, item, mirror, PlacementRole::Reference, 0)?;
                Ok((item, home, mirror))
            })
            .unwrap();

        // Removing the mirror leaves the primary home intact.
        let removed = db
            .write_txn("t", move |conn, meta| unplace(conn, meta, item, mirror))
            .unwrap();
        assert_eq!(removed, 1);
        assert!(db
            .read(move |conn| items_in(conn, mirror, None))
            .unwrap()
            .is_empty());
        assert_eq!(
            db.read(move |conn| items_in(conn, home, None)).unwrap(),
            vec![item]
        );

        // Idempotent, and it never touches a primary placement.
        let again = db
            .write_txn("t", move |conn, meta| unplace(conn, meta, item, home))
            .unwrap();
        assert_eq!(again, 0);
        assert_eq!(
            db.read(move |conn| items_in(conn, home, None)).unwrap(),
            vec![item]
        );
    }
}
