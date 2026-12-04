//! `rworker up` interrupted while the control host creates the worker: the
//! client ends the remote `up` and deletes the worker. A fake `ssh` stands
//! in for the control host; no real worker is involved.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const FAKE_SSH: &str = r#"#!/bin/sh
for last; do :; done
echo "$last" >> "$FAKE_LOG"
case "$last" in
"rworker up "*)
    [ -z "$FAKE_NAME" ] || echo "creating $FAKE_NAME (m1.small) from image img" >&2
    echo started > "$FAKE_DIR/started"
    trap 'echo "up terminated" >> "$FAKE_LOG"; exit 143' TERM HUP
    while :; do sleep 0.1; done
    ;;
esac
exit 0
"#;

fn setup(dir: &Path) {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let ssh = bin.join("ssh");
    fs::write(&ssh, FAKE_SSH).unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.join("key.pub"), "ssh-ed25519 AAAA test\n").unwrap();
}

fn wait_for(path: &Path) {
    let end = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(Instant::now() < end, "timed out waiting for {path:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Run `up`, send SIGNAL once the fake remote `up` runs: the exit code, the
/// terminating signal and the log of the remote commands.
fn interrupted_up(name: &str, signal: i32, fake_name: &str) -> (Option<i32>, Option<i32>, String) {
    let dir = std::env::temp_dir().join(format!("rworker-up-int-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    setup(&dir);
    let path = format!(
        "{}:{}",
        dir.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let log = dir.join("log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_rworker"))
        .args(["up", "--topic", "test"])
        .env("PATH", path)
        .env("HOME", &dir)
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("USER", "tester")
        .env("RWORKER_HOST", "control.example.com")
        .env("RWORKER_KEY", dir.join("key.pub"))
        .env("RWORKER_SSH_CONTROL_MASTER", "0")
        .env("FAKE_DIR", &dir)
        .env("FAKE_LOG", &log)
        .env("FAKE_NAME", fake_name)
        .env_remove("RWORKER_CONTROL_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&dir.join("started"));
    // The client reads the name from the progress line before the signal.
    std::thread::sleep(Duration::from_millis(500));
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: the child has not been reaped.
    unsafe {
        libc::kill(pid, signal);
    }
    let status = child.wait().unwrap();
    let log_text = fs::read_to_string(&log).unwrap_or_default();
    let _ = fs::remove_dir_all(&dir);
    (status.code(), status.signal(), log_text)
}

#[test]
fn sigint_ends_the_remote_up_and_deletes_the_named_worker() {
    let (code, killed, log) = interrupted_up("int", libc::SIGINT, "w-fake1");
    assert_eq!((code, killed), (Some(130), None), "{log}");
    assert!(log.contains("up terminated"), "{log}");
    assert!(
        log.lines()
            .any(|l| l.starts_with("rworker down w-fake1 --owner tester@")),
        "{log}"
    );
}

#[test]
fn sigterm_deletes_the_named_worker_too() {
    let (code, killed, log) = interrupted_up("term", libc::SIGTERM, "w-fake2");
    assert_eq!((code, killed), (Some(143), None), "{log}");
    assert!(
        log.lines().any(|l| l.starts_with("rworker down w-fake2 ")),
        "{log}"
    );
}

#[test]
fn an_unnamed_worker_only_gets_the_remote_up_ended() {
    let (code, killed, log) = interrupted_up("unnamed", libc::SIGINT, "");
    assert_eq!((code, killed), (Some(130), None), "{log}");
    assert!(log.contains("up terminated"), "{log}");
    assert!(!log.contains("rworker down"), "{log}");
}
