//! ssh, sync and cp: talking to a worker with its pinned host key.

use crate::ctx::{Ctx, Fail, R};
use crate::jq;
use crate::paint;
use crate::proc;
use crate::state;
use serde_json::json;
use std::process::Command;

/// "[user@]name": the worker and the user named in it (empty: per worker).
pub struct Target {
    pub name: String,
    pub user: String,
}

pub fn split_target(ctx: &Ctx, t: &str) -> R<Target> {
    let after_at = t.split_once('@').map(|(_, r)| r);
    if t.is_empty() || (t.ends_with('@') && after_at == Some("")) {
        ctx.err("Missing worker name");
        return Err(Fail(2));
    }
    Ok(match t.split_once('@') {
        Some((u, n)) => Target {
            name: n.to_string(),
            user: u.to_string(),
        },
        None => Target {
            name: t.to_string(),
            user: String::new(),
        },
    })
}

/// The login user: the one named, RWORKER_USER, or the worker's own.
pub fn target_user(ctx: &Ctx, t: &Target) -> R<String> {
    if !t.user.is_empty() {
        return Ok(t.user.clone());
    }
    let env = crate::ctx::env("RWORKER_USER");
    if !env.is_empty() {
        return Ok(env);
    }
    state::worker_field(ctx, &t.name, "user")
}

/// The ssh command for `cmd_ssh TARGET ARGS...`, ready to run.
pub fn ssh_command(ctx: &Ctx, args: &[String]) -> R<Command> {
    ssh_command_with_options(ctx, args, &[])
}

fn ssh_command_with_options(ctx: &Ctx, args: &[String], extra: &[&str]) -> R<Command> {
    let mut args = args;
    let mut login_user = String::new();
    let mut identity = String::new();
    // -l USER and -i FILE (like ssh's), before the name.
    while let Some(option @ ("-l" | "-i" | "--identity")) = args.first().map(String::as_str) {
        let value = args.get(1).cloned().unwrap_or_default();
        if value.is_empty() {
            ctx.err(if option == "-l" {
                "-l needs a user"
            } else {
                "-i needs a private key file"
            });
            crate::help::show(ctx, "ssh");
            return Err(Fail(2));
        }
        if option == "-l" {
            login_user = value;
        } else if std::path::Path::new(&value).is_file() {
            identity = value;
        } else {
            ctx.err(&format!("{value}: no such key file"));
            return Err(Fail(2));
        }
        args = &args[2..];
    }
    let Some(first) = args.first().filter(|a| !a.is_empty()) else {
        crate::help::show(ctx, "ssh");
        return Err(Fail(2));
    };
    let mut t = split_target(ctx, first).map_err(|_| Fail(2))?;
    if !login_user.is_empty() {
        t.user = login_user;
    }
    let ip = state::worker_ip(ctx, &t.name)?;
    let web_terminal = !extra.is_empty();
    let local_relay = web_terminal || state::relay_is_local(ctx);
    let user = if local_relay && state::hosted_id(&t.name).is_some() {
        // The controller may set a default login for its OpenStack workers.
        state::worker_field(ctx, &t.name, "user")?
    } else {
        target_user(ctx, &t).map_err(|_| Fail(1))?
    };
    let mut opts = state::ssh_opts_with_relay(ctx, &t.name, local_relay);
    if opts.is_empty() {
        ctx.err("Worker SSH host key or relay unavailable");
        return Err(Fail(1));
    }
    if let Some(identity) = super::jobs::identity_override()
        .or_else(|| std::env::var("RWORKER_LOG_CACHE_IDENTITY").ok())
    {
        // Keep the restricted collector transport separate from interactive SSH.
        // Its initial jobs request opens a master before the parallel tail reads.
        let directory = ctx.socket_dir().join("log-ssh");
        super::log_cache::private_dir(&directory).map_err(|error| {
            ctx.err(&format!("log collector SSH state: {error}"));
            Fail(1)
        })?;
        let connection = std::hash::BuildHasher::hash_one(
            &std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default(),
            (&t.name, &ip, &user, &identity),
        );
        let socket = directory.join(format!("{connection:016x}"));
        opts.splice(
            0..0,
            [
                "-o".into(),
                "IdentitiesOnly=yes".into(),
                "-o".into(),
                "IdentityAgent=none".into(),
                "-o".into(),
                "ConnectTimeout=5".into(),
                "-o".into(),
                "ServerAliveInterval=5".into(),
                "-o".into(),
                "ServerAliveCountMax=1".into(),
                "-o".into(),
                "ControlMaster=auto".into(),
                "-o".into(),
                "ControlPersist=45s".into(),
                "-o".into(),
                format!(
                    "ControlPath={}",
                    socket.display().to_string().replace('%', "%%")
                ),
                "-i".into(),
                identity,
            ],
        );
    }
    if web_terminal {
        opts.retain(|option| option != "-q");
        opts.splice(0..0, extra.iter().map(|option| (*option).to_owned()));
    }
    if !identity.is_empty() {
        opts.splice(
            0..0,
            [
                "-i".into(),
                identity,
                "-o".into(),
                "IdentitiesOnly=yes".into(),
            ],
        );
    }
    let mut cmd = state::worker_ssh(&opts, &format!("{user}@{ip}"));
    cmd.args(&args[1..]);
    Ok(cmd)
}

