//! The reconcile loop against a fake compute provider and a fake network.

use std::cell::Cell;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::server::fake::FakeCloud;

const NOW: f64 = 1_000_000.0;
/// Metadata of a worker of the default pool (`nixbot`).
const POOL: &[(&str, &str)] = &[("nixbot-worker", "pool"), ("rworker-pool", "nixbot")];

#[derive(Clone, Copy)]
enum Ssh {
    Busy,
    Idle,
    Down,
}

struct FakeRemote {
    demand: Cell<Option<(u64, u64)>>,
    ssh: Cell<Ssh>,
    assigned: Cell<bool>,
}

impl Default for FakeRemote {
    fn default() -> Self {
        Self {
            demand: Cell::new(Some((0, 0))),
            ssh: Cell::new(Ssh::Idle),
            assigned: Cell::new(false),
        }
    }
}

impl Remote for FakeRemote {
    fn demand(&self, _: &Value) -> Result<Demand, String> {
        self.demand
            .get()
            .map(|(pending, building)| Demand { pending, building })
            .ok_or_else(|| "no demand source".into())
    }

    fn ssh(&self, _: &Value, _: IpAddr, _: &str, _: &str) -> Result<Output, String> {
        let stdout = match self.ssh.get() {
            Ssh::Down => return Err("connection refused".into()),
            Ssh::Busy => b"/nix/.rw-store/builds/x\n".to_vec(),
            Ssh::Idle => Vec::new(),
        };
        Ok(Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout,
            stderr: Vec::new(),
        })
    }

    fn answers(&self, _: IpAddr) -> bool {
        true
    }

    fn assigned_jobs(&self, _: &Value, _: &str) -> Result<bool, String> {
        Ok(self.assigned.get())
    }
}

struct StateDir(PathBuf);

impl StateDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rworker-pool-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for StateDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn settings(state: &StateDir) -> Value {
    json!({
        "stateDir": state.0.to_str().unwrap(),
        "namePrefix": "pool-",
        "bootTimeout": 600,
        "idleSeconds": 300,
        "localMaxJobs": 0,
        "maxJobs": 4,
        "minWorkers": 0,
        "maxWorkers": 3,
        "scaleUpPending": 0,
        "scaleUpAfter": 0,
        "flavor": "m1.large",
        "volumeSize": 50,
        "netbirdSelf": "controller",
        "networkId": "net",
        "securityGroup": "sg",
        "fixedAddress": true,
        "profiles": {"standard": {"imageTags": ["worker"]}},
    })
}

fn pool<'a>(cfg: &'a Value, cloud: FakeCloud) -> Pool<'a, FakeCloud, FakeRemote> {
    let files = PoolFiles::from_settings(cfg).unwrap();
    Pool {
        workers: Workers::new(),
        files,
        cfg,
        compute: cloud,
        remote: FakeRemote::default(),
        netbird: NetBird::from_settings(cfg),
        scale: ScaleUp::default(),
        last_membership_check: 0.0,
    }
}

fn booting(id: &str, created: f64) -> Value {
    json!({"id": id, "created": created, "ready": false})
}

fn ready(id: &str) -> Value {
    json!({
        "id": id,
        "created": NOW - 10_000.0,
        "ready": true,
        "hostKey": "ssh-ed25519 AAAA",
        "ip": "10.0.0.1",
        "routeCheck": NOW,
        "lastBusy": NOW,
    })
}

#[test]
fn scale_up_needs_known_demand() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let mut pool = pool(&cfg, FakeCloud::default());

    pool.remote.demand.set(None);
    pool.reconcile_at(NOW).unwrap();
    assert_eq!(pool.compute.count(&["server", "create"]), 0);

    pool.remote.demand.set(Some((0, 0)));
    pool.reconcile_at(NOW + 30.0).unwrap();
    assert_eq!(pool.compute.count(&["server", "create"]), 0);

    pool.remote.demand.set(Some((3, 0)));
    pool.reconcile_at(NOW + 60.0).unwrap();
    assert_eq!(pool.compute.count(&["server", "create"]), 1);
    assert_eq!(pool.workers.len(), 1);
    let names = pool.compute.names();
    assert!(names[0].starts_with("pool-"), "{names:?}");
    let metadata = pool.compute.properties(&names[0]).unwrap();
    assert_eq!(metadata["rworker-pool"], "nixbot");
    assert_eq!(metadata["owner"], "nixbot@controller");

    // Capacity on its way: no second worker for the same demand.
    pool.reconcile_at(NOW + 90.0).unwrap();
    assert_eq!(pool.compute.count(&["server", "create"]), 1);
}

