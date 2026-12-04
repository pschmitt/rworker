use std::process::{Command, Stdio};

const DEMAND_SQL: &str = "
WITH demand AS (
  SELECT bool_or(a.status = 'building') AS building
  FROM build_attributes a
  JOIN builds b ON b.id = a.build_id
  WHERE b.status IN ('evaluating', 'building')
    AND coalesce(a.system, 'x86_64-linux') = 'x86_64-linux'
    AND a.status IN ('pending', 'building')
  GROUP BY a.drv_path, CASE WHEN a.drv_path IS NULL THEN a.id END
)
SELECT count(*) FILTER (WHERE NOT building),
       count(*) FILTER (WHERE building)
FROM demand
";

pub(super) struct Demand {
    pub pending: u64,
    pub building: u64,
}

impl Demand {
    pub fn read(database_url: &str) -> Result<Self, String> {
        // libpq treats PGDATABASE as a literal name. Parse the local
        // socket URI without putting a credential-bearing URL in argv.
        let (database, socket) = database_url
            .strip_prefix("postgresql:///")
            .and_then(|url| url.split_once("?host="))
            .filter(|(database, socket)| {
                !database.is_empty()
                    && database
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    && socket.starts_with('/')
                    && socket
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
            })
            .ok_or("Expected a PostgreSQL local socket URI (postgresql:///DATABASE?host=/PATH)")?;
        let output = Command::new("timeout")
            .args(["--kill-after=5", "30", "psql"])
            .args([
                "--no-psqlrc",
                "--no-password",
                "--no-align",
                "--tuples-only",
                "--set=ON_ERROR_STOP=1",
                "--command",
                DEMAND_SQL,
            ])
            .env("PGDATABASE", database)
            .env("PGHOST", socket)
            .env("PGCONNECT_TIMEOUT", "10")
            .env("PGOPTIONS", "-c statement_timeout=15000")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|error| format!("Read nixbot demand: {error}"))?;
        if !output.status.success() {
            return Err(format!("Read nixbot demand: psql {}", output.status));
        }
        let data =
            std::str::from_utf8(&output.stdout).map_err(|_| "Invalid nixbot demand response")?;
        let (pending, building) = data
            .trim()
            .split_once('|')
            .ok_or("Invalid nixbot demand response")?;
        Ok(Self {
            pending: pending.parse().map_err(|_| "Invalid pending build count")?,
            building: building
                .parse()
                .map_err(|_| "Invalid running build count")?,
        })
    }

    pub fn queued(&self, slots: u64) -> u64 {
        self.pending + self.building.saturating_sub(slots)
    }

    /// Demand of the configured source: nixbot's database (the default) or
    /// a Circus queue-runner (`demand.source = "circus"`).
    pub fn from_settings(cfg: &Value) -> Result<Self, String> {
        match cfg["demand"]["source"].as_str() {
            None | Some("nixbot") => Self::read(setting(cfg, "databaseUrl")?),
            Some("circus") => Self::read_circus(&cfg["demand"]),
            Some(other) => Err(format!("Unknown demand source: {other}")),
        }
    }

    /// Runnable builds Circus has not dispatched yet, from its operator
    /// queue.
    fn read_circus(demand: &Value) -> Result<Self, String> {
        let body = circus_get(demand, &circus_queue_url(demand)?, "demand")?;
        parse_circus_queue(
            &body,
            demand["system"].as_str().unwrap_or("x86_64-linux"),
            demand["qemuOverflow"].as_bool().unwrap_or(false),
        )
    }
}

/// An authenticated Circus API request. The API key goes to curl on stdin,
/// never in argv.
fn circus_get(demand: &Value, url: &str, what: &str) -> Result<Vec<u8>, String> {
    let failed = |error: &dyn std::fmt::Display| format!("Read Circus {what}: {error}");
    let key = fs::read_to_string(setting(demand, "apiKeyFile")?)
        .map_err(|error| format!("Read Circus API key: {error}"))?;
    let mut child = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--max-time",
            "20",
            "--header",
            "@-",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| failed(&error))?;
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "Authorization: Bearer {}", key.trim()).map_err(|error| failed(&error))?;
    }
    let output = child.wait_with_output().map_err(|error| failed(&error))?;
    if !output.status.success() {
        return Err(failed(&format!("curl {}", output.status)));
    }
    Ok(output.stdout)
}

/// Whether the demand source has assigned jobs to a worker, which its build
/// directory does not show yet while inputs are copied. Only Circus assigns
/// jobs to the workers itself.
fn has_assigned_jobs(cfg: &Value, name: &str) -> Result<bool, String> {
    let demand = &cfg["demand"];
    if demand["source"] != "circus" {
        return Ok(false);
    }
    let url = format!(
        "{}/api/v1/operator/workers",
        setting(demand, "url")?.trim_end_matches('/')
    );
    parse_assigned_jobs(&circus_get(demand, &url, "workers")?, name)
}

