//! The commands served as typed operations: the agent read set (tasks S6.1) — `query`, `find`,
//! `recent`, `search`, `ls`, `tree`, `grep`, `cat`, and `task next`/`show`/`subtasks` — and the
//! task-mutate set (S6.2), rendered in [`super::task_cli`].
//!
//! **Every op here goes through a [`Backend`], on the host too.** The host passes a
//! `LocalBackend` over its database and remote mode passes the daemon's, so the same op answers
//! both and this module only renders — `jkb ls` in the dev container and on the host cannot
//! disagree about what a namespace holds, because there is no second implementation to disagree.
//! The renderings are the ones these commands printed before they were ported; the UI parses the
//! `--json` shapes (D31), so a change to one is a change to that contract.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{bail, Result};
use jkb_api::kb::{
    Child, GrepAnswer, GrepMode, ItemRow, QueryOrder, SearchRoute, TaskDetail, TreeNode,
};
use jkb_api::{ApiError, Backend, ErrorCode, Request, Response};

use super::{first_line, output, output_line, Command, NsCmd, TaskCmd};

/// Depth `jkb tree` descends by default before eliding deeper folders with `…` — deep enough to map
/// any real subtree, shallow enough to bound the output and the per-namespace query fan-out.
const DEFAULT_TREE_DEPTH: usize = 4;

/// Whether `command` is one of this module's — what remote mode's dispatch routes here. [`Ops::run`]
/// refuses anything else. Remote mode's support table names the same commands in its own exhaustive
/// match; `the_ported_reads_are_the_ones_ops_cli_handles` holds the two lists together.
#[must_use]
pub const fn handles(command: &Command) -> bool {
    match command {
        Command::Query { .. }
        | Command::Search { .. }
        | Command::Find { .. }
        | Command::Recent { .. }
        | Command::Ls { .. }
        | Command::Tree { .. }
        | Command::Grep { .. }
        | Command::Cat { .. }
        | Command::Ingest { .. }
        | Command::Staging { .. }
        | Command::Session { .. }
        | Command::Repo { .. }
        | Command::Check { .. }
        | Command::Ci { .. }
        | Command::Stat { .. }
        | Command::Item { .. }
        | Command::Related { .. }
        | Command::Blob { .. }
        | Command::History { .. }
        | Command::Inv { .. }
        | Command::Design { .. }
        | Command::Timeline { .. }
        | Command::Trace { .. }
        | Command::Queue { .. }
        | Command::Ns {
            cmd: NsCmd::Ls { .. } | NsCmd::Mv { .. } | NsCmd::Step { .. },
        }
        // The report; a repair or a backup changes the host, and `main` runs it with the database.
        | Command::Doctor {
            fix: false,
            backup: None,
        } => true,
        Command::Task { cmd } => matches!(
            cmd,
            TaskCmd::Next { .. }
                | TaskCmd::Show { .. }
                | TaskCmd::Subtasks { .. }
                | TaskCmd::Why { .. }
                | TaskCmd::Unplanned { .. }
                | TaskCmd::SuggestStep { .. }
                | TaskCmd::Board { .. }
                | TaskCmd::Add { .. }
                | TaskCmd::Set { .. }
                | TaskCmd::Edit { .. }
                | TaskCmd::Tag { .. }
                | TaskCmd::Depend { .. }
                | TaskCmd::Undepend { .. }
                | TaskCmd::LandTarget { .. }
                | TaskCmd::Place { .. }
                | TaskCmd::Move { .. }
                | TaskCmd::Unplace { .. }
                | TaskCmd::Bind { .. }
                | TaskCmd::Claim { .. }
                | TaskCmd::Release { .. }
                | TaskCmd::Decline { .. }
                | TaskCmd::Start { .. }
                | TaskCmd::Work { .. }
                | TaskCmd::Abandon { .. }
                | TaskCmd::Sessions
                | TaskCmd::Land {
                    break_lock: false,
                    ..
                }
                | TaskCmd::Landed { .. }
                | TaskCmd::Review { .. }
                | TaskCmd::Reclaim { .. }
                | TaskCmd::Pr { .. }
                | TaskCmd::CloseMerged { .. }
                | TaskCmd::Reconcile { .. }
                | TaskCmd::Gate {
                    cmd: None,
                    clear: false
                }
        ),
        _ => false,
    }
}

/// How a read is served.
pub struct Ops<'a> {
    backend: &'a dyn Backend,
    global: bool,
    pub(crate) json: bool,
    /// Served by `jkb serve` rather than in this process: the daemon budgets reads and embeds no
    /// search text.
    pub(crate) remote: bool,
    /// Notices printed on stderr, kept so a test can see them.
    notices: std::cell::RefCell<Vec<String>>,
    /// The local database's path, on the host: the session verbs list the old worktree-removal
    /// records written beside it (`archive::Stores`).
    pub(crate) db_path: Option<&'a std::path::Path>,
    /// The local database itself, on the host — what `task land` stores a gate in (decision A).
    pub(crate) db: Option<&'a jkb_core::Db>,
}

impl<'a> Ops<'a> {
    /// Serves through `backend`, which is the daemon's when `remote`.
    #[must_use]
    pub const fn new(backend: &'a dyn Backend, global: bool, json: bool, remote: bool) -> Self {
        Self {
            backend,
            global,
            json,
            remote,
            notices: std::cell::RefCell::new(Vec::new()),
            db_path: None,
            db: None,
        }
    }

    /// Served in this process, over `db`, which is at `path`.
    #[must_use]
    pub const fn with_local(mut self, db: &'a jkb_core::Db, path: &'a std::path::Path) -> Self {
        self.db = Some(db);
        self.db_path = Some(path);
        self
    }

    /// The route `jkb search` takes when `--route` is not given: hybrid where the backend embeds, FTS
    /// through the daemon, which does not.
    fn default_route(&self) -> SearchRoute {
        if self.backend.embeds() {
            SearchRoute::Hybrid
        } else {
            SearchRoute::Fts
        }
    }

