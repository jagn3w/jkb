//! End-to-end verification (Section 14) wiring every library crate together over a
//! real migrated DB with `sqlite-vec` registered.
//!
//! A deterministic dim-16 fake embedder stands in for ollama, so the vector/hybrid
//! routes and the ingest→embed pipeline run offline. PDF and URL ingestion are
//! deferred with task 7.3, so this exercises text + Markdown sources.

use std::sync::Arc;

use jkb_core::query::{Query, Scope};
use jkb_core::{binding, item, mount, ns, task, view, Db};
use jkb_ingest::Pipeline;
use jkb_search::{Route, Searcher};
use jkb_sync::Outcome;
use jkb_types::{ConflictPolicy, Embedder, ItemId, Result as TypesResult, SyncMode};

/// Deterministic offline embedder (dim 16), mirroring the search/ingest tests.
struct FakeEmbedder;
impl Embedder for FakeEmbedder {
    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "fake"
    }
    fn dim(&self) -> usize {
        16
    }
    fn embed(&self, text: &str) -> TypesResult<Vec<f32>> {
        let mut v = vec![0.0f32; 16];
        for (i, b) in text.bytes().enumerate() {
            v[i % 16] += f32::from(b);
        }
        Ok(v)
    }
    fn health_check(&self) -> TypesResult<()> {
        Ok(())
    }
}

fn embedder() -> Arc<dyn Embedder + Send + Sync> {
    Arc::new(FakeEmbedder)
}

fn db() -> Db {
    Db::open_in_memory_with(&[jkb_index::register], jkb_core::EXTENSIONS).unwrap()
}

/// Mount this process's working directory at `repos/<repo>`: the MCP server sends it as the client's
/// directory, as `jkb mcp` started in a checkout does, so its tasks are filed in that repo's Inbox.
fn mount_cwd(db: &Db, repo: &str) {
    let ns_path = format!("repos/{repo}");
    let cwd = std::env::current_dir().unwrap();
    db.write_txn("t", move |conn, meta| {
        let ns_id = ns::ensure(conn, meta, &ns_path)?;
        mount::create(
            conn,
            meta,
            ns_id,
            &format!("file://{}", cwd.display()),
            SyncMode::Bidirectional,
            "document",
            None,
            None,
            ConflictPolicy::Manual,
        )
    })
    .unwrap();
}

/// Every task no plan step reaches: none, once every creator files under one.
fn unplanned(db: &Db) -> Vec<String> {
    db.read(|c| jkb_core::plan::unplanned(c))
        .unwrap()
        .into_iter()
        .map(|t| t.uid)
        .collect()
}

fn uri_for(path: &std::path::Path) -> String {
    format!("file://{}", path.to_string_lossy())
}

fn content_for(db: &Db, uri: &str) -> Option<String> {
    let uri = uri.to_owned();
    db.read(move |conn| match binding::item_for_uri(conn, &uri)? {
        Some(item) => item::get_content(conn, item),
        None => Ok(None),
    })
    .unwrap()
}

fn db_today(db: &Db) -> String {
    db.read(|conn| Ok(conn.query_row("SELECT date('now', 'localtime')", [], |r| r.get(0))?))
        .unwrap()
}

fn changelog_count(db: &Db) -> i64 {
    db.read(|conn| Ok(conn.query_row("SELECT count(*) FROM changelog", [], |r| r.get(0))?))
        .unwrap()
}

