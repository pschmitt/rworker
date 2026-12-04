//! A sandbox for running the `rworker` binary against fake `ssh`, `rsync`
//! and `nix` programs: its own home and state directory, a `PATH` that
//! starts with the fakes, and a log the fakes append to. No real worker or
//! control host is involved.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub struct Sandbox {
    pub dir: PathBuf,
}

impl Sandbox {
    pub fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rworker-it-{}-{label}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("key.pub"), "ssh-ed25519 AAAA test\n").unwrap();
        Self { dir }
    }

    /// An executable fake program in front of the real ones.
    pub fn script(&self, name: &str, body: &str) {
        let path = self.dir.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.dir.join(relative)
    }

    pub fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.path(relative)).unwrap_or_default()
    }

    /// What the fakes logged, one line per call.
    pub fn log(&self) -> String {
        self.read("log")
    }

    /// `rworker` with the sandbox's environment, run from its directory.
    pub fn rworker(&self) -> Command {
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rworker"));
        cmd.current_dir(&self.dir)
            .env("PATH", path)
            .env("HOME", &self.dir)
            .env("XDG_STATE_HOME", self.path("state"))
            .env("USER", "tester")
            .env("NO_COLOR", "1")
            .env("RWORKER_ICONS", "0")
            .env("RWORKER_HOST", "control.example.com")
            .env("RWORKER_KEY", self.path("key.pub"))
            .env("RWORKER_SSH_CONTROL_MASTER", "0")
            .env("FAKE_DIR", &self.dir)
            .env("FAKE_LOG", self.path("log"))
            .env_remove("RWORKER_CONTROL_SOCKET")
            .env_remove("RWORKER_LOCAL")
            .env_remove("RWORKER_LOCAL_RELAY");
        cmd
    }

    pub fn wait_for(&self, relative: &str) {
        let path = self.path(relative);
        let end = Instant::now() + Duration::from_secs(20);
        while !path.exists() {
            assert!(Instant::now() < end, "timed out waiting for {path:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub fn send(pid: u32, signal: i32) {
    let pid = libc::pid_t::try_from(pid).unwrap();
    // SAFETY: the process has not been reaped.
    unsafe {
        libc::kill(pid, signal);
    }
}

/// The calls in a log that start with PREFIX.
pub fn calls<'a>(log: &'a str, prefix: &str) -> Vec<&'a str> {
    log.lines().filter(|l| l.starts_with(prefix)).collect()
}

pub fn exists(path: &Path) -> bool {
    path.exists()
}
