//! Durable controller records for CI worker leases.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::github::{GitHub, RunStatus};
use super::gitlab::GitLab;
use super::metadata;
use super::netbird::NetBird;
use super::openstack::setting;
use super::tailscale::Tailscale;
use crate::github_profiles::{Forge, WORKER_SUFFIX_BYTES, valid_worker_suffix};

const MAX_LEASE_SECONDS: u64 = 7200;
const MESH_KEY_TTL: u64 = 600;
const MESH_SETUP_TIMEOUT: u64 = 300;
/// How long an expired lease directory is kept before `reap` removes it.
const LEASE_RETENTION_SECONDS: u64 = 7 * 86400;
/// How long a claim may hold a lease in the claiming state while it mints
/// mesh keys without the lease lock. A claim that dies leaves the lease
/// claimable again after this.
const CLAIM_TIMEOUT: u64 = 90;

#[derive(Serialize, Deserialize)]
struct Lease {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_suffix: Option<String>,
    repository: String,
    profile: String,
    expires_at: u64,
    run_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job_id: Option<u64>,
    state: LeaseState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_hash: Option<String>,
    #[serde(default)]
    public_key: String,
    #[serde(default)]
    endpoint: Option<Endpoint>,
    #[serde(default)]
    kvm: bool,
    #[serde(default)]
    created_at: u64,
    #[serde(default)]
    owner: String,
    #[serde(default)]
    topic: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    creator: Map<String, Value>,
    #[serde(default)]
    archive_logs: bool,
    #[serde(default)]
    workflow: Option<RunStatus>,
    #[serde(default)]
    disk: Option<Disk>,
    #[serde(default)]
    mesh_setup_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mesh_setup: Option<MeshSetup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claiming: Option<Claiming>,
}

/// A claim in progress: it mints mesh keys without holding the lease lock.
#[derive(Deserialize, Serialize)]
struct Claiming {
    attempt: String,
    until: u64,
}