#[cfg(feature = "web")]
pub fn web_ssh(ctx: &Ctx, worker: &str) -> R {
    use std::os::unix::process::CommandExt;
    let error = ssh_command_with_options(
        ctx,
        &[worker.to_owned()],
        &[
            "-tt",
            "-e",
            "none",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "ControlPath=none",
        ],
    )?
    .exec();
    ctx.err(&format!("ssh: {error}"));
    Err(Fail(1))
}

pub(super) fn take_wait(args: &[String]) -> (Vec<String>, Option<Option<u64>>) {
    let mut args = args.to_vec();
    let mut i = 0;
    let mut wait = None;
    let mut after_target = false;
    while i < args.len() {
        if args[i] == "--wait" {
            args.remove(i);
            let seconds = args.get(i).and_then(|arg| arg.parse::<u64>().ok());
            if seconds.is_some() {
                args.remove(i);
            }
            wait = Some(seconds);
            if after_target {
                break;
            }
        } else if matches!(args[i].as_str(), "-l" | "-i" | "--identity") {
            i += 2;
        } else {
            // The flag may also appear immediately after the target.
            i += 1;
            after_target = true;
            if args.get(i).is_none_or(|arg| arg != "--wait") {
                break;
            }
        }
    }
    (args, wait)
}

pub(crate) fn wait_for_worker(ctx: &Ctx, args: &[String], timeout: Option<u64>) -> R {
    if let Some(seconds) = timeout {
        if seconds == 0 {
            ctx.err("Timed out waiting for worker to accept SSH");
            return Err(Fail(1));
        }
        let exe = std::env::current_exe().map_err(|error| {
            ctx.err(&format!("Cannot locate rworker: {error}"));
            Fail(1)
        })?;
        use std::os::unix::process::CommandExt;
        crate::signals::trap();
        let mut child = Command::new(exe)
            .arg("__wait-worker")
            .args(args)
            .process_group(0)
            .spawn()
            .map_err(|error| {
                ctx.err(&format!("Cannot start SSH wait: {error}"));
                Fail(1)
            })?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        loop {
            if let Some(status) = child.try_wait().map_err(|_| Fail(1))? {
                return crate::ctx::status(proc::code_of(status));
            }
            let signal = crate::signals::pending();
            if signal.is_some() || std::time::Instant::now() >= deadline {
                // SAFETY: the child was started as the leader of this process group.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                if let Some(signal) = signal {
                    return Err(Fail(128 + signal));
                }
                ctx.err("Timed out waiting for worker to accept SSH");
                return Err(Fail(1));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    loop {
        if let Some(signal) = crate::signals::pending() {
            return Err(Fail(128 + signal));
        }
        match ssh_command(ctx, args) {
            Ok(probe) => {
                let mut check = Command::new(probe.get_program());
                check
                    .args(["-o", "ConnectTimeout=5"])
                    .args(probe.get_args())
                    .arg("true")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                if check
                    .status()
                    .map_err(|error| {
                        ctx.err(&format!("ssh: {error}"));
                        Fail(127)
                    })?
                    .success()
                {
                    break;
                }
            }
            Err(Fail(2)) => return Err(Fail(2)),
            Err(_) => {}
        }
        ctx.err("Waiting for worker to accept SSH...");
        crate::signals::sleep(3.0);
    }
    Ok(())
}

pub fn cmd_ssh(ctx: &Ctx, args: &[String]) -> R {
    let (args, wait) = take_wait(args);
    if let Some(timeout) = wait {
        let mut end = 0;
        while end < args.len() && matches!(args[end].as_str(), "-l" | "-i" | "--identity") {
            end += 2;
        }
        wait_for_worker(ctx, &args[..(end + 1).min(args.len())], timeout)?;
    }
    let mut cmd = ssh_command(ctx, &args)?;
    crate::ctx::status(proc::run(ctx, &mut cmd)?)
}

/// `--wait [SECONDS]` anywhere: unlike `ssh` and `start`, `sync` has no
/// remote command whose own `--wait` must be left alone.
fn take_wait_anywhere(args: &[String]) -> (Vec<String>, Option<Option<u64>>) {
    let mut rest = Vec::new();
    let mut wait = None;
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if arg == "--wait" {
            wait = Some(
                args.next_if(|next| next.parse::<u64>().is_ok())
                    .and_then(|n| n.parse().ok()),
            );
        } else {
            rest.push(arg.clone());
        }
    }
    (rest, wait)
}

/// The algorithms `--compress-alg` accepts (rsync's `--compress-choice`);
/// `gzip` is rsync's `zlib`.
const COMPRESS_ALGS: &[&str] = &["zstd", "lz4", "zlibx", "zlib", "gzip"];

/// `-z`/`--compress` and `--compress-alg ALGO` anywhere: the rsync
/// options that compress the transfer (none without either flag). Without
/// a choice rsync negotiates one: zstd where both ends have it, else zlib.
pub(super) fn take_compress(args: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
    let mut rest = Vec::new();
    let mut compress = false;
    let mut choice = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = if arg == "--compress-alg" {
            Some(args.next().cloned().unwrap_or_default())
        } else {
            arg.strip_prefix("--compress-alg=").map(str::to_owned)
        };
        if let Some(value) = value {
            if !COMPRESS_ALGS.contains(&value.as_str()) {
                return Err(format!(
                    "--compress-alg needs one of: {}",
                    COMPRESS_ALGS.join(", ")
                ));
            }
            compress = true;
            choice = Some(if value == "gzip" {
                "zlib".to_owned()
            } else {
                value
            });
        } else if matches!(arg.as_str(), "-z" | "--compress") {
            compress = true;
        } else {
            rest.push(arg.clone());
        }
    }
    let mut rsync = Vec::new();
    if compress {
        rsync.push("--compress".to_owned());
    }
    if let Some(choice) = choice {
        rsync.push(format!("--compress-choice={choice}"));
    }
    Ok((rest, rsync))
}

