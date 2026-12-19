use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use super::{niks3::token_id, openstack::setting};

const WEB_WORKER_KEY: &str = "rworker-web-worker-public-key";

pub(super) fn valid_public_key(key: &str) -> bool {
    if key.len() > 4096 || key.contains(['\r', '\n']) {
        return false;
    }
    let mut fields = key.split_ascii_whitespace();
    matches!(
        fields.next(),
        Some("ssh-ed25519" | "ssh-mldsa44-ed25519" | "ssh-rsa")
    ) && fields
        .next()
        .is_some_and(|encoded| STANDARD.decode(encoded).is_ok_and(|key| !key.is_empty()))
}

pub(crate) use crate::ssh_key::valid_extra_public_key;

fn restrict_web_key(key: &str, existing: &[&str]) -> Result<Option<String>, String> {
    let key = key.trim();
    if !valid_public_key(key) {
        return Err("Invalid web console SSH public key".into());
    }
    let mut fields = key.split_ascii_whitespace();
    let kind = fields.next().expect("validated key type");
    let blob = fields.next().expect("validated key blob");
    if existing
        .iter()
        .any(|key| key.split_ascii_whitespace().take(2).eq([kind, blob]))
    {
        return Ok(None);
    }
    Ok(Some(format!(
        "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc {kind} {blob}"
    )))
}

/// Add the configured console identity only to workers owned by its operator.
pub(super) fn web_worker_key(owner: &str, existing: &[&str]) -> Result<Option<String>, String> {
    let mut owner = owner.split('@');
    let operator = std::env::var("RWORKER_WEB_WORKER_OWNER").ok();
    let (Some(user), Some(host), None) = (owner.next(), owner.next(), owner.next()) else {
        return Ok(None);
    };
    if operator.as_deref() != Some(user) || user.is_empty() || host.is_empty() {
        return Ok(None);
    }
    let directory = std::env::var_os("CREDENTIALS_DIRECTORY")
        .ok_or("Missing systemd credentials directory for web worker access")?;
    let key = fs::read_to_string(Path::new(&directory).join(WEB_WORKER_KEY))
        .map_err(|error| format!("Read web console SSH public key: {error}"))?;
    restrict_web_key(&key, existing)
}

/// The operator's own client keys (`RWORKER_OPERATOR_KEYS_FILE`, one key per
/// line) for workers owned by one of the operator's devices
/// (`RWORKER_OPERATOR_KEYS_OWNER@DEVICE`), so `jobs`, `logs` and `ssh` from any
/// of the operator's workstations reach a worker leased by, for example, a
/// phone. Restricted like the console key; keys already present are skipped.
pub(super) fn operator_keys(owner: &str, existing: &[&str]) -> Result<Vec<String>, String> {
    let Ok(operator) = std::env::var("RWORKER_OPERATOR_KEYS_OWNER") else {
        return Ok(Vec::new());
    };
    if !owned_by(owner, &operator) {
        return Ok(Vec::new());
    }
    let path = std::env::var_os("RWORKER_OPERATOR_KEYS_FILE")
        .ok_or("Missing RWORKER_OPERATOR_KEYS_FILE for the operator keys")?;
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("Read operator SSH public keys: {error}"))?;
    restricted_keys(&text, existing)
}

/// Whether `owner` is `OPERATOR@HOST` for this operator.
fn owned_by(owner: &str, operator: &str) -> bool {
    let mut parts = owner.split('@');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(user), Some(host), None) if user == operator && !user.is_empty() && !host.is_empty()
    )
}

/// The keys of an authorized_keys-like text (blank lines and comments
/// skipped), restricted and without those already in `existing`.
fn restricted_keys(text: &str, existing: &[&str]) -> Result<Vec<String>, String> {
    // Keys are compared by type and blob, also behind an options prefix.
    let blob = |line: &str| -> Option<(String, String)> {
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        fields
            .iter()
            .position(|field| matches!(*field, "ssh-ed25519" | "ssh-mldsa44-ed25519" | "ssh-rsa"))
            .and_then(|at| Some((fields[at].to_owned(), (*fields.get(at + 1)?).to_owned())))
    };
    let mut seen: Vec<(String, String)> = existing.iter().filter_map(|key| blob(key)).collect();
    let mut keys = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let key = restrict_web_key(line, &[]).map_err(|_| {
            format!(
                "Invalid operator SSH public key: {}",
                line.split_ascii_whitespace().next().unwrap_or("")
            )
        })?;
        let Some(key) = key else { continue };
        let id = blob(&key).expect("a restricted key has a type and blob");
        if !seen.contains(&id) {
            seen.push(id);
            keys.push(key);
        }
    }
    Ok(keys)
}

