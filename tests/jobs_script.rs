//! `src/jobs.sh`, the job manager the client sends to workers: it is run the
//! way the client runs it, as `bash -s -- ACTION ARGS...` with the script on
//! stdin (so nothing in it may read stdin). Each test has its own job
//! directory; no worker is involved.

mod common;

use common::{Sandbox, send};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const JOBS_SH: &str = include_str!("../src/jobs.sh");

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

struct Jobs {
    sb: Sandbox,
}

impl Jobs {
    fn new(label: &str) -> Self {
        Self {
            sb: Sandbox::new(label),
        }
    }

    fn spawn(&self, args: &[&str]) -> Child {
        let mut command = Command::new("bash");
        command
            .args(["-s", "--"])
            .args(args)
            .env("HOME", &self.sb.dir)
            .env("RWORKER_JOBS_DIR", self.sb.path("jobs"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: only async-signal-safe calls between fork and exec. A test
        // run as a background job inherits an ignored SIGINT, which the
        // script could not trap.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::spawn(move || {
            let _ = stdin.write_all(JOBS_SH.as_bytes());
        });
        child
    }

    fn run(&self, args: &[&str]) -> Out {
        let out = self.spawn(args).wait_with_output().unwrap();
        Out {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// Run and expect success; the output.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert_eq!(out.code, Some(0), "{args:?}: {}", out.stderr);
        out.stdout
    }

    fn start(&self, name: &str, command: &str) {
        assert_eq!(
            self.ok(&["start", "--name", name, "--", command]),
            format!("{name}\n")
        );
    }

    /// The pids of the job's process tree, to clean up a test's `sleep`.
    fn pid(&self, job: &str) -> i32 {
        self.sb
            .read(&format!("jobs/{job}/pid"))
            .trim()
            .parse()
            .unwrap()
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        // Jobs that are still running belong to this test.
        if let Ok(dirs) = std::fs::read_dir(self.sb.path("jobs")) {
            for dir in dirs.flatten() {
                if let Ok(pid) = std::fs::read_to_string(dir.path().join("pid"))
                    && let Ok(pid) = pid.trim().parse::<u32>()
                {
                    kill_tree(pid);
                }
            }
        }
    }
}

fn children_of(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(child) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        // "pid (comm) state ppid ..."; comm may contain spaces and parentheses.
        let ppid = stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|p| p.parse::<u32>().ok());
        if ppid == Some(pid) {
            out.push(child);
        }
    }
    out
}

fn kill_tree(pid: u32) {
    for child in children_of(pid) {
        kill_tree(child);
    }
    send(pid, libc::SIGKILL);
}

/// Processes whose command line contains NEEDLE (for example a `tail -f`
/// of one job's log).
fn processes_with(needle: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let mut cmdline = Vec::new();
        if let Ok(mut file) = std::fs::File::open(entry.path().join("cmdline")) {
            let _ = file.read_to_end(&mut cmdline);
        }
        let text = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if text.contains(needle) && !text.contains("jobs_script") {
            out.push(pid);
        }
    }
    out
}

fn lines_of(reader: impl Read + Send + 'static) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn next_line(rx: &Receiver<String>) -> String {
    rx.recv_timeout(Duration::from_secs(20))
        .expect("a line of output")
}

