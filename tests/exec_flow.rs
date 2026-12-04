//! `rworker exec` against a fake control host and a fake worker: what it
//! fetches, what it returns and when it deletes the worker. Fake `ssh` and
//! `rsync` programs stand in for both; no real worker is created.

mod common;

use common::{Sandbox, calls, send};
use std::process::Stdio;

const UP_REPLY: &str = r#"{"name":"w-exec1","ip":"10.0.0.9","user":"rworker","host_key":"ssh-ed25519 AAAAC3Nza","expires_at":9999999999,"flavor":"s1","profile":"standard","topic":"t","created_at":"1","archive_logs":false}"#;

/// The control host answers `up` and `down`; the worker runs the command
/// (exit status FAKE_RC, or blocks until terminated with FAKE_BLOCK).
fn sandbox(label: &str) -> Sandbox {
    let sb = Sandbox::new(label);
    sb.script(
        "ssh",
        &format!(
            r#"for last; do :; done
printf '%s\n' "$last" | head -n 1 >> "$FAKE_LOG"
case "$last" in
"rworker up "*) printf '%s\n' '{UP_REPLY}' ;;
"rworker down "*) ;;
"bash -c "*)
    echo built
    if [ -n "$FAKE_BLOCK" ]; then
        touch "$FAKE_DIR/running"
        trap 'exit 143' TERM
        while :; do sleep 0.1; done
    fi
    exit "${{FAKE_RC:-0}}" ;;