pub fn cmd_sync(ctx: &Ctx, args: &[String]) -> R {
    let (args, compress) = take_compress(args).map_err(|e| {
        ctx.err(&e);
        Fail(2)
    })?;
    let (args, wait) = take_wait_anywhere(&args);
    let target = args.first().cloned().unwrap_or_default();
    let src = args.get(1).cloned().unwrap_or_default();
    let mut dest = args.get(2).cloned().unwrap_or_default();
    if target.is_empty() || src.is_empty() || args.len() > 3 {
        crate::help::show(ctx, "sync");
        return Err(Fail(2));
    }
    if dest.starts_with('-') {
        ctx.err(&format!("Unknown option: {dest}"));
        return Err(Fail(2));
    }
    if let Some(timeout) = wait {
        wait_for_worker(ctx, std::slice::from_ref(&target), timeout)?;
    }
    let t = split_target(ctx, &target).map_err(|_| Fail(2))?;
    let ip = state::worker_ip(ctx, &t.name)?;
    let user = target_user(ctx, &t).map_err(|_| Fail(1))?;
    let opts = state::ssh_opts(ctx, &t.name);
    if dest.is_empty() {
        dest = match realpath_basename(&src) {
            Some(b) => b,
            None => {
                ctx.err(&format!("realpath: {src}: No such file or directory"));
                return Err(Fail(1));
            }
        };
    }
    if !safe_sync_dest(&dest) {
        // rsync --delete would empty the login's home or the whole disk.
        ctx.err(&format!(
            "Refusing to mirror into {dest:?}; name a directory below the home"
        ));
        return Err(Fail(2));
    }
    let src = if src.starts_with('-') {
        format!("./{src}")
    } else {
        src
    };
    let src_dir = format!("{}/", src.strip_suffix('/').unwrap_or(&src));
    let code = proc::run(
        ctx,
        Command::new("rsync")
            .args([
                "-a",
                "--delete",
                "--exclude",
                "/target/",
                "--exclude",
                ".direnv/",
            ])
            .args(["--exclude", "/result"])
            // OpenTofu/Terraform providers: gigabytes, and rebuilt by `init`.
            .args(["--exclude", ".terraform/"])
            .args(&compress)
            .arg("-e")
            .arg(state::rsync_e(&opts))
            .arg(&src_dir)
            .arg(format!("{user}@{ip}:{dest}/")),
    )?;
    if code != 0 {
        return Err(Fail(1));
    }
    if ctx.json.get() {
        crate::ctx::json_out(
            ctx,
            &jq::compact(&json!({"name": t.name, "src": src, "dest": dest, "user": user})),
        );
    } else {
        paint::ok(
            ctx,
            &format!("synced {src} to {}:{dest}", paint::vm(ctx, &t.name)),
        );
    }
    Ok(())
}