fn wait_exit(child: &mut Child) -> Option<i32> {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        assert!(Instant::now() < end, "the script did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_started_job_runs_and_its_exit_status_is_kept() {
    let jobs = Jobs::new("start");
    assert_eq!(
        jobs.ok(&[
            "start",
            "--name",
            "build",
            "--topic",
            "release build",
            "--",
            "echo hi; exit 3"
        ]),
        "build\n"
    );
    assert_eq!(jobs.ok(&["wait", "build"]), "build\texit 3\n");
    let listing = jobs.ok(&["jobs"]);
    let fields: Vec<_> = listing.trim_end().split('\t').collect();
    assert_eq!(fields[..2], ["build", "exit 3"], "{listing}");
    assert_eq!(fields[3], "release build");
    assert_eq!(
        jobs.ok(&["logs", "build", "--worker-prefix", "w"]),
        "==> w/build <==\nhi\n"
    );
}

#[test]
fn start_checks_its_arguments() {
    let jobs = Jobs::new("start-args");
    for (args, message) in [
        (
            vec!["start", "--name", "bad name", "--", "true"],
            "invalid job name",
        ),
        (
            vec!["start", "--bogus", "--", "true"],
            "unknown option: --bogus",
        ),
        (vec!["start", "--name", "x"], "provide one command after --"),
        (vec!["start", "--name"], "--name needs a value"),
    ] {
        let out = jobs.run(&args);
        assert_eq!(out.code, Some(2), "{args:?}");
        assert!(out.stderr.contains(message), "{args:?}: {}", out.stderr);
    }
    // A name can be used once.
    jobs.start("once", "true");
    assert_eq!(
        jobs.run(&["start", "--name", "once", "--", "true"]).code,
        Some(1)
    );
}

#[test]
fn a_job_without_a_name_gets_one() {
    let jobs = Jobs::new("anonymous");
    let name = jobs.ok(&["start", "--", "echo anon"]);
    let name = name.trim();
    assert!(name.starts_with("job-") && name.len() == 12, "{name}");
    assert_eq!(jobs.ok(&["wait", name]), format!("{name}\texit 0\n"));
}

#[test]
fn wait_times_out_and_defaults_to_the_newest_job() {
    let jobs = Jobs::new("wait");
    assert_eq!(jobs.run(&["wait"]).code, Some(1), "no jobs yet");
    jobs.start("quick", "true");
    assert_eq!(jobs.ok(&["wait", "quick"]), "quick\texit 0\n");
    jobs.start("slow", "sleep 30");
    let started = Instant::now();
    assert_eq!(jobs.ok(&["wait", "--timeout", "1"]), "slow\trunning\n");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        jobs.ok(&["wait", "slow", "--timeout", "1"]),
        "slow\trunning\n"
    );

    for (args, code, message) in [
        (vec!["wait", "nope"], 1, "unknown job"),
        (vec!["wait", "slow", "--timeout", "x"], 2, "invalid timeout"),
        (vec!["wait", "a", "b"], 2, "usage: wait"),
        (vec!["wait", "--timeout"], 2, "--timeout needs a value"),
        (vec!["wait", "../x"], 2, "invalid job name"),
    ] {
        let out = jobs.run(&args);
        assert_eq!(out.code, Some(code), "{args:?}");
        assert!(out.stderr.contains(message), "{args:?}: {}", out.stderr);
    }
}