    /// Run one of the commands [`handles`] names.
    ///
    /// # Errors
    /// The op's refusal, or a command this module does not handle.
    #[allow(clippy::too_many_lines)] // one arm per command, like `exec_cli::run`
    pub fn run(&self, command: Command) -> Result<()> {
        match command {
            Command::Query {
                terms,
                limit,
                count,
            } => self.query(&terms.join(" "), limit, count),
            Command::Search {
                terms,
                route,
                limit,
                context,
            } => self.search(
                &terms.join(" "),
                route.map_or(self.default_route(), Into::into),
                limit,
                context,
            ),
            Command::Find {
                path,
                kind,
                tags,
                status,
                limit,
            } => self.find(
                path.as_deref(),
                kind.as_deref(),
                &tags,
                status.as_deref(),
                limit,
            ),
            Command::Recent { path, limit } => self.recent(path.as_deref(), limit),
            Command::Ls {
                path,
                all,
                long,
                recursive,
                time,
            } => self.ls(
                path.as_deref(),
                LsOpts {
                    all,
                    long,
                    recursive,
                    time,
                },
            ),
            Command::Tree { path, all, depth } => self.tree(path.as_deref(), all, depth),
            Command::Grep {
                pattern,
                path,
                ignore_case,
                names_only,
                count,
            } => self.grep(&pattern, path.as_deref(), ignore_case, names_only, count),
            Command::Cat { uid } => self.cat(&uid),
            Command::Ingest { path, ns } => self.ingest(&path, ns.as_deref()),
            Command::Stat { uid } => crate::item_cli::stat(self, &uid),
            Command::Item { cmd } => crate::item_cli::run(self, cmd),
            Command::Related {
                uid,
                edges,
                depth,
                direction,
            } => crate::item_cli::related(self, &uid, &edges, depth, direction),
            Command::Blob { cmd } => crate::item_cli::blob(self, cmd),
            Command::History { path } => crate::item_cli::history(self, &path),
            Command::Inv { cmd } => crate::inv_cli::run(self, cmd, self.global),
            Command::Design { cmd } => crate::design_cli::run(self, cmd, self.global),
            Command::Timeline { cmd } => crate::timeline_cli::run(self, cmd),
            Command::Session {
                cmd:
                    super::SessionCmd::Send {
                        session,
                        targets,
                        note,
                    },
            } => crate::timeline_cli::session(self, &session, targets, note),
            Command::Trace { cmd } => crate::trace_cli::run(self, cmd),
            Command::Queue { cmd } => crate::queue_cli::run(self, cmd),
            Command::Check { cmd } => crate::check_cli::run(self, cmd),
            Command::Ci { cmd } => crate::ci_cli::run(self, cmd),
            Command::Ns { cmd } => self.ns(cmd),
            Command::Staging {
                cmd: super::StagingCmd::Ls { all },
            } => crate::cmd_staging_ls(&crate::session_cli::Kb::from_ops(self), all, self.json),
            Command::Staging {
                cmd:
                    super::StagingCmd::Land {
                        branch,
                        onto,
                        head,
                        repo,
                        timeout,
                        no_wait,
                        gate,
                    },
            } => crate::land_cli::staging_land(
                self.backend,
                self.remote,
                &crate::land_cli::LandArgs {
                    branch,
                    onto,
                    head,
                    repo,
                    timeout,
                    no_wait,
                    gate,
                },
                self.json,
            ),
            Command::Staging {
                cmd:
                    super::StagingCmd::Ci {
                        cmd: super::StagingCiCmd::Fetch { branch },
                    },
            } => crate::gate_cli::staging_ci_fetch(self, &branch),
            Command::Staging {
                cmd:
                    super::StagingCmd::Retire {
                        branch,
                        repo,
                        apply,
                    },
            } => crate::staging::retire_cli(
                &crate::session_cli::Kb::from_ops(self),
                repo.as_deref(),
                &branch,
                apply,
                self.json,
            ),
            Command::Session {
                cmd: super::SessionCmd::Gate { session, gate },
            } => crate::gate_cli::session_gate(self, session.as_deref(), gate.as_deref()),
            Command::Session {
                cmd:
                    super::SessionCmd::Strategy {
                        session,
                        strategy,
                        repos,
                        clear: _,
                        preview,
                    },
            } => crate::gate_cli::session_strategy(self, &session, strategy, repos, preview),
            Command::Repo {
                cmd:
                    super::RepoCmd::Protect {
                        branch,
                        unprotect,
                        repo,
                    },
            } => crate::land_cli::repo_protect(
                self.backend,
                self.remote,
                branch.as_deref(),
                unprotect,
                repo,
                self.json,
            ),
            Command::Repo {
                cmd: super::RepoCmd::Scrub { repo, on, off },
            } => crate::scrub::repo_scrub(
                self.backend,
                self.remote,
                repo,
                if on {
                    Some(true)
                } else if off {
                    Some(false)
                } else {
                    None
                },
                self.json,
            ),
            Command::Repo {
                cmd:
                    super::RepoCmd::LandProfile {
                        repo,
                        kind,
                        fetch,
                        pin,
                        needs,
                        clear,
                    },
            } => crate::land_cli::repo_land_profile(
                self.backend,
                self.remote,
                &repo,
                &crate::land_cli::ProfileFlags {
                    kind,
                    fetch,
                    pin,
                    needs,
                    clear,
                },
                self.json,
            ),
            Command::Repo {
                cmd:
                    super::RepoCmd::Forge {
                        repo,
                        set,
                        moved,
                        clear,
                    },
            } => crate::gate_cli::repo_forge(self, repo, set.as_deref(), moved, clear),
            Command::Doctor { backup, fix } => {
                let host = self
                    .db
                    .zip(self.db_path)
                    .map(|(db, path)| crate::doctor::Host { db, path });
                crate::doctor::run(
                    &crate::session_cli::Kb::from_ops(self),
                    host.as_ref(),
                    backup.as_deref(),
                    fix,
                    self.json,
                )
            }
            Command::Task { cmd } => match cmd {
                TaskCmd::Next { terms, limit } => self.task_next(&terms.join(" "), limit),
                TaskCmd::Show { uid } => self.task_show(&uid),
                TaskCmd::Subtasks { uid, all } => self.task_subtasks(&uid, all),
                cmd => super::task_cli::run(self, cmd),
            },
            _ => bail!("internal: a command the read set does not handle"),
        }
    }

    /// The `jkb ns` verbs served as ops.
    fn ns(&self, cmd: NsCmd) -> Result<()> {
        match cmd {
            NsCmd::Ls { scope } => self.ns_ls(scope),
            NsCmd::Mv { from, to } => self.ns_mv(&from, &to),
            NsCmd::Step { path, step, clear } => {
                self.ns_step(&path, if clear { None } else { step })
            }
            _ => bail!("internal: an ns verb the read set does not handle"),
        }
    }

    /// `jkb ns ls [scope]`.
    fn ns_ls(&self, scope: Option<String>) -> Result<()> {
        let paths = match self.call(Request::NsList { scope })? {
            Response::Namespaces { paths, .. } => paths,
            other => return unexpected("ns.list", &other),
        };
        if self.json {
            println!("{}", serde_json::to_string_pretty(&paths)?);
        } else if paths.is_empty() {
            println!("(no namespaces)");
        } else {
            for p in paths {
                println!("{p}");
            }
        }
        Ok(())
    }

    /// `jkb ns mv <from> <to>`.
    fn ns_mv(&self, from: &str, to: &str) -> Result<()> {
        match self.call(Request::NsMv {
            from: from.to_owned(),
            to: to.to_owned(),
        })? {
            Response::Moved { count } => {
                println!("moved {count} namespace(s): {from} -> {to}");
                Ok(())
            }
            other => unexpected("ns.mv", &other),
        }
    }

