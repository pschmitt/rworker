pub(super) fn reap(cfg: &serde_json::Value, dry_run: bool) -> Result<(), String> {
    use super::reaper::{AfterProbe, BeforeProbe, Policy, Worker};
    use super::{
        mutations::{self, Compute},
        netbird::NetBird,
        openstack::{OpenStack, setting},
        pools::{Kind, Pools},
        worker_ssh,
    };
    use serde_json::{Value, json};

    let mut compute = OpenStack::from_settings(cfg)?;
    let netbird = NetBird::from_settings(cfg);
    let pools = Pools::from_settings(cfg)?;
    let number = |key: &str| {
        cfg[key]
            .as_f64()
            .ok_or_else(|| format!("Missing setting: {key}"))
    };
    let policy = Policy {
        boot_timeout: number("bootTimeout")?,
        grace_period: number("adhocGracePeriod")?,
        max_ttl: number("adhocMaxTtl")?,
    };
    let now = super::epoch();
    let output = compute.command(&[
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
    let servers: Vec<Value> =
        serde_json::from_slice(&output).map_err(|_| "Invalid OpenStack server listing")?;
    // One worker's failure (a server deleted mid-pass, a delete that keeps
    // failing) must not stop the pass for the workers listed after it.
    let mut reap_one = |server: &Value| -> Result<(), String> {
        let name = setting(server, "Name")?;
        // Only ever ad-hoc workers: pool workers belong to their autoscaler,
        // whatever their name says.
        let listed = server["Properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if pools.classify(name, &listed) != Some(Kind::Adhoc) {
            return Ok(());
        }
        let id = setting(server, "ID")?.to_owned();
        let metadata = compute.metadata(&id)?;
        let number = |key| {
            metadata
                .get(key)
                .and_then(|value| value.as_f64().or_else(|| value.as_str()?.parse().ok()))
        };
        let worker = Worker {
            created_at: number("created_at"),
            expires_at: number("expires_at").unwrap_or_default(),
            max_lifetime: number("max_lifetime"),
            host_key_present: metadata.contains_key("host_key"),
            last_active: number("last_active").unwrap_or_default(),
            token_expires_at: number("niks3_token_exp").unwrap_or_default(),
        };
        // A worker whose `up` was cut short booted but never got its host
        // key recorded: pin it from the boot console now instead of
        // deleting the worker as unready later.
        if !worker.host_key_present
            && !dry_run
            && now - worker.created_at.unwrap_or(now) > 120.0
            && let Ok((_, super::up::Boot::Ready((host_key, _, _)))) =
                super::up::boot_status(cfg, &compute, &id, name)
        {
            let mut recovered = metadata.clone();
            super::up::finish_boot(
                cfg,
                &mut compute,
                &netbird,
                &id,
                name,
                &mut recovered,
                &host_key,
            )?;
            super::inventory_cache::invalidate_current();
            eprintln!("recovered the host key of {name}");
            return Ok(());
        }
        let decision = policy.before_probe(&worker, now);
        if decision == BeforeProbe::Keep {
            return Ok(());
        }
        let protect_in_use = cfg["reapProtectInUse"] == true;
        let probe = if decision == BeforeProbe::Probe || protect_in_use {
            let key = metadata
                .get("host_key")
                .and_then(Value::as_str)
                .filter(|key| !key.is_empty());
            match key {
                Some(key) => match worker_ssh::activity(cfg, name, key, protect_in_use) {
                    Ok(probe) => probe,
                    Err(error) => {
                        eprintln!("keeping {name} (activity unknown: {error})");
                        return Ok(());
                    }
                },
                None => None,
            }
        } else {
            None
        };
        let (active, cpu_sample) = match &probe {
            Some(probe) => {
                let previous = metadata
                    .get(worker_ssh::CPU_SAMPLE_KEY)
                    .and_then(Value::as_str);
                let (active, sample) = worker_ssh::judge(probe, previous, now);
                (Some(active), sample)
            }
            None => (None, None),
        };
        // Kept workers remember the sample, for the next pass to measure
        // the CPU their workloads used in between.
        let keep = |compute: &mut OpenStack| -> Result<(), String> {
            if let Some(sample) = cpu_sample.as_ref().filter(|_| !dry_run) {
                compute.set_metadata(
                    &id,
                    [(worker_ssh::CPU_SAMPLE_KEY.into(), json!(sample))]
                        .into_iter()
                        .collect(),
                )?;
            }
            Ok(())
        };
        let reason = match decision {
            BeforeProbe::Keep => return Ok(()),
            BeforeProbe::DeleteUnready => "never became ready",
            BeforeProbe::DeleteAtMaximumLifetime => "maximum lifetime reached",
            BeforeProbe::Probe => match policy.after_probe(&worker, now, active) {
                AfterProbe::Keep => return keep(&mut compute),
                AfterProbe::DeleteExpired => "expired and idle",
                AfterProbe::Busy {
                    record_activity,
                    report_expired,
                    renew_token_until,
                } => {
                    if record_activity && !dry_run {
                        compute.set_metadata(
                            &id,
                            [("last_active".into(), json!((now as i64).to_string()))]
                                .into_iter()
                                .collect(),
                        )?;
                    }
                    if report_expired {
                        eprintln!("{name} expired but is in use; keeping it");
                    }
                    if let Some(end) = renew_token_until.filter(|_| !dry_run) {
                        super::niks3::install(cfg, &mut compute, &id, name, &metadata, end as i64)?;
                    }
                    return keep(&mut compute);
                }
            },
        };
        if super::reaper::protected(&decision, protect_in_use, active) {
            let activity = if active == Some(true) {
                "worker is active"
            } else {
                "activity could not be ruled out"
            };
            eprintln!("keeping {name} ({activity})");
            return keep(&mut compute);
        }
        if dry_run {
            eprintln!("would delete {name} ({reason})");
        } else {
            let current = compute.metadata(&id)?;
            if current != metadata {
                eprintln!("keeping {name} (metadata changed during reaping)");
                return Ok(());
            }
            mutations::retire(
                cfg,
                &compute,
                &netbird,
                (&id, name, &current),
                ("reaper", reason),
            )?;
        }
        Ok(())
    };
    let mut failed = 0;
    for server in &servers {
        if let Err(error) = reap_one(server) {
            let name = server["Name"].as_str().unwrap_or("?");
            eprintln!("reaping {name}: {error}");
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!("{failed} worker(s) could not be reaped"));
    }
    Ok(())
}