/// The console identity for a pool's workers, when its autoscaler was given
/// the key as a systemd credential.
pub(super) fn web_pool_key() -> Result<Option<String>, String> {
    let Some(directory) = std::env::var_os("CREDENTIALS_DIRECTORY") else {
        return Ok(None);
    };
    match fs::read_to_string(Path::new(&directory).join(WEB_WORKER_KEY)) {
        Ok(key) => restrict_web_key(&key, &[]),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Read web console SSH public key: {error}")),
    }
}

struct KnownHosts(PathBuf);

impl Drop for KnownHosts {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn answers(ip: IpAddr) -> bool {
    TcpStream::connect_timeout(&SocketAddr::new(ip, 22), Duration::from_secs(4)).is_ok()
}

/// A killed controller leaves its `known_hosts.<id>` files behind. They live
/// for the length of one SSH call, so anything this old is garbage.
const KNOWN_HOSTS_MAX_AGE: Duration = Duration::from_secs(3600);

fn sweep_known_hosts(state: &Path) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if now.saturating_sub(LAST.load(Ordering::Relaxed)) < 600 {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    remove_stale_known_hosts(state, KNOWN_HOSTS_MAX_AGE);
}

fn remove_stale_known_hosts(state: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(state) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let stale = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("known_hosts.") && name.len() > 12)
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= max_age);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn pinned_hosts(settings: &Value, ip: IpAddr, host_key: &str) -> Result<KnownHosts, String> {
    pinned_host(settings, &ip.to_string(), host_key)
}

fn pinned_host(settings: &Value, host: &str, host_key: &str) -> Result<KnownHosts, String> {
    if host_key.contains(['\r', '\n']) {
        return Err("Invalid worker host key".into());
    }
    let state = Path::new(setting(settings, "stateDir")?);
    sweep_known_hosts(state);
    let path = state.join(format!(
        "known_hosts.{}",
        token_id().map_err(|err| format!("Generate known-hosts suffix: {err}"))?
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|err| format!("Create worker known-hosts file: {err}"))?;
    let known = KnownHosts(path);
    writeln!(file, "{host} {host_key}").map_err(|err| format!("Write worker host key: {err}"))?;
    drop(file);
    Ok(known)
}

/// A Nix remote store connection leaves both protocol streams untouched.
pub(super) fn daemon_stdio(settings: &Value, ip: IpAddr, host_key: &str) -> Result<i32, String> {
    let user = setting(settings, "sshUser")?;
    daemon_stdio_at(settings, ip, 22, user, host_key, "nix-daemon --stdio")
}

/// Like `daemon_stdio`, for a daemon behind another port, account or
/// program (a hosted lease's local relay and its isolated store).
pub(super) fn daemon_stdio_at(
    settings: &Value,
    ip: IpAddr,
    port: u16,
    user: &str,
    host_key: &str,
    remote: &str,
) -> Result<i32, String> {
    let host = if port == 22 {
        ip.to_string()
    } else {
        format!("[{ip}]:{port}")
    };
    let known = pinned_host(settings, &host, host_key)?;
    let status = Command::new("ssh")
        .args(["-T", "-F", "/dev/null", "-p", &port.to_string(), "-i"])
        .arg(setting(settings, "sshKeyFile")?)
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "IdentityAgent=none",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
        ])
        .arg(format!("UserKnownHostsFile={}", known.0.display()))
        .args(["--", &format!("{user}@{ip}"), remote])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| format!("Connect to worker Nix daemon: {error}"))?;
    Ok(crate::proc::code_of(status))
}

