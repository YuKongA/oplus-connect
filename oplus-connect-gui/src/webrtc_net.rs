//! Shared UDP socket binding, polling, and ICE candidate parsing for `str0m` WebRTC engines.
use anyhow::{Context, Result};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    time::Duration,
};
use str0m::Candidate;

#[cfg(unix)]
const UDP_RECV_BUF_CANDIDATES: [libc::c_int; 3] = [4 * 1024 * 1024, 2 * 1024 * 1024, 1024 * 1024];
#[cfg(unix)]
const UDP_SEND_BUF_CANDIDATES: [libc::c_int; 2] = [2 * 1024 * 1024, 1024 * 1024];

#[cfg(unix)]
fn set_socket_buffer(socket: &UdpSocket, opt: libc::c_int, candidates: &[libc::c_int]) {
    use std::os::fd::AsRawFd;

    let fd = socket.as_raw_fd();
    for &size in candidates {
        // SAFETY: `size` is a valid `c_int` buffer size passed to `setsockopt`.
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                opt,
                std::ptr::from_ref(&size).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc == 0 {
            return;
        }
    }
}

#[cfg(unix)]
fn configure_udp_buffers(socket: &UdpSocket) {
    set_socket_buffer(socket, libc::SO_RCVBUF, &UDP_RECV_BUF_CANDIDATES);
    set_socket_buffer(socket, libc::SO_SNDBUF, &UDP_SEND_BUF_CANDIDATES);
}

#[cfg(not(unix))]
fn configure_udp_buffers(_socket: &UdpSocket) {}

pub(crate) struct BoundSocket {
    pub(crate) socket: UdpSocket,
    pub(crate) local_addr: SocketAddr,
}

pub(crate) fn bind_udp_sockets() -> Result<Vec<BoundSocket>> {
    let mut ips = oplus_connect_daemon::net_utils::private_interface_ips();
    if ips.is_empty() {
        ips.push(Ipv4Addr::LOCALHOST);
    }
    let mut bound = Vec::new();
    for ip in ips {
        if let Ok(socket) = UdpSocket::bind(SocketAddr::new(IpAddr::V4(ip), 0))
            && socket.set_nonblocking(true).is_ok()
            && let Ok(local_addr) = socket.local_addr()
        {
            configure_udp_buffers(&socket);
            bound.push(BoundSocket { socket, local_addr });
        }
    }
    if bound.is_empty() {
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .context("binding fallback loopback WebRTC UDP socket")?;
        socket.set_nonblocking(true)?;
        configure_udp_buffers(&socket);
        let local_addr = socket.local_addr()?;
        bound.push(BoundSocket { socket, local_addr });
    }
    Ok(bound)
}

pub(crate) fn parse_remote_candidate(raw: &str) -> Option<Candidate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.strip_prefix("a=").unwrap_or(trimmed);
    Candidate::from_sdp_string(stripped).ok()
}

#[cfg(unix)]
pub(crate) fn poll_readable_socket(
    sockets: &[BoundSocket],
    wait: Duration,
) -> Result<Option<usize>> {
    use std::io::ErrorKind;
    use std::os::fd::AsRawFd;

    let mut fds: Vec<libc::pollfd> = sockets
        .iter()
        .map(|s| libc::pollfd {
            fd: s.socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let timeout_ms = wait.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
    // SAFETY: `fds` points to a contiguous array of `fds.len()` valid `pollfd` structs.
    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == ErrorKind::Interrupted {
            return Ok(None);
        }
        return Err(err).context("polling WebRTC UDP sockets");
    }
    if rc == 0 {
        return Ok(None);
    }
    Ok(fds
        .iter()
        .position(|pfd| (pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0))
}

#[cfg(not(unix))]
pub(crate) fn poll_readable_socket(
    sockets: &[BoundSocket],
    wait: Duration,
) -> Result<Option<usize>> {
    let mut probe = [0u8; 1];
    for (idx, bound) in sockets.iter().enumerate() {
        if bound.socket.peek(&mut probe).is_ok() {
            return Ok(Some(idx));
        }
    }
    std::thread::sleep(wait.min(Duration::from_millis(2)));
    for (idx, bound) in sockets.iter().enumerate() {
        if bound.socket.peek(&mut probe).is_ok() {
            return Ok(Some(idx));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_remote_candidates_with_or_without_attribute_prefix() {
        let plain = "candidate:1 1 udp 2130706175 192.168.1.5 50000 typ host";
        let prefixed = "a=candidate:1 1 udp 2130706175 192.168.1.5 50000 typ host";
        assert!(parse_remote_candidate(plain).is_some());
        assert!(parse_remote_candidate(prefixed).is_some());
        assert!(parse_remote_candidate("").is_none());
        assert!(parse_remote_candidate("   ").is_none());
    }
}