#[test]
fn wait_returns_when_the_job_ends() {
    let jobs = Jobs::new("wait-ends");
    jobs.start("soon", "sleep 1; exit 7");
    let started = Instant::now();
    assert_eq!(
        jobs.ok(&["wait", "soon", "--timeout", "30"]),
        "soon\texit 7\n"
    );
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_killed_job_is_reported_as_unknown() {
    let jobs = Jobs::new("killed");
    jobs.start("doomed", "sleep 30");
    kill_tree(u32::try_from(jobs.pid("doomed")).unwrap());
    assert_eq!(jobs.ok(&["wait", "doomed"]), "doomed\tunknown\n");
    assert!(jobs.ok(&["jobs"]).contains("\tunknown\t"));
}

#[test]
fn ps_shows_the_process_tree_of_running_jobs_only() {
    let jobs = Jobs::new("ps");
    jobs.start("sleeper", "sleep 31");
    jobs.start("done", "true");
    jobs.ok(&["wait", "done"]);
    let short = jobs.ok(&["ps"]);
    let rows: Vec<Vec<&str>> = short.lines().map(|l| l.split('\t').collect()).collect();
    assert!(rows.len() >= 2, "{short}");
    assert!(
        rows.iter().all(|r| r[0] == "sleeper" && r.len() == 5),
        "{short}"
    );
    assert!(rows.iter().any(|r| r[4] == "sleep"), "{short}");

    let long = jobs.ok(&["ps", "--long"]);
    assert!(long.lines().any(|l| l.ends_with("\tsleep 31")), "{long}");
    assert!(
        long.lines().any(|l| l.contains("/jobs/sleeper/run")),
        "{long}"
    );

    let out = jobs.run(&["ps", "--bogus"]);
    assert_eq!(out.code, Some(2));
    assert!(out.stderr.contains("usage: ps [--long]"), "{}", out.stderr);
    // Once the job is over there is nothing to show.
    kill_tree(u32::try_from(jobs.pid("sleeper")).unwrap());
    std::fs::write(jobs.sb.path("jobs/sleeper/exit"), "137\n").unwrap();
    assert_eq!(jobs.ok(&["ps"]), "");
}

#[test]
fn logs_show_the_tail_of_one_job_or_of_all() {
    let jobs = Jobs::new("logs");
    jobs.start("a", "printf 'one\\ntwo\\nthree\\n'");
    jobs.start("b", "echo bee");
    jobs.ok(&["wait", "a"]);
    jobs.ok(&["wait", "b"]);
    assert_eq!(
        jobs.ok(&["logs", "a", "--lines", "2", "--worker-prefix", "w"]),
        "==> w/a <==\ntwo\nthree\n"
    );
    assert_eq!(
        jobs.ok(&["logs", "--worker-prefix", "w"]),
        "==> w/a <==\none\ntwo\nthree\n==> w/b <==\nbee\n"
    );
    for (args, code) in [
        (vec!["logs", "nope"], 1),
        (vec!["logs", "a", "--lines", "x"], 2),
        (vec!["logs", "a", "b"], 2),
    ] {
        assert_eq!(jobs.run(&args).code, Some(code), "{args:?}");
    }
}

#[test]
fn register_makes_an_existing_log_a_job() {
    let jobs = Jobs::new("register");
    let log = jobs.sb.path("external.log");
    std::fs::write(&log, "from outside\n").unwrap();
    let log = log.to_str().unwrap();
    jobs.ok(&["register", "ext", "--log", log, "--topic", "a log"]);
    let listing = jobs.ok(&["jobs"]);
    assert!(
        listing.starts_with("ext\tregistered\t") && listing.ends_with("\ta log\n"),
        "{listing}"
    );
    assert_eq!(jobs.ok(&["wait", "ext"]), "ext\tregistered\n");
    assert_eq!(
        jobs.ok(&["logs", "ext", "--worker-prefix", "w"]),
        "==> w/ext <==\nfrom outside\n"
    );
    for (args, code) in [
        (vec!["register", "ext", "--log", log], 1),
        (vec!["register", "x y", "--log", log], 2),
        (vec!["register", "rel", "--log", "relative.log"], 2),
        (vec!["register", "gone", "--log", "/nonexistent/x.log"], 2),
        (vec!["register", "nolog"], 2),
    ] {
        assert_eq!(jobs.run(&args).code, Some(code), "{args:?}");
    }
}

#[test]
fn following_one_job_prefixes_its_lines_and_stops_its_tail() {
    let jobs = Jobs::new("follow-one");
    jobs.start("web", "echo first; sleep 1; echo second; sleep 30");
    let mut child = jobs.spawn(&["logs", "web", "--follow", "--worker-prefix", "w"]);
    let out = lines_of(child.stdout.take().unwrap());
    assert_eq!(next_line(&out), "\x1b[1;31mw/web\x1b[0m first");
    assert_eq!(next_line(&out), "\x1b[1;31mw/web\x1b[0m second");
    let log = jobs.sb.path("jobs/web/log");
    let log = log.to_str().unwrap();
    assert!(!processes_with(&format!("tail -n 200 -f -- {log}")).is_empty());

    send(child.id(), libc::SIGTERM);
    assert_eq!(wait_exit(&mut child), Some(143));
    let end = Instant::now() + Duration::from_secs(10);
    while !processes_with(&format!("-f -- {log}")).is_empty() {
        assert!(Instant::now() < end, "tail -f outlived the follow");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn following_starts_at_the_requested_number_of_lines() {
    let jobs = Jobs::new("follow-lines");
    jobs.start("old", "printf '1\\n2\\n3\\n4\\n'; sleep 30");
    // Let the job write its lines first.
    let end = Instant::now() + Duration::from_secs(10);
    while jobs.sb.read("jobs/old/log").lines().count() < 4 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut child = jobs.spawn(&["logs", "old", "-f", "--lines", "2", "--worker-prefix", "w"]);
    let out = lines_of(child.stdout.take().unwrap());
    assert_eq!(next_line(&out), "\x1b[1;31mw/old\x1b[0m 3");
    assert_eq!(next_line(&out), "\x1b[1;31mw/old\x1b[0m 4");
    send(child.id(), libc::SIGINT);
    assert_eq!(wait_exit(&mut child), Some(130));
}

#[test]
fn following_all_jobs_waits_for_the_first_one_and_picks_up_later_ones() {
    let jobs = Jobs::new("follow-all");
    let mut child = jobs.spawn(&["logs", "--follow", "--worker-prefix", "w"]);
    let out = lines_of(child.stdout.take().unwrap());
    let err = lines_of(child.stderr.take().unwrap());
    assert!(next_line(&err).contains("waiting for jobs..."));

    jobs.start("one", "echo from-one; sleep 30");
    assert_eq!(next_line(&out), "\x1b[1;31mw/one\x1b[0m from-one");
    jobs.start("two", "echo from-two; sleep 30");
    assert_eq!(next_line(&out), "\x1b[1;32mw/two\x1b[0m from-two");

    send(child.id(), libc::SIGTERM);
    assert_eq!(wait_exit(&mut child), Some(143));
}

#[test]
fn quiet_following_does_not_announce_that_it_waits() {
    let jobs = Jobs::new("follow-quiet");
    let mut child = jobs.spawn(&["logs", "--follow", "--quiet", "--worker-prefix", "w"]);
    let err = lines_of(child.stderr.take().unwrap());
    assert!(err.recv_timeout(Duration::from_millis(2500)).is_err());
    send(child.id(), libc::SIGTERM);
    wait_exit(&mut child);
}

#[test]
fn a_registered_log_is_followed_from_its_own_path() {
    let jobs = Jobs::new("follow-registered");
    let external = jobs.sb.path("external.log");
    std::fs::write(&external, "already\n").unwrap();
    jobs.ok(&["register", "ext", "--log", external.to_str().unwrap()]);
    let mut child = jobs.spawn(&["logs", "ext", "--follow", "--worker-prefix", "w"]);
    let out = lines_of(child.stdout.take().unwrap());
    assert_eq!(next_line(&out), "\x1b[1;31mw/ext\x1b[0m already");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&external)
        .unwrap();
    writeln!(file, "later").unwrap();
    assert_eq!(next_line(&out), "\x1b[1;31mw/ext\x1b[0m later");
    send(child.id(), libc::SIGTERM);
    assert_eq!(wait_exit(&mut child), Some(143));
}

#[test]
fn following_an_unknown_job_fails() {
    let jobs = Jobs::new("follow-unknown");
    let out = jobs.run(&["logs", "nope", "--follow"]);
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("unknown job"), "{}", out.stderr);
}

#[test]
fn a_job_that_reads_stdin_sees_end_of_file_and_leaves_the_script_alone() {
    // The job runs with its own stdin: a command that reads it sees EOF and
    // does not eat the rest of the script that arrives on bash's stdin.
    let jobs = Jobs::new("stdin");
    jobs.start("reader", "cat; echo after-cat");
    assert_eq!(jobs.ok(&["wait", "reader"]), "reader\texit 0\n");
    assert_eq!(
        jobs.ok(&["logs", "reader", "--worker-prefix", "w"]),
        "==> w/reader <==\nafter-cat\n"
    );
}