#[derive(Deserialize, Serialize)]
struct MeshSetup {
    id: String,
    provider: String,
    requested_at: u64,
    dispatched: bool,
    result: Option<MeshResult>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct MeshResult {
    id: String,
    port: Option<u16>,
}

#[derive(Deserialize, Serialize, Clone, Copy)]
pub(super) struct Disk {
    total_bytes: u64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Endpoint {
    port: u16,
    host_key: String,
    /// The account the runner set up for the lease; agents before it was
    /// reported use `rworker-build`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

impl Endpoint {
    fn login_user(&self) -> &str {
        crate::worker_user::login_user(self.user.as_deref(), true)
    }
}

/// A POSIX account name a runner may report.
fn valid_user(user: &str) -> bool {
    let mut chars = user.chars();
    user.len() <= 32
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LeaseState {
    Dispatching,
    DispatchUnknown,
    Queued,
    /// Transient: a claim is minting mesh keys (see `Lease::claiming`).
    Claiming,
    Claimed,
    Ready,
    Cancelling,
    Ended,
}

enum Backend<'a> {
    GitHub(GitHub<'a>),
    GitLab(GitLab<'a>),
}

/// The provider's workflow runs a lease relies on. A trait so that tests
/// need no forge API.
trait Runs {
    fn dispatch(&self, id: &str, profile: &str) -> Result<u64, String>;
    fn status(&self, id: u64) -> Result<RunStatus, String>;
    fn job_id(&self, id: u64) -> Option<u64>;
    fn cancel(&self, id: u64) -> Result<(), String>;
}

impl Runs for Backend<'_> {
    fn dispatch(&self, id: &str, profile: &str) -> Result<u64, String> {
        match self {
            Self::GitHub(api) => api.dispatch(id, profile),
            Self::GitLab(api) => api.dispatch(id, profile),
        }
    }

    fn status(&self, id: u64) -> Result<RunStatus, String> {
        match self {
            Self::GitHub(api) => api.status(id),
            Self::GitLab(api) => api.status(id),
        }
    }

    fn job_id(&self, id: u64) -> Option<u64> {
        match self {
            Self::GitHub(api) => api.job_id(id),
            Self::GitLab(api) => api.job_id(id),
        }
        .filter(|id| *id != 0)
    }

    fn cancel(&self, id: u64) -> Result<(), String> {
        match self {
            Self::GitHub(api) => api.cancel(id),
            Self::GitLab(api) => api.cancel(id),
        }
    }
}

fn repository(config: &Value, forge: Forge) -> Option<String> {
    match forge {
        Forge::GitHub => config["repository"].as_str().map(str::to_owned),
        Forge::GitLab => Some(format!(
            "{}:{}",
            config["instance"].as_str()?,
            config["projectId"].as_u64()?
        )),
    }
}

pub(super) fn action(action: &str) -> Option<(Forge, &str)> {
    let (provider, command) = action.split_once('-')?;
    let forge = Forge::ALL
        .into_iter()
        .find(|forge| forge.key() == provider)?;
    matches!(
        command,
        "up" | "status" | "down" | "reap" | "mesh-setup" | "mesh-status"
    )
    .then_some((forge, command))
}

pub(super) fn run(
    settings: &Value,
    forge: Forge,
    command: &str,
    args: &[String],
) -> Result<Value, String> {
    let config = &settings[forge.settings_key()];
    let setting = |key: &str| {
        config[key]
            .as_str()
            .ok_or_else(|| format!("Missing {}.{key}", forge.settings_key()))
    };
    let repository = repository(config, forge).ok_or("Missing worker pipeline project")?;
    let token = fs::read_to_string(setting("tokenFile")?)
        .map_err(|error| format!("Read worker pipeline credential: {error}"))?;
    let backend = match forge {
        Forge::GitHub => Backend::GitHub(GitHub::new(&repository, token.trim())?),
        Forge::GitLab => Backend::GitLab(GitLab::new(
            setting("instance")?,
            config["projectId"]
                .as_u64()
                .ok_or("Missing GitLab project ID")?,
            token.trim(),
        )?),
    };
    let root = Path::new(setting("stateDirectory")?);
    if !root.is_absolute() {
        return Err("Worker lease state directory must be absolute".into());
    }

    match (command, args) {
        ("up", [profile, ttl, public_key, owner, topic, meta @ ..]) => {
            super::peer::verify_owner(Some(owner.as_str()))?;
            let pairs = meta
                .chunks(2)
                .map(|chunk| match chunk {
                    [flag, pair] if flag == "--meta" => Ok(pair.clone()),
                    _ => Err("Expected --meta KEY=VALUE after TOPIC"),
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut creator = metadata::creator_metadata(&pairs)?;
            let topic = match creator.remove("topic") {
                Some(Value::String(topic)) => topic,
                _ => metadata::clean(topic),
            };
            if !forge.profiles().iter().any(|entry| entry.runner == profile) {
                return Err("Unknown worker runner profile".into());
            }
            let ttl = super::duration_seconds(ttl)
                .filter(|seconds| (1..=MAX_LEASE_SECONDS).contains(seconds))
                .ok_or("Worker lease must be between 1 second and 2 hours")?;
            if !public_key
                .lines()
                .next()
                .is_some_and(super::worker_ssh::valid_public_key)
                || !public_key
                    .lines()
                    .skip(1)
                    .all(super::worker_ssh::valid_extra_public_key)
            {
                return Err("Expected an Ed25519, ML-DSA-44+Ed25519 or RSA SSH public key".into());
            }
            // The runner writes this string as authorized_keys. A second
            // line works with existing runner agents and stored leases.
            let mut keys = match super::worker_ssh::web_worker_key(
                owner,
                &public_key.lines().collect::<Vec<_>>(),
            )? {
                Some(key) => format!("{public_key}\n{key}"),
                None => public_key.clone(),
            };
            // The operator's workstations reach leases of the operator's devices.
            let present: Vec<&str> = keys.lines().collect();
            for key in super::worker_ssh::operator_keys(owner, &present)? {
                keys.push('\n');
                keys.push_str(&key);
            }
            let response = create(
                root,
                &backend,
                Lease {
                    id: random_hex::<16>()?,
                    worker_suffix: None,
                    repository: repository.clone(),
                    profile: profile.into(),
                    created_at: now(),
                    expires_at: now() + ttl,
                    run_id: None,
                    job_id: None,
                    state: LeaseState::Dispatching,
                    token_hash: None,
                    public_key: keys,
                    endpoint: None,
                    kvm: false,
                    owner: owner.into(),
                    topic,
                    creator,
                    archive_logs: settings["logCollectorOperator"].is_string(),
                    workflow: None,
                    disk: None,
                    mesh_setup_supported: false,
                    mesh_setup: None,
                    claiming: None,
                },
            )?;
            Ok(with_provider_links(response, forge, config))
        }
        ("mesh-setup" | "mesh-status", [id, owner, argument]) => {
            super::peer::verify_owner(Some(owner.as_str()))?;
            let dir = worker_lease_dir(root, id)?;
            let guard = File::open(dir.join("lock")).map_err(|error| error.to_string())?;
            lock(&guard)?;
            let mut lease = read_lease(&dir).map_err(|error| error.to_string())?;
            if lease.repository != repository || lease.owner != *owner {
                return Err("Worker lease belongs to a different operator or repository".into());
            }
            if command == "mesh-status" {
                let job = lease
                    .mesh_setup
                    .as_ref()
                    .filter(|job| job.id == *argument)
                    .ok_or("Unknown mesh setup request")?;
                if job.result.is_none()
                    && (lease.state != LeaseState::Ready || now() >= lease.expires_at)
                {
                    return Err("Worker lease ended during mesh setup".into());
                }
                return Ok(json!({"result": job.result}));
            }
            if lease.state != LeaseState::Ready
                || now() >= lease.expires_at
                || !lease.mesh_setup_supported
            {
                return Err(
                    "Mesh setup requires a ready lease with a current CI runner agent".into(),
                );
            }
            if !mesh_allowed(config, &lease.profile, argument) {
                return Err("This mesh provider is disabled for the worker profile".into());
            }
            if lease.mesh_setup.as_ref().is_some_and(|job| {
                job.result.is_none() && now().saturating_sub(job.requested_at) < MESH_SETUP_TIMEOUT
            }) {
                return Err("Another mesh setup request is in progress".into());
            }
            let id = random_hex::<16>()?;
            lease.mesh_setup = Some(MeshSetup {
                id: id.clone(),
                provider: argument.clone(),
                requested_at: now(),
                dispatched: false,
                result: None,
            });
            write_lease(&dir, &lease).map_err(|error| error.to_string())?;
            Ok(json!({"id": id}))
        }
        ("status", [id]) | ("down", [id, _]) | ("down", [id, _, _]) => {
            // `down ID OWNER [--force]`: --force deletes another operator's
            // lease, like an ad-hoc worker's (a phone's upgrade lease left
            // behind, say).
            let force = match args.get(2).map(String::as_str) {
                None => false,
                Some("--force") => true,
                Some(other) => return Err(format!("Unknown option: {other}")),
            };
            if command == "down" {
                super::peer::verify_owner(Some(args[1].as_str()))?;
            }
            let dir = worker_lease_dir(root, id)?;
            let guard = File::open(dir.join("lock")).map_err(|error| error.to_string())?;
            lock(&guard)?;
            let mut lease = read_lease(&dir).map_err(|error| error.to_string())?;
            if lease.repository != repository {
                return Err("Worker lease belongs to a different repository".into());
            }
            if command == "down" && !force && args[1] != lease.owner {
                return Err("Worker lease belongs to a different operator".into());
            }
            reconcile(&dir, &mut lease, &backend, command == "down", guard)?;
            Ok(with_provider_links(public_lease(lease), forge, config))
        }
        ("reap", []) => {
            for dir in directories(root)? {
                let result = (|| {
                    let guard = File::open(dir.join("lock")).map_err(|error| error.to_string())?;
                    lock(&guard)?;
                    let mut lease = read_lease(&dir).map_err(|error| error.to_string())?;
                    // A claim that died while minting mesh keys leaves the
                    // lease claimable again.
                    if lease.state == LeaseState::Claiming && claim_expired(&lease) {
                        end_claiming(&mut lease, LeaseState::Queued);
                        write_lease(&dir, &lease).map_err(|error| error.to_string())?;
                    }
                    // A lease whose dispatch never returned a run cannot be
                    // reconciled with the provider: end it once it expires
                    // instead of listing it forever. A run that did start
                    // cannot claim it (its run ID does not match) and ends.
                    if lease.repository == repository
                        && lease.run_id.is_none()
                        && matches!(
                            lease.state,
                            LeaseState::Dispatching | LeaseState::DispatchUnknown
                        )
                        && now() >= lease.expires_at
                    {
                        lease.state = LeaseState::Ended;
                        write_lease(&dir, &lease).map_err(|error| error.to_string())?;
                        return Ok(());
                    }
                    if lease.repository == repository
                        && let Some(run_id) = lease.run_id
                        && lease.state != LeaseState::Ended
                    {
                        let started =
                            matches!(lease.state, LeaseState::Claimed | LeaseState::Ready);
                        // Takes the lock over: it is released while the
                        // provider is asked.
                        reconcile(&dir, &mut lease, &backend, false, guard)?;
                        let lookup = lease.job_id.is_none()
                            && (started
                                || lease.workflow.as_ref().is_some_and(|workflow| {
                                    matches!(workflow.status.as_str(), "in_progress" | "completed")
                                }));
                        // The provider's jobs API must not hold the lock needed
                        // by readiness probes, status requests, or heartbeats.
                        if lookup && let Some(job_id) = backend.job_id(run_id) {
                            let guard =
                                File::open(dir.join("lock")).map_err(|error| error.to_string())?;
                            lock(&guard)?;
                            let mut current =
                                read_lease(&dir).map_err(|error| error.to_string())?;
                            if current.run_id == Some(run_id) && current.job_id.is_none() {
                                current.job_id = Some(job_id);
                                write_lease(&dir, &current).map_err(|error| error.to_string())?;
                            }
                        }
                    }
                    Ok::<_, String>(())
                })();
                if let Err(error) = result {
                    eprintln!("Reconcile worker lease: {error}");
                }
            }
            prune(root);
            Ok(Value::Null)
        }
        _ => Err("Invalid worker lease arguments".into()),
    }
}

/// The leases to delete: expired for longer than the retention, except the
/// newest one per profile that observed a disk size (`profiles` shows it).
fn prunable(leases: &[(PathBuf, Lease)], now: u64) -> Vec<&PathBuf> {
    let mut newest: std::collections::HashMap<(&str, &str), u64> = Default::default();
    for (_, lease) in leases.iter().filter(|(_, lease)| lease.disk.is_some()) {
        let entry = newest
            .entry((&lease.repository, &lease.profile))
            .or_default();
        *entry = (*entry).max(lease.created_at);
    }
    leases
        .iter()
        .filter(|(_, lease)| {
            lease.expires_at.saturating_add(LEASE_RETENTION_SECONDS) < now
                && !(lease.disk.is_some()
                    && newest.get(&(lease.repository.as_str(), lease.profile.as_str()))
                        == Some(&lease.created_at))
        })
        .map(|(dir, _)| dir)
        .collect()
}

/// Remove old lease directories and their `names/` aliases; every `reap`
/// and inventory pass opens each lease, so they must not pile up.
fn prune(root: &Path) {
    let leases: Vec<_> = directories(root)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|dir| Some((dir.clone(), read_lease(&dir).ok()?)))
        .collect();
    for dir in prunable(&leases, now()) {
        let result = (|| {
            let guard = File::open(dir.join("lock")).map_err(|error| error.to_string())?;
            lock(&guard)?;
            // Read again under the lock: nothing may have touched it since.
            let lease = read_lease(dir).map_err(|error| error.to_string())?;
            if lease.expires_at.saturating_add(LEASE_RETENTION_SECONDS) >= now() {
                return Ok(());
            }
            if let Some(suffix) = &lease.worker_suffix
                && valid_worker_suffix(suffix)
            {
                match fs::remove_file(root.join("names").join(suffix)) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(error.to_string());
                    }
                    _ => {}
                }
            }
            fs::remove_dir_all(dir).map_err(|error| error.to_string())
        })();
        if let Err(error) = result {
            eprintln!("Prune worker lease {}: {error}", dir.display());
        }
    }
}

/// A niks3 push token for a CI lease, valid until the lease ends. The
/// controller cannot log in to a lease (only the operator's key is
/// authorized there), so the token goes back to the operator's client, which
/// installs it over its own SSH route. `error: "not-configured"` when the
/// controller has no niks3 issuer.
pub(super) fn niks3_token(
    settings: &Value,
    forge: Forge,
    suffix: &str,
    owner: Option<&str>,
    force: bool,
) -> Result<Value, String> {
    let name = format!("{}{suffix}", forge.prefix());
    let cfg = &settings["niks3"];
    if !cfg.as_object().is_some_and(|cfg| !cfg.is_empty()) {
        return Ok(json!({"name": name, "niks3_token": {"ok": false, "error": "not-configured"}}));
    }
    let config = &settings[forge.settings_key()];
    let repository = repository(config, forge).ok_or("Missing worker pipeline project")?;
    let root = state_directory(config).ok_or("Missing worker lease state directory")?;
    let dir = worker_lease_dir(root, suffix).map_err(|_| format!("no worker {name}"))?;
    let guard = File::open(dir.join("lock")).map_err(|_| format!("no worker {name}"))?;
    lock(&guard)?;
    let lease = read_lease(&dir).map_err(|error| error.to_string())?;
    if lease.repository != repository {
        return Err("Worker lease belongs to a different repository".into());
    }
    if !force && owner != Some(lease.owner.as_str()) {
        return Err("Worker lease belongs to a different operator".into());
    }
    if lease.state != LeaseState::Ready || now() >= lease.expires_at {
        return Err(format!("{name} is not running"));
    }
    let token = super::niks3::mint(cfg, &name, now() as i64, lease.expires_at as i64)?;
    Ok(json!({"name": name, "niks3_token": {
        "ok": true, "expires_at": lease.expires_at,
        "server_url": super::openstack::setting(cfg, "serverUrl")?, "token": token,
    }}))
}

pub(super) fn claim(
    settings: &Value,
    id: &str,
    oidc_token: &str,
    profile: &str,
    architecture: &str,
    capabilities: &[String],
    disk: Option<Disk>,
) -> Result<Value, String> {
    let (forge, id) = agent_lease(id);
    let config = &settings[forge.settings_key()];
    let repository = repository(config, forge).ok_or("Missing worker pipeline project")?;
    let root = state_directory(config).ok_or("Missing worker lease state directory")?;
    let (run_id, job_id) = match forge {
        Forge::GitHub => (
            super::github_oidc::verify(
                oidc_token,
                &repository,
                config["repositoryId"]
                    .as_str()
                    .ok_or("Missing GitHub repository ID")?,
            )?,
            None,
        ),
        Forge::GitLab => super::github_oidc::verify_gitlab(oidc_token, config)?,
    };
    if !config["meshProfiles"][profile].is_null()
        && !capabilities
            .iter()
            .any(|capability| capability == "mesh-v1")
    {
        return Err("Pipeline agent does not support mesh enrollment".into());
    }
    let dir = lease_dir(root, id)?;
    let request = ClaimRequest {
        run_id,
        job_id,
        repository: &repository,
        profile,
        architecture,
        capabilities,
        disk,
    };
    claim_lease(&dir, &request, |lease| {
        mesh_assignment(settings, config, forge, lease, None)
    })
}

struct ClaimRequest<'a> {
    run_id: u64,
    job_id: Option<u64>,
    repository: &'a str,
    profile: &'a str,
    architecture: &'a str,
    capabilities: &'a [String],
    disk: Option<Disk>,
}

fn claim_expired(lease: &Lease) -> bool {
    lease
        .claiming
        .as_ref()
        .is_none_or(|claiming| now() >= claiming.until)
}

/// Leave the claiming state, back to `state`.
fn end_claiming(lease: &mut Lease, state: LeaseState) {
    lease.claiming = None;
    lease.state = state;
}

/// Claim a queued lease. The lease lock is held only to move the lease into
/// the claiming state and to commit the result; `mint` (network calls to the
/// overlay providers) runs without it, so heartbeats and status requests for
/// the lease do not stall behind slow overlay APIs.
fn claim_lease(
    dir: &Path,
    request: &ClaimRequest<'_>,
    mint: impl FnOnce(&Lease) -> Result<Option<Value>, String>,
) -> Result<Value, String> {
    let guard = File::open(dir.join("lock")).map_err(|error| error.to_string())?;
    lock(&guard)?;
    let mut lease = read_lease(dir).map_err(|error| error.to_string())?;
    // A claim past its deadline died: the lease is claimable again.
    if lease.state == LeaseState::Claiming && claim_expired(&lease) {
        end_claiming(&mut lease, LeaseState::Queued);
    }
    if lease.run_id != Some(request.run_id)
        || lease.repository != request.repository
        || lease.profile != request.profile
        || !matches!(
            (request.profile, request.architecture),
            ("linux-arm64", "aarch64")
                | (
                    "linux-x64" | "gl-linux-x64" | "gl-linux-x64-lease",
                    "x86_64"
                )
        )
        || lease.state != LeaseState::Queued
        || now() >= lease.expires_at
    {
        return Err("Pipeline job cannot claim the lease".into());
    }
    let attempt = random_hex::<16>()?;
    lease.state = LeaseState::Claiming;
    lease.claiming = Some(Claiming {
        attempt: attempt.clone(),
        until: now() + CLAIM_TIMEOUT,
    });
    write_lease(dir, &lease).map_err(|error| error.to_string())?;
    unlock(guard);

    // Mint the mesh keys before recording the claim: a lease saved as
    // claimed whose assignment never reached the runner could not be
    // claimed again and idled until it expired.
    let mesh = mint(&lease);

    let guard = File::open(dir.join("lock")).map_err(|error| error.to_string())?;
    lock(&guard)?;
    let mut lease = read_lease(dir).map_err(|error| error.to_string())?;
    if lease.state != LeaseState::Claiming
        || lease
            .claiming
            .as_ref()
            .is_none_or(|claiming| claiming.attempt != attempt)
    {
        // Cancelled, ended or reclaimed after our deadline: not ours to
        // change. The minted keys are short-lived and go unused.
        return Err("Lease changed during the claim".into());
    }
    let mesh = match mesh {
        Ok(mesh) if now() < lease.expires_at => mesh,
        outcome => {
            end_claiming(&mut lease, LeaseState::Queued);
            write_lease(dir, &lease).map_err(|error| error.to_string())?;
            return Err(outcome.err().unwrap_or_else(|| "Lease has ended".into()));
        }
    };
    let token = random_hex::<32>()?;
    let hash = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
    lease.token_hash = Some(STANDARD.encode(hash.as_ref()));
    end_claiming(&mut lease, LeaseState::Claimed);
    lease.job_id = request.job_id;
    lease.kvm = request.capabilities.iter().any(|c| c == "kvm");
    lease.disk = request.disk.filter(|disk| disk.total_bytes != 0);
    lease.mesh_setup_supported = request.capabilities.iter().any(|c| c == "mesh-setup-v1");
    let mut assignment = json!({
        "token": token, "expires_at": lease.expires_at, "public_key": lease.public_key,
    });
    if let Some(mesh) = mesh {
        assignment["mesh"] = mesh;
    }
    write_lease(dir, &lease).map_err(|error| error.to_string())?;
    Ok(assignment)
}

fn mesh_profile<'a>(config: &'a Value, profile: &str, provider: &str) -> &'a Value {
    let on_demand = &config["meshOnDemand"][profile][provider];
    if on_demand.is_null() {
        &config["meshProfiles"][profile][provider]
    } else {
        on_demand
    }
}

