//! Worker creation in the background. The console's create request returns
//! at once with an id; `rworker up` runs in a task that no HTTP request owns,
//! so a proxy timeout or a closed tab neither cancels nor duplicates it. The
//! console follows the result under `/v1/ui/creates`.

use super::{Failure, RunFailure, exec, name};
use axum::http::StatusCode;
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

/// Creates running at once. A further one is refused, not queued: the
/// console says so and the operator decides.
const MAX_RUNNING: usize = 4;
static RUNNING: Semaphore = Semaphore::const_new(MAX_RUNNING);
/// `rworker up` gets this long, then SIGTERM, which lets it clean up what
/// it provisioned; SIGKILL follows only after `KILL_AFTER` seconds.
const SECONDS: u16 = 900;
const KILL_AFTER: u16 = 60;
/// Finished creates stay listed this long (and at most `KEEP_MAX` of them),
/// so a reload shows how the last ones ended.
const KEEP: Duration = Duration::from_secs(3600);
const KEEP_MAX: usize = 32;

#[derive(Clone, Debug, Serialize)]
pub(super) struct Create {
    id: String,
    profile: String,
    ttl: String,
    topic: String,
    /// `running`, `done` or `failed`.
    state: &'static str,
    started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Default)]
struct Registry(Vec<Create>);

impl Registry {
    /// Forgets finished creates that are old or beyond the newest `KEEP_MAX`.
    fn prune(&mut self, now: u64) {
        self.0.retain(|c| {
            c.finished_at
                .is_none_or(|at| now.saturating_sub(at) < KEEP.as_secs())
        });
        let finished = self.0.iter().filter(|c| c.finished_at.is_some()).count();
        let mut excess = finished.saturating_sub(KEEP_MAX);
        // The list is in start order, so the oldest finished go first.
        self.0.retain(|c| {
            if excess > 0 && c.finished_at.is_some() {
                excess -= 1;
                false
            } else {
                true
            }
        });
    }
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry(Vec::new()));

/// Bumped whenever a create starts or ends; the consoles' update sockets
/// tell their pages to read the list again.
fn changed() -> &'static tokio::sync::watch::Sender<u64> {
    static CHANGED: std::sync::OnceLock<tokio::sync::watch::Sender<u64>> =
        std::sync::OnceLock::new();
    CHANGED.get_or_init(|| tokio::sync::watch::channel(0).0)
}

pub(super) fn changes() -> tokio::sync::watch::Receiver<u64> {
    changed().subscribe()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

fn new_id() -> String {
    let mut bytes = [0_u8; 12];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        bytes[..8].copy_from_slice(&now().to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Starts `rworker up` with ARGS and returns its record at once.
pub(super) fn submit(
    args: Vec<String>,
    profile: &str,
    ttl: &str,
    topic: &str,
) -> Result<Create, Failure> {
    let Ok(permit) = RUNNING.try_acquire() else {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "Too many workers are being created. Wait for one to finish.",
        ));
    };
    let create = Create {
        id: new_id(),
        profile: profile.to_owned(),
        ttl: ttl.to_owned(),
        topic: topic.to_owned(),
        state: "running",
        started_at: now(),
        finished_at: None,
        worker: None,
        error: None,
    };
    {
        let mut all = registry();
        all.prune(create.started_at);
        all.0.push(create.clone());
    }
    changed().send_modify(|count| *count += 1);
    let id = create.id.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let outcome = tokio::task::spawn_blocking(move || exec(args, SECONDS, KILL_AFTER))
            .await
            .unwrap_or_else(|_| {
                Err(RunFailure::from((
                    StatusCode::BAD_GATEWAY,
                    "The controller did not complete the request.",
                )))
            });
        finish(&id, outcome);
    });
    Ok(create)
}

/// Records how a create ended: the worker's name, or the error.
fn finish(id: &str, outcome: Result<String, RunFailure>) {
    let worker = outcome.and_then(|output| {
        serde_json::from_str::<serde_json::Value>(&output)
            .ok()
            .and_then(|created| created["name"].as_str().map(str::to_owned))
            .filter(|worker| name(worker).is_ok())
            .ok_or_else(|| {
                RunFailure::from((StatusCode::BAD_GATEWAY, "Invalid controller response."))
            })
    });
    let mut all = registry();
    if let Some(create) = all.0.iter_mut().find(|c| c.id == id) {
        create.finished_at = Some(now());
        match worker {
            Ok(worker) => {
                create.state = "done";
                create.worker = Some(worker);
            }
            Err(error) => {
                create.state = "failed";
                create.error = Some(error.1);
            }
        }
    }
    all.prune(now());
    drop(all);
    changed().send_modify(|count| *count += 1);
}

/// Running creates first, then the finished ones, newest first.
pub(super) fn list() -> Vec<Create> {
    let mut all = registry();
    all.prune(now());
    let mut rows = all.0.clone();
    rows.sort_by_key(|c| (c.finished_at.is_some(), std::cmp::Reverse(c.started_at)));
    rows
}

pub(super) fn get(id: &str) -> Option<Create> {
    registry().0.iter().find(|c| c.id == id).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(id: &str, finished_at: Option<u64>) -> Create {
        Create {
            id: id.to_owned(),
            profile: "standard".into(),
            ttl: "2h".into(),
            topic: String::new(),
            state: if finished_at.is_some() {
                "done"
            } else {
                "running"
            },
            started_at: 0,
            finished_at,
            worker: None,
            error: None,
        }
    }

    #[test]
    fn prune_keeps_running_and_recent_creates() {
        let mut all = Registry(vec![
            create("running", None),
            create("old", Some(10)),
            create("recent", Some(5000)),
        ]);
        all.prune(5100);
        let ids: Vec<_> = all.0.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["running", "recent"]);
    }

    #[test]
    fn prune_caps_the_finished_creates() {
        let mut all = Registry(vec![create("running", None)]);
        for n in 0..KEEP_MAX + 5 {
            all.0
                .push(create(&format!("done{n}"), Some(100 + n as u64)));
        }
        all.prune(200);
        assert_eq!(all.0.len(), KEEP_MAX + 1);
        assert_eq!(all.0[0].id, "running");
        assert_eq!(all.0[1].id, "done5");
    }

    #[test]
    fn ids_are_distinct_hex() {
        let (a, b) = (new_id(), new_id());
        assert_eq!(a.len(), 24);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    }
}