/// Whether DEST (relative to the login's home, or absolute) names a directory
/// that `sync --delete` may mirror into.
fn safe_sync_dest(dest: &str) -> bool {
    let trimmed = dest.trim_matches('/');
    !trimmed.is_empty()
        && !trimmed
            .split('/')
            .all(|part| matches!(part, "" | "." | ".." | "~"))
}

/// `basename "$(realpath SRC)"`: GNU realpath accepts a missing last
/// component (only the directories above it must exist).
fn realpath_basename(src: &str) -> Option<String> {
    let base = |p: &std::path::Path| {
        p.file_name()
            .map_or_else(|| "/".to_string(), |f| f.to_string_lossy().into_owned())
    };
    if let Ok(p) = std::fs::canonicalize(src) {
        return Some(base(&p));
    }
    let path = std::path::Path::new(src);
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    std::fs::canonicalize(parent).ok()?;
    path.file_name().map(|f| f.to_string_lossy().into_owned())
}

/// NAME:PATH (a local path with ":" needs a ./ or / prefix).
pub fn is_remote_spec(s: &str) -> bool {
    s.contains(':') && !s.starts_with("./") && !s.starts_with('/')
}

pub fn cmd_cp(ctx: &Ctx, args: &[String]) -> R {
    let (args, compress) = take_compress(args).map_err(|e| {
        ctx.err(&e);
        Fail(2)
    })?;
    let (args, wait) = take_wait(&args);
    let src = args.first().cloned().unwrap_or_default();
    let dst = args.get(1).cloned().unwrap_or_default();
    if src.is_empty() || dst.is_empty() || args.get(2).is_some_and(|a| !a.is_empty()) {
        crate::help::show(ctx, "cp");
        return Err(Fail(2));
    }
    let (down, remote, mut local) = if is_remote_spec(&src) {
        (true, src.clone(), dst.clone())
    } else if is_remote_spec(&dst) {
        (false, dst.clone(), src.clone())
    } else {
        ctx.err("One side must be [USER@]NAME:PATH");
        crate::help::show(ctx, "cp");
        return Err(Fail(2));
    };
    // Make relative local paths unambiguous to rsync, including names with
    // colons.
    if !local.starts_with('/') && !local.starts_with("./") && !local.starts_with("../") {
        local = format!("./{local}");
    }
    let (target, path) = remote.split_once(':').unwrap_or((&remote, ""));
    if let Some(timeout) = wait {
        wait_for_worker(ctx, &[target.to_owned()], timeout)?;
    }
    let t = split_target(ctx, target).map_err(|_| Fail(2))?;
    let ip = state::worker_ip(ctx, &t.name)?;
    let user = target_user(ctx, &t).map_err(|_| Fail(1))?;
    let opts = state::ssh_opts(ctx, &t.name);
    let spec = format!("{user}@{ip}:{path}");
    let mut cmd = Command::new("rsync");
    cmd.args(["-a", "--partial"])
        .args(&compress)
        .arg("-e")
        .arg(state::rsync_e(&opts));
    if down {
        cmd.arg(&spec).arg(&local);
    } else {
        cmd.arg(&local).arg(&spec);
    }
    if proc::run(ctx, &mut cmd)? != 0 {
        return Err(Fail(1));
    }
    if ctx.json.get() {
        let direction = if down { "down" } else { "up" };
        crate::ctx::json_out(
            ctx,
            &jq::compact(&json!({"name": t.name, "src": src, "dest": dst, "direction": direction})),
        );
    } else {
        paint::ok(ctx, &format!("copied {src} to {dst}"));
    }
    Ok(())
}

#[cfg(test)]
mod ssh_wait_tests {
    use super::{safe_sync_dest, take_compress, take_wait, take_wait_anywhere};

    #[test]
    fn compress_is_taken_anywhere() {
        let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(
            take_compress(&strings(&["-z", "w:a", "b"])),
            Ok((strings(&["w:a", "b"]), strings(&["--compress"])))
        );
        assert_eq!(
            take_compress(&strings(&["w", "src", "--compress", "--wait"])),
            Ok((strings(&["w", "src", "--wait"]), strings(&["--compress"])))
        );
        assert_eq!(
            take_compress(&strings(&["w", "src"])),
            Ok((strings(&["w", "src"]), Vec::new()))
        );
    }

