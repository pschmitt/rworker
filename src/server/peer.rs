//! Who is on the other end of the control socket.
//!
//! Clients reach the socket as their own account: through an SSH forced
//! command, or through the local wrapper. The socket server reads the peer's
//! uid with `SO_PEERCRED`, maps it to an account name and hands it to the
//! request it spawns in `RWORKER_PEER_USER`. A request that carries it may
//! only act as that account: the user part of `--owner USER@DEVICE` must match
//! (the device part stays the client's own label). Without the variable the
//! request does not come through the socket (a unit or an administrator's
//! shell) and its owner is taken as given.
//!
//! Exceptions, who may assert any owner: root, the service account itself and
//! the web console's account (`RWORKER_WEB_WORKER_OWNER`), which acts for the
//! operator. `--force` stays the client's override of an ownership mismatch,
//! so the members of the socket's group remain trusted with each other's
//! ad-hoc workers.

use std::io;
use std::os::fd::RawFd;

/// The account of the connecting process, set by the socket server.
pub(super) const ENV: &str = "RWORKER_PEER_USER";

/// The account name of the peer of a connected Unix socket. `None` when the
/// descriptor is not a socket at all (an administrator running the handler by
/// hand).
pub(super) fn of_connection(fd: RawFd) -> io::Result<Option<String>> {
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the buffer is a ucred and `length` is its size.
    let status = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut credentials).cast(),
            &mut length,
        )
    };
    if status != 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ENOTSOCK) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    Ok(Some(user_name(credentials.uid)))
}

/// The name of an account, or `#UID` when it has none (which no owner matches).
pub(super) fn user_name(uid: libc::uid_t) -> String {
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: the entry and buffer outlive the call; the name is copied out
    // before either is dropped.
    unsafe {
        libc::getpwuid_r(
            uid,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        );
        if found.is_null() {
            return format!("#{uid}");
        }
        std::ffi::CStr::from_ptr(entry.pw_name)
            .to_string_lossy()
            .into_owned()
    }
}

/// The accounts that may assert any owner besides root.
fn trusted_accounts() -> Vec<String> {
    // SAFETY: geteuid has no preconditions.
    let mut accounts = vec![user_name(unsafe { libc::geteuid() })];
    accounts.extend(
        std::env::var("RWORKER_WEB_WORKER_OWNER")
            .ok()
            .filter(|account| !account.is_empty()),
    );
    accounts
}

/// Whether `owner` (`USER@DEVICE`, or just `USER`) is allowed for a peer.
pub(super) fn check(
    peer: Option<&str>,
    trusted: &[String],
    owner: Option<&str>,
) -> Result<(), String> {
    let Some(peer) = peer.filter(|peer| !peer.is_empty()) else {
        return Ok(());
    };
    if peer == "root" || trusted.iter().any(|account| account == peer) {
        return Ok(());
    }
    match owner.filter(|owner| !owner.is_empty()) {
        None => Err(format!("--owner is required (this connection is {peer})")),
        Some(owner) if owner.split('@').next() == Some(peer) => Ok(()),
        Some(owner) => Err(format!(
            "owner {owner} does not belong to {peer}, the account of this connection"
        )),
    }
}

/// [`check`] for the request being served, in its environment.
pub(super) fn verify_owner(owner: Option<&str>) -> Result<(), String> {
    let peer = std::env::var(ENV).ok();
    check(peer.as_deref(), &trusted_accounts(), owner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    fn trusted() -> Vec<String> {
        vec!["rworker".into(), "operator".into()]
    }

    #[test]
    fn a_peer_acts_only_as_itself() {
        let check = |peer, owner| check(peer, &trusted(), owner);
        assert!(check(Some("alice"), Some("alice@laptop")).is_ok());
        assert!(check(Some("alice"), Some("alice")).is_ok());
        assert!(check(Some("alice"), Some("bob@laptop")).is_err());
        assert!(
            check(Some("alice"), Some("alicia@laptop")).is_err(),
            "a prefix is not a match"
        );
        assert!(check(Some("alice"), Some("bob@alice")).is_err());
        // Leaving the owner out must not skip the check.
        assert!(check(Some("alice"), None).is_err());
        assert!(check(Some("alice"), Some("")).is_err());
        // An account without a name matches no owner.
        assert!(check(Some("#4711"), Some("alice@laptop")).is_err());
    }

    #[test]
    fn root_the_service_and_the_console_may_assert_any_owner() {
        for peer in ["root", "rworker", "operator"] {
            assert!(check(Some(peer), &trusted(), Some("bob@phone")).is_ok());
            assert!(check(Some(peer), &trusted(), None).is_ok());
        }
    }

    #[test]
    fn requests_outside_the_socket_are_trusted() {
        assert!(check(None, &trusted(), Some("anyone@host")).is_ok());
        assert!(check(Some(""), &trusted(), None).is_ok());
    }

    #[test]
    fn the_peer_of_a_socket_is_its_creator() {
        let (left, _right) = UnixStream::pair().unwrap();
        // SAFETY: geteuid has no preconditions.
        let me = user_name(unsafe { libc::geteuid() });
        assert_eq!(of_connection(left.as_raw_fd()).unwrap(), Some(me));
    }

    #[test]
    fn a_descriptor_that_is_no_socket_has_no_peer() {
        let file = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(of_connection(file.as_raw_fd()).unwrap(), None);
    }
}
