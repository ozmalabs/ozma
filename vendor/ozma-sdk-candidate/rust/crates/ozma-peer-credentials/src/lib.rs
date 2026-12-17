// SPDX-License-Identifier: MIT
//! Kernel-derived peer identity for local Unix-domain broker sockets.
//!
//! The caller must keep the accepted socket open while collecting credentials
//! and must bind this process identity to current app/session policy. These
//! credentials identify a process; they do not establish an app identity.

use ozma_broker_contracts::PeerCredentials;
use std::io;
use std::os::fd::RawFd;

#[cfg(target_os = "linux")]
pub fn peer_credentials(fd: RawFd) -> io::Result<PeerCredentials> {
    let mut credentials = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `credentials` is writable for `length`; `fd` is borrowed from
    // the accepted socket for the duration of this call.
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            credentials.as_mut_ptr().cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected SO_PEERCRED size",
        ));
    }
    // SAFETY: getsockopt succeeded and returned the exact `ucred` size.
    let credentials = unsafe { credentials.assume_init() };
    if credentials.pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid peer pid",
        ));
    }
    Ok(PeerCredentials {
        pid: credentials.pid as u32,
        uid: credentials.uid,
        gid: credentials.gid,
    })
}

#[cfg(target_os = "macos")]
pub fn peer_credentials(fd: RawFd) -> io::Result<PeerCredentials> {
    let mut uid = 0 as libc::uid_t;
    let mut gid = 0 as libc::gid_t;
    // SAFETY: both output pointers are valid and `fd` is borrowed from the
    // accepted socket for the duration of this call.
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }

    let mut pid = 0 as libc::pid_t;
    let mut length = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `pid` is writable for `length`; `fd` is borrowed from the
    // accepted socket for the duration of this call.
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize != std::mem::size_of::<libc::pid_t>() || pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid LOCAL_PEERPID response",
        ));
    }
    Ok(PeerCredentials {
        pid: pid as u32,
        uid,
        gid,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn peer_credentials(_fd: RawFd) -> io::Result<PeerCredentials> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Unix peer credentials are unsupported on this host",
    ))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn accepted_socket_reports_kernel_peer_pid_uid_and_gid() {
        let (server, _client) = UnixStream::pair().unwrap();
        let credentials = peer_credentials(server.as_raw_fd()).unwrap();
        assert_eq!(credentials.pid, std::process::id());
        // The peer is this process. Compare against its effective IDs because
        // macOS getpeereid reports effective UID/GID.
        assert_eq!(credentials.uid, unsafe { libc::geteuid() });
        assert_eq!(credentials.gid, unsafe { libc::getegid() });
    }

    #[test]
    fn invalid_descriptor_fails_closed() {
        let error = peer_credentials(-1).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::Unsupported);
    }
}