fn count_kind(db: &Db, kind: &str) -> i64 {
    let kind = kind.to_owned();
    db.read(move |conn| {
        Ok(
            conn.query_row("SELECT count(*) FROM items WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })?,
        )
    })
    .unwrap()
}

fn evaluate(db: &Db, dsl: &str) -> Vec<ItemId> {
    let q = jkb_core::query::parse(&jkb_core::in_tree_registry().unwrap(), dsl).unwrap();
    db.read(move |conn| q.evaluate(conn)).unwrap()
}

fn uid_of(db: &Db, id: ItemId) -> String {
    db.read(move |conn| {
        Ok(
            conn.query_row("SELECT uid FROM items WHERE id = ?1", [id.get()], |r| {
                r.get(0)
            })?,
        )
    })
    .unwrap()
}

/// 14.1 — the full flow: mount + bidirectional sync round-trip, ingest, query
/// (open small tasks + due:today), search (vector/fts/hybrid + context), a task DAG
/// whose ready frontier changes when a dependency completes, saved views, and undo.
#[test]
fn end_to_end_full_flow() {
    let db = db();
    let repo = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
    let guide = repo.path().join("guide.md");
    std::fs::write(&guide, "# Guide\nfile-backed content").unwrap();

    // --- mount + import ---
    let repo_dir = repo.path().to_string_lossy().into_owned();
    db.write_txn("t", move |conn, meta| {
        let ns_id = ns::ensure(conn, meta, "docs/repo")?;
        mount::create(
            conn,
            meta,
            ns_id,
            &format!("file://{repo_dir}"),
            SyncMode::Bidirectional,
            "document",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        )
    })
    .unwrap();

    let report = jkb_sync::sync(&db, "docs/repo").unwrap();
    assert_eq!(report.count(Outcome::Created), 1);
    let guide_uri = uri_for(&guide);
    assert_eq!(
        content_for(&db, &guide_uri).as_deref(),
        Some("# Guide\nfile-backed content")
    );

    // --- bidirectional round-trip: disk edit imports, KB edit exports ---
    std::fs::write(&guide, "# Guide\nedited on disk").unwrap();
    assert_eq!(
        jkb_sync::sync(&db, "docs/repo")
            .unwrap()
            .count(Outcome::Imported),
        1
    );
    assert_eq!(
        content_for(&db, &guide_uri).as_deref(),
        Some("# Guide\nedited on disk")
    );

    let item_id = db
        .read({
            let uri = guide_uri.clone();
            move |conn| binding::item_for_uri(conn, &uri)
        })
        .unwrap()
        .unwrap();
    db.write_txn("cli", move |conn, meta| {
        item::set_content(conn, meta, item_id, "# Guide\nedited in kb", None)
    })
    .unwrap();
    assert_eq!(
        jkb_sync::sync(&db, "docs/repo")
            .unwrap()
            .count(Outcome::Exported),
        1
    );
    assert_eq!(
        std::fs::read_to_string(&guide).unwrap(),
        "# Guide\nedited in kb"
    );

    // --- ingest text + markdown (PDF/URL deferred with 7.3) ---
    let src = tempfile::tempdir().unwrap();
    let note = src.path().join("note.txt");
    std::fs::write(
        &note,
        "A distinctive keyword and plenty of surrounding words so the source has real content.",
    )
    .unwrap();
    let md = src.path().join("article.md");
    std::fs::write(&md, "# Article\nAnother distinctive passage lives here.").unwrap();

    let pipeline = Pipeline::new(embedder());
    let out = pipeline.ingest_path(&db, &note, "docs/e2e").unwrap();
    assert!(out.embedded && !out.already_ingested);
    pipeline.ingest_path(&db, &md, "docs/e2e").unwrap();
    assert!(count_kind(&db, "document") >= 3); // guide + note + article

    // --- task DAG with priorities/tags/due ---
    let today = db_today(&db);
    db.write_txn("t", {
        let today = today.clone();
        move |conn, meta| {
            let mut b =
                task::NewTask::new("task:b", "set up CI", jkb_core::task::Under::inbox_of("t"));
            b.tags = vec![("size".to_owned(), "small".to_owned())];
            b.priority = Some(3);
            task::create(conn, meta, &b)?;

            let mut c = task::NewTask::new(
                "task:c",
                "write README",
                jkb_core::task::Under::inbox_of("t"),
            );
            c.tags = vec![("size".to_owned(), "small".to_owned())];
            c.priority = Some(2);
            c.due = Some(today.clone());
            task::create(conn, meta, &c)?;

            let mut a = task::NewTask::new(
                "task:a",
                "ship release",
                jkb_core::task::Under::inbox_of("t"),
            );
            a.tags = vec![("size".to_owned(), "small".to_owned())];
            a.priority = Some(1);
            a.due = Some(today.clone());
            a.depends_on = vec!["task:b".to_owned()]; // A blocked by B
            task::create(conn, meta, &a)?;
            Ok(())
        }
    })
    .unwrap();

    // "open small tasks" under tasks/** — all three, before any completion.
    let open_small = evaluate(&db, "kind:task status:open tag:size=small ns:tasks/**");
    assert_eq!(open_small.len(), 3);

    // due:today — A and C.
    let due_today = evaluate(&db, "kind:task due:today");
    let due_uids: Vec<String> = due_today.iter().map(|id| uid_of(&db, *id)).collect();
    assert!(due_uids.contains(&"task:a".to_owned()) && due_uids.contains(&"task:c".to_owned()));

    // --- search: every route returns hits, and context expands a hit ---
    let searcher = Searcher::new(embedder());
    for route in [Route::Fts, Route::Vector, Route::Hybrid] {
        let query = search_query(route);
        let hits = searcher.search(&db, &query, route, 10).unwrap().hits;
        assert!(
            !hits.is_empty(),
            "route {} returned no hits",
            route.as_str()
        );
        let context = searcher.get_context(&db, hits[0].item, 1).unwrap();
        assert!(context.iter().filter(|c| c.is_hit).count() == 1);
    }

    // --- ready frontier changes when the dependency completes ---
    let ready_before = ready_uids(&db);
    assert!(!ready_before.contains(&"task:a".to_owned())); // A is blocked by B
    assert!(ready_before.contains(&"task:b".to_owned()));

    db.write_txn("cli", |conn, meta| {
        let b = item::id_for_uid(conn, "task:b")?.unwrap();
        task::set_status_str(conn, meta, b, "done")
    })
    .unwrap();

    // Now A (p1) is ready and ordered ahead of C (p2); B is done and gone.
    let ready_after = ready_uids(&db);
    assert_eq!(ready_after, vec!["task:a".to_owned(), "task:c".to_owned()]);

    // --- saved view round-trip ---
    db.write_txn("cli", |conn, meta| {
        view::save(conn, meta, "small-tasks", "kind:task tag:size=small")
    })
    .unwrap();
    let view_ids = db.read(|conn| view::run(conn, "small-tasks")).unwrap();
    assert_eq!(view_ids.len(), 3);

    // --- undo reverts the last change ---
    let before = count_kind(&db, "task");
    db.write_txn("cli", |conn, meta| {
        task::create(
            conn,
            meta,
            &task::NewTask::new(
                "task:throwaway",
                "temp",
                jkb_core::task::Under::inbox_of("t"),
            ),
        )
    })
    .unwrap();
    assert_eq!(count_kind(&db, "task"), before + 1);
    let reverted = db.write_txn("cli", jkb_core::undo::undo_last).unwrap();
    assert!(reverted > 0);
    assert_eq!(count_kind(&db, "task"), before);

    // Every mutation was audited.
    assert!(changelog_count(&db) > 0);
    // And every task is in a plan.
    assert!(unplanned(&db).is_empty(), "{:?}", unplanned(&db));
}

/// `document`'s chunks as `(id, uid, content)`, in position order.
fn chunks_of(db: &Db, document: ItemId) -> Vec<(ItemId, String, String)> {
    db.read(move |conn| {
        Ok(item::derived_children(conn, document, "chunk")?
            .into_iter()
            .map(|m| (m.id, m.uid, m.content.unwrap_or_default()))
            .collect())
    })
    .unwrap()
}

/// The FTS route's hits for `word`, over the whole store.
fn fts_hits(db: &Db, word: &str) -> Vec<ItemId> {
    let query = Query {
        scope: Scope::All,
        fts: Some(word.to_owned()),
        ..Query::default()
    };
    Searcher::new(embedder())
        .search(db, &query, Route::Fts, 50)
        .unwrap()
        .hits
        .into_iter()
        .map(|h| h.item)
        .collect()
}

/// Assert `document`'s chunks are cut from `text`, are what `get_context` and keyword search
/// return, and that its vector is their centroid; `gone` is a word only the replaced text held.
fn assert_chunks_follow(
    db: &Db,
    document: ItemId,
    text: &str,
    chunking: &jkb_ingest::chunk::ChunkConfig,
    gone: &str,
) {
    let chunks = chunks_of(db, document);
    assert_eq!(
        chunks.iter().map(|c| c.2.clone()).collect::<Vec<_>>(),
        jkb_ingest::chunk::chunk_text(text, chunking),
        "the chunks are not cut from the document's text"
    );

    let context = Searcher::new(embedder())
        .get_context(db, chunks[0].0, chunks.len())
        .unwrap();
    assert_eq!(context.len(), chunks.len(), "{context:?}");
    for c in &context {
        assert!(
            text.contains(&c.content) && !c.content.contains(gone),
            "get_context returned text the document no longer holds: {:?}",
            c.content
        );
    }

    let chunk_ids: Vec<ItemId> = chunks.iter().map(|c| c.0).collect();
    let stale: Vec<ItemId> = fts_hits(db, gone)
        .into_iter()
        .filter(|hit| *hit == document || chunk_ids.contains(hit))
        .collect();
    assert!(
        stale.is_empty(),
        "keyword search still finds {gone:?} in {stale:?}"
    );
    let other: Vec<ItemId> = fts_hits(db, first_word(text))
        .into_iter()
        .filter(|hit| chunk_ids.contains(hit))
        .collect();
    assert!(
        !other.is_empty(),
        "keyword search does not find the new text's chunks"
    );

    let vector = jkb_index::VectorIndexer::new(embedder());
    let mut ids = chunk_ids.clone();
    ids.push(document);
    let mut vectors = db
        .read(move |conn| Ok(vector.vectors_for(conn, &ids).unwrap()))
        .unwrap();
    let doc_vector = vectors
        .remove(&document)
        .expect("the document has a vector");
    assert_eq!(vectors.len(), chunk_ids.len(), "a chunk has no vector");
    #[allow(clippy::cast_precision_loss)]
    let n = vectors.len() as f32;
    for (i, component) in doc_vector.iter().enumerate() {
        let mean = vectors.values().map(|v| v[i]).sum::<f32>() / n;
        assert!(
            (component - mean).abs() < 1e-3,
            "component {i}: {component} is not the mean {mean} of the chunks' vectors"
        );
    }
}

/// The first word of `text`.
fn first_word(text: &str) -> &str {
    text.split_whitespace().next().unwrap_or_default()
}

/// Editing an ingested document's text through the edit op's own function (`item::edit_content`,
/// behind `jkb task edit` and `jkb item edit`) replaces its chunks at the next index pass: none of
/// the captured chunks survives, the new ones are cut from the new text, `get_context` and keyword
/// search return only the new text, and the document's vector is the centroid of the new chunks'.
/// Undoing the edit brings chunks of the restored text back in step.
#[test]
fn an_edited_document_is_re_chunked_through_the_edit_op() {
    const CAPTURED: &str = "lambda rivers carve the valley floor while lambda winds shape \
                            the ridges above, and the lambda lake fills every spring";
    const EDITED: &str = "zebra crossings need fresh paint every spring and the council \
                          argues about the budget for zebra crossings every autumn";
    let db = db();
    let chunking = jkb_ingest::chunk::ChunkConfig::new(40, 10, 10).expect("valid chunk config");
    let pipeline = Pipeline::new(embedder()).with_chunking(chunking);
    let src = tempfile::tempdir().unwrap();
    let path = src.path().join("valley.md");
    std::fs::write(&path, CAPTURED).unwrap();
    let document = pipeline
        .ingest_path(&db, &path, "docs/edited")
        .unwrap()
        .document;
    pipeline.index_pending(&db).unwrap();
    let captured = chunks_of(&db, document);
    assert!(captured.len() > 1, "need several chunks to replace");
    assert!(
        captured.iter().all(|c| c.1.starts_with("b3:")),
        "{captured:?}"
    );
    let captured_text = db
        .read(move |conn| item::get_content(conn, document))
        .unwrap()
        .unwrap();
    assert_chunks_follow(&db, document, &captured_text, &chunking, "zebra");

    let edit = db
        .write_txn("cli", move |conn, meta| {
            item::edit_content(
                conn,
                meta,
                document,
                &item::ContentEdit::Replace {
                    text: EDITED,
                    expected: None,
                },
                None,
            )?;
            Ok(meta.txn_id)
        })
        .unwrap();
    pipeline.index_pending(&db).unwrap();

    for (_, uid, _) in &captured {
        let uid = uid.clone();
        let left = db.read(move |conn| item::id_for_uid(conn, &uid)).unwrap();
        assert!(left.is_none(), "a captured chunk survived the edit");
    }
    assert_chunks_follow(&db, document, EDITED, &chunking, "lambda");
    assert_eq!(pipeline.unembedded_count(&db).unwrap(), 0);

    db.write_txn("cli", move |conn, meta| {
        jkb_core::undo::undo(conn, meta, edit)
    })
    .unwrap();
    pipeline.index_pending(&db).unwrap();
    assert_chunks_follow(&db, document, &captured_text, &chunking, "zebra");
    assert_eq!(pipeline.unembedded_count(&db).unwrap(), 0);
}

/// 14.3 — re-running ingest and sync are no-ops, and the changelog grows only when
/// something actually changes.
#[test]
fn ingest_and_sync_are_idempotent_and_audited() {
    let db = db();
    let repo = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
    std::fs::write(repo.path().join("readme.md"), "stable content").unwrap();

    let repo_dir = repo.path().to_string_lossy().into_owned();
    db.write_txn("t", move |conn, meta| {
        let ns_id = ns::ensure(conn, meta, "docs/repo")?;
        mount::create(
            conn,
            meta,
            ns_id,
            &format!("file://{repo_dir}"),
            SyncMode::Bidirectional,
            "document",
            Some("**/*.md"),
            None,
            ConflictPolicy::Manual,
        )
    })
    .unwrap();

    // First sync imports; a second sync with nothing changed is a pure no-op.
    assert_eq!(
        jkb_sync::sync(&db, "docs/repo")
            .unwrap()
            .count(Outcome::Created),
        1
    );
    let after_first = changelog_count(&db);
    let second = jkb_sync::sync(&db, "docs/repo").unwrap();
    assert_eq!(second.count(Outcome::UpToDate), 1);
    assert_eq!(second.count(Outcome::Created), 0);
    assert_eq!(
        changelog_count(&db),
        after_first,
        "no-op sync wrote to the changelog"
    );

    // Re-ingesting the same source is reported as already-ingested with no new items.
    let note = repo.path().join("note.txt");
    std::fs::write(&note, "some ingestable text content here").unwrap();
    let pipeline = Pipeline::new(embedder());
    assert!(
        !pipeline
            .ingest_path(&db, &note, "docs/e2e")
            .unwrap()
            .already_ingested
    );
    let docs = count_kind(&db, "document");
    let again = pipeline.ingest_path(&db, &note, "docs/e2e").unwrap();
    assert!(again.already_ingested);
    assert_eq!(count_kind(&db, "document"), docs);
}

/// 14.2 — MCP smoke: drive the server logic (`search` → `get_context` →
/// `task_create`), confirm the created task appears in `task_next` and is undoable.
#[test]
fn mcp_smoke_flow() {
    use jkb_mcp::logic;

    let db = db();
    mount_cwd(&db, "t");
    let tools = jkb_mcp::Tools {
        backend: std::sync::Arc::new(
            jkb_api::LocalBackend::new(db.clone()).with_embedder(embedder()),
        ),
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.md");
    std::fs::write(
        &file,
        "# Note\nA searchable distinctive term for the agent.",
    )
    .unwrap();
    logic::ingest(
        &tools,
        &logic::IngestArgs {
            source: file.to_string_lossy().into_owned(),
            namespace: Some("docs".to_owned()),
        },
        logic::SourceKind::Path,
    )
    .unwrap();

    // search → get_context.
    let hits = logic::search(
        &tools,
        &logic::SearchArgs {
            query: "distinctive".to_owned(),
            route: Some("fts".to_owned()),
            limit: Some(5),
        },
    )
    .unwrap();
    let hits = hits.value.as_array().unwrap();
    assert!(!hits.is_empty());
    let item_id = hits[0]["item"].as_i64().unwrap();
    let context = logic::get_context(
        &tools,
        &logic::GetContextArgs {
            item_id,
            n: Some(1),
        },
    )
    .unwrap();
    assert!(!context.value.as_array().unwrap().is_empty());

    // task_create → appears in task_next → is undoable.
    let created = logic::task_create(
        &tools,
        &logic::TaskCreateArgs {
            title: "follow up on the note".to_owned(),
            body: None,
            priority: Some(1),
            due: None,
            namespace: Some("repos/app".to_owned()),
            under: None,
            over_cap_reason: None,
        },
    )
    .unwrap();
    let new_uid = created.value["uid"].as_str().unwrap().to_owned();

    let next = logic::task_next(
        &tools,
        &logic::QueryArgs {
            query: String::new(),
            limit: None,
        },
    )
    .unwrap();
    let next_uids: Vec<&str> = next
        .value
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["uid"].as_str())
        .collect();
    assert!(next_uids.contains(&new_uid.as_str()));

    // Agent-created change is undoable like any CLI change.
    let reverted = db.write_txn("cli", jkb_core::undo::undo_last).unwrap();
    assert!(reverted > 0);
    assert_eq!(count_kind(&db, "task"), 0);
}

// ---- helpers --------------------------------------------------------------

/// A scoped search query for `route`: FTS uses a keyword, vector uses a `~"…"` term.
fn search_query(route: Route) -> Query {
    let mut q = Query {
        scope: Scope::Subtree("docs".to_owned()),
        ..Query::default()
    };
    match route {
        Route::Vector => q.vector = Some("distinctive keyword".to_owned()),
        Route::Fts => q.fts = Some("distinctive".to_owned()),
        Route::Hybrid => {
            q.fts = Some("distinctive".to_owned());
            q.vector = Some("distinctive keyword".to_owned());
        }
    }
    q
}

fn ready_uids(db: &Db) -> Vec<String> {
    let rows = db
        .read(|conn| {
            task::ready(
                conn,
                jkb_core::query::Query {
                    scope: Scope::All,
                    ..jkb_core::query::Query::default()
                },
            )
        })
        .unwrap();
    rows.into_iter().map(|r| r.uid).collect()
}

/// 22 — **every creator files under a step.** One repo, `app` (its checkout mounted at
/// `repos/app/plan`), and a task made through each surface that makes one: `task.add` (the op
/// `jkb task add` sends) plain, with `--backlog` and with `--under`; the MCP `task_create`; a
/// review's findings; and `task.move`. Afterwards no task is unplanned and each one's ancestry names
/// a step. A creator that went back to `item::upsert` is refused by its gate; one that wrote rows any
/// other way leaves a loose task and fails the emptiness check.
#[test]
fn every_creator_files_under_a_step() {
    use jkb_api::{Backend as _, Response};

    let db = db();
    let repo = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
    let repo_dir = repo.path().to_string_lossy().into_owned();
    {
        let repo_dir = repo_dir.clone();
        db.write_txn("t", move |conn, meta| {
            let ns_id = ns::ensure(conn, meta, "repos/app/plan")?;
            mount::create(
                conn,
                meta,
                ns_id,
                &format!("file://{repo_dir}"),
                SyncMode::Bidirectional,
                "document",
                Some("**/*.md"),
                None,
                ConflictPolicy::Manual,
            )
        })
        .unwrap();
    }
    mount_cwd(&db, "mcp");
    let step = db
        .write_txn("t", |conn, meta| {
            let d = jkb_core::design::create(
                conn,
                meta,
                "app",
                "Factory",
                "",
                &jkb_core::design::Author::operator(),
            )?
            .uid;
            let p = jkb_core::plan::create(conn, meta, &d, "Ship", &["one".to_owned()])?;
            Ok(p.steps[0].uid.clone())
        })
        .unwrap();
    let backend = jkb_api::LocalBackend::new(db.clone()).with_embedder(embedder());
    let call = |r: serde_json::Value| backend.call(serde_json::from_value(r).unwrap()).unwrap();
    let mut uids = Vec::new();

    // `jkb task add`, from inside the repo: plain, `--backlog`, `--under <step>`.
    for ask in [
        serde_json::json!({ "op": "task.add", "text": "plain", "cwd": repo_dir }),
        serde_json::json!({ "op": "task.add", "text": "later", "backlog": true, "cwd": repo_dir }),
        serde_json::json!({ "op": "task.add", "text": "planned", "under": step, "cwd": repo_dir }),
    ] {
        match call(ask) {
            Response::Added { added } => uids.push(added.uid),
            other => panic!("{other:?}"),
        }
    }
    // The MCP `task_create`, in the server's own working directory.
    let tools = jkb_mcp::Tools {
        backend: std::sync::Arc::new(jkb_api::LocalBackend::new(db.clone())),
    };
    let created = jkb_mcp::logic::task_create(
        &tools,
        &jkb_mcp::logic::TaskCreateArgs {
            title: "from an agent".to_owned(),
            body: None,
            priority: None,
            due: None,
            namespace: None,
            under: None,
            over_cap_reason: None,
        },
    )
    .unwrap();
    uids.push(created.value["uid"].as_str().unwrap().to_owned());
    // A review's findings.
    match call(serde_json::json!({
        "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
        "ns": "repos/app/codereviews/r1",
        "findings": [{ "severity": "must-fix", "summary": "a bug" },
                     { "severity": "nit", "summary": "a nit" }],
    })) {
        Response::ReviewFiled { filed } => uids.extend(filed.uids),
        other => panic!("{other:?}"),
    }
    // `task.move`: the plain task out of the Inbox, under the planned one.
    call(serde_json::json!({ "op": "task.move", "uid": uids[0], "under": uids[2] }));

    assert!(unplanned(&db).is_empty(), "{:?}", unplanned(&db));
    for uid in &uids {
        let u = uid.clone();
        let ancestry = db
            .read(move |conn| {
                let id = item::id_for_uid(conn, &u)?.unwrap();
                jkb_core::plan::ancestry_of(conn, id)
            })
            .unwrap();
        assert!(
            ancestry.is_some_and(|a| a.step.is_some()),
            "{uid} is under no step"
        );
    }
    let step_of = |uid: &str| {
        let uid = uid.to_owned();
        db.read(move |conn| {
            let id = item::id_for_uid(conn, &uid)?.unwrap();
            let step = jkb_core::containment::parent(conn, id)?.unwrap();
            Ok(item::get(conn, step)?.unwrap().uid)
        })
        .unwrap()
    };
    let inbox = jkb_core::plan::triage_step_uid("app");
    // The pre-existing-code path (`jkb task add --backlog` in the repo) is the Inbox.
    assert_eq!(step_of(&uids[1]), inbox);

    // A reviewer bound to the planned task files its findings beside it, under its step.
    let planned = uids[2].clone();
    call(
        serde_json::json!({ "op": "task.tag", "uid": planned, "facet_value": "repo=app",
                             "mode": "add" }),
    );
    let token = match call(serde_json::json!({ "op": "role.grant", "role": "reviewer",
                                               "task": planned, "agent": "r" }))
    {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let reviewer =
        jkb_api::LocalBackend::new(db.clone()).with_caller(jkb_api::rbac::Caller::Token(token));
    let round = "repos/app/codereviews/r2";
    let filed = match reviewer
        .call(
            serde_json::from_value(serde_json::json!({
                "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": round,
                "findings": [{ "severity": "must-fix", "summary": "a bug" },
                             { "severity": "nit", "summary": "a nit" }],
            }))
            .unwrap(),
        )
        .unwrap()
    {
        Response::ReviewFiled { filed } => filed,
        other => panic!("{other:?}"),
    };
    assert_eq!(filed.step, step);
    for uid in &filed.uids {
        assert_eq!(step_of(uid), step, "{uid}");
    }
    {
        let planned = planned.clone();
        db.write_txn("t", move |conn, meta| {
            let id = item::id_for_uid(conn, &planned)?.unwrap();
            jkb_core::reviews::record(
                conn,
                meta,
                id,
                round,
                "abc123",
                "operator",
                jkb_core::reviews::RoundSource::AnyNamespace,
            )
        })
        .unwrap();
    }
    // The must-fix is fixed, the subtask moved under the planned task is done, and the task lands:
    // the nit left open goes to the Inbox, and the plan archives.
    for uid in [&filed.uids[0], &uids[0], &planned] {
        call(serde_json::json!({ "op": "task.set", "uid": uid, "status": "done" }));
    }
    assert_eq!(step_of(&filed.uids[1]), inbox, "the open nit is shelved");
    assert_eq!(step_of(&filed.uids[0]), step, "the fixed must-fix stays");
    let step_uid = step.clone();
    let plans = db
        .read(move |conn| {
            let design = item::get(
                conn,
                jkb_core::containment::parent(
                    conn,
                    jkb_core::containment::parent(
                        conn,
                        item::id_for_uid(conn, &step_uid)?.unwrap(),
                    )?
                    .unwrap(),
                )?
                .unwrap(),
            )?
            .unwrap()
            .uid;
            jkb_core::plan::list(conn, &design, true)
        })
        .unwrap();
    assert!(
        !plans.plans.is_empty() && plans.plans.iter().all(|p| p.archived),
        "{plans:?}"
    );
}