pub(super) fn run(
    settings: &Value,
    ip: IpAddr,
    host_key: &str,
    remote: &str,
    input: Option<&str>,
    timeout_secs: u64,
) -> Result<Output, String> {
    let known = pinned_hosts(settings, ip, host_key)?;
    let user = setting(settings, "sshUser")?;
    let mut child = Command::new("timeout")
        .args(["--kill-after=5", &timeout_secs.to_string(), "ssh", "-i"])
        .arg(setting(settings, "sshKeyFile")?)
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-o",
        ])
        .arg(format!("UserKnownHostsFile={}", known.0.display()))
        .args(["--", &format!("{user}@{ip}"), remote])
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("Start worker SSH: {err}"))?;
    if let Some(input) = input
        && let Some(mut stdin) = child.stdin.take()
        && let Err(err) = stdin.write_all(input.as_bytes())
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("Write worker SSH input: {err}"));
    }
    child
        .wait_with_output()
        .map_err(|err| format!("Wait for worker SSH: {err}"))
}

pub(super) fn route(settings: &Value, name: &str) -> Result<Option<IpAddr>, String> {
    routes(settings, name).map(|(route, _)| route)
}

type Routes = (Option<IpAddr>, serde_json::Map<String, Value>);

pub(super) fn routes(settings: &Value, name: &str) -> Result<Routes, String> {
    let (routes, netbird_error) = lookup(settings, name);
    match netbird_error {
        // Without its API, NetBird is only optional for a worker Tailscale
        // knows: "no address" must not look like "gone".
        Some(error) if routes.1.is_empty() => Err(error),
        Some(error) => {
            eprintln!("{name}: not using NetBird: {error}");
            Ok(routes)
        }
        None => Ok(routes),
    }
}

type Peers = Result<Vec<Value>, String>;
type Devices = Result<std::collections::HashMap<String, Value>, String>;

/// How long the NetBird peer list and the Tailscale device list are reused:
/// one reconcile or reap pass looks up many workers, and every lookup used
/// to fetch both lists (and a Tailscale OAuth token) again.
const OVERLAY_TTL: Duration = Duration::from_secs(3);

static OVERLAYS: std::sync::Mutex<Option<(String, std::time::Instant, Peers, Devices)>> =
    std::sync::Mutex::new(None);

fn overlay_snapshot(settings: &Value) -> (Peers, Devices) {
    let key = settings.to_string();
    if let Some((cached, at, peers, devices)) = OVERLAYS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        && *cached == key
        && at.elapsed() < OVERLAY_TTL
    {
        return (peers.clone(), devices.clone());
    }
    // Fetched without holding the lock: both are network calls.
    let peers = super::netbird::NetBird::from_settings(settings).peers();
    let devices = if settings["tailscale"].is_object() {
        super::tailscale::Tailscale::from_settings(&settings["tailscale"])
            .and_then(|mut client| client.devices())
    } else {
        Ok(Default::default())
    };
    *OVERLAYS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((
        key,
        std::time::Instant::now(),
        peers.clone(),
        devices.clone(),
    ));
    (peers, devices)
}

/// The routes to a worker, and why NetBird could not be asked.
fn lookup(settings: &Value, name: &str) -> (Routes, Option<String>) {
    let (peers, devices) = overlay_snapshot(settings);
    let primary: Option<IpAddr> = peers
        .as_ref()
        .ok()
        .and_then(|peers| peers.iter().find(|peer| peer["name"] == name))
        .and_then(|peer| peer["ip"].as_str())
        .and_then(|ip| ip.parse().ok());
    let mut secondary = None;
    match devices {
        Ok(devices) => {
            secondary = devices
                .get(name)
                .and_then(|device| device["addresses"].as_array())
                .and_then(|addresses| {
                    addresses
                        .iter()
                        .filter_map(Value::as_str)
                        .find_map(|ip| ip.parse::<std::net::Ipv4Addr>().ok())
                })
                .map(std::net::IpAddr::V4);
        }
        Err(error) => eprintln!("Tailscale device lookup for {name}: {error}"),
    }
    let fixed = if fixed_addresses(settings) {
        super::openstack::OpenStack::from_settings(settings)
            .and_then(|compute| {
                compute.command(&[
                    "server",
                    "show",
                    "-f",
                    "json",
                    "-c",
                    "addresses",
                    "--",
                    name,
                ])
            })
            .map_err(|error| eprintln!("fixed address of {name}: {error}"))
            .ok()
            .and_then(|output| serde_json::from_slice::<Value>(&output).ok())
            .and_then(|server| fixed_address(&server["addresses"]))
            .map(IpAddr::V4)
    } else {
        None
    };
    let ips = [
        ("netbird", primary),
        ("tailscale", secondary),
        ("fixed", fixed),
    ]
    .into_iter()
    .filter_map(|(overlay, ip)| Some((overlay.into(), Value::String(ip?.to_string()))))
    .collect();
    let route = primary
        .into_iter()
        .chain(secondary)
        .chain(fixed)
        .find(|ip| answers(*ip));
    ((route, ips), peers.err())
}

