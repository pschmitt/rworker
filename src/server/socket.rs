//! Local control transport. Requests are a JSON argv line followed by EOF.
//! Responses carry stream tags so progress remains on stderr.

use std::io::{self, BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;

use crate::ctx::{Fail, R};

pub(crate) fn request(path: &str, args: &[String]) -> R {
    match exchange(path, args) {
        Ok(0) => Ok(()),
        Ok(code) => Err(Fail(code)),
        Err(error) => {
            eprintln!("rworker control socket: {error}");
            Err(Fail(1))
        }
    }
}

/// A relay run by an SSH forced command: when the SSH session ends, sshd
/// closes our stdout, which shows as POLLERR or POLLHUP. Exit then, which
/// closes the control socket and lets the controller stop the request.
/// (Not stdin: an `ssh -n` client has it at EOF from the start.)
fn exit_with_the_session() {
    std::thread::spawn(|| {
        loop {
            let mut poll = libc::pollfd {
                fd: 1,
                events: 0,
                revents: 0,
            };
            // SAFETY: one valid pollfd; the timeout bounds the wait.
            let ready = unsafe { libc::poll(&mut poll, 1, 500) };
            if ready > 0 && poll.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                std::process::exit(128 + libc::SIGHUP);
            }
        }
    });
}

fn exchange(path: &str, args: &[String]) -> io::Result<i32> {
    let mut socket = UnixStream::connect(path)?;
    exit_with_the_session();
    serde_json::to_writer(&mut socket, args)?;
    socket.write_all(b"\n")?;
    socket.shutdown(Shutdown::Write)?;
    let mut reader = BufReader::new(socket);
    let mut frame = Vec::new();
    loop {
        frame.clear();
        if reader.read_until(b'\n', &mut frame)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "missing exit status",
            ));
        }
        match frame[0] {
            b'o' | b'b' => {
                let mut out = io::stdout().lock();
                let bytes = &frame[1..];
                out.write_all(if frame[0] == b'b' {
                    bytes.strip_suffix(b"\n").unwrap_or(bytes)
                } else {
                    bytes
                })?;
                out.flush()?;
            }
            b'e' => io::stderr().lock().write_all(&frame[1..])?,
            b'x' => {
                return std::str::from_utf8(&frame[1..])
                    .ok()
                    .and_then(|status| status.trim().parse::<u8>().ok())
                    .map(i32::from)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "invalid exit status")
                    });
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown response frame",
                ));
            }
        }
    }
}

/// Whether a socket client may run this command. Daemons and maintenance
/// passes (`autoscale`, the reapers, the inventory and agent APIs) run from
/// their own units and are never started through the socket.
fn client_action(args: &[String]) -> bool {
    match args {
        [action, rest @ ..] if action == "ls" => rest.is_empty() || rest == ["--fresh"],
        [action, ..] => {
            matches!(
                action.as_str(),
                "profiles"
                    | "up"
                    | "down"
                    | "extend"
                    | "topic"
                    | "claim"
                    | "niks3-token"
                    | "lifecycle-events"
                    | "__builder-history"
                    | "__builder-logs"
                    | "__builder-preview"
            ) || action.split_once('-').is_some_and(|(forge, command)| {
                matches!(forge, "github" | "gitlab")
                    && matches!(
                        command,
                        "up" | "status" | "down" | "mesh-setup" | "mesh-status"
                    )
            })
        }
        [] => false,
    }
}

/// How long a request whose client went away may take to clean up (for
/// example `up` deleting a half-created server) before it is killed.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(20);

/// Ask the request to stop with SIGTERM, wait for it up to `grace`, then kill
/// it. The reader threads end when the child's pipes close.
fn stop(child: &mut std::process::Child, grace: std::time::Duration) {
    // SAFETY: kill only signals the process this handle still owns; it has
    // not been waited for yet.
    if unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) } != 0 {
        let _ = child.kill();
        return;
    }
    let deadline = std::time::Instant::now() + grace;
    while std::time::Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = child.kill();
}

/// Whether the peer of a connected Unix socket has closed it completely.
/// A half-close (the client's `shutdown(Write)` after its request) is not
/// that: POLLHUP only appears once both directions are shut down.
fn client_gone(fd: std::os::fd::RawFd) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: 0,
        revents: 0,
    };
    // SAFETY: one valid pollfd, zero timeout.
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready > 0 && poll.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