    /// `jkb ns step <path> [<step>] [--clear]`.
    fn ns_step(&self, path: &str, step: Option<String>) -> Result<()> {
        let to = step.clone();
        match self.call(Request::NsStep {
            path: path.to_owned(),
            step,
        })? {
            Response::Mapped { before } => {
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ns": path, "step": to, "before": before,
                        }))?
                    );
                } else {
                    match (&to, &before) {
                        (Some(step), _) => println!("{path}: new tasks file under {step}"),
                        (None, Some(was)) => println!("{path}: cleared the mapping to {was}"),
                        (None, None) => println!("{path}: no mapping to clear"),
                    }
                }
                Ok(())
            }
            other => unexpected("ns.step", &other),
        }
    }

    /// The backend this serves through, for a client module that speaks to it directly
    /// ([`crate::session_cli::Kb`]).
    pub(crate) fn backend(&self) -> &'a dyn Backend {
        self.backend
    }

    /// Whether this serves through `jkb serve`.
    pub(crate) const fn is_remote(&self) -> bool {
        self.remote
    }

    /// [`Ops::call`], presenting `token` as the bearer instead of this command's own credential —
    /// a check run's record credential, for `check.finish`, or a CI watch credential, for
    /// `ci.state`. Through the daemon, a client built for that credential alone
    /// ([`crate::remote::credential_client`]); in this process, the same
    /// backend serving the token's holder, so the run begun on it is found.
    /// Answers the op's own error, so the caller can tell a refusal from a failure worth one retry.
    pub(crate) fn call_with_bearer(
        &self,
        token: &str,
        request: Request,
    ) -> Result<Response, ApiError> {
        if self.remote {
            crate::remote::credential_client(&crate::remote::daemon_url(), token)
                .and_then(|client| client.call(request))
        } else {
            self.backend.call_with_bearer(token, request)
        }
    }

    /// Every op goes through here, so a cut answer is reported here — once, for every command, rather
    /// than in each place an answer is taken apart, where one arm could forget.
    pub(crate) fn call(&self, request: Request) -> Result<Response> {
        let op = request.op();
        let response = self
            .backend
            .call(request)
            .map_err(|e| op_error(e, self.remote, op))?;
        // What cut it decides what lifts it: the daemon's byte budget is lifted on the host, which has
        // none; a tree's node cap is the same everywhere.
        let notice = match &response {
            Response::Tree {
                at_node_cap: true, ..
            } => Some(format!(
                "jkb: this tree stopped at {} nodes — root it at a path, or lower --depth",
                jkb_api::kb::MAX_TREE_NODES
            )),
            Response::Related {
                at_node_cap: true, ..
            }
            | Response::Inv {
                answer:
                    jkb_api::inv::InvAnswer::Units {
                        at_node_cap: true, ..
                    }
                    | jkb_api::inv::InvAnswer::Evidence {
                        at_node_cap: true, ..
                    },
                ..
            } => Some(format!(
                "jkb: this answer stopped at {} items, the most a walk or an evidence list reads — \
                 narrow what you ask",
                jkb_api::items::MAX_RELATED_NODES
            )),
            r if r.truncated() && self.remote => Some(
                "jkb: this answer was cut short at the daemon's read budget — narrow it, or run it on \
                 the host"
                    .to_owned(),
            ),
            r if r.truncated() => Some("jkb: this answer was cut short — narrow it".to_owned()),
            _ => None,
        };
        if let Some(notice) = notice {
            self.notice(notice);
        }
        // Said here, for every `kb.search` this client sends, rather than by each command that
        // takes a search apart: the liveness filter hides the orphan rows from the hits, so this
        // count is the only sign left that the table needs a sweep.
        if let Response::SearchHits { orphan_vectors, .. } = &response {
            if orphan_vectors.needs_sweep() {
                self.notice(format!(
                    "jkb: {} of the {} nearest vector rows this search read belong to deleted \
                     items — run `jkb index --sweep` to remove them",
                    orphan_vectors.dropped, orphan_vectors.scanned
                ));
            }
        }
        Ok(response)
    }

    /// Tell the user something about an answer, on stderr whatever the output mode, so `--json`'s
    /// stdout stays exactly the answer.
    fn notice(&self, notice: String) {
        eprintln!("{notice}");
        self.notices.borrow_mut().push(notice);
    }

    /// `jkb ingest`: read and parse the source here — in the dev container, the container's file or a
    /// page fetched through its firewall — and send the host only the text (`ingest.text`). In this
    /// host's own process the raw bytes go too, so the document is addressed and stored by them as a
    /// host ingest always was; they never cross the wire.
    fn ingest(&self, source: &str, ns: Option<&str>) -> Result<()> {
        let namespace = match ns {
            Some(n) => n.to_owned(),
            None => self.ambient()?.unwrap_or_else(|| "inbox".to_owned()),
        };
        let request = Request::IngestText(jkb_api::ingest::IngestAsk::for_source(
            source,
            namespace,
            self.backend,
        )?);
        let ingested = match self.call(request)? {
            Response::Ingested { ingested } => ingested,
            other => return unexpected("ingest.text", &other),
        };
        if self.json {
            let v = serde_json::json!({
                "document": ingested.document,
                "chunk_count": ingested.chunk_count,
                "embedded": ingested.embedded,
                "already_ingested": ingested.already_ingested,
                "warnings": ingested.warnings,
            });
            println!("{}", serde_json::to_string_pretty(&v)?);
            return Ok(());
        }
        let state = if ingested.already_ingested {
            "already ingested"
        } else if ingested.embedded {
            "ingested + embedded"
        } else {
            "captured (not embedded)"
        };
        println!(
            "{state}: document {} under {} ({} chunks)",
            ingested.document, ingested.namespace, ingested.chunk_count
        );
        for w in &ingested.warnings {
            println!("  warning: {w}");
        }
        Ok(())
    }

    /// The ambient namespace for this process's working directory, unless `--global`.
    fn ambient(&self) -> Result<Option<String>> {
        if self.global {
            return Ok(None);
        }
        self.ambient_here()
    }

    /// The repo the command runs in: the first segment after `repos/` of the ambient mount, or
    /// `None` outside one — a mount elsewhere (`references/papers`) names no repo. The one
    /// derivation `jkb design` and `jkb inv` share; each once carried its own copy, which took a
    /// non-repo mount's first segment for a repo name.
    ///
    /// # Errors
    /// The ambient lookup's.
    pub(crate) fn ambient_repo(&self) -> Result<Option<String>> {
        self.ambient_repo_at(&std::env::current_dir()?)
    }

    /// The repo whose mount covers `dir`, as [`Self::ambient_repo`] answers for the current one.
    ///
    /// # Errors
    /// The ambient lookup's.
    pub(crate) fn ambient_repo_at(&self, dir: &std::path::Path) -> Result<Option<String>> {
        Ok(self
            .ambient_at(dir)?
            .and_then(|mount| jkb_core::mount::repo_of_namespace(&mount)))
    }

    /// The ambient namespace, `--global` or not — task homing always reflects where you are.
    pub(crate) fn ambient_here(&self) -> Result<Option<String>> {
        self.ambient_at(&std::env::current_dir()?)
    }

    /// The ambient namespace of `dir`: the namespace of the mount covering it, if any.
    pub(crate) fn ambient_at(&self, dir: &std::path::Path) -> Result<Option<String>> {
        let cwd = dir.to_string_lossy().into_owned();
        let home = std::env::var("HOME").unwrap_or_default();
        match self.call(Request::KbAmbient { cwd, home })? {
            Response::Ambient { namespace } => Ok(namespace),
            other => unexpected("kb.ambient", &other),
        }
    }

    fn items(&self, request: Request) -> Result<Vec<ItemRow>> {
        let op = request.op();
        match self.call(request)? {
            Response::Items { items, .. } => Ok(items),
            other => unexpected(op, &other),
        }
    }

    fn query(&self, dsl: &str, limit: Option<usize>, count: bool) -> Result<()> {
        let default_scope = self.ambient()?;
        if count {
            let n = match self.call(Request::KbQuery {
                dsl: dsl.to_owned(),
                default_scope,
                limit: None,
                count: true,
                order: QueryOrder::Id,
            })? {
                Response::Count { count } => count,
                other => return unexpected("kb.query", &other),
            };
            if self.json {
                println!("{}", serde_json::json!({ "count": n }));
            } else {
                println!("{n}");
            }
            return Ok(());
        }
        let items = self.items(Request::KbQuery {
            dsl: dsl.to_owned(),
            default_scope,
            limit,
            count: false,
            order: QueryOrder::Id,
        })?;
        output::print_items(&items, self.json);
        Ok(())
    }

    /// `jkb find [path] --kind --tag --status`: flags compiled to the query DSL.
    fn find(
        &self,
        path: Option<&str>,
        kind: Option<&str>,
        tags: &[String],
        status: Option<&str>,
        limit: Option<usize>,
    ) -> Result<()> {
        // Refuse the one footgun: no filter, no path, no ambient scope and no limit would list the
        // entire KB. Any of them (or being inside a mounted repo) makes it fine.
        let unfiltered = kind.is_none() && tags.is_empty() && status.is_none() && path.is_none();
        if unfiltered && limit.is_none() && self.ambient()?.is_none() {
            bail!(
                "`find` with no filters would list the entire KB — add --kind/--tag/--status, a path, or --limit"
            );
        }
        let mut terms: Vec<String> = Vec::new();
        if let Some(k) = kind {
            terms.push(format!("kind:{k}"));
        }
        for t in tags {
            terms.push(format!("tag:{t}"));
        }
        if let Some(s) = status {
            terms.push(format!("status:{s}"));
        }
        if let Some(p) = path {
            terms.push(format!("ns:{p}/**"));
        }
        self.query(&terms.join(" "), limit, false)
    }

    /// `jkb recent [path]`: the most-recently-updated items in a subtree, newest first.
    fn recent(&self, path: Option<&str>, limit: usize) -> Result<()> {
        let items = self.items(Request::KbQuery {
            dsl: path.map(|p| format!("ns:{p}/**")).unwrap_or_default(),
            default_scope: self.ambient()?,
            limit: Some(limit),
            count: false,
            order: QueryOrder::UpdatedDesc,
        })?;
        output::print_items(&items, self.json);
        Ok(())
    }

    fn search(
        &self,
        dsl: &str,
        route: SearchRoute,
        limit: usize,
        context: Option<usize>,
    ) -> Result<()> {
        let hits = match self.call(Request::KbSearch {
            dsl: dsl.to_owned(),
            default_scope: self.ambient()?,
            route,
            limit,
            context,
        })? {
            Response::SearchHits { hits, .. } => hits,
            other => return unexpected("kb.search", &other),
        };
        if self.json {
            // Every hit resolved to a real item: a result identified only by a row id is not
            // interpretable by the agent that asked for it.
            let arr: Vec<serde_json::Value> = hits
                .iter()
                .map(|hit| {
                    let item = hit.row.as_ref();
                    serde_json::json!({
                        "item": hit.item,
                        "uid": item.map(|i| i.uid.clone()),
                        "kind": item.map(|i| i.kind.clone()),
                        "status": item.and_then(|i| i.status.clone()),
                        "snippet": item.and_then(|i| i.snippet.clone()),
                        "route": hit.route,
                        "score": hit.score,
                        "distance": hit.distance,
                        "namespace": hit.namespace,
                        "source_document": hit.source_document.as_ref()
                            .map(|d| serde_json::json!({ "id": d.id, "uid": d.uid, "kind": d.kind })),
                        "context": hit.context.iter().map(|c| serde_json::json!({
                            "item": c.item,
                            "position": c.position,
                            "is_hit": c.is_hit,
                            "content": c.content,
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::Value::Array(arr))?
            );
            return Ok(());
        }
        if hits.is_empty() {
            println!("(no results)");
            return Ok(());
        }
        for hit in &hits {
            let Some(item) = &hit.row else {
                // A hit whose item is gone should be unreachable now that the KNN filters dead
                // rows (and `call` reports how many it dropped), so say so rather than skipping
                // silently (design D42.4): the item went between the search and resolving it.
                eprintln!(
                    "warning: search hit {} has no item row; run `jkb index --sweep`",
                    hit.item
                );
                continue;
            };
            println!("[{} {:.3}] {}", hit.route, hit.score, output_line(item));
            if context.is_some() {
                for c in &hit.context {
                    let marker = if c.is_hit { "»" } else { " " };
                    println!("    {marker} {}: {}", c.position, first_line(&c.content));
                }
            }
        }
        Ok(())
    }

    fn ls(&self, path: Option<&str>, opts: LsOpts) -> Result<()> {
        let mut rows = match self.call(Request::KbLs {
            path: path.map(str::to_owned),
            all: opts.all,
            recursive: opts.recursive,
        })? {
            Response::Listing { rows, .. } => rows,
            other => return unexpected("kb.ls", &other),
        };
        if opts.time {
            // Most-recently-updated first; rows without an `updated` (namespaces) sort last.
            rows.sort_by(|a, b| b.child.updated.cmp(&a.child.updated));
        }
        if self.json {
            let children: Vec<_> = rows.iter().map(|r| child_json(&r.child)).collect();
            let v = serde_json::json!({ "path": path, "children": children });
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else if rows.is_empty() {
            println!("(empty)");
        } else {
            for r in &rows {
                print_ls_row(r.parent.as_deref(), &r.child, opts);
            }
        }
        Ok(())
    }

    fn tree(&self, path: Option<&str>, all: bool, depth: Option<usize>) -> Result<()> {
        let nodes = match self.call(Request::KbTree {
            path: path.map(str::to_owned),
            all,
            depth: Some(depth.unwrap_or(DEFAULT_TREE_DEPTH)),
        })? {
            Response::Tree { nodes, .. } => nodes,
            other => return unexpected("kb.tree", &other),
        };
        if self.json {
            let v = serde_json::json!({
                "path": path,
                "tree": nodes.iter().map(tree_json).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else {
            println!("{}", path.unwrap_or("."));
            print_tree(&nodes, "");
        }
        Ok(())
    }

    /// `jkb grep`: prints `uid:line:text` per matching line (uids with `-l`, a count with `-c`), and
    /// **exits 1 when nothing matched**, like grep.
    fn grep(
        &self,
        pattern: &str,
        path: Option<&str>,
        ignore_case: bool,
        names_only: bool,
        count: bool,
    ) -> Result<()> {
        // An explicit path wins; otherwise the ambient namespace (nothing = search all).
        let scope = match path {
            Some(p) => Some(p.to_owned()),
            None => self.ambient()?,
        };
        // `--json` prints the lines, so it wins over `-l`, as it did before the op existed.
        let mode = if count {
            GrepMode::Count
        } else if names_only && !self.json {
            GrepMode::Names
        } else {
            GrepMode::Lines
        };
        let answer: GrepAnswer = match self.call(Request::KbGrep {
            pattern: pattern.to_owned(),
            scope,
            ignore_case,
            mode,
        })? {
            Response::GrepHits { answer } => answer,
            other => return unexpected("kb.grep", &other),
        };
        let hits = &answer.hits;
        match mode {
            GrepMode::Count => {
                if self.json {
                    println!("{}", serde_json::json!({ "count": answer.count }));
                } else {
                    println!("{}", answer.count);
                }
            }
            _ if self.json => {
                let arr: Vec<_> = hits
                    .iter()
                    .map(|h| {
                        let lines: Vec<_> = h
                            .lines
                            .iter()
                            .map(|l| serde_json::json!({ "line": l.line, "text": l.text }))
                            .collect();
                        serde_json::json!({ "uid": h.uid, "kind": h.kind, "matches": lines })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&arr)?);
            }
            GrepMode::Names => {
                for h in hits {
                    println!("{}", h.uid);
                }
            }
            GrepMode::Lines => {
                for h in hits {
                    for l in &h.lines {
                        println!("{}:{}:{}", h.uid, l.line, l.text.trim_end());
                    }
                }
            }
        }
        if answer.truncated {
            eprintln!("jkb: {} items matched in all", answer.count);
        }
        if answer.count == 0 {
            std::process::exit(1);
        }
        Ok(())
    }

    /// `jkb cat <uid>`: the full content, no metadata, no truncation.
    fn cat(&self, uid: &str) -> Result<()> {
        match self.call(Request::KbCat {
            uid: uid.to_owned(),
        })? {
            Response::Content { content } => {
                print!("{content}");
                Ok(())
            }
            other => unexpected("kb.cat", &other),
        }
    }

    /// `jkb task next`: the ready frontier, scoped by default to the ambient repo's task tree
    /// (`tasks/<repo>/**`) inside a repo and to `tasks/**` outside one or with `--global`.
    fn task_next(&self, dsl: &str, limit: Option<usize>) -> Result<()> {
        let root = jkb_core::task::DEFAULT_ROOT;
        let base = if self.global {
            root.to_owned()
        } else {
            match self.ambient_here()? {
                Some(repo) => format!("{root}/{repo}"),
                None => root.to_owned(),
            }
        };
        let items = self.items(Request::TaskReady {
            dsl: dsl.to_owned(),
            default_scope: Some(base),
            limit,
        })?;
        output::print_items(&items, self.json);
        Ok(())
    }

    fn task_show(&self, uid: &str) -> Result<()> {
        let (task, truncated) = match self.call(Request::TaskShow {
            uid: uid.to_owned(),
        })? {
            Response::Task { task, truncated } => (task, truncated),
            other => return unexpected("task.show", &other),
        };
        print_task(&task, truncated, self.json)
    }

    /// `jkb task subtasks <uid>`: a parent's children, shaped exactly like `jkb ls` output, so the
    /// tree expands a namespace and a parent task with one parser.
    fn task_subtasks(&self, uid: &str, all: bool) -> Result<()> {
        let children = match self.call(Request::TaskSubtasks {
            uid: uid.to_owned(),
            all,
        })? {
            Response::Children { children, .. } => children,
            other => return unexpected("task.subtasks", &other),
        };
        if self.json {
            let arr: Vec<_> = children.iter().map(child_json).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "path": uid, "children": arr }))?
            );
        } else if children.is_empty() {
            println!("(no subtasks)");
        } else {
            for c in &children {
                print_ls_row(None, c, LsOpts::default());
            }
        }
        Ok(())
    }
}

/// Whether `e` is a daemon older than this client refusing `op` because it does not know it — the
/// one test, for [`op_error`]'s wording and for a client that falls back to an older op.
pub(crate) fn daemon_lacks_op(e: &ApiError, remote: bool, op: &str) -> bool {
    remote
        && e.code == ErrorCode::BadRequest
        && e.message.starts_with(&format!("unknown variant `{op}`"))
}

/// An op's refusal as this command's error — the one mapping, for [`Ops`] and every client module
/// that speaks to a backend directly.
pub(crate) fn op_error(e: ApiError, remote: bool, op: &str) -> anyhow::Error {
    match e.code {
        // The daemon's body cap is its own; the host takes the same request whole.
        ErrorCode::TooLarge if remote => anyhow::anyhow!(
            "{} — larger than the daemon accepts in one request; run it on the host",
            e.message
        ),
        // A daemon from an older build than this client does not know an op added since, and serde
        // says so as "unknown variant `<op>`, expected one of …" followed by every op it does know
        // (measured against a `jkb serve` sent an op it lacks). Normal here: a pull rebuilds this
        // client and not the host's daemon. Keyed on the op actually sent, because serde words an
        // unknown value INSIDE a request (a status, say) the same way, and that is not a stale daemon.
        ErrorCode::BadRequest if daemon_lacks_op(&e, remote, op) => {
            anyhow::anyhow!(
                "the daemon does not know `{op}`: its jkb is older than this client. Update the \
                 machine running `jkb serve` (./scripts/setup.sh there) and try again"
            )
        }
        // A replace whose `--expected` base no longer holds: nothing was written.
        ErrorCode::Stale => anyhow::anyhow!(
            "{} (stale: it changed since you read it). Read it again, redo the edit against what it \
             says now, and pass that as --expected",
            e.message
        ),
        // Kept findable, so a filing command can add the steps the task best matches.
        ErrorCode::StepFull => anyhow::Error::new(StepFull(e.message)),
        _ => anyhow::Error::msg(e.message),
    }
}

/// A filing refused because its plan step already holds its cap of open tasks
/// ([`ErrorCode::StepFull`]): the refusal's message, as an error a command can downcast to.
#[derive(Debug)]
pub(crate) struct StepFull(pub(crate) String);

impl std::fmt::Display for StepFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StepFull {}

/// An answer of the wrong shape: a daemon from another build that means something else by the op.
pub(crate) fn unexpected<T>(op: &str, response: &Response) -> Result<T> {
    let kind = serde_json::to_value(response)
        .ok()
        .and_then(|v| v.get("result").and_then(|r| r.as_str()).map(str::to_owned))
        .unwrap_or_default();
    bail!("{op} was answered with `{kind}`, which it never returns — the daemon's jkb and this one disagree about the op; rebuild whichever is older")
}

/// Flags for `jkb ls`.
#[derive(Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools)] // a CLI flags bag, not state
struct LsOpts {
    all: bool,
    long: bool,
    recursive: bool,
    time: bool,
}

/// A per-kind leaf breakdown as `8 task · 4 document`, ordered by kind name. Kinds are not
/// pluralized: they are `items.kind` values verbatim, and pluralizing an open vocabulary goes wrong
/// fast (`hypothesis` → `hypothesiss`).
fn format_leaf_kinds(kinds: &BTreeMap<String, i64>) -> String {
    kinds
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(kind, n)| format!("{n} {kind}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The item's hidden chunk count as a suffix, e.g. ` (3 chunks)`, or empty.
fn chunk_label(c: &Child) -> String {
    c.chunk_count
        .filter(|n| *n > 0)
        .map(|n| format!(" ({n} chunk{})", if n == 1 { "" } else { "s" }))
        .unwrap_or_default()
}

/// The namespace's own type as a bracketed label, e.g. ` [tasks]`, or empty.
fn type_label(c: &Child) -> String {
    c.ns_type
        .as_deref()
        .map(|t| format!(" [{t}]"))
        .unwrap_or_default()
}

fn child_json(c: &Child) -> serde_json::Value {
    serde_json::json!({
        "kind": c.kind,
        "ref": c.reference,
        "label": c.label,
        "has_children": c.has_children,
        "status": c.status,
        "priority": c.priority,
        "leaf_count": c.leaf_count,
        "leaf_kinds": c.leaf_kinds,
        "type": c.ns_type,
        "type_about": c.ns_type_about,
        "chunk_count": c.chunk_count,
        "subtask_count": c.subtask_count,
        "open_subtask_count": c.open_subtask_count,
        "updated": c.updated,
    })
}

/// One human `ls` row. `-l` adds kind/status and the location; the default is the compact tree row.
fn print_ls_row(parent: Option<&str>, c: &Child, opts: LsOpts) {
    let status = c
        .status
        .as_deref()
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    if opts.long {
        let loc = if c.kind == "namespace" {
            c.reference.clone()
        } else {
            match parent {
                Some(p) => format!("{p} → {}", c.reference),
                None => c.reference.clone(),
            }
        };
        let updated = c.updated.as_deref().unwrap_or("");
        println!(
            "{:<10} {:<12} {:<24} {}{}{status}",
            c.kind,
            updated,
            loc,
            c.label,
            type_label(c)
        );
    } else {
        let arrow = if c.has_children { "▸" } else { " " };
        // When recursing, prefix items with their namespace so the flattened list stays legible.
        let loc = match (opts.recursive, parent, c.kind.as_str()) {
            (true, Some(p), k) if k != "namespace" => format!("{p}/"),
            _ => String::new(),
        };
        println!(
            "{arrow} {:<10} {loc}{}{}{}{status}",
            c.kind,
            c.label,
            type_label(c),
            chunk_label(c)
        );
    }
}

fn tree_json(node: &TreeNode) -> serde_json::Value {
    let mut v = child_json(&node.child);
    if !node.children.is_empty() {
        v["children"] = node.children.iter().map(tree_json).collect();
    }
    v
}

/// One tree level with box-drawing prefixes; a namespace elided by the depth cap gets a `…`.
fn print_tree(nodes: &[TreeNode], prefix: &str) {
    for (i, node) in nodes.iter().enumerate() {
        let last = i + 1 == nodes.len();
        let (branch, cont) = if last {
            ("└─ ", "   ")
        } else {
            ("├─ ", "│  ")
        };
        // WHAT is in the subtree, not just how much: a bare number invites reading every leaf as a
        // task, which is what this display used to claim.
        let leaves = node
            .child
            .leaf_kinds
            .as_ref()
            .filter(|_| node.child.kind == "namespace")
            .map(|kinds| match format_leaf_kinds(kinds) {
                s if s.is_empty() => String::new(),
                s => format!(" ({s})"),
            })
            .unwrap_or_default();
        let status = node
            .child
            .status
            .as_deref()
            .map(|s| format!(" [{s}]"))
            .unwrap_or_default();
        let elided = if node.children.is_empty()
            && node.child.has_children
            && node.child.kind == "namespace"
        {
            " …"
        } else {
            ""
        };
        println!(
            "{prefix}{branch}{}{}{leaves}{}{status}{elided}",
            node.child.label,
            type_label(&node.child),
            chunk_label(&node.child)
        );
        print_tree(&node.children, &format!("{prefix}{cont}"));
    }
}

/// `jkb task show`: the task's fields, its recent transitions inside the header block, the body, and
/// — human output only — its subtasks, since a parent is off the ready frontier until they are all
/// terminal and "why isn't this actionable?" must be answerable from the command that shows it.
/// A task's review record on one line, or `None` when it has none — the facts the land gate reads,
/// printed beside the tags because they are not tags (D52.7).
fn review_line(review: &jkb_core::reviews::ReviewState) -> Option<String> {
    if review.reviewed.is_none() && review.waived.is_none() {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(sha) = &review.reviewed {
        parts.push(format!("reviewed={sha}"));
    }
    parts.extend(review.namespaces.iter().map(|ns| format!("round={ns}")));
    if let Some(sha) = &review.waived {
        parts.push(format!("review-waived={sha}"));
    }
    Some(parts.join(", "))
}

/// `task show --json`: the task, its transitions, its review record and its subtasks, in **one**
/// document — a consumer reading one document must not get half the answer.
fn task_json(task: &TaskDetail) -> serde_json::Value {
    let item = &task.item;
    serde_json::json!({
        "id": item.id,
        "uid": item.uid,
        "kind": item.kind,
        "status": item.status,
        "priority": item.priority,
        "due": item.due,
        "namespace": item.namespace,
        "content": item.content,
        "tags": item.tags.iter()
            .map(|t| serde_json::json!({ "facet": t.facet, "value": t.value }))
            .collect::<Vec<_>>(),
        "transitions": task.transitions.iter()
            .map(|r| serde_json::json!({
                "at": r.at, "event": r.event, "to": r.to,
                "branch": r.branch, "onto": r.onto, "pr": r.pr,
                "old_repository": r.old_repository,
            }))
            .collect::<Vec<_>>(),
        // The review record the land gate reads (D52.7): not a tag, so it has its own key.
        "review": task.review,
        // Additive: a `--json` consumer can see why a task is off the frontier too, and a notice
        // that the subtasks were cut refers to something in the document.
        "subtasks": task.subtasks.iter()
            .map(|t| serde_json::json!({ "uid": t.uid, "title": t.title, "status": t.status }))
            .collect::<Vec<_>>(),
        // Additive: the step, plan and design it sits under (null under none), so an implementer
        // finds the design that governs it.
        "place": task.place,
        // Additive: the `needs:^id`s its line in a retired tasks.md declared that named no task
        // there.
        "unresolved_needs": task.unresolved_needs,
        // Additive: the review findings filed about it, and (for a finding) the tasks it was
        // found in — display provenance, which no gate reads.
        "findings": task.findings,
        "found_in": task.found_in,
        // Additive: its message-board topic, summarized; null when it has none.
        "board": task.board,
        // Additive: the designs granted to it as record edits, by uid.
        "record_grants": task.record_grants,
        // Additive: who holds its claim (owner, claimed_at, sessions, agent); null when unclaimed.
        "claim": task.claim,
    })
}

/// `task show`'s `milestone:` and `design:` lines: where the task sits, or nothing under no design.
/// A plan is shown as a milestone and its step as a sprint; `--json` keeps `place.plan` and
/// `place.step`.
fn place_lines(place: Option<&jkb_api::kb::TaskPlacement>) -> Vec<String> {
    let Some(p) = place else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if let (Some(step), Some(plan)) = (&p.step, &p.plan) {
        lines.push(format!(
            "milestone: {} · sprint {}. {} ({})",
            first_line(&plan.title),
            step.number,
            first_line(&step.title),
            step.uid
        ));
    }
    let mut design = format!(
        "design:    {} ({})",
        first_line(&p.design.title),
        p.design.uid
    );
    if let Some(root) = &p.root {
        let _ = write!(design, ", under {} ({})", first_line(&root.title), root.uid);
    }
    lines.push(design);
    lines
}

#[allow(clippy::too_many_lines)] // one line per field of the answer, in the order printed
fn print_task(task: &TaskDetail, truncated: bool, json: bool) -> Result<()> {
    let item = &task.item;
    if json {
        println!("{}", serde_json::to_string_pretty(&task_json(task))?);
        return Ok(());
    }
    println!("uid:       {}", item.uid);
    println!("kind:      {}", item.kind);
    if let Some(s) = &item.status {
        println!("status:    {s}");
    }
    if let Some(p) = item.priority {
        println!("priority:  {p}");
    }
    if let Some(d) = &item.due {
        println!("due:       {d}");
    }
    if let Some(ns) = &item.namespace {
        println!("namespace: {ns}");
    }
    if let Some(line) = claim_line(task.claim.as_ref()) {
        println!("claimed:   {line}");
    }
    if !item.tags.is_empty() {
        let pairs: Vec<String> = item
            .tags
            .iter()
            .map(|t| format!("{}={}", t.facet, t.value))
            .collect();
        println!("tags:      {}", pairs.join(", "));
    }
    if !task.unresolved_needs.is_empty() {
        let ids: Vec<String> = task
            .unresolved_needs
            .iter()
            .map(|id| format!("^{id}"))
            .collect();
        println!(
            "needs:     {} (parked from its tasks.md line, which named no task with that id; \
             `jkb task depend` records one)",
            ids.join(", ")
        );
    }
    if let Some(line) = review_line(&task.review) {
        println!("review:    {line}");
    }
    if let Some(line) = found_in_line(&task.found_in) {
        println!("found in:  {line}");
    }
    for line in place_lines(task.place.as_ref()) {
        println!("{line}");
    }
    for design in &task.record_grants {
        println!("record edit: {design}");
    }
    if let Some(board) = &task.board {
        println!("board:     {}", board.line());
    }
    if !task.transitions.is_empty() {
        println!("recent transitions (`jkb task why` for all):");
        for r in &task.transitions {
            let mut line = format!("  {} {} -> {}", r.at, r.event, r.to);
            if let Some(b) = &r.branch {
                let _ = write!(line, " on {b}");
            }
            if let Some(o) = &r.onto {
                let _ = write!(line, " onto {o}");
            }
            if let Some(n) = r.pr {
                let _ = write!(
                    line,
                    " {}",
                    jkb_core::repo_forge::pr_label(n, r.old_repository)
                );
            }
            println!("{line}");
        }
    }
    println!();
    println!("{}", item.content.as_deref().unwrap_or("(no content)"));
    if !task.subtasks.is_empty() || truncated {
        let open = task
            .subtasks
            .iter()
            .filter(|t| !jkb_types::TaskStatus::is_terminal_str(t.status.as_deref()))
            .count();
        if truncated {
            // A prefix: its counts are lower bounds, and a verdict on the whole list is not drawn
            // from part of it.
            println!(
                "\nsubtasks (the first {}, {open} open; the list was cut short):",
                task.subtasks.len()
            );
        } else {
            println!("\nsubtasks ({open} open of {}):", task.subtasks.len());
        }
        for t in &task.subtasks {
            let status = t.status.as_deref().unwrap_or("?");
            println!("  [{status:^12}] {} — {}", t.uid, first_line(&t.title));
        }
        if open > 0 {
            println!("this task is held off the ready frontier until they are done");
        }
    }
    for line in finding_lines(&task.findings) {
        println!("{line}");
    }
    Ok(())
}

/// `task show`'s `claimed:` line: the owner as stored, then the agent and sessions it names and
/// when it was taken — `None` for an unclaimed task, which prints no line.
fn claim_line(claim: Option<&jkb_core::claim::Claimant>) -> Option<String> {
    let c = claim?;
    let mut line = c.owner.clone();
    if let Some(a) = &c.agent {
        let _ = write!(line, " · agent {a}");
    }
    match c.sessions.as_slice() {
        [] => {}
        [one] => {
            let _ = write!(line, " · session {one}");
        }
        many => {
            let _ = write!(line, " · sessions {}", many.join(", "));
        }
    }
    if let Some(at) = &c.claimed_at {
        let _ = write!(line, " · since {at}");
    }
    Some(line)
}

/// `task show`'s `found in:` line: for a review finding, the tasks it was found in.
fn found_in_line(found_in: &[jkb_core::plan::TaskRef]) -> Option<String> {
    (!found_in.is_empty()).then(|| {
        found_in
            .iter()
            .map(|t| format!("{} ({})", first_line(&t.title), t.uid))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// `task show`'s `findings:` block: the review findings filed about the task, grouped by round in
/// the order the answer lists them (recording order). They never hold the task: a finding sits
/// beside it under its step, linked only by `found_in`.
fn finding_lines(findings: &[jkb_api::kb::FindingSummary]) -> Vec<String> {
    if findings.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![String::new(), format!("findings ({}):", findings.len())];
    let mut round: Option<Option<&str>> = None;
    for f in findings {
        if round != Some(f.round.as_deref()) {
            round = Some(f.round.as_deref());
            lines.push(format!("  {}:", f.round.as_deref().unwrap_or("(no round)")));
        }
        let status = f.status.as_deref().unwrap_or("?");
        let mut line = format!("    [{status:^12}] {} — {}", f.uid, first_line(&f.title));
        if f.must_fix {
            line.push_str(" (must-fix)");
        }
        if let Some(step) = f.step_title.as_deref().or(f.step.as_deref()) {
            let _ = write!(line, " · under {step}");
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use jkb_api::kb::{GrepAnswer, GrepHit, ItemDetail, TaskDetail};
    use jkb_api::{ApiError, Backend, Request, Response};

    /// A daemon older than this client rejects an op added since with serde's "unknown variant
    /// `<op>`, expected one of …" -- the wording measured against a real `jkb serve` -- and the
    /// client says what that means instead of printing every op the old daemon knows. Only for the
    /// op actually sent: an unknown value inside a request is worded the same way and is the
    /// caller's mistake, not a stale daemon.
    #[test]
    fn an_op_the_daemon_does_not_know_is_reported_as_a_stale_daemon() {
        let unknown = |what: &str| {
            ApiError::bad_request(format!(
                "unknown variant `{what}`, expected one of `mq.topic_create`, `mq.send`"
            ))
        };
        let stale =
            super::op_error(unknown("task.land_check"), true, "task.land_check").to_string();
        assert!(stale.contains("older than this client"), "{stale}");
        assert!(stale.contains("setup.sh"), "{stale}");
        // An unknown value inside the request, not the op: passed through as the daemon said it.
        let inner = super::op_error(unknown("bogus"), true, "task.set").to_string();
        assert!(inner.starts_with("unknown variant `bogus`"), "{inner}");
        // Never on the host, where nothing crosses a wire to be stale.
        let local =
            super::op_error(unknown("task.land_check"), false, "task.land_check").to_string();
        assert!(local.starts_with("unknown variant"), "{local}");
    }

    use super::Ops;
    use crate::Cli;

    /// Answers every read with a cut answer of the right shape.
    struct CutShort;

    impl Backend for CutShort {
        #[allow(clippy::too_many_lines)] // one cut answer per read op
        fn call(&self, request: Request) -> Result<Response, ApiError> {
            Ok(match request {
                Request::KbAmbient { .. } => Response::Ambient {
                    namespace: Some("repos/x".into()),
                },
                Request::KbQuery { .. } | Request::TaskReady { .. } => Response::Items {
                    items: Vec::new(),
                    truncated: true,
                },
                Request::KbLs { .. } => Response::Listing {
                    rows: Vec::new(),
                    truncated: true,
                },
                Request::KbTree { depth, .. } => Response::Tree {
                    nodes: Vec::new(),
                    truncated: true,
                    // `--depth 3` asks for a node-cap cut; any other depth, a budget cut.
                    at_node_cap: depth == Some(3),
                },
                Request::KbGrep { .. } => Response::GrepHits {
                    answer: GrepAnswer {
                        hits: vec![GrepHit {
                            uid: "u".into(),
                            kind: "note".into(),
                            lines: Vec::new(),
                        }],
                        count: 2,
                        truncated: true,
                    },
                },
                Request::KbSearch { .. } => Response::SearchHits {
                    hits: Vec::new(),
                    truncated: true,
                    orphan_vectors: jkb_api::kb::OrphanVectors::default(),
                },
                Request::TaskShow { .. } => Response::Task {
                    task: Box::new(TaskDetail {
                        review: jkb_core::reviews::ReviewState::default(),
                        item: ItemDetail {
                            id: 1,
                            uid: "task:t".into(),
                            kind: "task".into(),
                            status: None,
                            priority: None,
                            due: None,
                            namespace: None,
                            content: None,
                            tags: Vec::new(),
                        },
                        transitions: Vec::new(),
                        subtasks: Vec::new(),
                        place: None,
                        unresolved_needs: Vec::new(),
                        findings: Vec::new(),
                        found_in: Vec::new(),
                        board: None,
                        record_grants: Vec::new(),
                        claim: None,
                    }),
                    truncated: true,
                },
                Request::TaskWhy { .. } => Response::History {
                    entries: Vec::new(),
                    truncated: true,
                },
                Request::TaskSubtasks { .. } => Response::Children {
                    children: Vec::new(),
                    truncated: true,
                },
                // Depth 3 asks for a node-cap cut, as `tree` does.
                Request::KbRelated { depth, .. } => Response::Related {
                    rows: Vec::new(),
                    truncated: depth != 3,
                    at_node_cap: depth == 3,
                },
                Request::InvRead(jkb_api::inv::InvRead::Evidence { .. }) => Response::Inv {
                    answer: jkb_api::inv::InvAnswer::Evidence {
                        balance: 0.0,
                        edges: Vec::new(),
                        at_node_cap: true,
                    },
                    truncated: false,
                },
                Request::InvRead(ask) => Response::Inv {
                    answer: jkb_api::inv::InvAnswer::Units {
                        units: Vec::new(),
                        at_node_cap: matches!(ask, jkb_api::inv::InvRead::Retread { depth: 3, .. }),
                    },
                    truncated: !matches!(ask, jkb_api::inv::InvRead::Retread { depth: 3, .. }),
                },
                Request::NsList { .. } => Response::Namespaces {
                    paths: Vec::new(),
                    truncated: true,
                },
                Request::KbBlobs { .. } => Response::Blobs {
                    blobs: Vec::new(),
                    truncated: true,
                },
                other => {
                    return Err(ApiError::bad_request(format!(
                        "not scripted: {}",
                        other.op()
                    )))
                }
            })
        }
    }

    /// Every listing command says when its answer was cut — asked of each command, because a notice
    /// taken apart per command was one arm's to forget.
    #[test]
    fn every_listing_command_reports_a_cut_answer() {
        for args in [
            vec!["query", "kind:task"],
            vec!["find", "--kind", "task"],
            vec!["recent"],
            vec!["search", "x"],
            vec!["ls"],
            vec!["tree"],
            vec!["tree", "--depth", "3"],
            vec!["grep", "x"],
            vec!["task", "next"],
            vec!["task", "show", "t"],
            vec!["task", "subtasks", "t"],
            vec!["task", "why", "t"],
            vec!["related", "u"],
            vec!["related", "u", "--depth", "3"],
            vec!["inv", "frontier", "memory/x"],
            vec!["inv", "retread", "u", "--depth", "3"],
            vec!["inv", "evidence", "u"],
            vec!["ns", "ls"],
            vec!["blob", "ls"],
        ] {
            for remote in [true, false] {
                let cli = Cli::try_parse_from(std::iter::once("jkb").chain(args.iter().copied()))
                    .unwrap();
                let reads = Ops::new(&CutShort, false, false, remote);
                reads
                    .run(cli.command)
                    .unwrap_or_else(|e| panic!("{args:?}: {e:#}"));
                let notices = reads.notices.borrow();
                assert_eq!(notices.len(), 1, "{args:?} (remote {remote}): {notices:?}");
                let node_cap =
                    args.ends_with(&["--depth", "3"]) || args == ["inv", "evidence", "u"];
                assert_eq!(
                    notices[0].contains("run it on the host"),
                    remote && !node_cap,
                    "{args:?}: only the daemon's budget is lifted by running it on the host"
                );
                assert_eq!(
                    notices[0].contains("stopped at"),
                    node_cap,
                    "{args:?}: {notices:?}"
                );
            }
        }
    }

    /// Answers `kb.search` with no hits and the orphan count it was built with.
    struct Orphaned(jkb_api::kb::OrphanVectors);

    impl Backend for Orphaned {
        fn call(&self, request: Request) -> Result<Response, ApiError> {
            Ok(match request {
                Request::KbAmbient { .. } => Response::Ambient { namespace: None },
                Request::KbSearch { .. } => Response::SearchHits {
                    hits: Vec::new(),
                    truncated: false,
                    orphan_vectors: self.0,
                },
                other => {
                    return Err(ApiError::bad_request(format!(
                        "not scripted: {}",
                        other.op()
                    )))
                }
            })
        }
    }

    /// `jkb search` points the user at `jkb index --sweep`, with the count, when a large share of
    /// the rows its scan read were orphans — in either output mode, on stderr so `--json`'s
    /// stdout is unchanged — and says nothing on a clean or barely-dirty table.
    #[test]
    fn search_hints_at_a_sweep_when_the_scan_was_mostly_orphans() {
        use jkb_api::kb::OrphanVectors;
        let cases = [
            (OrphanVectors::default(), false),
            (
                OrphanVectors {
                    dropped: 0,
                    scanned: 40,
                },
                false,
            ),
            (
                OrphanVectors {
                    dropped: 3,
                    scanned: 40,
                },
                false,
            ),
            (
                OrphanVectors {
                    dropped: 2010,
                    scanned: 2048,
                },
                true,
            ),
        ];
        for (orphans, hinted) in cases {
            for json in [false, true] {
                let cli = Cli::try_parse_from(["jkb", "search", "x", "--route", "fts"]).unwrap();
                let backend = Orphaned(orphans);
                let reads = Ops::new(&backend, false, json, false);
                reads
                    .run(cli.command)
                    .unwrap_or_else(|e| panic!("{orphans:?}: {e:#}"));
                let notices = reads.notices.borrow();
                if hinted {
                    assert_eq!(notices.len(), 1, "{orphans:?} json={json}: {notices:?}");
                    assert!(notices[0].contains("jkb index --sweep"), "{notices:?}");
                    assert!(notices[0].contains("2010 of the 2048"), "{notices:?}");
                } else {
                    assert!(notices.is_empty(), "{orphans:?} json={json}: {notices:?}");
                }
            }
        }
    }
}
