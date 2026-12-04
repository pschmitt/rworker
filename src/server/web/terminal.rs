//! Interactive worker SSH over a same-origin, authenticated WebSocket.

use super::{authorized, log_stream, name, same_origin};
use axum::Router;
use axum::extract::Path;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path as FilePath, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::io::{Interest, unix::AsyncFd};
use tokio::process::Child;
use tokio::sync::Semaphore;
use tokio::time::timeout;

static SESSIONS: Semaphore = Semaphore::const_new(8);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_INPUT: usize = 64 * 1024;

pub(super) fn routes() -> Router<PathBuf> {
    Router::new().route("/v1/ui/follow/ssh/{worker}", get(connect))
}

/// Close codes the console maps to a message. A browser cannot read the
/// status of a refused upgrade, so every refusal is an accepted upgrade that
/// closes at once with one of these.
const UNAUTHORIZED: u16 = log_stream::CLOSE_UNAUTHORIZED;
const FORBIDDEN: u16 = 4403;
const BUSY: u16 = 4503;
const FAILED: u16 = 4000;

async fn connect(
    Path(worker): Path<String>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let verdict = admit(&worker, &headers);
    upgrade
        .max_message_size(MAX_INPUT)
        .max_frame_size(MAX_INPUT)
        .on_upgrade(move |mut socket| async move {
            let (check, _permit) = match verdict {
                Ok(admitted) => admitted,
                Err((code, reason)) => return refuse(&mut socket, code, reason).await,
            };
            let Ok(Some(Ok(Message::Text(request)))) = timeout(IO_TIMEOUT, socket.recv()).await
            else {
                return refuse(&mut socket, FAILED, "No SSH request received.").await;
            };
            let Ok(request) = serde_json::from_str::<Connect>(&request) else {
                return refuse(&mut socket, FAILED, "Invalid SSH request.").await;
            };
            if check.is_err() && !log_stream::authorize_token(&request.token) {
                return refuse(&mut socket, UNAUTHORIZED, "SSH access denied.").await;
            }
            if session(&mut socket, &worker, request.size).await.is_err() {
                refuse(&mut socket, FAILED, "SSH session failed.").await;
            }
        })
        .into_response()
}

type Admitted = (
    Result<(), super::Failure>,
    tokio::sync::SemaphorePermit<'static>,
);

fn admit(worker: &str, headers: &HeaderMap) -> Result<Admitted, (u16, &'static str)> {
    if !same_origin(headers) {
        return Err((FORBIDDEN, "Invalid WebSocket origin."));
    }
    // A token holder is authorized by the first message (browsers cannot set
    // headers); anything else that fails is final.
    let check = authorized(headers);
    if let Err((status, message)) = check
        && status != StatusCode::UNAUTHORIZED
    {
        let code = if status == StatusCode::SERVICE_UNAVAILABLE {
            BUSY
        } else {
            FORBIDDEN
        };
        return Err((code, message));
    }
    name(worker).map_err(|_| (FAILED, "Invalid worker name."))?;
    let permit = SESSIONS
        .try_acquire()
        .map_err(|_| (BUSY, "Too many SSH sessions."))?;
    Ok((check, permit))
}

/// Tell the console why, as text for its status line, then close with CODE.
async fn refuse(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = send(socket, Message::Text(reason.into())).await;
    let _ = send(
        socket,
        Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })),
    )
    .await;
}

#[derive(Deserialize)]
struct Connect {
    #[serde(default)]
    token: String,
    size: Size,
}

#[derive(Deserialize)]
struct Size {
    cols: u16,
    rows: u16,
}

impl Size {
    fn apply(&self, fd: &File) -> io::Result<()> {
        if !(1..=512).contains(&self.cols) || !(1..=256).contains(&self.rows) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid terminal size",
            ));
        }
        let size = libc::winsize {
            ws_col: self.cols,
            ws_row: self.rows,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: fd is a live PTY and size points to a fully initialized winsize.
        syscall(unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &size) })
    }
}

