//! The daemon as the land runner uses it: five ops of `jkb-api`, over any backend.
//!
//! THIS MODULE IS OUTSIDE THE RUNNER'S BOUNDARY, so it keeps the boundary's rules by its shape: it is a
//! thin adapter that calls nothing but `jkb-api` requests on the backend it is given, `jkb_types`'
//! pure helpers and `jkb_core::host::name` (the environment, then `uname`). It touches no file, opens
//! nothing an agent wrote and follows no link, and it judges no lease holder's liveness here: a held
//! land lease is a refusal, never a path or a process probed on a holder string the daemon returned
//! (which other clients write). `tests::the_daemon_adapter_reaches_only_the_daemon` holds the shape.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use jkb_api::{ApiError, Backend, ErrorCode, Request, Response};
use jkb_land::{Claimed, Daemon, DaemonError, ErrorKind, Finish, Lease};
use jkb_land_host::{Admission, Admissions};

/// What the daemon admitted each landing this runner claimed to move: filled by [`ApiDaemon`] from the
/// daemon's own claim replies, each removed when its landing finishes — written where no runner code
/// can. Made before the adapter is, so its [`Admitted::lookup`] can be installed before anything else.
#[derive(Default, Clone)]
pub(crate) struct Admitted(Arc<Mutex<HashMap<String, Admission>>>);

impl Admitted {
    /// The trust base's lookup of what a landing may move: the repository and staging branch the
    /// daemon's claim reply named, while that landing is claimed and not yet finished.
    pub(crate) fn lookup(&self) -> Admissions {
        let admitted = Arc::clone(&self.0);
        Box::new(move |landing| admitted.lock().ok()?.get(landing).cloned())
    }

    /// The landings admitted now (tests).
    #[cfg(test)]
    pub(crate) fn landings(&self) -> Vec<String> {
        self.0
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }
}

/// The daemon over `backend`, and what it admitted each landing this runner claimed to move.
pub(crate) struct ApiDaemon<'a> {
    backend: &'a (dyn Backend + Sync),
    admitted: Admitted,
}

impl<'a> ApiDaemon<'a> {
    /// The daemon over `backend`, having claimed nothing yet, recording into `admitted`.
    pub(crate) fn new(backend: &'a (dyn Backend + Sync), admitted: Admitted) -> Self {
        Self { backend, admitted }
    }
}

fn daemon_error(e: ApiError) -> DaemonError {
    let kind = match e.code {
        ErrorCode::Busy => ErrorKind::Busy,
        ErrorCode::Unavailable => ErrorKind::Unavailable,
        ErrorCode::Stale => ErrorKind::Stale,
        ErrorCode::NotFound => ErrorKind::NotFound,
        ErrorCode::Unauthorized => ErrorKind::Unauthorized,
        ErrorCode::Forbidden => ErrorKind::Forbidden,
        _ => ErrorKind::Other,
    };
    DaemonError::new(kind, e.message)
}

fn unexpected(op: &str, r: &Response) -> DaemonError {
    DaemonError::new(ErrorKind::Other, format!("{op}: {r:?}"))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A land lease this runner took: released when dropped.
struct RunnerLease<'a> {
    backend: &'a dyn Backend,
    name: String,
    holder: String,
}

impl Drop for RunnerLease<'_> {
    fn drop(&mut self) {
        let _ = self.backend.call(Request::LeaseRelease {
            name: self.name.clone(),
            holder: self.holder.clone(),
        });
    }
}

impl Daemon for ApiDaemon<'_> {
    fn land_due(
        &self,
        instance: &str,
        max: usize,
        starting: bool,
    ) -> Result<Vec<String>, DaemonError> {
        match self
            .backend
            .call(Request::ExecLandDue {
                instance: instance.to_owned(),
                max,
                starting,
            })
            .map_err(daemon_error)?
        {
            Response::ExecInboxDue { ids } => Ok(ids),
            other => Err(unexpected("exec.land.due", &other)),
        }
    }

    fn land_claim(&self, id: &str, instance: &str) -> Result<Claimed, DaemonError> {
        match self
            .backend
            .call(Request::ExecLandClaim {
                id: id.to_owned(),
                instance: instance.to_owned(),
            })
            .map_err(daemon_error)?
        {
            Response::ExecRequest { request } => {
                if let (Some(l), Ok(mut admitted)) = (&request.land, self.admitted.0.lock()) {
                    admitted.insert(
                        request.id.clone(),
                        Admission {
                            repo: l.repo.clone(),
                            onto: l.onto.clone(),
                        },
                    );
                }
                Ok(Claimed {
                    id: request.id,
                    timeout_ms: request.timeout_ms,
                    land: request.land,
                })
            }
            other => Err(unexpected("exec.land.claim", &other)),
        }
    }

    fn output(&self, id: &str, runner: &str, chunk: &[u8]) -> Result<(), DaemonError> {
        self.backend
            .call(Request::ExecOutput {
                id: id.to_owned(),
                runner: runner.to_owned(),
                chunk_b64: b64(chunk),
            })
            .map(|_| ())
            .map_err(daemon_error)
    }

    fn finish(&self, f: &Finish) -> Result<(), DaemonError> {
        // First, whatever the daemon answers: a finished landing moves nothing more, even if its
        // id is somehow seen again.
        if let Ok(mut admitted) = self.admitted.0.lock() {
            admitted.remove(&f.id);
        }
        match self
            .backend
            .call(Request::ExecFinish {
                id: f.id.clone(),
                runner: f.runner.clone(),
                outcome: f.outcome.to_owned(),
                exit_status: f.exit_status,
                tail_b64: b64(&f.tail),
                total_bytes: f.total_bytes,
                log_path: f.log_path.clone(),
                land_result: Some(f.result.clone()),
            })
            .map_err(daemon_error)?
        {
            Response::ExecRequest { .. } => Ok(()),
            other => Err(unexpected("exec.finish", &other)),
        }
    }

    /// `lease.take` of the repository's land lease, as `jkb task land` takes it — and a refusal when it
    /// is held, whoever holds it: the runner never judges a holder gone (`jkb task land --break-lock`
    /// on the host is how a dead holder's lease is broken).
    fn land_lease(&self, repo: &str) -> Result<Lease<'_>, String> {
        let name = format!("{}{repo}", jkb_api::removals::LAND_LEASE_PREFIX);
        let nonce = format!(
            "{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let owner = jkb_types::AgentId::this_process(&jkb_core::host::name(), std::process::id());
        let holder = format!("{} {nonce} -", owner.as_str());
        match self.backend.call(Request::LeaseTake {
            name: name.clone(),
            holder: holder.clone(),
            displace: None,
        }) {
            Ok(Response::Changed { changed: true }) => Ok(Box::new(RunnerLease {
                backend: self.backend,
                name,
                holder,
            })),
            Ok(Response::Changed { changed: false }) => {
                let by = match self.backend.call(Request::LeaseGet { name: name.clone() }) {
                    Ok(Response::Lease { lease: Some(l) }) => l.holder,
                    _ => "another landing".to_owned(),
                };
                Err(format!(
                    "the land lease {name} is held ({by}): a `jkb task land` or `jkb task abandon` is \
                     running for this repository; wait for it, or run `jkb task land --break-lock` \
                     on the host if it is gone for good"
                ))
            }
            Ok(other) => Err(format!("lease.take: {other:?}")),
            Err(e) => Err(format!("lease.take: {}", e.message)),
        }
    }
}
