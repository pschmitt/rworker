//! The controller's bounded record of observed worker and job transitions.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_EVENTS: usize = 8192;

pub(crate) type Jobs = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Worker {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub provider: String,
    pub agent: String,
    pub agent_id: String,
    pub topic: String,
    pub owner: String,
    status: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Event {
    pub id: u64,
    pub timestamp: i64,
    pub kind: String,
    pub target: String,
    pub details: String,
    #[serde(flatten)]
    pub worker: Worker,
}

/// Who deleted a worker and why, noted by the deleting process until the
/// inventory diff turns it into the `worker-deleted` event's details.
#[derive(Clone, Deserialize, Serialize)]
struct Deletion {
    by: String,
    reason: String,
    at: i64,
}

/// Notes the inventory never confirms (a failed deletion) expire.
const DELETION_NOTE_SECONDS: i64 = 86400;
/// OpenStack can list a deleted server once more, as DELETING, right after
/// it vanished; within this window that is not a new worker.
const DELETED_ECHO_SECONDS: i64 = 120;

#[derive(Default, Deserialize, Serialize)]
struct History {
    next_id: u64,
    events: VecDeque<Event>,
    workers: BTreeMap<String, Worker>,
    jobs: Jobs,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    job_topics: Jobs,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    deletions: BTreeMap<String, Deletion>,
    /// When each recently deleted worker vanished, to ignore its echoes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    deleted: BTreeMap<String, i64>,
}

pub(crate) fn directory() -> Option<PathBuf> {
    std::env::var_os("RWORKER_EVENT_DIRECTORY").map(PathBuf::from)
}

fn read(dir: &Path) -> io::Result<History> {
    match File::open(dir.join("events.json")) {
        Ok(file) => serde_json::from_reader(BufReader::new(file))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(History::default()),
        Err(error) => Err(error),
    }
}

/// Releases a flock with LOCK_UN before its descriptor closes: a child forked
/// at that moment shares the descriptor until it execs and would keep the
/// lock held.
struct Unlock<'a>(&'a File);