/// Whether the controller reaches workers on their OpenStack fixed address
/// (`fixedAddress`), next to the overlays.
pub(super) fn fixed_addresses(settings: &Value) -> bool {
    settings["fixedAddress"].as_bool() == Some(true)
}

/// The first IPv4 address of an OpenStack server's `addresses` (or a
/// listing's `Networks`): `{"net": ["10.0.0.5", "fd00::5"]}`, or the older
/// text form `net=10.0.0.5, fd00::5; other=...`.
pub(super) fn fixed_address(addresses: &Value) -> Option<std::net::Ipv4Addr> {
    match addresses {
        Value::Object(networks) => networks
            .values()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(Value::as_str)
            .find_map(|ip| ip.parse().ok()),
        Value::String(text) => text
            .split([';', ','])
            .map(|part| part.rsplit('=').next().unwrap_or(part).trim())
            .find_map(|ip| ip.parse().ok()),
        _ => None,
    }
}

/// What a probe saw on a worker.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Probe {
    /// A workload (or, without `workloads_only`, a busy user's process) runs.
    pub processes: bool,
    pub load: f64,
    /// CPU seconds used so far by the workloads, the build users and the
    /// Nix daemon, children included; only with `workloads_only`.
    pub cpu: Option<f64>,
}

/// The share of one core the workloads must use between two probes to count
/// as working. A build stuck for hours (a hung test under emulation) stays
/// far below it; a slow download or a link step stays above.
const WORKING_CPU_SHARE: f64 = 0.01;
/// The shortest span a CPU rate is measured over.
const MIN_SAMPLE_SPAN: f64 = 60.0;
/// How long a CPU sample is used before it is replaced.
const SAMPLE_REFRESH: f64 = 600.0;
/// Worker metadata key of the last CPU sample, `SECONDS@EPOCH`.
pub(super) const CPU_SAMPLE_KEY: &str = "activity_cpu";

/// Whether a probed worker is in use, and the CPU sample to record for the
/// next probe, if it changed. Running workloads count only while they use
/// CPU: a hung build would otherwise renew the grace period until the
/// maximum lifetime. Without an earlier sample they count as working.
pub(super) fn judge(probe: &Probe, previous: Option<&str>, now: f64) -> (bool, Option<String>) {
    let Some(cpu) = probe.cpu else {
        return (probe.processes || probe.load > 1.0, None);
    };
    if !probe.processes {
        return (probe.load > 1.0, None);
    }
    let sample = || Some(format!("{cpu}@{}", now as i64));
    let previous = previous.and_then(|text| {
        let (seconds, at) = text.split_once('@')?;
        Some((seconds.parse::<f64>().ok()?, at.parse::<f64>().ok()?))
    });
    let Some((seconds, at)) = previous.filter(|(seconds, at)| *seconds <= cpu && *at <= now) else {
        // No sample yet, or the processes changed: start measuring.
        return (true, sample());
    };
    let span = now - at;
    if span < MIN_SAMPLE_SPAN {
        return (true, None);
    }
    let working = (cpu - seconds) / span >= WORKING_CPU_SHARE || probe.load > 1.0;
    (working, (span >= SAMPLE_REFRESH).then(sample).flatten())
}