fn mesh_allowed(config: &Value, profile: &str, provider: &str) -> bool {
    match provider {
        "tailscale" => mesh_profile(config, profile, provider).as_bool() == Some(true),
        "netbird" => mesh_profile(config, profile, provider).is_object(),
        _ => false,
    }
}

fn mesh_assignment(
    settings: &Value,
    config: &Value,
    forge: Forge,
    lease: &Lease,
    only: Option<&str>,
) -> Result<Option<Value>, String> {
    let mesh = &config["meshProfiles"][&lease.profile];
    if mesh.is_null() && only.is_none() {
        return Ok(None);
    }
    let ttl = MESH_KEY_TTL.min(lease.expires_at.saturating_sub(now()));
    if ttl == 0 {
        return Err("Lease has ended".into());
    }
    let name = format!(
        "{}{}",
        forge.prefix(),
        lease.worker_suffix.as_deref().unwrap_or(&lease.id)
    );
    let mut assignment = json!({"hostname": name});
    let netbird_config = if only == Some("netbird") {
        mesh_profile(config, &lease.profile, "netbird")
    } else {
        &mesh["netbird"]
    };
    let netbird = if netbird_config.is_null() || only == Some("tailscale") {
        false
    } else {
        let config = netbird_config;
        let management_url = setting(config, "managementUrl")?;
        if !management_url.starts_with("https://") {
            return Err("NetBird management URL must use HTTPS".into());
        }
        let group = setting(config, "group")?;
        let client = NetBird::from_settings(settings);
        let key = client
            .group(group)
            .and_then(|group| {
                client.create_ephemeral_key(&name, &[setting(&group, "id")?.to_owned()], ttl)
            })
            .and_then(|key| Ok(setting(&key, "key")?.to_owned()));
        match key {
            Ok(key) => {
                assignment["netbird"] = json!({"management_url": management_url, "key": key});
                true
            }
            // Asked for by name, or by the profile alone: nothing to fall
            // back to.
            Err(error) if only.is_some() || mesh["tailscale"].as_bool() != Some(true) => {
                return Err(error);
            }
            Err(error) => {
                eprintln!("warning: {name} does not join NetBird: {error}");
                false
            }
        }
    };
    if only == Some("tailscale") || (only.is_none() && mesh["tailscale"].as_bool() == Some(true)) {
        let tailscale = (|| {
            let mut client = Tailscale::from_settings(&settings["tailscale"])?;
            let key = client.create_ephemeral_key(&name, ttl)?;
            Ok::<_, String>(json!({"key": setting(&key, "key")?}))
        })();
        match tailscale {
            Ok(key) => assignment["tailscale"] = key,
            Err(error) if netbird => {
                eprintln!("warning: {name} does not join Tailscale: {error}");
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Some(assignment))
}

/// Rows of the CI leases of every forge. A forge whose leases cannot be read
/// keeps showing its last successful rows, marked `"stale": true`, so its
/// workers do not vanish from the list; the error is logged.
pub(super) fn inventory(settings: &Value) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    for forge in Forge::ALL {
        match provider_inventory(settings, forge) {
            Ok(live) => {
                store_inventory(settings, forge, &live);
                rows.extend(live);
            }
            Err(error) => {
                eprintln!("List {} worker leases: {error}", forge.key());
                rows.extend(cached_inventory(settings, forge));
            }
        }
    }
    Ok(rows)
}

/// Next to the inventory snapshots when the controller keeps those, else in
/// the lease state directory.
fn inventory_cache(settings: &Value, forge: Forge) -> Option<PathBuf> {
    let name = format!("lease-rows-{}.json", forge.key());
    let state = state_directory(&settings[forge.settings_key()])?;
    let base = super::inventory_cache::directory().unwrap_or_else(|| state.to_path_buf());
    Some(base.join(name))
}

/// Remember the rows of a successful listing. Best effort: a cache that
/// cannot be written only loses the fallback.
fn store_inventory(settings: &Value, forge: Forge, rows: &[Value]) {
    let Some(path) = inventory_cache(settings, forge) else {
        return;
    };
    let Ok(data) = serde_json::to_vec(rows) else {
        return;
    };
    if fs::read(&path).is_ok_and(|current| current == data) {
        return;
    }
    let pending = path.with_extension("pending");
    let written = fs::write(&pending, &data).and_then(|()| fs::rename(&pending, &path));
    if let Err(error) = written {
        eprintln!("Cache {} worker lease rows: {error}", forge.key());
        let _ = fs::remove_file(pending);
    }
}

fn cached_inventory(settings: &Value, forge: Forge) -> Vec<Value> {
    let rows: Vec<Value> = inventory_cache(settings, forge)
        .and_then(|path| fs::read(path).ok())
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default();
    rows.into_iter()
        .filter(|row| row["expires_at"].as_u64().is_some_and(|at| at > now()))
        .map(|mut row| {
            row["stale"] = json!(true);
            row
        })
        .collect()
}

fn provider_inventory(settings: &Value, forge: Forge) -> Result<Vec<Value>, String> {
    let config = &settings[forge.settings_key()];
    let Some(root) = state_directory(config) else {
        return Ok(Vec::new());
    };
    let repository = repository(config, forge);
    Ok(directories(root)?
        .into_iter()
        .filter_map(|dir| read_lease(&dir).ok())
        .filter(|lease| {
            Some(lease.repository.as_str()) == repository.as_deref()
                && lease.expires_at > now()
                && matches!(lease.state, LeaseState::Queued | LeaseState::Claiming | LeaseState::Claimed | LeaseState::Ready | LeaseState::Cancelling)
        })
        .map(|lease| {
            let name = format!("{}{}", forge.prefix(), lease.worker_suffix.as_deref().unwrap_or(&lease.id));
            let ready = lease.state == LeaseState::Ready;
            let row = json!({
                "name": name,
                "ip": ready.then_some(&name),
                "provider": forge.key(),
                "kind": "adhoc",
                "profile": forge.profiles().iter().find(|profile| profile.runner == lease.profile).map(|profile| profile.name),
                "status": match lease.state {
                    LeaseState::Ready => "ACTIVE",
                    LeaseState::Cancelling => "DELETING",
                    _ => "BUILD",
                },
                "user": lease.endpoint.as_ref().map_or(crate::worker_user::WORKER_USER, Endpoint::login_user),
                "login_user": lease.endpoint.as_ref().map_or(crate::worker_user::WORKER_USER, Endpoint::login_user),
                "owner": lease.owner,
                "topic": lease.topic,
                "host_key": lease.endpoint.as_ref().map(|endpoint| &endpoint.host_key),
                "github_port": lease.endpoint.as_ref().map(|endpoint| endpoint.port),
                "expires_at": lease.expires_at,
                "created_at": jiff::Timestamp::from_second(lease.created_at as i64).ok().map(|time| time.to_string()),
                "kvm": lease.kvm,
                "run_id": lease.run_id,
                "job_id": lease.job_id,
            });
            with_provider_links(with_creator(row, &lease.creator), forge, config)
        })
        .collect())
}

pub(super) fn add_disk_observations(settings: &Value, rows: &mut [Value]) {
    for forge in Forge::ALL {
        add_provider_disk_observations(settings, forge, rows);
    }
}

fn add_provider_disk_observations(settings: &Value, forge: Forge, rows: &mut [Value]) {
    let config = &settings[forge.settings_key()];
    let repository = repository(config, forge);
    let Some(root) = state_directory(config) else {
        return;
    };
    let Ok(dirs) = directories(root) else {
        return;
    };
    let mut latest = std::collections::BTreeMap::new();
    for lease in dirs.into_iter().filter_map(|dir| read_lease(&dir).ok()) {
        if Some(lease.repository.as_str()) != repository.as_deref() {
            continue;
        }
        if let Some(disk) = lease.disk {
            let entry = latest
                .entry(lease.profile)
                .or_insert((lease.created_at, disk));
            if lease.created_at > entry.0 {
                *entry = (lease.created_at, disk);
            }
        }
    }
    for row in rows {
        let Some(profile) = row["name"]
            .as_str()
            .and_then(crate::github_profiles::from_name)
        else {
            continue;
        };
        if row["provider"] == forge.key()
            && let Some((_, disk)) = latest.get(profile.runner)
        {
            row["disk_total_bytes"] = json!(disk.total_bytes);
        }
    }
}

fn directories(root: &Path) -> Result<Vec<PathBuf>, String> {
    match fs::read_dir(root) {
        Ok(entries) => Ok(entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|id| lease_dir(root, id).ok())
            })
            .collect()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn agent_update(
    settings: &Value,
    id: &str,
    token: &str,
    endpoint: Option<Endpoint>,
    mesh_result: Option<MeshResult>,
) -> Result<Option<Value>, String> {
    if token.len() != 64 {
        return Err("Invalid lease credential".into());
    }
    let (forge, id) = agent_lease(id);
    let config = &settings[forge.settings_key()];
    let root = state_directory(config).ok_or("Missing worker lease state directory")?;
    let dir = lease_dir(root, id)?;
    let guard = File::open(dir.join("lock")).map_err(|error| error.to_string())?;
    lock(&guard)?;
    let mut lease = read_lease(&dir).map_err(|error| error.to_string())?;
    if repository(config, forge).as_deref() != Some(lease.repository.as_str()) {
        return Err("Invalid lease credential".into());
    }
    let hash = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
    let expected = lease
        .token_hash
        .as_deref()
        .ok_or("Invalid lease credential")?;
    let expected = STANDARD
        .decode(expected)
        .map_err(|_| "Invalid lease credential")?;
    // Verify the hash without comparing secret-derived strings byte by byte.
    #[allow(deprecated)]
    ring::constant_time::verify_slices_are_equal(hash.as_ref(), &expected)
        .map_err(|_| "Invalid lease credential")?;
    if now() >= lease.expires_at || !matches!(lease.state, LeaseState::Claimed | LeaseState::Ready)
    {
        return Err("Lease has ended".into());
    }
    if let Some(endpoint) = endpoint {
        if endpoint.port < 1024
            || !super::worker_ssh::valid_public_key(&endpoint.host_key)
            || !endpoint.host_key.starts_with("ssh-ed25519 ")
            || endpoint
                .user
                .as_deref()
                .is_some_and(|user| !valid_user(user))
        {
            return Err("Invalid SSH endpoint".into());
        }
        lease.endpoint = Some(endpoint);
        lease.state = LeaseState::Ready;
        write_lease(&dir, &lease).map_err(|error| error.to_string())?;
        return Ok(None);
    }
    let Some(job) = &mut lease.mesh_setup else {
        return Ok(None);
    };
    if let Some(result) = mesh_result
        && job.id == result.id
        && job.dispatched
        && job.result.is_none()
    {
        job.result = Some(result);
        write_lease(&dir, &lease).map_err(|error| error.to_string())?;
        return Ok(None);
    }
    if job.dispatched || now().saturating_sub(job.requested_at) >= MESH_SETUP_TIMEOUT {
        return Ok(None);
    }
    job.dispatched = true;
    let (id, provider) = (job.id.clone(), job.provider.clone());
    write_lease(&dir, &lease).map_err(|error| error.to_string())?;
    if mesh_allowed(config, &lease.profile, &provider)
        && let Ok(Some(mesh)) = mesh_assignment(settings, config, forge, &lease, Some(&provider))
    {
        return Ok(Some(json!({"id": id, "provider": provider, "mesh": mesh})));
    }
    if let Some(job) = &mut lease.mesh_setup {
        job.result = Some(MeshResult { id, port: None });
    }
    write_lease(&dir, &lease).map_err(|error| error.to_string())?;
    Ok(None)
}

fn agent_lease(id: &str) -> (Forge, &str) {
    match id.strip_prefix(Forge::GitLab.prefix()) {
        Some(id) => (Forge::GitLab, id),
        None => (Forge::GitHub, id),
    }
}

fn state_directory(config: &Value) -> Option<&Path> {
    config["stateDirectory"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
}

fn public_lease(mut lease: Lease) -> Value {
    // Claiming is internal: clients see a queued lease until it is claimed.
    if lease.state == LeaseState::Claiming {
        lease.state = LeaseState::Queued;
    }
    lease.claiming = None;
    lease.token_hash = None;
    lease.mesh_setup = None;
    let creator = std::mem::take(&mut lease.creator);
    with_creator(json!(lease), &creator)
}

fn with_creator(mut row: Value, creator: &Map<String, Value>) -> Value {
    for key in metadata::CREATOR_KEYS {
        if key != "topic"
            && let Some(value) = creator.get(key)
        {
            row[key] = value.clone();
        }
    }
    row
}

fn with_provider_links(mut row: Value, forge: Forge, config: &Value) -> Value {
    let Some(run) = row["run_id"].as_u64() else {
        return row;
    };
    let job = row["job_id"].as_u64();
    match forge {
        Forge::GitHub => {
            if let Some(repository) = config["repository"].as_str() {
                let run_url = format!("https://github.com/{repository}/actions/runs/{run}");
                if let Some(job) = job {
                    row["job_url"] = json!(format!("{run_url}/job/{job}"));
                }
                row["run_url"] = json!(run_url);
            }
        }
        Forge::GitLab => {
            if let (Some(instance), Some(project)) =
                (config["instance"].as_str(), config["project"].as_str())
            {
                let base = format!("{instance}/{project}/-");
                row["run_url"] = json!(format!("{base}/pipelines/{run}"));
                if let Some(job) = job {
                    row["job_url"] = json!(format!("{base}/jobs/{job}"));
                }
            }
        }
    }
    row
}

fn random_hex<const N: usize>() -> Result<String, String> {
    let mut random = [0u8; N];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut random))
        .map_err(|error| error.to_string())?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn lock(file: &File) -> Result<(), String> {
    // SAFETY: flock borrows a live descriptor; closing it releases the lock.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().to_string())
    }
}