#[test]
fn a_pool_below_its_minimum_still_waits_for_demand() {
    let state = StateDir::new();
    let mut cfg = settings(&state);
    cfg["minWorkers"] = json!(1);
    let mut pool = pool(&cfg, FakeCloud::default());

    pool.remote.demand.set(None);
    pool.reconcile_at(NOW).unwrap();
    assert_eq!(pool.compute.count(&["server", "create"]), 0);

    pool.remote.demand.set(Some((0, 0)));
    pool.reconcile_at(NOW + 30.0).unwrap();
    assert_eq!(pool.compute.count(&["server", "create"]), 1);
}

#[test]
fn an_unrecoverable_adopted_worker_is_deleted_after_three_boot_timeouts() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let cloud = FakeCloud::default().with_server("id-1", "pool-old", "ACTIVE", POOL);
    let mut pool = pool(&cfg, cloud);

    pool.reconcile_at(NOW).unwrap();
    assert_eq!(pool.workers["pool-old"]["recovering"], true);

    // Past one timeout (600 s) but not three.
    pool.reconcile_at(NOW + 1_700.0).unwrap();
    assert_eq!(pool.compute.names(), ["pool-old"]);

    pool.reconcile_at(NOW + 1_801.0).unwrap();
    assert!(pool.compute.names().is_empty());
    assert!(pool.workers.is_empty());
    assert!(pool.files.load().unwrap().is_empty());
}

#[test]
fn a_worker_that_never_boots_is_deleted_after_one_boot_timeout() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let cloud = FakeCloud::default().with_server("id-1", "pool-slow", "BUILD", POOL);
    let mut pool = pool(&cfg, cloud);
    pool.workers
        .insert("pool-slow".into(), booting("id-1", NOW));

    pool.reconcile_at(NOW + 600.0).unwrap();
    assert_eq!(pool.compute.names(), ["pool-slow"]);

    pool.reconcile_at(NOW + 601.0).unwrap();
    assert!(pool.compute.names().is_empty());
    assert!(pool.workers.is_empty());
}

#[test]
fn a_server_in_error_state_is_removed() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let cloud = FakeCloud::default().with_server("id-1", "pool-bad", "ERROR", POOL);
    let mut pool = pool(&cfg, cloud);
    pool.workers.insert("pool-bad".into(), booting("id-1", NOW));

    pool.reconcile_at(NOW + 1.0).unwrap();
    assert!(pool.compute.names().is_empty());
    assert!(pool.workers.is_empty());
    assert_eq!(pool.compute.count(&["server", "delete"]), 1);
}

#[test]
fn an_unreachable_ready_worker_is_deleted_after_unreachable_seconds() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let cloud = FakeCloud::default().with_server("id-1", "pool-a", "ACTIVE", POOL);
    let mut pool = pool(&cfg, cloud);
    pool.workers.insert("pool-a".into(), ready("id-1"));
    pool.remote.ssh.set(Ssh::Down);

    pool.reconcile_at(NOW).unwrap();
    assert_eq!(pool.workers["pool-a"]["unreachableSince"], NOW);

    // The default is 1800 s, counted from the first failed probe.
    pool.reconcile_at(NOW + 1_800.0).unwrap();
    assert_eq!(pool.compute.names(), ["pool-a"]);

    pool.reconcile_at(NOW + 1_801.0).unwrap();
    assert!(pool.compute.names().is_empty());
    assert!(pool.workers.is_empty());
}

#[test]
fn unreachable_seconds_can_be_configured() {
    let state = StateDir::new();
    let mut cfg = settings(&state);
    cfg["unreachableSeconds"] = json!(60);
    let cloud = FakeCloud::default().with_server("id-1", "pool-a", "ACTIVE", POOL);
    let mut pool = pool(&cfg, cloud);
    pool.workers.insert("pool-a".into(), ready("id-1"));
    pool.remote.ssh.set(Ssh::Down);

    pool.reconcile_at(NOW).unwrap();
    pool.reconcile_at(NOW + 61.0).unwrap();
    assert!(pool.compute.names().is_empty());
}

#[test]
fn a_worker_that_answers_again_is_no_longer_unreachable() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let cloud = FakeCloud::default().with_server("id-1", "pool-a", "ACTIVE", POOL);
    let mut pool = pool(&cfg, cloud);
    pool.workers.insert("pool-a".into(), ready("id-1"));

    pool.remote.ssh.set(Ssh::Down);
    pool.reconcile_at(NOW).unwrap();
    pool.remote.ssh.set(Ssh::Busy);
    pool.reconcile_at(NOW + 1_000.0).unwrap();
    assert!(pool.workers["pool-a"]["unreachableSince"].is_null());

    // A fresh outage starts a fresh clock.
    pool.remote.ssh.set(Ssh::Down);
    pool.reconcile_at(NOW + 2_000.0).unwrap();
    pool.reconcile_at(NOW + 3_000.0).unwrap();
    assert_eq!(pool.compute.names(), ["pool-a"]);
}