/// What a worker is doing; `None` if it could not be reached. An error
/// means that NetBird, which may reach it, could not be asked.
pub(super) fn activity(
    settings: &Value,
    name: &str,
    host_key: &str,
    workloads_only: bool,
) -> Result<Option<Probe>, String> {
    let ((preferred, overlays), netbird_error) = lookup(settings, name);
    let mut routes = preferred.into_iter();
    let mut alternate = overlays
        .values()
        .filter_map(Value::as_str)
        .filter_map(|ip| ip.parse::<IpAddr>().ok())
        .filter(|ip| Some(*ip) != preferred);
    let result = routes.find_map(|ip| active(settings, ip, host_key, workloads_only));
    let result = if workloads_only {
        result.or_else(|| alternate.find_map(|ip| active(settings, ip, host_key, workloads_only)))
    } else {
        result
    };
    match (result, netbird_error) {
        (None, Some(error)) => Err(error),
        (result, _) => Ok(result),
    }
}

/// pgrep matches Linux comm, which is limited to 15 bytes.
const WORKLOADS: &str = "-x 'nix|nix-build|nix-store|cargo.*|rustc|gcc.*|g\\+\\+.*|cc|cc1.*|c\\+\\+|clang.*|make|gmake|ninja|cmake|ld|ld\\.lld|mold|go|javac|gradle.*|meson|bazel.*|buck2|zig'";

/// Prints the CPU seconds (user and system, with waited-for children) of
/// the workloads, the build users and the Nix daemon, or `-`.
fn cpu_command() -> String {
    format!(
        "p=$({{ pgrep {WORKLOADS}; pgrep -G nixbld; pgrep -x nix-daemon; }} | sort -un | sed 's|.*|/proc/&/stat|'); \
         if [ -n \"$p\" ]; then awk '{{ sub(/.*\\) /, \"\"); t += $12 + $13 + $14 + $15 }} END {{ printf \"%.2f\\n\", t / 100 }}' $p 2>/dev/null; else echo 0; fi"
    )
}

fn active(settings: &Value, ip: IpAddr, host_key: &str, workloads_only: bool) -> Option<Probe> {
    let process_filter = if workloads_only {
        WORKLOADS.to_owned()
    } else {
        let users = settings["busyUsers"]
            .as_array()?
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()?
            .join(",");
        format!("-u {}", crate::proc::quote_words(&[users]))
    };
    let cpu = if workloads_only {
        cpu_command()
    } else {
        "echo -".to_owned()
    };
    let command = format!(
        "printf '%s %s %s %s\\n' \"$(pgrep -c {process_filter} || true)\" \"$(pgrep -c -G nixbld || true)\" \"$(cut -d' ' -f1 /proc/loadavg)\" \"$({cpu})\""
    );
    let output = match run(settings, ip, host_key, &command, None, 30) {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            eprintln!("checking {ip}: SSH {}", output.status);
            return None;
        }
        Err(error) => {
            eprintln!("checking {ip}: {error}");
            return None;
        }
    };
    parse_probe(&String::from_utf8_lossy(&output.stdout))
}