/// Until `done`, watch the client; when it goes away, send the request
/// SIGTERM, and SIGKILL it if it is not finished within `grace`.
fn watch_client(
    fd: std::os::fd::RawFd,
    pid: libc::pid_t,
    grace: std::time::Duration,
    done: &std::sync::atomic::AtomicBool,
) {
    use std::sync::atomic::Ordering::SeqCst;
    let pause = std::time::Duration::from_millis(100);
    while !done.load(SeqCst) {
        if client_gone(fd) {
            eprintln!("control client left; stopping its request");
            // SAFETY: the child is reaped only after the threads finish, so
            // the pid still names it.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let deadline = std::time::Instant::now() + grace;
            while std::time::Instant::now() < deadline {
                if done.load(SeqCst) {
                    return;
                }
                std::thread::sleep(pause);
            }
            if !done.load(SeqCst) {
                // SAFETY: as above.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            return;
        }
        std::thread::sleep(pause);
    }
}

/// Serve one connection, with stdin and stdout attached to the accepted socket.
pub(crate) fn serve(config: &str) -> R {
    match serve_connection(config) {
        Ok(()) => Ok(()),
        Err(error) => {
            eprintln!("rworker control connection: {error}");
            Err(Fail(1))
        }
    }
}

fn serve_connection(config: &str) -> io::Result<()> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc::sync_channel;

    const MAX_REQUEST: u64 = 256 * 1024;
    let mut request = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST + 1)
        .read_until(b'\n', &mut request)?;
    if request.len() as u64 > MAX_REQUEST || !request.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid control request size",
        ));
    }
    let args: Vec<String> = serde_json::from_slice(&request)?;
    // The account on the other end, from the kernel: requests may only act
    // as it (see `peer`). Not a socket: an administrator's own shell.
    let peer = super::peer::of_connection(0)?;
    if !client_action(&args) {
        io::stdout()
            .lock()
            .write_all(b"eInvalid control command\nx2\n")?;
        return Ok(());
    }
    if let [action, flag, cursor] = args.as_slice()
        && action == "lifecycle-events"
        && flag == "--watch"
        && let Ok(cursor) = cursor.parse()
        && let Some(dir) = crate::event_history::directory()
    {
        let mut out = io::stdout().lock();
        return crate::event_history::watch(&dir, cursor, |event| {
            out.write_all(b"o")?;
            if let Some(event) = event {
                serde_json::to_writer(&mut out, event)?;
            }
            out.write_all(b"\n")?;
            out.flush()
        })
        .or_else(|error| {
            if matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            ) {
                Ok(())
            } else {
                Err(error)
            }
        });
    }
    if matches!(args.as_slice(), [action, rest @ ..] if action == "ls" && (rest.is_empty() || rest == ["--fresh"]))
        && let Some(dir) = super::inventory_cache::directory()
    {
        let result = super::inventory_cache::list(&dir, args.len() == 2);
        let mut out = io::stdout().lock();
        match result {
            Ok(workers) => {
                out.write_all(b"o")?;
                serde_json::to_writer(&mut out, &workers)?;
                out.write_all(b"\nx0\n")?;
            }
            Err(error) => write!(out, "e{error}\nx1\n")?,
        }
        return out.flush();
    }
    let binary_output = args
        .first()
        .is_some_and(|action| matches!(action.as_str(), "__builder-logs" | "__builder-preview"));
    let mut command = Command::new(std::env::current_exe()?);
    // Never inherit a peer from our own environment.
    command.env_remove(super::peer::ENV);
    if let Some(peer) = &peer {
        command.env(super::peer::ENV, peer);
    }
    let mut child = command
        .args(["server", config])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let (send, receive) = sync_channel(16);
    let pipes: [(u8, Option<Box<dyn Read + Send>>); 2] = [
        (b'o', child.stdout.take().map(|pipe| Box::new(pipe) as _)),
        (b'e', child.stderr.take().map(|pipe| Box::new(pipe) as _)),
    ];
    let pid = child.id() as libc::pid_t;
    let done = std::sync::atomic::AtomicBool::new(false);
    let forwarded = std::thread::scope(|scope| {
        // The client half-closes its write side after the request, so only a
        // full close counts as leaving: the request then stops and cleans up
        // instead of running on for nobody.
        scope.spawn(|| watch_client(1, pid, STOP_GRACE, &done));
        for (tag, pipe) in pipes {
            let Some(pipe) = pipe else { continue };
            let send = send.clone();
            scope.spawn(move || {
                let mut reader = BufReader::new(pipe);
                loop {
                    let mut frame = vec![tag];
                    match reader.read_until(b'\n', &mut frame) {
                        Ok(0) => break,
                        Ok(_) => {
                            if !frame.ends_with(b"\n") {
                                if binary_output && tag == b'o' {
                                    frame[0] = b'b';
                                }
                                frame.push(b'\n');
                            }
                            if send.send(Ok(frame)).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = send.send(Err(error));
                            break;
                        }
                    }
                }
            });
        }
        drop(send);
        let result = (|| -> io::Result<()> {
            let mut out = io::stdout().lock();
            while let Ok(frame) = receive.recv() {
                out.write_all(&frame?)?;
                out.flush()?;
            }
            Ok(())
        })();
        drop(receive);
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        if result.is_err() {
            stop(&mut child, STOP_GRACE);
        }
        result
    });
    let status = child.wait()?;
    forwarded?;
    use std::os::unix::process::ExitStatusExt;
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
    let mut out = io::stdout().lock();
    writeln!(out, "x{code}")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::{client_action, client_gone, stop, watch_client};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn shell(script: &str) -> std::process::Child {
        let child = Command::new("sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Let the shell install its trap before the signal arrives.
        std::thread::sleep(Duration::from_millis(300));
        child
    }

    #[test]
    fn only_a_full_close_counts_as_the_client_leaving() {
        let (server, client) = UnixStream::pair().unwrap();
        assert!(!client_gone(server.as_raw_fd()));
        // What `rworker` does after sending its request.
        client.shutdown(std::net::Shutdown::Write).unwrap();
        assert!(
            !client_gone(server.as_raw_fd()),
            "half-close is not leaving"
        );
        drop(client);
        // A child that another test forks at this moment holds a copy of the
        // client end until it execs, so the hangup can come a moment later.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !client_gone(server.as_raw_fd()) {
            assert!(std::time::Instant::now() < deadline, "full close not seen");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_vanished_client_stops_its_request_with_sigterm() {
        let (server, client) = UnixStream::pair().unwrap();
        let mut child = shell("trap 'exit 7' TERM; while :; do sleep 0.05; done");
        let pid = child.id() as libc::pid_t;
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| watch_client(server.as_raw_fd(), pid, Duration::from_secs(10), &done));
            std::thread::sleep(Duration::from_millis(300));
            assert!(
                child.try_wait().unwrap().is_none(),
                "still running while the client is there"
            );
            drop(client);
            let status = child.wait().unwrap();
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(status.code(), Some(7), "{status:?}");
        });
    }

    #[test]
    fn a_request_that_handles_sigterm_gets_to_finish_its_cleanup() {
        let mut child = shell("trap 'echo cleaned; exit 7' TERM; while :; do sleep 0.05; done");
        let started = Instant::now();
        stop(&mut child, Duration::from_secs(10));
        assert!(started.elapsed() < Duration::from_secs(5));
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(7), "{status:?}");
    }

    #[test]
    fn a_request_that_ignores_sigterm_is_killed_after_the_grace_period() {
        let mut child = shell("trap '' TERM; while :; do sleep 0.05; done");
        let started = Instant::now();
        stop(&mut child, Duration::from_millis(400));
        let status = child.wait().unwrap();
        assert!(started.elapsed() >= Duration::from_millis(400));
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
    }

    fn allowed(args: &[&str]) -> bool {
        client_action(
            &args
                .iter()
                .map(|arg| (*arg).to_string())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn socket_clients_cannot_start_daemons_or_reapers() {
        for args in [
            &["autoscale"][..],
            &["autoscale", "--once"],
            &["reap"],
            &["reap", "--dry-run"],
            &["github-reap"],
            &["gitlab-reap"],
            &["refresh-inventory"],
            &["inventory-api", "/run/x"],
            &["github-agent-api", "/run/x"],
            &["ls", "--json"],
            &[],
        ] {
            assert!(!allowed(args), "{args:?}");
        }
        for args in [
            &["ls"][..],
            &["ls", "--fresh"],
            &["up", "--ttl", "1h"],
            &["down", "w", "--force"],
            &["profiles"],
            &["lifecycle-events", "--watch", "0"],
            &["__builder-logs", "x"],
            &["github-up"],
            &["gitlab-mesh-status", "x"],
        ] {
            assert!(allowed(args), "{args:?}");
        }
    }
}