    #[test]
    fn compress_alg_implies_compress_and_maps_gzip_to_zlib() {
        let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(
            take_compress(&strings(&["--compress-alg", "gzip", "w:a", "b"])),
            Ok((
                strings(&["w:a", "b"]),
                strings(&["--compress", "--compress-choice=zlib"])
            ))
        );
        assert_eq!(
            take_compress(&strings(&["w", "src", "-z", "--compress-alg=lz4"])),
            Ok((
                strings(&["w", "src"]),
                strings(&["--compress", "--compress-choice=lz4"])
            ))
        );
        assert!(take_compress(&strings(&["--compress-alg", "brotli", "w"])).is_err());
        assert!(take_compress(&strings(&["w", "--compress-alg"])).is_err());
    }

    #[test]
    fn sync_takes_wait_after_the_source_too() {
        let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(
            take_wait_anywhere(&strings(&["w", "src", "--wait"])),
            (strings(&["w", "src"]), Some(None))
        );
        assert_eq!(
            take_wait_anywhere(&strings(&["w", "src", "dest", "--wait", "30"])),
            (strings(&["w", "src", "dest"]), Some(Some(30)))
        );
        assert_eq!(
            take_wait_anywhere(&strings(&["w", "src"])),
            (strings(&["w", "src"]), None)
        );
    }

    #[test]
    fn wait_is_found_before_and_after_the_target_and_after_login_options() {
        let strings = |args: &[&str]| args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // (arguments, remaining arguments, wait)
        type Case<'a> = (&'a [&'a str], &'a [&'a str], Option<Option<u64>>);
        let cases: &[Case] = &[
            (&["worker"], &["worker"], None),
            (&["--wait", "worker"], &["worker"], Some(None)),
            (&["--wait", "30", "worker"], &["worker"], Some(Some(30))),
            // A word that is not a number is not the wait time.
            (&["--wait", "worker", "ls"], &["worker", "ls"], Some(None)),
            (&["worker", "--wait"], &["worker"], Some(None)),
            (&["worker", "--wait", "5"], &["worker"], Some(Some(5))),
            // The values of -l, -i and --identity are not the target.
            (
                &["-l", "user", "--wait", "worker"],
                &["-l", "user", "worker"],
                Some(None),
            ),
            (
                &["-i", "key", "--wait", "9", "worker", "ls"],
                &["-i", "key", "worker", "ls"],
                Some(Some(9)),
            ),
            (
                &["--identity", "key", "worker", "--wait"],
                &["--identity", "key", "worker"],
                Some(None),
            ),
            (&["-l", "user", "worker"], &["-l", "user", "worker"], None),
            // Only a number directly after --wait belongs to it.
            (
                &["worker", "--wait", "5", "7"],
                &["worker", "7"],
                Some(Some(5)),
            ),
            (&[], &[], None),
        ];
        for (args, remaining, wait) in cases {
            assert_eq!(
                take_wait(&strings(args)),
                (strings(remaining), *wait),
                "{args:?}"
            );
        }
    }

    #[test]
    fn sync_refuses_to_mirror_into_the_home_or_root() {
        for dest in ["/", "", ".", "./", "..", "~", "//", "./.."] {
            assert!(!safe_sync_dest(dest), "{dest:?}");
        }
        for dest in ["rworker", "src/app", "/tmp/x", "./repo"] {
            assert!(safe_sync_dest(dest), "{dest:?}");
        }
    }

    #[test]
    fn wait_is_only_consumed_before_the_remote_command() {
        let strings = |args: &[&str]| args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for args in [
            vec!["--wait", "-l", "agent", "worker", "echo", "--wait"],
            vec!["-l", "agent", "worker", "--wait", "echo", "--wait"],
        ] {
            let (remaining, wait) = take_wait(&strings(&args));
            assert_eq!(wait, Some(None));
            assert_eq!(
                remaining,
                strings(&["-l", "agent", "worker", "echo", "--wait"])
            );
        }
        assert_eq!(
            take_wait(&strings(&["--wait", "60", "worker"])),
            (strings(&["worker"]), Some(Some(60)))
        );
        assert_eq!(
            take_wait(&strings(&["worker", "--wait", "60", "echo"])),
            (strings(&["worker", "echo"]), Some(Some(60)))
        );
        let args = strings(&["worker", "echo", "--wait"]);
        assert_eq!(take_wait(&args), (args, None));
    }
}