impl Drop for Unlock<'_> {
    fn drop(&mut self) {
        // SAFETY: flock borrows the live descriptor.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn update(dir: &Path, change: impl FnOnce(&mut History, i64) -> bool) -> io::Result<()> {
    let guard = File::open(dir)?;
    // SAFETY: the live directory descriptor is held until the update ends.
    if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let _unlock = Unlock(&guard);
    let mut history = match read(dir) {
        // An unreadable file would otherwise fail every update, forever.
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            eprintln!("Event history is unreadable ({error}); starting a new one");
            fs::rename(dir.join("events.json"), dir.join("events.json.corrupt"))?;
            History::default()
        }
        result => result?,
    };
    let now = jiff::Timestamp::now().as_second();
    let changed = change(&mut history, now);
    let days = std::env::var("RWORKER_EVENT_RETENTION_DAYS")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(7);
    let cutoff = now.saturating_sub(days.saturating_mul(86400));
    let len = history.events.len();
    while history.events.len() > MAX_EVENTS
        || history
            .events
            .front()
            .is_some_and(|event| event.timestamp < cutoff)
    {
        history.events.pop_front();
    }
    if !changed && len == history.events.len() {
        return Ok(());
    }
    let temporary = dir.join(format!(".events-{}", std::process::id()));
    let result = (|| {
        let mut writer = io::BufWriter::new(File::create(&temporary)?);
        serde_json::to_writer(&mut writer, &history)?;
        io::Write::flush(&mut writer)?;
        let file = writer
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        file.set_permissions(fs::Permissions::from_mode(0o660))?;
        file.sync_all()?;
        fs::rename(&temporary, dir.join("events.json"))?;
        guard.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

impl History {
    fn push(&mut self, timestamp: i64, kind: &str, target: &str, details: String, worker: &Worker) {
        self.next_id = self.next_id.saturating_add(1);
        self.events.push_back(Event {
            id: self.next_id,
            timestamp,
            kind: kind.into(),
            target: target.into(),
            details,
            worker: worker.clone(),
        });
    }

    fn workers(&mut self, now: i64, mut current: BTreeMap<String, Worker>) -> bool {
        self.deleted
            .retain(|_, at| now.saturating_sub(*at) < DELETED_ECHO_SECONDS);
        current.retain(|name, worker| {
            !(self.deleted.contains_key(name) && worker.status.eq_ignore_ascii_case("DELETING"))
        });
        if self.workers == current {
            return false;
        }
        let old = std::mem::replace(&mut self.workers, current);
        let changes: Vec<_> = self
            .workers
            .iter()
            .filter_map(|(name, worker)| match old.get(name) {
                None => Some((
                    name.clone(),
                    worker.clone(),
                    "worker-added",
                    format!("status={}", worker.status),
                )),
                Some(before) if before.status != worker.status => Some((
                    name.clone(),
                    worker.clone(),
                    "worker-state",
                    format!("{} -> {}", before.status, worker.status),
                )),
                _ => None,
            })
            .collect();
        for (name, worker, kind, details) in changes {
            self.push(now, kind, &name, details, &worker);
        }
        for (name, worker) in old {
            if !self.workers.contains_key(&name) {
                self.jobs.remove(&name);
                self.job_topics.remove(&name);
                self.deleted.insert(name.clone(), now);
                let details = self
                    .deletions
                    .remove(&name)
                    .map(|note| format!("by {}: {}", note.by, note.reason))
                    .unwrap_or_default();
                self.push(now, "worker-deleted", &name, details, &worker);
            }
        }
        self.deletions
            .retain(|_, note| now.saturating_sub(note.at) < DELETION_NOTE_SECONDS);
        true
    }

    fn jobs(&mut self, now: i64, polled: &Jobs) -> bool {
        let mut changed = false;
        for (name, current) in polled {
            let Some(worker) = self.workers.get(name).cloned() else {
                continue;
            };
            if self.jobs.get(name) == Some(current)
                || (current.is_empty() && !self.jobs.contains_key(name))
            {
                continue;
            }
            let old = self
                .jobs
                .insert(name.clone(), current.clone())
                .unwrap_or_default();
            changed = true;
            for (job, state) in current {
                match old.get(job) {
                    None => self.push(
                        now,
                        "job-added",
                        &format!("{name}/{job}"),
                        format!("state={state}"),
                        &worker,
                    ),
                    Some(before) if before != state => self.push(
                        now,
                        "job-state",
                        &format!("{name}/{job}"),
                        format!("{before} -> {state}"),
                        &worker,
                    ),
                    _ => {}
                }
            }
            for job in old.keys().filter(|job| !current.contains_key(*job)) {
                self.push(
                    now,
                    "job-deleted",
                    &format!("{name}/{job}"),
                    String::new(),
                    &worker,
                );
            }
        }
        changed
    }

    /// Keep the topics of the polled workers' jobs.
    fn job_topics(&mut self, polled: Jobs) -> bool {
        let mut changed = false;
        for (name, topics) in polled {
            if !self.workers.contains_key(&name) {
                continue;
            }
            if topics.is_empty() {
                changed |= self.job_topics.remove(&name).is_some();
            } else if self.job_topics.get(&name) != Some(&topics) {
                self.job_topics.insert(name, topics);
                changed = true;
            }
        }
        changed
    }
}

/// Record who deleted a worker and why, for its `worker-deleted` event.
/// Best effort: without an event directory there is no history to annotate.
pub(crate) fn note_deletion(name: &str, by: &str, reason: &str) {
    let Some(dir) = directory() else {
        return;
    };
    let note = Deletion {
        by: by.to_owned(),
        reason: reason.to_owned(),
        at: 0,
    };
    let result = update(&dir, |history, now| {
        history
            .deletions
            .insert(name.to_owned(), Deletion { at: now, ..note });
        true
    });
    if let Err(error) = result {
        eprintln!("Record the deletion of {name}: {error}");
    }
}

pub(crate) fn observe_workers(dir: &Path, inventory: &Value) -> io::Result<()> {
    let rows = inventory
        .as_array()
        .ok_or_else(|| io::Error::other("invalid event inventory"))?;
    let workers = rows
        .iter()
        .filter_map(|row| {
            let name = row["name"].as_str()?.to_owned();
            let field = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
            Some((
                name,
                Worker {
                    profile: row["profile"]
                        .as_str()
                        .filter(|profile| !profile.is_empty())
                        .unwrap_or("standard")
                        .to_owned(),
                    provider: field("provider"),
                    agent: field("agent"),
                    agent_id: field("agent_id"),
                    topic: field("topic"),
                    owner: field("owner"),
                    status: field("status"),
                },
            ))
        })
        .collect();
    update(dir, |history, now| history.workers(now, workers))
}

pub(crate) fn observe_jobs(dir: &Path, jobs: &Jobs, topics: Jobs) -> io::Result<()> {
    update(dir, |history, now| {
        let changed = history.jobs(now, jobs);
        history.job_topics(topics) || changed
    })
}

pub(crate) fn list(dir: &Path) -> io::Result<VecDeque<Event>> {
    Ok(read(dir)?.events)
}

/// The states and the topics of the observed jobs.
#[cfg(feature = "web")]
pub(crate) fn jobs(dir: &Path) -> io::Result<(Jobs, Jobs)> {
    let history = read(dir)?;
    Ok((history.jobs, history.job_topics))
}

pub(crate) fn latest_id(dir: &Path) -> io::Result<u64> {
    Ok(read(dir)?.next_id)
}

pub(crate) fn watch(
    dir: &Path,
    mut cursor: u64,
    mut send: impl FnMut(Option<&Event>) -> io::Result<()>,
) -> io::Result<()> {
    let mut previous = None;
    let mut heartbeat = Instant::now();
    loop {
        let stamp = match fs::metadata(dir.join("events.json")) {
            Ok(metadata) => Some((metadata.ino(), metadata.modified()?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if stamp != previous {
            previous = stamp;
            for event in list(dir)? {
                if event.id > cursor {
                    send(Some(&event))?;
                    cursor = event.id;
                    heartbeat = Instant::now();
                }
            }
        }
        if heartbeat.elapsed() >= Duration::from_secs(5) {
            send(None)?;
            heartbeat = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corrupt_history_is_set_aside_and_replaced() -> io::Result<()> {
        let dir =
            std::env::temp_dir().join(format!("rworker-events-corrupt-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let result = (|| {
            fs::write(dir.join("events.json"), "{not json")?;
            assert!(read(&dir).is_err());
            update(&dir, |_, _| true)?;
            assert_eq!(fs::read(dir.join("events.json.corrupt"))?, b"{not json");
            assert!(read(&dir).is_ok());
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn preserves_metadata_and_ignores_unobserved_jobs() {
        let mut history = History::default();
        let worker = Worker {
            agent: "fixture".into(),
            profile: "gh-x86_64".into(),
            provider: "github".into(),
            status: "BUILD".into(),
            ..Worker::default()
        };
        assert!(history.workers(1, BTreeMap::from([("worker".into(), worker.clone())])));
        let active = Worker {
            status: "ACTIVE".into(),
            ..worker
        };
        assert!(history.workers(2, BTreeMap::from([("worker".into(), active)])));
        let jobs = |state: &str| {
            BTreeMap::from([(
                "worker".into(),
                BTreeMap::from([("exec".into(), state.into())]),
            )])
        };
        assert!(history.jobs(3, &jobs("running")));
        assert!(!history.jobs(4, &Jobs::new()));
        assert!(history.job_topics(jobs("release build")));
        assert!(!history.job_topics(jobs("release build")));
        assert!(!history.job_topics(Jobs::new()));
        assert!(history.jobs(5, &jobs("exit 0")));
        assert!(history.jobs(6, &BTreeMap::from([("worker".into(), BTreeMap::new())])));
        assert!(history.workers(7, BTreeMap::new()));
        assert!(history.job_topics.is_empty());
        let kinds: Vec<_> = history
            .events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "worker-added",
                "worker-state",
                "job-added",
                "job-state",
                "job-deleted",
                "worker-deleted"
            ]
        );
        assert_eq!(history.events.back().unwrap().worker.agent, "fixture");
        assert_eq!(history.events.back().unwrap().worker.profile, "gh-x86_64");
        assert_eq!(history.events.back().unwrap().worker.provider, "github");
        assert_eq!(history.events[3].details, "running -> exit 0");
        assert_eq!(history.events.back().unwrap().id, 6);
    }

    #[test]
    fn deletion_notes_become_event_details() {
        let mut history = History::default();
        let workers = BTreeMap::from([
            ("reaped".to_owned(), Worker::default()),
            ("vanished".to_owned(), Worker::default()),
        ]);
        assert!(history.workers(1, workers));
        history.deletions.insert(
            "reaped".into(),
            Deletion {
                by: "reaper".into(),
                reason: "expired and idle".into(),
                at: 2,
            },
        );
        history.deletions.insert(
            "stale".into(),
            Deletion {
                by: "pschmitt@host".into(),
                reason: "down".into(),
                at: 2 - DELETION_NOTE_SECONDS,
            },
        );
        assert!(history.workers(3, BTreeMap::new()));
        let details: BTreeMap<_, _> = history
            .events
            .iter()
            .filter(|event| event.kind == "worker-deleted")
            .map(|event| (event.target.as_str(), event.details.as_str()))
            .collect();
        assert_eq!(details["reaped"], "by reaper: expired and idle");
        assert_eq!(details["vanished"], "");
        assert!(
            history.deletions.is_empty(),
            "consumed and expired notes go"
        );
        let old: History =
            serde_json::from_str(r#"{"next_id":0,"events":[],"workers":{},"jobs":{}}"#).unwrap();
        assert!(old.deletions.is_empty());
    }

    #[test]
    fn a_deleting_echo_after_deletion_is_not_a_new_worker() {
        let mut history = History::default();
        let worker = |status: &str| Worker {
            status: status.into(),
            ..Worker::default()
        };
        let one = |status: &str| BTreeMap::from([("w".to_owned(), worker(status))]);
        assert!(history.workers(1, one("ACTIVE")));
        assert!(history.workers(2, one("DELETING")));
        assert!(history.workers(3, BTreeMap::new()));
        // The echo, then the final disappearance: no events.
        assert!(!history.workers(4, one("DELETING")));
        assert!(!history.workers(5, BTreeMap::new()));
        // A worker of the same name created later is new again.
        assert!(history.workers(3 + DELETED_ECHO_SECONDS, one("BUILD")));
        let kinds: Vec<_> = history
            .events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "worker-added",
                "worker-state",
                "worker-deleted",
                "worker-added"
            ]
        );
    }

    #[test]
    fn old_history_without_profile_remains_readable() {
        let worker: Worker = serde_json::from_str(
            r#"{"agent":"codex","agent_id":"","topic":"","owner":"","status":"ACTIVE"}"#,
        )
        .unwrap();
        assert!(worker.profile.is_empty());
        assert!(worker.provider.is_empty());
    }
}
