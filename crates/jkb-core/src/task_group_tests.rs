//! [`task::group_members`]: the tasks a swarm group's lead starts with it.

use jkb_types::{ItemId, TaskStatus};

use crate::location::FACET_SWARM_LEAD;
use crate::task::{self, NewTask, Under};
use crate::{tag, Db};

fn task(db: &Db, uid: &str, lead: Option<&str>) -> ItemId {
    let (uid, lead) = (uid.to_owned(), lead.map(str::to_owned));
    db.write_txn("t", move |c, m| {
        let id = task::create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of("t")))?;
        if let Some(lead) = lead {
            tag::apply(c, m, id, FACET_SWARM_LEAD, &lead)?;
        }
        Ok(id)
    })
    .unwrap()
}

fn members(db: &Db, lead: ItemId) -> Vec<ItemId> {
    db.read(move |c| task::group_members(c, lead)).unwrap()
}

/// The members are the unfinished tasks naming the lead, in id order: not the lead (tagged with its
/// own uid), not a finished member, not another lead's task, and not an item that is no task.
#[test]
fn a_group_is_its_lead_s_unfinished_members_in_id_order() {
    let db = Db::open_in_memory().unwrap();
    let lead = task(&db, "task:lead", Some("task:lead"));
    let a = task(&db, "task:a", Some("task:lead"));
    let done = task(&db, "task:done", Some("task:lead"));
    let cancelled = task(&db, "task:cancelled", Some("task:lead"));
    let _other = task(&db, "task:other", Some("task:another-lead"));
    let _loose = task(&db, "task:loose", None);
    let b = task(&db, "task:b", Some("task:lead"));
    db.write_txn("t", move |c, m| {
        task::set_status(c, m, done, TaskStatus::Done)?;
        task::set_status(c, m, cancelled, TaskStatus::Cancelled)?;
        let note = crate::item::upsert(
            c,
            m,
            &crate::item::NewItem {
                uid: "note:n".to_owned(),
                kind: "note".to_owned(),
                content: Some("a note, not a task".to_owned()),
                content_hash: None,
                mime: None,
            },
        )?;
        tag::apply(c, m, note, FACET_SWARM_LEAD, "task:lead")
    })
    .unwrap();
    assert_eq!(members(&db, lead), [a, b]);
    // A lead with no group has no members, and a member is no lead.
    assert!(members(&db, a).is_empty());
}

/// An unknown lead is an error, not an empty group.
#[test]
fn an_unknown_lead_is_not_found() {
    let db = Db::open_in_memory().unwrap();
    let e = db
        .read(|c| task::group_members(c, ItemId::new(999)))
        .unwrap_err();
    assert!(e.to_string().contains("999"), "{e}");
}