esac
exit 0
"#
        ),
    );
    sb.script(
        "rsync",
        r#"echo "rsync $*" >> "$FAKE_LOG"
[ "${FAKE_RSYNC_RC:-0}" = 0 ] || exit "$FAKE_RSYNC_RC"
for dest; do :; done
echo fetched > "$dest"
"#,
    );
    sb
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn exec(sb: &Sandbox, args: &[&str], envs: &[(&str, &str)]) -> Run {
    let out = sb
        .rworker()
        .args(["exec", "--no-credentials", "--topic", "t"])
        .args(args)
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn deleted(sb: &Sandbox) -> bool {
    !calls(&sb.log(), "rworker down w-exec1 --owner tester@").is_empty()
}

#[test]
fn a_successful_run_fetches_and_deletes_the_worker() {
    let sb = sandbox("ok");
    let run = exec(
        &sb,
        &["--fetch", "out/result.txt:got.txt", "--", "make"],
        &[],
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(sb.read("got.txt"), "fetched\n");
    let log = sb.log();
    let rsync = calls(&log, "rsync ");
    assert_eq!(rsync.len(), 1, "{log}");
    assert!(
        rsync[0].contains("rworker@10.0.0.9:out/result.txt got.txt"),
        "{log}"
    );
    assert!(deleted(&sb), "{log}");
    assert!(
        run.stderr.contains("fetched out/result.txt to got.txt"),
        "{}",
        run.stderr
    );
}

#[test]
fn a_fetch_without_a_local_name_uses_the_last_path_component() {
    let sb = sandbox("basename");
    let run = exec(&sb, &["--fetch", "build/logs/", "--", "make"], &[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        sb.log().contains("rworker@10.0.0.9:build/logs/ logs"),
        "{}",
        sb.log()
    );
    assert_eq!(sb.read("logs"), "fetched\n");
}

#[test]
fn a_failed_command_still_fetches_and_returns_its_status() {
    let sb = sandbox("rc");
    let run = exec(&sb, &["--fetch", "out", "--", "make"], &[("FAKE_RC", "3")]);
    assert_eq!(run.code, Some(3), "{}", run.stderr);
    assert!(!calls(&sb.log(), "rsync ").is_empty(), "{}", sb.log());
    assert!(deleted(&sb), "{}", sb.log());
}

#[test]
fn keep_on_failure_keeps_the_worker_of_a_failed_command_only() {
    let sb = sandbox("keep-failed");
    let run = exec(
        &sb,
        &["--keep-on-failure", "--", "make"],
        &[("FAKE_RC", "2")],
    );
    assert_eq!(run.code, Some(2));
    assert!(!deleted(&sb), "{}", sb.log());
    assert!(
        run.stderr.contains("Command failed (2); keeping"),
        "{}",
        run.stderr
    );

    let sb = sandbox("keep-ok");
    let run = exec(&sb, &["--keep-on-failure", "--", "make"], &[]);
    assert_eq!(run.code, Some(0));
    assert!(deleted(&sb), "{}", sb.log());
}

#[test]
fn keep_leaves_the_worker_alone() {
    let sb = sandbox("keep");
    let run = exec(&sb, &["--keep", "--", "make"], &[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(!deleted(&sb), "{}", sb.log());
}

#[test]
fn a_failed_fetch_fails_the_run_after_a_good_command() {
    let sb = sandbox("fetch-fails");
    let run = exec(
        &sb,
        &["--fetch", "out", "--", "make"],
        &[("FAKE_RSYNC_RC", "23")],
    );
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert!(run.stderr.contains("Could not fetch out"), "{}", run.stderr);
    assert!(deleted(&sb), "{}", sb.log());

    // The failing command's own status wins over the fetch failure.
    let sb = sandbox("fetch-and-rc");
    let run = exec(
        &sb,
        &["--fetch", "out", "--", "make"],
        &[("FAKE_RSYNC_RC", "23"), ("FAKE_RC", "4")],
    );
    assert_eq!(run.code, Some(4), "{}", run.stderr);
}

#[test]
fn keep_on_failure_also_keeps_the_worker_after_a_failed_fetch() {
    let sb = sandbox("fetch-keep");
    let run = exec(
        &sb,
        &["--keep-on-failure", "--fetch", "out", "--", "make"],
        &[("FAKE_RSYNC_RC", "23")],
    );
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert!(!deleted(&sb), "{}", sb.log());
    assert!(
        run.stderr.contains("A fetch failed; keeping"),
        "{}",
        run.stderr
    );
}

#[test]
fn json_reports_the_status_output_and_what_became_of_the_worker() {
    let sb = sandbox("json");
    let run = exec(
        &sb,
        &[
            "--json",
            "--keep-on-failure",
            "--fetch",
            "out",
            "--",
            "make",
        ],
        &[("FAKE_RC", "5"), ("FAKE_RSYNC_RC", "23")],
    );
    assert_eq!(run.code, Some(5), "{}", run.stderr);
    let result: serde_json::Value = serde_json::from_str(&run.stdout).expect(&run.stdout);
    assert_eq!(result["name"], "w-exec1");
    assert_eq!(result["exit_code"], 5);
    assert_eq!(result["stdout"], "built\n");
    assert_eq!(result["kept"], true);
    assert_eq!(result["fetch_failed"], true);
    assert!(!deleted(&sb));
}

#[test]
fn a_missing_command_or_an_unknown_option_creates_nothing() {
    let sb = sandbox("usage");
    let run = exec(&sb, &["--keep"], &[]);
    assert_eq!(run.code, Some(2));
    assert!(run.stderr.contains("Missing command"), "{}", run.stderr);
    let run = exec(&sb, &["--bogus", "--", "make"], &[]);
    assert_eq!(run.code, Some(2));
    assert!(
        run.stderr.contains("Unknown option: --bogus"),
        "{}",
        run.stderr
    );
    let run = exec(&sb, &["--ttl"], &[]);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert!(run.stderr.contains("--ttl needs a value"), "{}", run.stderr);
    assert!(calls(&sb.log(), "rworker up").is_empty(), "{}", sb.log());
}

#[test]
fn sigterm_during_the_command_ends_it_and_deletes_the_worker() {
    let sb = sandbox("term");
    let mut child = sb
        .rworker()
        .args([
            "exec",
            "--no-credentials",
            "--topic",
            "t",
            "--",
            "sleep",
            "1000",
        ])
        .env("FAKE_BLOCK", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    sb.wait_for("running");
    send(child.id(), libc::SIGTERM);
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(130), "{}", sb.log());
    assert!(deleted(&sb), "{}", sb.log());
}