#[test]
fn a_vanished_booting_worker_is_dropped_only_after_the_grace_period() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let mut pool = pool(&cfg, FakeCloud::default());
    pool.workers
        .insert("pool-new".into(), booting("id-1", NOW - 100.0));
    pool.workers
        .insert("pool-old".into(), booting("id-2", NOW - 301.0));

    pool.reconcile_at(NOW).unwrap();
    assert!(pool.workers.contains_key("pool-new"));
    assert!(!pool.workers.contains_key("pool-old"));
    assert!(!pool.files.load().unwrap().contains_key("pool-old"));

    // Nothing is deleted for a server that is gone already.
    assert_eq!(pool.compute.count(&["server", "delete"]), 0);

    pool.reconcile_at(NOW + 201.0).unwrap();
    assert!(pool.workers.is_empty());
}

#[test]
fn a_vanished_ready_worker_is_dropped_at_once() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let mut pool = pool(&cfg, FakeCloud::default());
    pool.workers.insert("pool-a".into(), ready("id-1"));

    pool.reconcile_at(NOW).unwrap();
    assert!(pool.workers.is_empty());
}

#[test]
fn an_idle_worker_drains_and_is_then_removed() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let cloud = FakeCloud::default().with_server("id-1", "pool-a", "ACTIVE", POOL);
    let mut pool = pool(&cfg, cloud);
    let mut worker = ready("id-1");
    worker["lastBusy"] = json!(NOW - 301.0);
    pool.workers.insert("pool-a".into(), worker);

    pool.reconcile_at(NOW).unwrap();
    assert_eq!(pool.workers["pool-a"]["draining"], true);
    assert_eq!(
        pool.compute.properties("pool-a").unwrap()["pool_state"],
        "draining"
    );
    // A draining worker leaves the published builders.
    assert_eq!(pool.compute.count(&["server", "delete"]), 0);

    // Quiet for less than two minutes: wait.
    pool.reconcile_at(NOW + 60.0).unwrap();
    assert_eq!(pool.compute.names(), ["pool-a"]);

    // Jobs the source assigned in the meantime keep it.
    pool.remote.assigned.set(true);
    pool.reconcile_at(NOW + 121.0).unwrap();
    assert_eq!(pool.compute.names(), ["pool-a"]);
    assert!(pool.workers["pool-a"]["draining"].is_null());
}

#[test]
fn a_drained_worker_is_deleted() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let cloud = FakeCloud::default().with_server("id-1", "pool-a", "ACTIVE", POOL);
    let mut pool = pool(&cfg, cloud);
    let mut worker = ready("id-1");
    worker["lastBusy"] = json!(NOW - 301.0);
    pool.workers.insert("pool-a".into(), worker);

    pool.reconcile_at(NOW).unwrap();
    pool.reconcile_at(NOW + 121.0).unwrap();
    assert!(pool.compute.names().is_empty());
    assert!(pool.workers.is_empty());
}

#[test]
fn queued_builds_stop_a_drain() {
    let state = StateDir::new();
    let mut cfg = settings(&state);
    // At capacity: demand cannot start another worker here.
    cfg["maxWorkers"] = json!(1);
    let cloud = FakeCloud::default().with_server("id-1", "pool-a", "ACTIVE", POOL);
    let mut pool = pool(&cfg, cloud);
    let mut worker = ready("id-1");
    worker["lastBusy"] = json!(NOW - 301.0);
    pool.workers.insert("pool-a".into(), worker);

    pool.reconcile_at(NOW).unwrap();
    assert_eq!(pool.workers["pool-a"]["draining"], true);

    pool.remote.demand.set(Some((5, 0)));
    pool.reconcile_at(NOW + 130.0).unwrap();
    assert_eq!(pool.compute.names(), ["pool-a"]);
    assert!(pool.workers["pool-a"]["draining"].is_null());
}

#[test]
fn a_busy_worker_is_never_drained() {
    let state = StateDir::new();
    let cfg = settings(&state);
    let cloud = FakeCloud::default().with_server("id-1", "pool-a", "ACTIVE", POOL);
    let mut pool = pool(&cfg, cloud);
    let mut worker = ready("id-1");
    worker["lastBusy"] = json!(NOW - 10_000.0);
    pool.workers.insert("pool-a".into(), worker);
    pool.remote.ssh.set(Ssh::Busy);

    pool.reconcile_at(NOW).unwrap();
    assert!(pool.workers["pool-a"]["draining"].is_null());
    assert_eq!(pool.workers["pool-a"]["state"], "busy");
    assert_eq!(pool.workers["pool-a"]["lastBusy"], NOW);
}