/// A worker Circus does not list has no agent, so it has no jobs.
fn parse_assigned_jobs(body: &[u8], name: &str) -> Result<bool, String> {
    let workers: Vec<Value> =
        serde_json::from_slice(body).map_err(|_| "Invalid Circus workers response")?;
    for worker in workers.iter().filter(|worker| worker["name"] == name) {
        let jobs = worker["current_jobs"]
            .as_u64()
            .ok_or("Invalid Circus workers response")?;
        if jobs > 0 && worker["status_text"] != "offline" {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The operator queue, limited to builds needing only the pool's `features`
/// (`demand.features`): a pool must not stay up for builds it cannot run.
fn circus_queue_url(demand: &Value) -> Result<String, String> {
    let mut url = format!(
        "{}/api/v1/operator/queue",
        setting(demand, "url")?.trim_end_matches('/')
    );
    if let Some(features) = demand["features"].as_array() {
        let features = features
            .iter()
            .map(|feature| {
                feature
                    .as_str()
                    .filter(|name| {
                        !name.is_empty()
                            && name
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                    })
                    .ok_or_else(|| "Invalid demand feature".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        url.push_str("?features=");
        url.push_str(&features.join(","));
    }
    Ok(url)
}

/// `GET /api/v1/operator/queue` answers `[{"system": ..., "count": ...}]`:
/// pending builds per system, which is all the pool needs.
pub(super) fn parse_circus_queue(
    body: &[u8],
    system: &str,
    qemu_overflow: bool,
) -> Result<Demand, String> {
    let queue: Vec<Value> =
        serde_json::from_slice(body).map_err(|_| "Invalid Circus queue response")?;
    let pending = queue
        .iter()
        .filter(|entry| entry["system"] == system)
        .map(|entry| {
            if qemu_overflow {
                entry["qemu_overflow_count"].as_u64().unwrap_or(0)
            } else {
                entry["count"].as_u64().unwrap_or(0)
            }
        })
        .sum();
    Ok(Demand {
        pending,
        building: 0,
    })
}

pub(super) struct Capacity {
    pub minimum: usize,
    pub maximum: usize,
    pub pending_threshold: u64,
    pub sustained_seconds: f64,
}

#[derive(Default)]
pub(super) struct ScaleUp {
    high_since: Option<f64>,
}

impl ScaleUp {
    pub fn decide(
        &mut self,
        capacity: &Capacity,
        now: f64,
        queued: u64,
        active: usize,
        allocated: usize,
        booting: bool,
    ) -> bool {
        if queued > capacity.pending_threshold {
            self.high_since.get_or_insert(now);
        } else {
            self.high_since = None;
        }
        let sustained = self
            .high_since
            .is_some_and(|since| now - since >= capacity.sustained_seconds);
        (sustained || active < capacity.minimum) && allocated < capacity.maximum && !booting
    }

    pub fn attempted(&mut self, now: f64) {
        self.high_since = Some(now);
    }
}

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::openstack::setting;

type Workers = BTreeMap<String, Value>;

pub(super) struct PoolFiles {
    state: PathBuf,
    known_hosts: PathBuf,
    /// Nix machines file of nixbot's pool; a pool without builders (Circus
    /// agents dial in themselves) has none.
    machines: Option<PathBuf>,
    static_machines: Option<PathBuf>,
}

impl PoolFiles {
    pub fn from_settings(cfg: &Value) -> Result<Self, String> {
        let state_dir = Path::new(setting(cfg, "stateDir")?);
        Ok(Self {
            state: state_dir.join("state.json"),
            known_hosts: state_dir.join("known_hosts"),
            machines: cfg["machinesFile"].as_str().map(PathBuf::from),
            static_machines: cfg["staticMachinesFile"].as_str().map(PathBuf::from),
        })
    }

    fn lock(&self) -> Result<File, String> {
        use std::os::fd::AsRawFd;
        let path = self.state.with_file_name("autoscale.lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("Open {}: {error}", path.display()))?;
        // SAFETY: flock borrows a live descriptor; closing it releases the lock.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            Ok(file)
        } else {
            Err(format!(
                "Another autoscaler holds {}: {}",
                path.display(),
                io::Error::last_os_error()
            ))
        }
    }

    pub fn load(&self) -> Result<Workers, String> {
        match File::open(&self.state) {
            Ok(file) => {
                serde_json::from_reader(file).map_err(|error| format!("Read pool state: {error}"))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Workers::new()),
            Err(error) => Err(format!("Open pool state: {error}")),
        }
    }

    pub fn save(&self, workers: &Workers) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(workers).map_err(|error| error.to_string())?;
        replace(&self.state, &bytes, 0o600).map_err(|error| format!("Save pool state: {error}"))
    }

    pub fn static_slots(&self, local: u64) -> Result<u64, String> {
        let Some(static_machines) = &self.static_machines else {
            return Ok(local);
        };
        let text = fs::read_to_string(static_machines)
            .map_err(|error| format!("Read static builders: {error}"))?;
        Ok(text.lines().fold(local, |slots, line| {
            slots
                + line
                    .split_whitespace()
                    .nth(3)
                    .and_then(|count| count.parse().ok())
                    .unwrap_or(0)
        }))
    }

    pub fn write_builders(&self, cfg: &Value, workers: &Workers) -> Result<(), String> {
        let Some(machines_file) = &self.machines else {
            return self.write_known_hosts(workers);
        };
        let static_machines = match &self.static_machines {
            Some(path) => fs::read_to_string(path)
                .map_err(|error| format!("Read static builders: {error}"))?,
            None => String::new(),
        };
        let mut machines: String = static_machines
            .split_terminator('\n')
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| [line, "\n"])
            .collect();
        let mut known = String::new();
        let user = setting(cfg, "sshUser")?;
        let key_file = setting(cfg, "machinesSshKeyFile")?;
        let jobs = cfg["maxJobs"].as_u64().ok_or("Missing setting: maxJobs")?;
        let features = cfg["supportedFeatures"]
            .as_array()
            .ok_or("Missing setting: supportedFeatures")?
            .iter()
            .map(|feature| feature.as_str().ok_or("Invalid supported feature"))
            .collect::<Result<Vec<_>, _>>()?
            .join(",");
        for worker in workers.values().filter(|worker| worker["ready"] == true) {
            let ip = setting(worker, "ip")?;
            let key = setting(worker, "hostKey")?;
            if worker["draining"] != true {
                let encoded = crate::cmd::simple::base64(key.as_bytes());
                machines.push_str(&format!(
                    "ssh-ng://{user}@{ip} x86_64-linux {key_file} {jobs} 1 {features} - {encoded}\n"
                ));
            }
            let mut ips = BTreeSet::from([ip]);
            if let Some(overlays) = worker["ips"].as_object() {
                ips.extend(overlays.values().filter_map(Value::as_str));
            }
            for ip in ips {
                known.push_str(&format!("{ip} {key}\n"));
            }
        }
        replace(&self.known_hosts, known.as_bytes(), 0o644)
            .map_err(|error| format!("Publish pool known_hosts: {error}"))?;
        replace(machines_file, machines.as_bytes(), 0o644)
            .map_err(|error| format!("Publish pool builders: {error}"))
    }

    /// The pool's host keys only, for a pool that publishes no builders.
    fn write_known_hosts(&self, workers: &Workers) -> Result<(), String> {
        let mut known = String::new();
        for worker in workers.values().filter(|worker| worker["ready"] == true) {
            let key = setting(worker, "hostKey")?;
            let mut ips = BTreeSet::from([setting(worker, "ip")?]);
            if let Some(overlays) = worker["ips"].as_object() {
                ips.extend(overlays.values().filter_map(Value::as_str));
            }
            for ip in ips {
                known.push_str(&format!("{ip} {key}\n"));
            }
        }
        replace(&self.known_hosts, known.as_bytes(), 0o644)
            .map_err(|error| format!("Publish pool known_hosts: {error}"))
    }
}

fn replace(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // publish() runs on every poll: leave an unchanged file alone.
    if fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o777 == mode)
        && fs::read(path).is_ok_and(|old| old == bytes)
    {
        return Ok(());
    }
    let id = super::niks3::token_id()?;
    let temporary = path.with_extension(format!("{id}.tmp"));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(mode)
        .open(&temporary)?;
    let result = file.write_all(bytes).and_then(|()| {
        drop(file);
        fs::rename(&temporary, path)
    });
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

use std::net::IpAddr;
use std::process::Output;

use super::{
    epoch,
    mutations::{self, Compute},
    netbird::NetBird,
    openstack::OpenStack,
    pools, provision,
    up::{self, Boot},
    worker_ssh,
};
use serde_json::json;

/// What the pool asks of the network beyond its compute provider: reading
/// the demand, talking to a worker over SSH. A trait so that tests need no
/// SSH and no demand source.
trait Remote {
    fn demand(&self, cfg: &Value) -> Result<Demand, String>;

    /// Run `command` on the worker at `ip`.
    fn ssh(&self, cfg: &Value, ip: IpAddr, host_key: &str, command: &str)
    -> Result<Output, String>;

    /// Whether SSH answers at `ip`.
    fn answers(&self, ip: IpAddr) -> bool;

    /// Whether the demand source has assigned jobs to the worker.
    fn assigned_jobs(&self, cfg: &Value, name: &str) -> Result<bool, String>;
}

struct Live;

impl Remote for Live {
    fn demand(&self, cfg: &Value) -> Result<Demand, String> {
        Demand::from_settings(cfg)
    }

    fn ssh(
        &self,
        cfg: &Value,
        ip: IpAddr,
        host_key: &str,
        command: &str,
    ) -> Result<Output, String> {
        worker_ssh::run(cfg, ip, host_key, command, None, 30)
    }

    fn answers(&self, ip: IpAddr) -> bool {
        worker_ssh::answers(ip)
    }

    fn assigned_jobs(&self, cfg: &Value, name: &str) -> Result<bool, String> {
        has_assigned_jobs(cfg, name)
    }
}

/// How long a worker may stay unlisted after its creation before its state
/// entry is dropped.
const VANISHED_GRACE: f64 = 300.0;

/// How long a ready worker may fail its SSH probe before it is deleted
/// (`unreachableSeconds`).
const UNREACHABLE_SECONDS: u64 = 1800;

/// Whether the build probe found running builds; `None` when the worker could
/// not be asked (SSH failed or timed out).
fn probe_busy(probe: &Result<std::process::Output, String>) -> Option<bool> {
    let output = probe.as_ref().ok()?;
    // 255 is ssh's own failure; 124 and 137 are `timeout`.
    if matches!(output.status.code(), Some(255 | 124 | 137) | None) {
        return None;
    }
    Some(!output.status.success() || !String::from_utf8_lossy(&output.stdout).trim().is_empty())
}

pub(super) fn run(cfg: &Value, once: bool) -> Result<(), String> {
    let seconds = count(cfg, "pollSeconds")?;
    let files = PoolFiles::from_settings(cfg)?;
    // Two autoscalers of one pool would race on state.json and double-create
    // workers; the lock is held for the life of this process.
    let _lock = files.lock()?;
    let mut pool = Pool {
        workers: files.load()?,
        files,
        cfg,
        compute: OpenStack::from_settings(cfg)?,
        remote: Live,
        netbird: NetBird::from_settings(cfg),
        scale: ScaleUp::default(),
        last_membership_check: 0.0,
    };
    pool.files.write_builders(cfg, &pool.workers)?;
    if once {
        return pool.reconcile();
    }
    loop {
        if let Err(error) = pool.reconcile() {
            eprintln!("reconcile failed: {error}");
        }
        std::thread::sleep(std::time::Duration::from_secs(seconds));
    }
}

fn count(cfg: &Value, key: &str) -> Result<u64, String> {
    cfg[key]
        .as_u64()
        .ok_or_else(|| format!("Missing setting: {key}"))
}

struct Pool<'a, C, R> {
    workers: Workers,
    files: PoolFiles,
    cfg: &'a Value,
    compute: C,
    remote: R,
    netbird: NetBird,
    scale: ScaleUp,
    last_membership_check: f64,
}

impl<C: Compute<WorkerId = String>, R: Remote> Pool<'_, C, R> {
    fn publish(&self) -> Result<(), String> {
        self.files.save(&self.workers)?;
        self.files.write_builders(self.cfg, &self.workers)
    }

    fn reconcile(&mut self) -> Result<(), String> {
        self.reconcile_at(epoch())
    }

    fn reconcile_at(&mut self, now: f64) -> Result<(), String> {
        let cfg = self.cfg;
        let own = pools::own_pool(cfg);
        let classification = legacy_prefixes(cfg);
        let pools = pools::Pools::from_settings(&classification)?;
        if self.netbird.configured() && now - self.last_membership_check > 600.0 {
            match self.netbird.ensure_member(
                setting(cfg, "netbirdNixbotGroup")?,
                setting(cfg, "netbirdSelf")?,
            ) {
                Ok(()) => self.last_membership_check = now,
                // The rest of the pool does not need the NetBird API.
                Err(error) => eprintln!("checking the NetBird group membership: {error}"),
            }
        }
        if cfg["reapAdhoc"] == true
            && let Err(error) = super::reap_command::reap(cfg, false)
        {
            eprintln!("reaping ad-hoc workers: {error}");
        }
        let output = self.compute.command(&[
            "server",
            "list",
            "-f",
            "json",
            "-c",
            "ID",
            "-c",
            "Name",
            "-c",
            "Properties",
        ])?;
        let list: Vec<Value> =
            serde_json::from_slice(&output).map_err(|_| "Invalid OpenStack server listing")?;
        let mut servers = BTreeMap::new();
        for server in &list {
            let name = setting(server, "Name")?;
            let listed = server["Properties"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            // This pool's workers by their metadata; `namePrefix` only for
            // workers created before `rworker-pool` existed.
            if pools.classify(name, &listed) == Some(pools::Kind::Pool(own.clone())) {
                servers.insert(name, setting(server, "ID")?);
            }
        }
        for (name, id) in &servers {
            self.workers.entry((*name).into()).or_insert_with(|| {
                eprintln!("recovering unrecognized pool worker {name}");
                json!({"id": id, "created": now, "ready": false, "recovering": true})
            });
        }
        let vanished: Vec<_> = self
            .workers
            .iter()
            .filter(|(name, worker)| {
                // A worker that is still booting may not be listed yet
                // right after its creation.
                !servers.contains_key(name.as_str())
                    && (worker["ready"] == true
                        || now - worker["created"].as_f64().unwrap_or(now) > VANISHED_GRACE)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in vanished {
            if let Err(error) = self.netbird.delete_peer(&name) {
                eprintln!("removing {name} from NetBird: {error}");
            }
            self.workers.remove(&name);
            self.publish()?;
        }
        let ready_workers: Vec<_> = self
            .workers
            .iter()
            .filter(|(_, worker)| worker["ready"] == true)
            .filter_map(|(name, worker)| {
                let id = servers.get(name.as_str())?;
                Some((name.clone(), worker.clone(), (*id).to_owned()))
            })
            .collect();
        for (name, worker, id) in ready_workers {
            if let Err(error) = self.sync_metadata(&worker, &id) {
                eprintln!("updating the metadata of {name}: {error}");
            }
        }
        let demand = match self.remote.demand(cfg) {
            Ok(demand) => Some(demand),
            Err(error) => {
                eprintln!("demand unknown, not scaling: {error}");
                None
            }
        };
        let active = self
            .workers
            .values()
            .filter(|worker| worker["draining"] != true)
            .count();
        let ready = self
            .workers
            .values()
            .filter(|worker| worker["ready"] == true && worker["draining"] != true)
            .count();
        // An adopted worker being recovered is not capacity on its way.
        let booting = self
            .workers
            .values()
            .any(|worker| worker["ready"] != true && worker["recovering"] != true);
        let slots = self.files.static_slots(count(cfg, "localMaxJobs")?)?
            + count(cfg, "maxJobs")? * ready as u64;
        let queued = demand.as_ref().map(|demand| demand.queued(slots));
        let minimum = count(cfg, "minWorkers")? as usize;
        let idle_scale_down = cfg["demand"]["source"] == "circus";
        let mut idle_drain_budget = active.saturating_sub(minimum);
        let names: Vec<_> = self.workers.keys().cloned().collect();
        for name in names {
            let mut worker = self.workers[&name].clone();
            let kept = self.reconcile_worker(
                &name,
                &mut worker,
                now,
                if idle_scale_down {
                    idle_drain_budget > 0
                } else {
                    queued == Some(0) && active > minimum
                },
                (!idle_scale_down && queued.is_some_and(|queued| queued > 0)) || active < minimum,
            );
            // One worker's failure must not hold up the rest of the pool.
            let kept = match kept {
                Ok(kept) => kept,
                Err(error) => {
                    eprintln!("reconciling {name}: {error}");
                    continue;
                }
            };
            if kept {
                if idle_scale_down
                    && self.workers[&name]["draining"] != true
                    && worker["draining"] == true
                {
                    idle_drain_budget = idle_drain_budget.saturating_sub(1);
                }
                self.workers.insert(name, worker);
            } else {
                self.workers.remove(&name);
            }
            self.publish()?;
        }
        self.files.save(&self.workers)?;
        let capacity = Capacity {
            minimum,
            maximum: count(cfg, "maxWorkers")? as usize,
            pending_threshold: count(cfg, "scaleUpPending")?,
            sustained_seconds: count(cfg, "scaleUpAfter")? as f64,
        };
        // A draining worker still occupies cloud quota until it is removed.
        if let (Some(demand), Some(queued)) = (&demand, queued)
            && self
                .scale
                .decide(&capacity, now, queued, active, self.workers.len(), booting)
        {
            eprintln!(
                "demand: {queued} queued ({} pending, {} building, {slots} slots)",
                demand.pending, demand.building
            );
            if let Err(error) = self.create_worker(setting(cfg, "namePrefix")?) {
                eprintln!("not scaling up: {error}");
            }
            self.scale.attempted(now);
        }
        Ok(())
    }

    /// Bring a ready worker's OpenStack metadata back to what the pool sets.
    fn sync_metadata(&mut self, worker: &Value, id: &String) -> Result<(), String> {
        let cfg = self.cfg;
        let metadata = self.compute.metadata(id)?;
        let labels = PoolLabels::from_settings(cfg);
        let wanted = [
            ("host_key", json!(setting(worker, "hostKey")?)),
            (
                "owner",
                json!(format!("{}@{}", labels.agent, setting(cfg, "netbirdSelf")?)),
            ),
            ("nixbot-worker", json!(labels.kind)),
            (pools::POOL_KEY, json!(pools::own_pool(cfg))),
            ("agent", json!(labels.agent)),
            ("topic", json!(labels.topic)),
        ]
        .into_iter()
        .filter(|(key, value)| metadata.get(*key) != Some(value))
        .map(|(key, value)| (key.to_owned(), value))
        .collect::<serde_json::Map<_, _>>();
        if !wanted.is_empty() {
            self.compute.set_metadata(id, wanted)?;
        }
        Ok(())
    }

    fn create_worker(&mut self, prefix: &str) -> Result<(), String> {
        let cfg = self.cfg;
        let suffix = super::niks3::token_id().map_err(|error| error.to_string())?;
        let name = format!("{prefix}{}", &suffix[..8]);
        let labels = PoolLabels::from_settings(cfg);
        let metadata = [
            ("nixbot-worker".into(), json!(labels.kind)),
            (pools::POOL_KEY.into(), json!(pools::own_pool(cfg))),
            (
                "owner".into(),
                json!(format!("{}@{}", labels.agent, setting(cfg, "netbirdSelf")?)),
            ),
            ("agent".into(), json!(labels.agent)),
            ("topic".into(), json!(labels.topic)),
        ]
        .into_iter()
        .collect();
        let mut user_data = user_data(cfg)?;
        if !user_data.contains_key("agent_authorized_keys")
            && let Some(key) = super::worker_ssh::web_pool_key()?
        {
            user_data.insert("agent_authorized_keys".into(), json!([key]));
        }
        let (id, metadata) = provision::create(
            cfg,
            &self.compute,
            provision::Request {
                name: &name,
                overlay: super::overlay::Overlay::group(
                    cfg["netbirdWorkersGroup"].as_str().unwrap_or_default(),
                ),
                flavor: setting(cfg, "flavor")?,
                disk: count(cfg, "volumeSize")? as i64,
                profile: cfg["profile"].as_str().unwrap_or("standard"),
                metadata,
                user_data,
            },
        )?;
        self.workers.insert(name, json!({
            "id": id, "created": epoch(), "ready": false, "setupKeyId": metadata.get("setup_key_id"),
        }));
        self.files.save(&self.workers)
    }

    fn reconcile_worker(
        &mut self,
        name: &str,
        worker: &mut Value,
        now: f64,
        may_drain: bool,
        needed: bool,
    ) -> Result<bool, String> {
        let cfg = self.cfg;
        let id = setting(worker, "id")?.to_owned();
        if worker["ready"] != true {
            let recovering = worker["recovering"] == true;
            // An adopted worker gets longer to announce its host key; one
            // that never does cannot be used safely and only holds a slot.
            let limit = count(cfg, "bootTimeout")? as f64 * if recovering { 3.0 } else { 1.0 };
            let created = worker["created"]
                .as_f64()
                .ok_or("Missing worker creation time")?;
            let timed_out = super::reaper::boot_overdue(now, Some(created), limit);
            if timed_out {
                eprintln!("{}", up::boot_diagnostics(cfg, &self.compute, &id, name));
                let reason = if recovering {
                    "could not be recovered"
                } else {
                    "did not come up in time"
                };
                self.remove(name, &id, worker, reason)?;
                return Ok(false);
            }
            match up::boot_status(cfg, &self.compute, &id, name)?.1 {
                Boot::Waiting => {}
                Boot::Failed => {
                    eprintln!("{}", up::boot_diagnostics(cfg, &self.compute, &id, name));
                    self.remove(name, &id, worker, "server in ERROR state")?;
                    return Ok(false);
                }
                Boot::Ready((key, ip, ips)) => {
                    self.compute.set_metadata(
                        &id,
                        [("host_key".into(), json!(key))].into_iter().collect(),
                    )?;
                    if let Some(key) = worker["setupKeyId"].as_str() {
                        self.netbird.delete_key(key);
                    }
                    let _ = self.compute.delete_metadata(&id, &["setup_key_id"]);
                    if cfg["tailscale"].is_object() {
                        let result = (|| -> Result<(), String> {
                            let Some((_, metadata)) = self.compute.worker(name)? else {
                                return Ok(());
                            };
                            if let Some(key) = metadata
                                .get("ts_key_id")
                                .and_then(Value::as_str)
                                .filter(|key| !key.is_empty())
                            {
                                let mut client =
                                    super::tailscale::Tailscale::from_settings(&cfg["tailscale"])?;
                                client.delete_key(key);
                                self.compute.delete_metadata(&id, &["ts_key_id"])?;
                            }
                            Ok(())
                        })();
                        if let Err(error) = result {
                            eprintln!("releasing the Tailscale key of {name}: {error}");
                        }
                    }
                    worker["ready"] = json!(true);
                    worker["hostKey"] = json!(key);
                    worker["ip"] = json!(ip);
                    worker["ips"] = json!(ips);
                    worker["lastBusy"] = json!(epoch());
                    if let Some(fields) = worker.as_object_mut() {
                        fields.remove("recovering");
                        fields.remove("setupKeyId");
                    }
                    eprintln!("{name} is ready at {ip}");
                }
            }
            return Ok(true);
        }
        let mut ip: IpAddr = setting(worker, "ip")?
            .parse()
            .map_err(|_| "Invalid pool worker IP")?;
        if worker["draining"] != true
            && now - worker["routeCheck"].as_f64().unwrap_or_default() >= 60.0
        {
            worker["routeCheck"] = json!(now);
            if !self.remote.answers(ip) {
                match worker_ssh::routes(cfg, name) {
                    Ok((Some(route), ips)) => {
                        ip = route;
                        worker["ip"] = json!(ip);
                        worker["ips"] = json!(ips);
                    }
                    Ok((None, _)) => {}
                    Err(error) => eprintln!("finding a route to {name}: {error}"),
                }
            }
        }
        let probe = self.remote.ssh(
            cfg,
            ip,
            setting(worker, "hostKey")?,
            "find /nix/.rw-store/builds -mindepth 1 -maxdepth 1 -print -quit",
        );
        let Some(busy) = probe_busy(&probe) else {
            // Neither drain nor idle: nothing is known about its builds.
            // A worker that stays unreachable is gone for good (lost peer,
            // hung kernel) and would otherwise be kept and billed forever.
            let since = worker["unreachableSince"].as_f64().unwrap_or(now);
            worker["unreachableSince"] = json!(since);
            let limit = cfg["unreachableSeconds"]
                .as_u64()
                .unwrap_or(UNREACHABLE_SECONDS) as f64;
            if now - since > limit {
                self.remove(name, &id, worker, "unreachable")?;
                return Ok(false);
            }
            eprintln!("{name} does not answer SSH");
            return Ok(true);
        };
        if let Some(fields) = worker.as_object_mut() {
            fields.remove("unreachableSince");
        }
        let circus = cfg["demand"]["source"] == "circus";
        let expired = circus && pool_worker_expired(now, worker["created"].as_f64());
        let low_disk = !busy
            && circus
            && !expired
            && self
                .remote
                .ssh(
                    cfg,
                    ip,
                    setting(worker, "hostKey")?,
                    "df -B1 --output=avail /nix/.rw-store",
                )
                .is_ok_and(|output| output.status.success() && low_store_space(&output.stdout));
        let retire_reason = if expired {
            Some("five-day lifetime reached")
        } else if low_disk {
            Some("low store space")
        } else {
            None
        };
        if worker["draining"] == true {
            // The source keeps assigning jobs to a draining worker.
            match drain(
                busy,
                needed && retire_reason.is_none(),
                now - worker["drainQuietSince"].as_f64().unwrap_or(now),
                || self.remote.assigned_jobs(cfg, name),
            ) {
                Ok(Drain::Wait) => {
                    if !worker["drainQuietSince"].is_number() {
                        worker["drainQuietSince"] = json!(now);
                    }
                    return Ok(true);
                }
                Ok(Drain::Remove) => {
                    self.remove(name, &id, worker, retire_reason.unwrap_or("drained"))?;
                    return Ok(false);
                }
                Ok(Drain::Cancel) => {
                    eprintln!("{name} is needed again");
                    if let Some(fields) = worker.as_object_mut() {
                        fields.remove("draining");
                        fields.remove("drainQuietSince");
                    }
                    worker["lastBusy"] = json!(now);
                }
                Err(error) => {
                    eprintln!("not removing {name}: {error}");
                    return Ok(true);
                }
            }
        }
        let state = if busy {
            worker["lastBusy"] = json!(now);
            "busy"
        } else if retire_reason.is_some()
            || (may_drain
                && now - worker["lastBusy"].as_f64().unwrap_or(now)
                    > count(cfg, "idleSeconds")? as f64)
        {
            worker["draining"] = json!(true);
            worker["drainQuietSince"] = json!(now);
            "draining"
        } else {
            "idle"
        };
        if worker["state"] != state {
            worker["state"] = json!(state);
            let last = worker["lastBusy"].as_f64().unwrap_or(now) as i64;
            if let Err(error) = self.compute.set_metadata(
                &id,
                [
                    ("pool_state".into(), json!(state)),
                    ("last_busy".into(), json!(last.to_string())),
                ]
                .into_iter()
                .collect(),
            ) {
                eprintln!("recording the state of {name}: {error}");
            }
        }
        Ok(true)
    }

    fn remove(&mut self, name: &str, id: &str, worker: &Value, reason: &str) -> Result<(), String> {
        if let Some((current_id, mut metadata)) = self.compute.worker(name)?
            && current_id == id
        {
            if let Some(key) = worker["setupKeyId"].as_str() {
                metadata.insert("setup_key_id".into(), json!(key));
            }
            mutations::retire(
                self.cfg,
                &self.compute,
                &self.netbird,
                (id, name, &metadata),
                ("autoscaler", reason),
            )?;
        }
        Ok(())
    }
}

enum Drain {
    Wait,
    Cancel,
    Remove,
}

fn low_store_space(df_output: &[u8]) -> bool {
    const MIN_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024;
    String::from_utf8_lossy(df_output)
        .lines()
        .nth(1)
        .and_then(|line| line.trim().parse::<u64>().ok())
        .is_some_and(|free| free < MIN_FREE_BYTES)
}

fn pool_worker_expired(now: f64, created: Option<f64>) -> bool {
    const MAX_AGE_SECONDS: f64 = 5.0 * 24.0 * 60.0 * 60.0;
    created.is_some_and(|created| now - created >= MAX_AGE_SECONDS)
}

/// What to do with a draining worker. `needed`: builds are queued or the pool
/// is below its minimum. `assigned` is asked last, right
/// before the removal.
fn drain(
    busy: bool,
    needed: bool,
    quiet_seconds: f64,
    assigned: impl FnOnce() -> Result<bool, String>,
) -> Result<Drain, String> {
    if busy || needed {
        return Ok(Drain::Cancel);
    }
    if quiet_seconds < 120.0 {
        return Ok(Drain::Wait);
    }
    Ok(if assigned()? {
        Drain::Cancel
    } else {
        Drain::Remove
    })
}

/// Retain other pools' more specific prefixes when classifying legacy workers.
fn legacy_prefixes(cfg: &Value) -> Value {
    let mut prefixes = cfg["poolPrefixes"].as_object().cloned().unwrap_or_default();
    if let Some(prefix) = cfg["namePrefix"].as_str() {
        prefixes.insert(prefix.into(), json!(pools::own_pool(cfg)));
    }
    json!({ "adhocPrefix": "", "poolPrefixes": prefixes })
}

/// How the pool's workers are labelled in their OpenStack metadata (`ls`,
/// the console): nixbot's pool by default, another pool (Circus) by setting
/// `poolLabels`.
pub(super) struct PoolLabels<'a> {
    pub kind: &'a str,
    pub agent: &'a str,
    pub topic: &'a str,
}

impl<'a> PoolLabels<'a> {
    pub fn from_settings(cfg: &'a Value) -> Self {
        let labels = &cfg["poolLabels"];
        Self {
            kind: labels["kind"].as_str().unwrap_or("pool"),
            agent: labels["agent"].as_str().unwrap_or("nixbot"),
            topic: labels["topic"].as_str().unwrap_or("build pool"),
        }
    }
}

/// User-data for a new worker from `userDataFiles` (key -> secret file),
/// read at creation so the values never sit in the settings file. The
/// worker reads them from its metadata service at boot.
pub(super) fn user_data(cfg: &Value) -> Result<serde_json::Map<String, Value>, String> {
    let mut data = serde_json::Map::new();
    if let Some(files) = cfg["userDataFiles"].as_object() {
        for (key, path) in files {
            let path = path
                .as_str()
                .ok_or_else(|| format!("Invalid userDataFiles entry: {key}"))?;
            let value = fs::read_to_string(path)
                .map_err(|error| format!("Read user-data {key}: {error}"))?;
            let value = value.trim();
            if value.is_empty() {
                return Err(format!("Empty user-data {key}"));
            }
            data.insert(key.clone(), json!(value));
        }
    }
    Ok(data)
}

#[cfg(test)]
mod reconcile_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_leaves_an_unchanged_file_alone() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let dir = std::env::temp_dir().join(format!("rworker-replace-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let path = dir.join("state.json");
        let result = (|| {
            replace(&path, b"one", 0o600)?;
            let inode = fs::metadata(&path)?.ino();
            replace(&path, b"one", 0o600)?;
            assert_eq!(fs::metadata(&path)?.ino(), inode);
            replace(&path, b"two", 0o600)?;
            assert_eq!(fs::read(&path)?, b"two");
            assert_ne!(fs::metadata(&path)?.ino(), inode);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn a_failed_or_timed_out_probe_is_unreachable_not_busy() {
        use std::os::unix::process::ExitStatusExt;
        let output = |code: i32, stdout: &str| {
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            })
        };
        assert_eq!(probe_busy(&Err("no ssh".into())), None);
        assert_eq!(probe_busy(&output(255, "")), None);
        assert_eq!(probe_busy(&output(124, "")), None);
        assert_eq!(probe_busy(&output(0, "")), Some(false));
        assert_eq!(
            probe_busy(&output(0, "/nix/.rw-store/builds/x\n")),
            Some(true)
        );
        assert_eq!(probe_busy(&output(1, "")), Some(true));
    }

    #[test]
    fn regular_circus_pool_does_not_adopt_legacy_qemu_workers() {
        let cfg = json!({
            "namePrefix": "circus-",
            "poolName": "circus",
            "poolPrefixes": {"circus-qemu-": "circus-qemu"}
        });
        let settings = legacy_prefixes(&cfg);
        let classifier = pools::Pools::from_settings(&settings).unwrap();
        let metadata = serde_json::Map::new();
        assert_eq!(
            classifier.classify("circus-qemu-1234", &metadata),
            Some(pools::Kind::Pool("circus-qemu".into()))
        );
    }

    #[test]
    fn circus_queue_counts_only_the_pool_system() {
        let body = br#"[{"system":"x86_64-linux","count":7},{"system":"aarch64-linux","count":3,"qemu_overflow_count":1}]"#;
        let demand = parse_circus_queue(body, "x86_64-linux", false).unwrap();
        assert_eq!(demand.pending, 7);
        assert_eq!(demand.building, 0);
        assert_eq!(demand.queued(16), 7);

        let overflow = parse_circus_queue(body, "aarch64-linux", true).unwrap();
        assert_eq!(overflow.pending, 1);
        assert_eq!(overflow.queued(16), 1);

        let stale_or_unconfigured = parse_circus_queue(
            br#"[{"system":"aarch64-linux","count":8}]"#,
            "aarch64-linux",
            true,
        )
        .unwrap();
        assert_eq!(stale_or_unconfigured.pending, 0);
    }

    #[test]
    fn circus_queue_url_carries_the_pool_features() {
        let mut demand = json!({"url": "https://circus.example/"});
        let base = "https://circus.example/api/v1/operator/queue";
        assert_eq!(circus_queue_url(&demand).unwrap(), base);
        demand["features"] = json!(["nixos-test", "uid-range"]);
        assert_eq!(
            circus_queue_url(&demand).unwrap(),
            format!("{base}?features=nixos-test,uid-range")
        );
        demand["features"] = json!([]);
        assert_eq!(
            circus_queue_url(&demand).unwrap(),
            format!("{base}?features=")
        );
        demand["features"] = json!(["a&b"]);
        assert!(circus_queue_url(&demand).is_err());
    }

    #[test]
    fn circus_queue_without_the_system_is_idle() {
        let demand = parse_circus_queue(b"[]", "x86_64-linux", false).unwrap();
        assert_eq!(demand.pending, 0);
        assert!(parse_circus_queue(b"{}", "x86_64-linux", false).is_err());
    }

    #[test]
    fn draining_workers_count_toward_the_pool_cap() {
        let capacity = Capacity {
            minimum: 0,
            maximum: 1,
            pending_threshold: 1,
            sustained_seconds: 0.0,
        };
        let mut scale = ScaleUp::default();
        assert!(!scale.decide(&capacity, 0.0, 2, 0, 1, false));
        assert!(scale.decide(&capacity, 30.0, 2, 0, 0, false));
    }

    #[test]
    fn pool_worker_expires_at_five_days() {
        assert!(!pool_worker_expired(431_999.0, Some(0.0)));
        assert!(pool_worker_expired(432_000.0, Some(0.0)));
        assert!(!pool_worker_expired(432_000.0, None));
    }

    #[test]
    fn detects_low_writable_store_space() {
        assert!(low_store_space(b"       Avail\n           0\n"));
        assert!(!low_store_space(b"       Avail\n  5368709120\n"));
        assert!(!low_store_space(b"unavailable\n"));
    }

    #[test]
    fn draining_stops_for_new_work() {
        let idle = || Ok(false);
        assert!(matches!(drain(true, false, 300.0, idle), Ok(Drain::Cancel)));
        assert!(matches!(drain(false, true, 300.0, idle), Ok(Drain::Cancel)));
        assert!(matches!(drain(false, false, 60.0, idle), Ok(Drain::Wait)));
        assert!(matches!(
            drain(false, false, 120.0, idle),
            Ok(Drain::Remove)
        ));
        assert!(matches!(
            drain(false, false, 120.0, || Ok(true)),
            Ok(Drain::Cancel)
        ));
        assert!(drain(false, false, 120.0, || Err("down".into())).is_err());
    }

    #[test]
    fn assigned_jobs_are_read_per_worker() {
        let body = br#"[{"name":"circus-1","status_text":"busy","current_jobs":2},
            {"name":"circus-2","status_text":"idle","current_jobs":0},
            {"name":"circus-3","status_text":"offline","current_jobs":1}]"#;
        assert!(parse_assigned_jobs(body, "circus-1").unwrap());
        assert!(!parse_assigned_jobs(body, "circus-2").unwrap());
        assert!(!parse_assigned_jobs(body, "circus-3").unwrap());
        assert!(!parse_assigned_jobs(body, "circus-4").unwrap());
        assert!(parse_assigned_jobs(br#"[{"name":"circus-1"}]"#, "circus-1").is_err());
        assert!(parse_assigned_jobs(b"{}", "circus-1").is_err());
        assert!(!has_assigned_jobs(&json!({}), "circus-1").unwrap());
    }

    #[test]
    fn unknown_demand_source_is_an_error() {
        let cfg = json!({"demand": {"source": "jenkins"}});
        assert!(Demand::from_settings(&cfg).is_err());
    }

    #[test]
    fn labels_default_to_nixbots_pool() {
        let cfg = json!({});
        let labels = PoolLabels::from_settings(&cfg);
        assert_eq!(
            (labels.kind, labels.agent, labels.topic),
            ("pool", "nixbot", "build pool")
        );
        let cfg = json!({"poolLabels": {"kind": "circus-pool", "agent": "circus", "topic": "circus pool"}});
        let labels = PoolLabels::from_settings(&cfg);
        assert_eq!(
            (labels.kind, labels.agent, labels.topic),
            ("circus-pool", "circus", "circus pool")
        );
    }

    #[test]
    fn user_data_reads_and_trims_files() {
        let dir = std::env::temp_dir().join(format!("rworker-ud-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("token");
        fs::write(&file, "secret-value\n").unwrap();
        let cfg = json!({"userDataFiles": {"circus_join_token": file.to_str().unwrap()}});
        let data = user_data(&cfg).unwrap();
        assert_eq!(data["circus_join_token"], "secret-value");
        fs::write(&file, "\n").unwrap();
        assert!(user_data(&cfg).is_err());
        assert!(user_data(&json!({})).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pool_without_machines_counts_local_slots_only() {
        let files = PoolFiles::from_settings(&json!({"stateDir": "/nonexistent"})).unwrap();
        assert_eq!(files.static_slots(4).unwrap(), 4);
    }
}