fn syscall(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct SshProcess(Child);

impl Drop for SshProcess {
    fn drop(&mut self) {
        if let Some(pid) = self.0.id() {
            // SAFETY: this unreaped child is the leader of its own session and
            // the group ID is still reserved by that child.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
    }
}

fn spawn(worker: &str, size: Size) -> io::Result<(AsyncFd<File>, SshProcess)> {
    // SAFETY: successful posix_openpt returns a new descriptor owned by us.
    let fd = unsafe {
        libc::posix_openpt(libc::O_CLOEXEC | libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK)
    };
    syscall(fd)?;
    let master = unsafe { File::from_raw_fd(fd) };
    // SAFETY: fd is a live PTY master and path is a writable character buffer.
    let mut path = [0; 128];
    unsafe {
        syscall(libc::grantpt(fd))?;
        syscall(libc::unlockpt(fd))?;
        let result = libc::ptsname_r(fd, path.as_mut_ptr(), path.len());
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
    }
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: successful ptsname_r wrote a NUL-terminated path.
    let path = unsafe { CStr::from_ptr(path.as_ptr()) };
    // The service can itself be a session leader. Only the SSH child should
    // acquire this terminal, explicitly with TIOCSCTTY after setsid.
    let slave = OpenOptions::new()
        .custom_flags(libc::O_NOCTTY)
        .read(true)
        .write(true)
        .open(FilePath::new(std::ffi::OsStr::from_bytes(path.to_bytes())))?;
    size.apply(&master)?;
    // SAFETY: AsyncFd owns the nonblocking File and its descriptor stays open
    // and refers to this PTY for as long as the registration exists.
    let master = unsafe { AsyncFd::register(master) }.map_err(|error| error.into_parts().1)?;

    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["__web-ssh", worker])
        .env("TERM", "xterm-256color")
        .env_remove("SSH_CONNECTION")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: pre_exec only calls async-signal-safe syscalls. By this point the
    // child stdin is the PTY slave, which becomes its controlling terminal.
    unsafe {
        command.pre_exec(|| {
            syscall(libc::setsid())?;
            syscall(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0))
        });
    }
    let child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    Ok((master, SshProcess(child)))
}

async fn send(socket: &mut WebSocket, frame: Message) -> io::Result<()> {
    timeout(IO_TIMEOUT, socket.send(frame))
        .await?
        .map_err(io::Error::other)
}

async fn session(socket: &mut WebSocket, worker: &str, size: Size) -> io::Result<()> {
    let (pty, mut child) = spawn(worker, size)?;
    send(socket, Message::Text("SSH session opened.".into())).await?;
    let mut ping = tokio::time::interval(Duration::from_secs(20));
    let mut output = [0; 8192];
    let mut input = axum::body::Bytes::new();
    let mut write_deadline = tokio::time::Instant::now();
    loop {
        tokio::select! {
            result = pty.async_io(Interest::READABLE, |mut file| file.read(&mut output)) => {
                let count = match result {
                    Ok(0) => 0,
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => 0,
                    result => result?,
                };
                if count == 0 {
                    if let Ok(Ok(status)) = timeout(Duration::from_secs(1), child.0.wait()).await
                        && !status.success()
                    {
                        let message = status.code().map_or_else(
                            || "SSH process was terminated.".to_owned(),
                            |code| format!("SSH exited with status {code}."),
                        );
                        send(socket, Message::Text(message.into())).await?;
                    }
                    break;
                }
                send(socket, Message::Binary(output[..count].to_vec().into())).await?;
            }
            result = pty.async_io(Interest::WRITABLE, |mut file| file.write(&input)), if !input.is_empty() => {
                input = input.slice(result?..);
            }
            message = socket.recv(), if input.is_empty() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    input = bytes;
                    write_deadline = tokio::time::Instant::now() + IO_TIMEOUT;
                }
                Some(Ok(Message::Text(text))) => serde_json::from_str::<Size>(&text)?.apply(pty.get_ref())?,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => break,
            },
            _ = tokio::time::sleep_until(write_deadline), if !input.is_empty() => break,
            _ = ping.tick() => send(socket, Message::Ping(axum::body::Bytes::new())).await?,
        }
    }
    Ok(())
}