fn parse_probe(text: &str) -> Option<Probe> {
    let mut fields = text.split_whitespace();
    let processes = fields.next()?.parse::<i64>().ok()?;
    let builds = fields.next()?.parse::<i64>().ok()?;
    let load = fields.next()?.parse::<f64>().ok()?;
    let cpu = fields.next().and_then(|field| field.parse::<f64>().ok());
    Some(Probe {
        processes: processes > 0 || builds > 0,
        load,
        cpu,
    })
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    fn probe(processes: bool, load: f64, cpu: Option<f64>) -> Probe {
        Probe {
            processes,
            load,
            cpu,
        }
    }

    #[test]
    fn parses_the_probe_output_with_and_without_cpu() {
        assert_eq!(
            parse_probe("2 0 0.28 93.5\n"),
            Some(probe(true, 0.28, Some(93.5)))
        );
        assert_eq!(parse_probe("0 0 1.5 -\n"), Some(probe(false, 1.5, None)));
        assert_eq!(parse_probe("garbage"), None);
    }

    #[test]
    fn a_first_sample_counts_as_working_and_is_recorded() {
        let (active, sample) = judge(&probe(true, 0.1, Some(50.0)), None, 1000.0);
        assert!(active);
        assert_eq!(sample.as_deref(), Some("50@1000"));
    }

    #[test]
    fn a_hung_build_is_idle_once_measured() {
        // 1.5 CPU seconds in ten minutes: far below 1% of a core.
        let (active, sample) = judge(&probe(true, 0.2, Some(51.5)), Some("50@1000"), 1600.0);
        assert!(!active);
        assert_eq!(sample.as_deref(), Some("51.5@1600"));
    }

    #[test]
    fn a_working_build_stays_active_and_keeps_its_sample_for_a_while() {
        let (active, sample) = judge(&probe(true, 0.5, Some(110.0)), Some("50@1000"), 1120.0);
        assert!(active);
        assert_eq!(sample, None);
    }

    #[test]
    fn too_short_a_span_or_changed_processes_count_as_working() {
        assert_eq!(
            judge(&probe(true, 0.0, Some(50.0)), Some("50@1000"), 1030.0),
            (true, None)
        );
        let (active, sample) = judge(&probe(true, 0.0, Some(10.0)), Some("50@1000"), 1600.0);
        assert!(active);
        assert_eq!(sample.as_deref(), Some("10@1600"));
    }

    #[test]
    fn load_and_busy_users_count_without_cpu() {
        assert_eq!(
            judge(&probe(false, 2.0, Some(0.0)), None, 1000.0),
            (true, None)
        );
        assert_eq!(
            judge(&probe(false, 0.1, Some(0.0)), None, 1000.0),
            (false, None)
        );
        assert_eq!(judge(&probe(true, 0.0, None), None, 1000.0), (true, None));
        assert!(judge(&probe(true, 3.0, Some(50.0)), Some("50@1000"), 1600.0).0);
    }
}

#[cfg(test)]
mod web_key_tests {
    use super::*;

    #[test]
    fn restricts_the_console_key_and_ignores_comments_for_deduplication() {
        let key = "ssh-ed25519 Zml4dHVyZQ== console";
        let restricted = restrict_web_key(key, &[]).unwrap().unwrap();
        assert!(
            restricted.starts_with(
                "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc "
            )
        );
        assert!(restricted.ends_with("ssh-ed25519 Zml4dHVyZQ=="));
        assert_eq!(
            restrict_web_key(key, &["ssh-ed25519 Zml4dHVyZQ== another comment"]).unwrap(),
            None
        );
        assert!(
            restrict_web_key("ssh-ed25519 Zml4dHVyZQ==\nssh-ed25519 Zml4dHVyZQ==", &[]).is_err()
        );
    }
}

#[cfg(test)]
mod known_hosts_tests {
    use super::*;