/// Release the lease lock before the descriptor closes. Closing alone is not
/// enough: a child forked at that moment (any subprocess the controller
/// starts) shares the descriptor until it execs, and keeps the lock held.
fn unlock(file: File) {
    // SAFETY: flock borrows a live descriptor.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
}

fn lease_dir(root: &Path, id: &str) -> Result<PathBuf, String> {
    if id.len() != 32 || !valid_worker_suffix(id) {
        return Err("Invalid worker lease ID".into());
    }
    Ok(root.join(id))
}

fn worker_lease_dir(root: &Path, suffix: &str) -> Result<PathBuf, String> {
    if suffix.len() != WORKER_SUFFIX_BYTES * 2 || !valid_worker_suffix(suffix) {
        return lease_dir(root, suffix);
    }
    let target =
        fs::read_link(root.join("names").join(suffix)).map_err(|error| error.to_string())?;
    let id = target
        .strip_prefix("..")
        .ok()
        .and_then(Path::to_str)
        .ok_or("Invalid worker lease alias")?;
    lease_dir(root, id)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn create(root: &Path, backend: &impl Runs, mut lease: Lease) -> Result<Value, String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .map_err(|error| error.to_string())?;
    let dir = lease_dir(root, &lease.id)?;
    DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|error| error.to_string())?;
    let names = root.join("names");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&names)
        .map_err(|error| error.to_string())?;
    loop {
        let suffix = random_hex::<WORKER_SUFFIX_BYTES>()?;
        // A symlink reserves the name atomically and records the assignment
        // ID without requiring a network lookup or a scan of past leases.
        match symlink(Path::new("..").join(&lease.id), names.join(&suffix)) {
            Ok(()) => {
                lease.worker_suffix = Some(suffix);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    let guard = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("lock"))
        .map_err(|error| error.to_string())?;
    lock(&guard)?;
    write_lease(&dir, &lease).map_err(|error| error.to_string())?;

    match backend.dispatch(&lease.id, &lease.profile) {
        Ok(run_id) => {
            lease.run_id = Some(run_id);
            lease.state = LeaseState::Queued;
            if let Err(error) = write_lease(&dir, &lease) {
                return Err(format!(
                    "Save pipeline run {run_id} for lease {}: {error}",
                    lease.id
                ));
            }
        }
        Err(error) => {
            // A lost HTTP response can hide a successful dispatch. Do not
            // automatically submit another run for this lease.
            lease.state = LeaseState::DispatchUnknown;
            write_lease(&dir, &lease).map_err(|error| error.to_string())?;
            return Err(format!("Dispatch lease {}: {error}", lease.id));
        }
    }
    Ok(public_lease(lease))
}

/// Brings the lease up to date with the provider's run. The lock is held
/// only while the lease file changes, never across a provider call (they can
/// take half a minute and would stall heartbeats and readiness probes), so
/// `lease` is read again once the status is in.
fn reconcile(
    dir: &Path,
    lease: &mut Lease,
    backend: &impl Runs,
    cancel: bool,
    guard: File,
) -> Result<(), String> {
    if lease.state == LeaseState::Ended {
        return Ok(());
    }
    let run_id = lease.run_id.ok_or("Pipeline run ID is unknown")?;
    unlock(guard);
    let workflow = backend.status(run_id);
    let guard = File::open(dir.join("lock")).map_err(|error| error.to_string())?;
    lock(&guard)?;
    *lease = read_lease(dir).map_err(|error| error.to_string())?;
    if lease.state == LeaseState::Ended {
        return Ok(());
    }
    let cancel = cancel || lease.state == LeaseState::Cancelling || now() >= lease.expires_at;
    if !cancel && workflow.is_err() {
        return workflow.map(|_| ());
    }
    let changed = match workflow {
        Ok(workflow) if lease.workflow.as_ref() != Some(&workflow) => {
            lease.workflow = Some(workflow);
            true
        }
        _ => false,
    };
    if lease
        .workflow
        .as_ref()
        .is_some_and(|workflow| workflow.status == "completed")
    {
        lease.state = LeaseState::Ended;
    } else if cancel {
        lease.state = LeaseState::Cancelling;
        write_lease(dir, lease).map_err(|error| error.to_string())?;
        unlock(guard);
        return backend.cancel(run_id);
    } else if !changed {
        return Ok(());
    }
    write_lease(dir, lease).map_err(|error| error.to_string())
}

fn read_lease(dir: &Path) -> io::Result<Lease> {
    serde_json::from_reader(File::open(dir.join("lease.json"))?).map_err(io::Error::other)
}

fn write_lease(dir: &Path, lease: &Lease) -> io::Result<()> {
    let pending = dir.join("lease.pending");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&pending)?;
    serde_json::to_writer(&mut file, lease)?;
    file.sync_all()?;
    fs::rename(pending, dir.join("lease.json"))?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod mesh_setup_tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn mesh_setup_is_profile_and_provider_specific() {
        let config = json!({
            "meshOnDemand": {"linux-x64": {"tailscale": true}},
            "meshProfiles": {"linux-x64": {"netbird": {"group": "workers"}}},
        });
        assert!(mesh_allowed(&config, "linux-x64", "tailscale"));
        assert!(mesh_allowed(&config, "linux-x64", "netbird"));
        assert!(!mesh_allowed(&config, "linux-arm64", "tailscale"));
        assert!(!mesh_allowed(&config, "linux-x64", "other"));
        assert!(config["meshProfiles"]["linux-x64"]["tailscale"].is_null());
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rworker-claim-{name}-{}-{}",
            std::process::id(),
            random_hex::<4>().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("lock"), "").unwrap();
        write_lease(&dir, &queued_lease()).unwrap();
        dir
    }

    /// A lease waiting for its job, for the project `example/project`.
    pub(super) fn queued_lease() -> Lease {
        Lease {
            id: "0".repeat(32),
            worker_suffix: None,
            repository: "example/project".into(),
            profile: "linux-x64".into(),
            expires_at: now() + 600,
            run_id: Some(42),
            job_id: None,
            state: LeaseState::Queued,
            token_hash: None,
            public_key: "key".into(),
            endpoint: None,
            kvm: false,
            created_at: now(),
            owner: String::new(),
            topic: String::new(),
            creator: Map::new(),
            archive_logs: false,
            workflow: None,
            disk: None,
            mesh_setup_supported: false,
            mesh_setup: None,
            claiming: None,
        }
    }

    fn request(capabilities: &[String]) -> ClaimRequest<'_> {
        ClaimRequest {
            run_id: 42,
            job_id: None,
            repository: "example/project",
            profile: "linux-x64",
            architecture: "x86_64",
            capabilities,
            disk: None,
        }
    }

    #[test]
    fn claim_commits_after_minting_without_the_lock() {
        let dir = test_dir("commit");
        let result = claim_lease(&dir, &request(&[]), |lease| {
            // The lock is free and the lease is in the claiming state.
            let guard = File::open(dir.join("lock")).unwrap();
            // SAFETY: non-blocking flock on a live descriptor.
            let free =
                unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
            assert!(free, "lease lock held while minting");
            assert!(lease.state == LeaseState::Claiming);
            Ok(Some(json!({"hostname": "x"})))
        })
        .unwrap();
        assert_eq!(result["mesh"]["hostname"], "x");
        let lease = read_lease(&dir).unwrap();
        assert!(lease.state == LeaseState::Claimed && lease.claiming.is_none());
        assert!(lease.token_hash.is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_claim_does_not_mint_twice() {
        let dir = test_dir("double");
        let second = RefCell::new(None);
        claim_lease(&dir, &request(&[]), |_| {
            *second.borrow_mut() = Some(claim_lease(&dir, &request(&[]), |_| {
                panic!("second claim minted keys")
            }));
            Ok(None)
        })
        .unwrap();
        assert!(second.into_inner().unwrap().is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_mint_rolls_back_to_queued() {
        let dir = test_dir("rollback");
        assert!(claim_lease(&dir, &request(&[]), |_| Err("overlay down".into())).is_err());
        let lease = read_lease(&dir).unwrap();
        assert!(lease.state == LeaseState::Queued && lease.claiming.is_none());
        assert!(claim_lease(&dir, &request(&[]), |_| Ok(None)).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn claim_yields_to_a_cancellation_during_minting() {
        let dir = test_dir("cancel");
        let result = claim_lease(&dir, &request(&[]), |_| {
            let mut lease = read_lease(&dir).unwrap();
            lease.state = LeaseState::Cancelling;
            write_lease(&dir, &lease).unwrap();
            Ok(None)
        });
        assert!(result.is_err());
        let lease = read_lease(&dir).unwrap();
        assert!(lease.state == LeaseState::Cancelling && lease.token_hash.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_claiming_state_is_recoverable() {
        let dir = test_dir("stale");
        let mut lease = read_lease(&dir).unwrap();
        lease.state = LeaseState::Claiming;
        lease.claiming = Some(Claiming {
            attempt: "old".into(),
            until: now() - 1,
        });
        write_lease(&dir, &lease).unwrap();
        assert!(claim_lease(&dir, &request(&[]), |_| Ok(None)).is_ok());
        assert!(read_lease(&dir).unwrap().state == LeaseState::Claimed);

        // A live claiming state refuses a second claim.
        let mut lease = read_lease(&dir).unwrap();
        lease.state = LeaseState::Claiming;
        lease.claiming = Some(Claiming {
            attempt: "live".into(),
            until: now() + 60,
        });
        write_lease(&dir, &lease).unwrap();
        assert!(claim_lease(&dir, &request(&[]), |_| Ok(None)).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_listing_serves_the_last_rows_as_stale() {
        let dir = std::env::temp_dir().join(format!(
            "rworker-inventory-{}-{}",
            std::process::id(),
            random_hex::<4>().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let settings = json!({"githubActions": {"stateDirectory": dir}});
        let rows = [
            json!({"name": "gha-live", "expires_at": now() + 600}),
            json!({"name": "gha-gone", "expires_at": now() - 1}),
        ];
        assert!(cached_inventory(&settings, Forge::GitHub).is_empty());
        store_inventory(&settings, Forge::GitHub, &rows);
        let cached = cached_inventory(&settings, Forge::GitHub);
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0]["name"], "gha-live");
        assert_eq!(cached[0]["stale"], true);

        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod lease_flow_tests {
    use std::cell::{Cell, RefCell};

    use super::mesh_setup_tests::queued_lease;
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const HOST_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB";

    /// A state directory holding one lease.
    struct Fixture {
        root: PathBuf,
        id: String,
    }

    impl Fixture {
        fn new(edit: impl FnOnce(&mut Lease)) -> Self {
            let root = std::env::temp_dir().join(format!(
                "rworker-leases-{}-{}",
                std::process::id(),
                random_hex::<4>().unwrap()
            ));
            let mut lease = queued_lease();
            edit(&mut lease);
            let dir = root.join(&lease.id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("lock"), "").unwrap();
            write_lease(&dir, &lease).unwrap();
            Self { root, id: lease.id }
        }

        /// A lease that was claimed, holding `TOKEN`'s credential.
        fn claimed() -> Self {
            Self::new(|lease| {
                lease.state = LeaseState::Claimed;
                lease.token_hash = Some(hash(TOKEN));
            })
        }

        fn dir(&self) -> PathBuf {
            self.root.join(&self.id)
        }

        fn lease(&self) -> Lease {
            read_lease(&self.dir()).unwrap()
        }

        fn settings(&self) -> Value {
            json!({"githubActions": {
                "repository": "example/project",
                "stateDirectory": self.root,
            }})
        }

        fn update(
            &self,
            token: &str,
            endpoint: Option<Endpoint>,
            result: Option<MeshResult>,
        ) -> Result<Option<Value>, String> {
            agent_update(&self.settings(), &self.id, token, endpoint, result)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn hash(token: &str) -> String {
        STANDARD.encode(ring::digest::digest(
            &ring::digest::SHA256,
            token.as_bytes(),
        ))
    }

    fn endpoint(port: u16, host_key: &str, user: Option<&str>) -> Endpoint {
        Endpoint {
            port,
            host_key: host_key.into(),
            user: user.map(str::to_owned),
        }
    }

    fn job(id: &str, requested_ago: u64, dispatched: bool) -> MeshSetup {
        MeshSetup {
            id: id.into(),
            provider: "tailscale".into(),
            requested_at: now() - requested_ago,
            dispatched,
            result: None,
        }
    }

    // agent_update

    #[test]
    fn an_agent_needs_the_credential_of_its_lease() {
        let fixture = Fixture::claimed();
        let invalid = Err("Invalid lease credential".to_owned());
        assert_eq!(fixture.update("short", None, None), invalid);
        assert_eq!(fixture.update(&"f".repeat(64), None, None), invalid);
        assert_eq!(fixture.update(TOKEN, None, None), Ok(None));

        // The same credential does not open another project's lease.
        let mut settings = fixture.settings();
        settings["githubActions"]["repository"] = json!("example/other");
        assert_eq!(
            agent_update(&settings, &fixture.id, TOKEN, None, None),
            invalid
        );
    }

    #[test]
    fn an_unclaimed_lease_has_no_credential() {
        let fixture = Fixture::new(|_| {});
        assert_eq!(
            fixture.update(TOKEN, None, None),
            Err("Invalid lease credential".into())
        );
    }

    #[test]
    fn an_ended_or_expired_lease_takes_no_updates() {
        let ended = Fixture::new(|lease| {
            lease.state = LeaseState::Ended;
            lease.token_hash = Some(hash(TOKEN));
        });
        let ended_error = ended.update(TOKEN, None, None);
        let expired = Fixture::new(|lease| {
            lease.state = LeaseState::Claimed;
            lease.token_hash = Some(hash(TOKEN));
            lease.expires_at = now() - 1;
        });
        let expired_error = expired.update(TOKEN, None, None);
        assert_eq!(ended_error, Err("Lease has ended".into()));
        assert_eq!(expired_error, Err("Lease has ended".into()));
    }

    #[test]
    fn the_runner_reports_its_ssh_endpoint() {
        let fixture = Fixture::claimed();
        let reported = endpoint(2222, HOST_KEY, Some("runner"));
        assert_eq!(fixture.update(TOKEN, Some(reported), None), Ok(None));
        let lease = fixture.lease();
        assert!(lease.state == LeaseState::Ready);
        let stored = lease.endpoint.unwrap();
        assert_eq!(stored.port, 2222);
        assert_eq!(stored.host_key, HOST_KEY);
        assert_eq!(stored.login_user(), "runner");

        // A runner that reports again stays ready.
        let again = endpoint(2223, HOST_KEY, None);
        assert_eq!(fixture.update(TOKEN, Some(again), None), Ok(None));
        assert!(fixture.lease().state == LeaseState::Ready);
    }

    #[test]
    fn an_invalid_endpoint_is_refused_and_changes_nothing() {
        let fixture = Fixture::claimed();
        let rsa = "ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB";
        for bad in [
            endpoint(80, HOST_KEY, None),
            endpoint(2222, rsa, None),
            endpoint(2222, "not a key", None),
            endpoint(2222, HOST_KEY, Some("Root")),
            endpoint(2222, HOST_KEY, Some("")),
        ] {
            assert_eq!(
                fixture.update(TOKEN, Some(bad), None),
                Err("Invalid SSH endpoint".into())
            );
        }
        let lease = fixture.lease();
        assert!(lease.state == LeaseState::Claimed && lease.endpoint.is_none());
    }

    #[test]
    fn a_mesh_setup_request_is_dispatched_once() {
        let fixture = Fixture::new(|lease| {
            lease.state = LeaseState::Ready;
            lease.token_hash = Some(hash(TOKEN));
            lease.mesh_setup = Some(job("job-1", 5, false));
        });
        // Neither overlay is configured for the profile: the runner is told
        // nothing, and the request is answered as failed (no port).
        assert_eq!(fixture.update(TOKEN, None, None), Ok(None));
        let setup = fixture.lease().mesh_setup.unwrap();
        assert!(setup.dispatched);
        let result = setup.result.unwrap();
        assert_eq!((result.id.as_str(), result.port), ("job-1", None));
        // Polling again does not dispatch it again.
        assert_eq!(fixture.update(TOKEN, None, None), Ok(None));
    }

    #[test]
    fn a_stale_mesh_setup_request_is_not_dispatched() {
        let fixture = Fixture::new(|lease| {
            lease.state = LeaseState::Ready;
            lease.token_hash = Some(hash(TOKEN));
            lease.mesh_setup = Some(job("job-1", MESH_SETUP_TIMEOUT, false));
        });
        assert_eq!(fixture.update(TOKEN, None, None), Ok(None));
        let setup = fixture.lease().mesh_setup.unwrap();
        assert!(!setup.dispatched && setup.result.is_none());
    }

    #[test]
    fn the_runner_reports_the_mesh_setup_result_once() {
        let fixture = Fixture::new(|lease| {
            lease.state = LeaseState::Ready;
            lease.token_hash = Some(hash(TOKEN));
            lease.mesh_setup = Some(job("job-1", 5, true));
        });
        let result = |id: &str, port| {
            Some(MeshResult {
                id: id.into(),
                port,
            })
        };
        // Another request's result is not this one's.
        assert_eq!(
            fixture.update(TOKEN, None, result("job-2", Some(1))),
            Ok(None)
        );
        assert!(fixture.lease().mesh_setup.unwrap().result.is_none());
        assert_eq!(
            fixture.update(TOKEN, None, result("job-1", Some(4000))),
            Ok(None)
        );
        assert_eq!(
            fixture.update(TOKEN, None, result("job-1", Some(5000))),
            Ok(None)
        );
        let stored = fixture.lease().mesh_setup.unwrap().result.unwrap();
        assert_eq!(stored.port, Some(4000));
    }

    // claim

    fn claim_request(capabilities: &[String]) -> ClaimRequest<'_> {
        ClaimRequest {
            run_id: 42,
            job_id: Some(7),
            repository: "example/project",
            profile: "linux-x64",
            architecture: "x86_64",
            capabilities,
            disk: Some(Disk { total_bytes: 100 }),
        }
    }

    #[test]
    fn a_claim_records_the_job_and_its_capabilities() {
        let fixture = Fixture::new(|_| {});
        let capabilities = ["kvm".to_owned(), "mesh-setup-v1".to_owned()];
        let assignment =
            claim_lease(&fixture.dir(), &claim_request(&capabilities), |_| Ok(None)).unwrap();
        let token = assignment["token"].as_str().unwrap().to_owned();
        assert_eq!(token.len(), 64);
        assert_eq!(assignment["public_key"], "key");
        assert!(assignment["mesh"].is_null());
        let lease = fixture.lease();
        assert!(lease.state == LeaseState::Claimed);
        assert_eq!(lease.job_id, Some(7));
        assert!(lease.kvm && lease.mesh_setup_supported);
        assert_eq!(lease.disk.map(|disk| disk.total_bytes), Some(100));
        // Only the hash is stored, and it is the one the agent proves.
        assert_eq!(lease.token_hash, Some(hash(&token)));
        assert_eq!(
            fixture.update(&token, Some(endpoint(2222, HOST_KEY, None)), None),
            Ok(None)
        );
    }

    #[test]
    fn an_empty_disk_report_is_not_recorded() {
        let fixture = Fixture::new(|_| {});
        let mut request = claim_request(&[]);
        request.disk = Some(Disk { total_bytes: 0 });
        claim_lease(&fixture.dir(), &request, |_| Ok(None)).unwrap();
        assert!(fixture.lease().disk.is_none());
    }

    #[test]
    fn only_the_leased_job_can_claim() {
        let fixture = Fixture::new(|_| {});
        let capabilities = [];
        type Change = fn(&mut ClaimRequest<'_>);
        let mutations: [(&str, Change); 5] = [
            ("another run", |r| r.run_id = 43),
            ("another project", |r| r.repository = "example/other"),
            ("another profile", |r| r.profile = "linux-arm64"),
            ("another architecture", |r| r.architecture = "aarch64"),
            ("a profile without an architecture", |r| {
                r.profile = "unknown"
            }),
        ];
        for (what, mutate) in mutations {
            let mut request = claim_request(&capabilities);
            mutate(&mut request);
            let result = claim_lease(&fixture.dir(), &request, |_| panic!("minted for {what}"));
            assert_eq!(
                result,
                Err("Pipeline job cannot claim the lease".into()),
                "{what}"
            );
        }
        assert!(fixture.lease().state == LeaseState::Queued);

        // Nor a lease that ran out, or that is claimed already.
        let expired = Fixture::new(|lease| lease.expires_at = now() - 1);
        assert!(claim_lease(&expired.dir(), &claim_request(&[]), |_| Ok(None)).is_err());
        assert!(expired.lease().state == LeaseState::Queued);
        claim_lease(&fixture.dir(), &claim_request(&[]), |_| Ok(None)).unwrap();
        assert!(claim_lease(&fixture.dir(), &claim_request(&[]), |_| Ok(None)).is_err());
    }

    #[test]
    fn a_claim_whose_lease_ran_out_while_minting_goes_back_to_queued() {
        let fixture = Fixture::new(|_| {});
        let result = claim_lease(&fixture.dir(), &claim_request(&[]), |_| {
            let mut lease = fixture.lease();
            lease.expires_at = now() - 1;
            write_lease(&fixture.dir(), &lease).unwrap();
            Ok(Some(json!({"hostname": "x"})))
        });
        assert_eq!(result, Err("Lease has ended".into()));
        let lease = fixture.lease();
        assert!(lease.state == LeaseState::Queued && lease.token_hash.is_none());
    }

    // reconcile

    #[derive(Default)]
    struct FakeRuns {
        /// The run's status; `None` makes the provider fail.
        status: RefCell<Option<(String, Option<String>)>>,
        dispatched: RefCell<Option<Result<u64, String>>>,
        cancel_fails: Cell<bool>,
        cancelled: RefCell<Vec<u64>>,
        status_calls: Cell<u32>,
        /// A lease directory whose lock must be free during provider calls.
        unlocked: RefCell<Option<PathBuf>>,
    }

    impl FakeRuns {
        fn with_status(status: &str, conclusion: Option<&str>) -> Self {
            let runs = Self::default();
            *runs.status.borrow_mut() = Some((status.into(), conclusion.map(str::to_owned)));
            runs
        }

        fn assert_unlocked(&self) {
            let Some(dir) = self.unlocked.borrow().clone() else {
                return;
            };
            let guard = File::open(dir.join("lock")).unwrap();
            // Another test's fork can briefly share the descriptor.
            for _ in 0..100 {
                // SAFETY: non-blocking flock on a live descriptor.
                if unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("lease lock held during a provider call");
        }
    }

    impl Runs for FakeRuns {
        fn dispatch(&self, _: &str, _: &str) -> Result<u64, String> {
            self.dispatched.borrow().clone().unwrap_or(Ok(77))
        }

        fn status(&self, _: u64) -> Result<RunStatus, String> {
            self.assert_unlocked();
            self.status_calls.set(self.status_calls.get() + 1);
            match &*self.status.borrow() {
                Some((status, conclusion)) => Ok(RunStatus {
                    status: status.clone(),
                    conclusion: conclusion.clone(),
                }),
                None => Err("provider down".into()),
            }
        }

        fn job_id(&self, _: u64) -> Option<u64> {
            None
        }

        fn cancel(&self, id: u64) -> Result<(), String> {
            self.assert_unlocked();
            self.cancelled.borrow_mut().push(id);
            if self.cancel_fails.get() {
                Err("cancel refused".into())
            } else {
                Ok(())
            }
        }
    }

    /// Reconcile the fixture's lease the way `status` and `down` do.
    fn reconcile_lease(fixture: &Fixture, runs: &FakeRuns, cancel: bool) -> Result<(), String> {
        *runs.unlocked.borrow_mut() = Some(fixture.dir());
        let guard = File::open(fixture.dir().join("lock")).unwrap();
        lock(&guard)?;
        let mut lease = fixture.lease();
        reconcile(&fixture.dir(), &mut lease, runs, cancel, guard)
    }

    #[test]
    fn reconcile_records_the_run_without_holding_the_lock() {
        let fixture = Fixture::new(|_| {});
        let runs = FakeRuns::with_status("in_progress", None);
        reconcile_lease(&fixture, &runs, false).unwrap();
        let lease = fixture.lease();
        assert!(lease.state == LeaseState::Queued);
        let workflow = lease.workflow.unwrap();
        assert_eq!(workflow.status, "in_progress");
        assert!(runs.cancelled.borrow().is_empty());
    }

    #[test]
    fn a_completed_run_ends_the_lease() {
        let fixture = Fixture::new(|lease| lease.state = LeaseState::Ready);
        let runs = FakeRuns::with_status("completed", Some("success"));
        reconcile_lease(&fixture, &runs, false).unwrap();
        let lease = fixture.lease();
        assert!(lease.state == LeaseState::Ended);
        assert_eq!(
            lease.workflow.unwrap().conclusion.as_deref(),
            Some("success")
        );
        assert!(runs.cancelled.borrow().is_empty());
    }

    #[test]
    fn an_ended_lease_is_not_asked_about_again() {
        let fixture = Fixture::new(|lease| lease.state = LeaseState::Ended);
        let runs = FakeRuns::with_status("in_progress", None);
        reconcile_lease(&fixture, &runs, true).unwrap();
        assert_eq!(runs.status_calls.get(), 0);
        assert!(runs.cancelled.borrow().is_empty());
    }

    #[test]
    fn down_cancels_the_run() {
        let fixture = Fixture::new(|lease| lease.state = LeaseState::Ready);
        let runs = FakeRuns::with_status("in_progress", None);
        reconcile_lease(&fixture, &runs, true).unwrap();
        assert_eq!(*runs.cancelled.borrow(), [42]);
        assert!(fixture.lease().state == LeaseState::Cancelling);
    }

    #[test]
    fn an_expired_lease_is_cancelled() {
        let fixture = Fixture::new(|lease| {
            lease.state = LeaseState::Ready;
            lease.expires_at = now() - 1;
        });
        let runs = FakeRuns::with_status("in_progress", None);
        reconcile_lease(&fixture, &runs, false).unwrap();
        assert_eq!(*runs.cancelled.borrow(), [42]);
        assert!(fixture.lease().state == LeaseState::Cancelling);
    }

    #[test]
    fn a_cancelling_lease_retries_the_cancel() {
        let fixture = Fixture::new(|lease| lease.state = LeaseState::Cancelling);
        let runs = FakeRuns::with_status("in_progress", None);
        reconcile_lease(&fixture, &runs, false).unwrap();
        assert_eq!(*runs.cancelled.borrow(), [42]);
    }

    #[test]
    fn a_failed_cancel_leaves_the_lease_cancelling() {
        let fixture = Fixture::new(|lease| lease.state = LeaseState::Ready);
        let runs = FakeRuns::with_status("in_progress", None);
        runs.cancel_fails.set(true);
        assert_eq!(
            reconcile_lease(&fixture, &runs, true),
            Err("cancel refused".into())
        );
        assert!(fixture.lease().state == LeaseState::Cancelling);
    }

    #[test]
    fn a_provider_outage_changes_nothing_but_does_not_stop_a_cancel() {
        let fixture = Fixture::new(|lease| lease.state = LeaseState::Ready);
        let down = FakeRuns::default();
        assert_eq!(
            reconcile_lease(&fixture, &down, false),
            Err("provider down".into())
        );
        assert!(fixture.lease().state == LeaseState::Ready);
        assert!(down.cancelled.borrow().is_empty());

        reconcile_lease(&fixture, &down, true).unwrap();
        assert_eq!(*down.cancelled.borrow(), [42]);
        assert!(fixture.lease().state == LeaseState::Cancelling);
    }

    #[test]
    fn a_lease_without_a_run_cannot_be_reconciled() {
        let fixture = Fixture::new(|lease| lease.run_id = None);
        let runs = FakeRuns::with_status("in_progress", None);
        assert_eq!(
            reconcile_lease(&fixture, &runs, false),
            Err("Pipeline run ID is unknown".into())
        );
    }

    // create

    #[test]
    fn create_queues_a_dispatched_lease() {
        let fixture = Fixture::new(|_| {});
        let root = fixture.root.join("new");
        let mut lease = queued_lease();
        lease.id = "1".repeat(32);
        lease.state = LeaseState::Dispatching;
        lease.run_id = None;
        let row = create(&root, &FakeRuns::default(), lease).unwrap();
        assert_eq!(row["run_id"], 77);
        assert_eq!(row["state"], "queued");
        let stored = read_lease(&root.join("1".repeat(32))).unwrap();
        assert!(stored.state == LeaseState::Queued && stored.run_id == Some(77));
        let alias = stored.worker_suffix.unwrap();
        assert!(fs::read_link(root.join("names").join(alias)).is_ok());
    }

    #[test]
    fn a_dispatch_that_may_have_gone_through_is_not_retried() {
        let fixture = Fixture::new(|_| {});
        let root = fixture.root.join("new");
        let mut lease = queued_lease();
        lease.id = "1".repeat(32);
        lease.state = LeaseState::Dispatching;
        lease.run_id = None;
        let runs = FakeRuns::default();
        *runs.dispatched.borrow_mut() = Some(Err("timeout".into()));
        let error = create(&root, &runs, lease).unwrap_err();
        assert!(error.contains("timeout"), "{error}");
        let stored = read_lease(&root.join("1".repeat(32))).unwrap();
        assert!(stored.state == LeaseState::DispatchUnknown && stored.run_id.is_none());
    }
}

#[cfg(test)]
mod prune_tests {
    use super::*;

    fn lease(profile: &str, created_at: u64, expires_at: u64, disk: bool) -> Lease {
        let mut value = json!({
            "id": "x", "repository": "r", "profile": profile, "expires_at": expires_at,
            "run_id": null, "state": "ended", "created_at": created_at,
        });
        if disk {
            value["disk"] = json!({"total_bytes": 1});
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn old_leases_go_but_the_newest_disk_observation_stays() {
        let now = 100 * 86400;
        let old = 10 * 86400;
        let leases = [
            (
                PathBuf::from("recent"),
                lease("a", now - 100, now + 60, false),
            ),
            (PathBuf::from("old"), lease("a", old, old + 7200, false)),
            (
                PathBuf::from("old-disk"),
                lease("a", old + 1, old + 7200, true),
            ),
            (
                PathBuf::from("older-disk"),
                lease("a", old - 1, old + 7200, true),
            ),
            (
                PathBuf::from("other-disk"),
                lease("b", old, old + 7200, true),
            ),
        ];
        let gone: Vec<_> = prunable(&leases, now)
            .into_iter()
            .map(|dir| dir.to_str().unwrap())
            .collect();
        assert_eq!(gone, ["old", "older-disk"]);
    }
}