    #[test]
    fn only_stale_per_call_known_hosts_files_are_removed() {
        let dir = std::env::temp_dir().join(format!("rworker-kh-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for name in ["known_hosts.abc", "known_hosts", "state.json"] {
            fs::write(dir.join(name), "x").unwrap();
        }
        // Nothing is old enough yet.
        remove_stale_known_hosts(&dir, Duration::from_secs(3600));
        assert!(dir.join("known_hosts.abc").exists());
        // Everything is, but the pool's own files do not match the pattern.
        remove_stale_known_hosts(&dir, Duration::ZERO);
        assert!(!dir.join("known_hosts.abc").exists());
        assert!(dir.join("known_hosts").exists() && dir.join("state.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_failing_netbird_api_is_unknown_not_unreachable() {
        let settings = json!({
            "netbirdApi": "http://127.0.0.1:1", "netbirdTokenFile": "/nonexistent/token",
        });
        assert!(routes(&settings, "adhoc-1").is_err());
        assert!(activity(&settings, "adhoc-1", "key", false).is_err());
        assert!(activity(&settings, "adhoc-1", "key", true).is_err());
    }

    #[test]
    fn fixed_addresses_take_the_first_ipv4() {
        let ip = |text: &str| fixed_address(&serde_json::from_str(text).unwrap());
        assert_eq!(
            ip(r#"{"tenant": ["fd00::5", "10.0.0.5"]}"#),
            Some([10, 0, 0, 5].into())
        );
        assert_eq!(
            ip(r#""tenant=fd00::5, 10.0.0.6; other=192.0.2.1""#),
            Some([10, 0, 0, 6].into())
        );
        assert_eq!(ip(r#"{"tenant": []}"#), None);
        assert_eq!(ip("null"), None);
        assert!(!fixed_addresses(&json!({"fixedAddress": "yes"})));
    }

    #[test]
    fn unconfigured_netbird_just_has_no_route() {
        let (route, ips) = routes(&json!({}), "adhoc-1").unwrap();
        assert!(route.is_none() && ips.is_empty());
        assert_eq!(activity(&json!({}), "adhoc-1", "key", false), Ok(None));
    }
}

#[cfg(test)]
mod operator_key_tests {
    use super::*;

    #[test]
    fn validates_key_wire_format() {
        assert!(super::valid_extra_public_key(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB comment"
        ));
        assert!(!super::valid_extra_public_key("ssh-ed25519 YWJj"));
        assert!(!super::valid_extra_public_key(
            "ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB"
        ));
    }

    /// An `ssh-mldsa44-ed25519` line: the key type and one string holding the
    /// 1312-byte ML-DSA-44 key followed by the 32-byte Ed25519 one.
    fn mldsa_key(kind: &str, key_len: usize) -> String {
        let name = b"ssh-mldsa44-ed25519";
        let mut blob = (name.len() as u32).to_be_bytes().to_vec();
        blob.extend_from_slice(name);
        blob.extend_from_slice(&(key_len as u32).to_be_bytes());
        blob.extend(std::iter::repeat_n(7u8, key_len));
        format!("{kind} {} pq@host", STANDARD.encode(blob))
    }

    #[test]
    fn accepts_mldsa44_ed25519_keys() {
        let key = mldsa_key("ssh-mldsa44-ed25519", 1344);
        assert!(super::valid_extra_public_key(&key));
        assert!(super::valid_public_key(&key));
        // Wrong key length, wrong type, a type that disagrees with the blob.
        assert!(!super::valid_extra_public_key(&mldsa_key(
            "ssh-mldsa44-ed25519",
            32
        )));
        assert!(!super::valid_extra_public_key(&mldsa_key(
            "ssh-mldsa44-ed25519",
            1343
        )));
        assert!(!super::valid_extra_public_key(&mldsa_key(
            "ssh-ed25519",
            1344
        )));
        assert!(!super::valid_extra_public_key(&format!("{key}\n{key}")));
    }

    #[test]
    fn operator_keys_may_be_mldsa44_ed25519() {
        let key = mldsa_key("ssh-mldsa44-ed25519", 1344);
        let keys = restricted_keys(&key, &[]).unwrap();
        assert_eq!(keys.len(), 1);
        assert!(keys[0].contains(" ssh-mldsa44-ed25519 "));
        // The same key behind an options prefix counts as already present.
        assert!(
            restricted_keys(&key, &[keys[0].as_str()])
                .unwrap()
                .is_empty()
        );
        assert!(!super::valid_extra_public_key(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB\nssh-rsa YWJj"
        ));
    }

    const PHONE: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB pschmitt@phone";
    const DESK: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgIC pschmitt@desk";

    #[test]
    fn only_the_operators_devices_get_the_operator_keys() {
        assert!(owned_by("pschmitt@tablet", "pschmitt"));
        assert!(!owned_by("someone@tablet", "pschmitt"));
        assert!(!owned_by("pschmitt", "pschmitt"));
        assert!(!owned_by("pschmitt@", "pschmitt"));
        assert!(!owned_by("pschmitt@a@b", "pschmitt"));
        assert!(!owned_by("@host", ""));
    }

    #[test]
    fn operator_keys_are_restricted_and_not_repeated() {
        let text = format!("# workstations\n\n{DESK}\n{DESK}\n{PHONE}\n");
        let keys = restricted_keys(&text, &[PHONE]).unwrap();
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert!(keys[0].starts_with(
            "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc ssh-ed25519 "
        ));
        assert!(
            keys[0]
                .ends_with("AAAAC3NzaC1lZDI1NTE5AAAAIAICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgIC")
        );
        assert!(restricted_keys("not a key\n", &[]).is_err());
        assert!(restricted_keys("", &[]).unwrap().is_empty());
    }
}
