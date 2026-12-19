//! Mark the packets the client sends ahead of bulk traffic on the local
//! network.
//!
//! Input and control messages are small and each one is a wait somebody
//! feels; on Wi-Fi they queue behind whatever else the device uploads
//! (a sync, a backup, a video call). A Wi-Fi access point with WMM, the
//! device's own Wi-Fi driver and managed switches all pick a queue by the
//! packet's DSCP. Expedited Forwarding (46) is the one RFC 8325 maps to the
//! voice queue, which Wi-Fi serves first; Linux and Android follow it for
//! the device's own uplink. `SO_PRIORITY` puts the packets in the first band
//! of the device's own queueing too.
//!
//! Only toward private, link-local and loopback addresses: routers on the
//! internet reset the mark at best and drop marked packets at worst, and a
//! VPN does not carry it to the host.
//!
//! Windows ignores `IP_TOS` from applications. There the socket joins a
//! qWAVE flow of the voice traffic type for its destination, as Moonlight
//! does: Windows then marks the packets itself (the Wi-Fi voice queue,
//! DSCP where the network policy lets an application have it).

use std::io;
#[cfg_attr(windows, allow(unused_imports))]
use std::net::{IpAddr, SocketAddr, UdpSocket};

/// Expedited Forwarding, in the TOS byte (DSCP 46 << 2).
pub const DSCP_EXPEDITED_FORWARDING: u8 = 46 << 2;

/// How [`mark_interactive`] marks the packets here, for the logs.
pub const MARK: &str = if cfg!(windows) {
    "qWAVE voice traffic"
} else {
    "DSCP EF"
};

/// Marks `socket`'s packets toward `remote` for interactive traffic, when
/// `remote` is on the local network. Returns whether it marked them.
pub fn mark_interactive(socket: &UdpSocket, remote: &SocketAddr) -> io::Result<bool> {
    let ip = remote.ip().to_canonical();
    if !crate::is_private_address(ip) {
        return Ok(false);
    }
    #[cfg(windows)]
    sys::mark(socket, SocketAddr::new(ip, remote.port()))?;
    #[cfg(not(windows))]
    sys::mark(socket, ip, DSCP_EXPEDITED_FORWARDING)?;
    Ok(true)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod sys {
    use std::os::fd::AsRawFd;

    use super::*;

    const SOL_SOCKET: i32 = 1;
    const SO_PRIORITY: i32 = 12;
    const IPPROTO_IP: i32 = 0;
    const IP_TOS: i32 = 1;
    const IPPROTO_IPV6: i32 = 41;
    const IPV6_TCLASS: i32 = 67;
    /// `TC_PRIO_INTERACTIVE`, the highest an unprivileged socket may ask.
    const PRIORITY_INTERACTIVE: i32 = 6;

    unsafe extern "C" {
        fn setsockopt(fd: i32, level: i32, name: i32, value: *const std::ffi::c_void, len: u32) -> i32;
    }

    fn set(socket: &UdpSocket, level: i32, name: i32, value: i32) -> io::Result<()> {
        // SAFETY: setsockopt on a socket we own, with an i32 option value.
        let result = unsafe { setsockopt(socket.as_raw_fd(), level, name, (&raw const value).cast(), 4) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn mark(socket: &UdpSocket, remote: IpAddr, tos: u8) -> io::Result<()> {
        // The socket's family, not the remote's: an IPv6 socket talking to
        // an IPv4-mapped address takes the IPv4 option as well.
        match socket.local_addr()? {
            SocketAddr::V4(_) => set(socket, IPPROTO_IP, IP_TOS, i32::from(tos))?,
            SocketAddr::V6(_) => {
                set(socket, IPPROTO_IPV6, IPV6_TCLASS, i32::from(tos))?;
                if remote.is_ipv4() {
                    set(socket, IPPROTO_IP, IP_TOS, i32::from(tos))?;
                }
            }
        }
        // Best effort: the mark above is what the network reads.
        let _ = set(socket, SOL_SOCKET, SO_PRIORITY, PRIORITY_INTERACTIVE);
        Ok(())
    }
}

#[cfg(windows)]
mod sys {
    use std::os::windows::io::AsRawSocket;
    use std::sync::OnceLock;

    use windows_sys::Win32::NetworkManagement::QoS::{
        QOS_NON_ADAPTIVE_FLOW, QOS_VERSION, QOSAddSocketToFlow, QOSCreateHandle, QOSTrafficTypeVoice,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKET};

    use super::*;

    /// The process' qWAVE handle; its flows end with their sockets.
    fn handle() -> io::Result<usize> {
        static HANDLE: OnceLock<Result<usize, i32>> = OnceLock::new();
        let handle = HANDLE.get_or_init(|| {
            let version = QOS_VERSION {
                MajorVersion: 1,
                MinorVersion: 0,
            };
            let mut handle = std::ptr::null_mut();
            // SAFETY: writes one handle, kept for the life of the process.
            if unsafe { QOSCreateHandle(&version, &mut handle) } == 0 {
                return Err(io::Error::last_os_error().raw_os_error().unwrap_or(0));
            }
            Ok(handle as usize)
        });
        handle.map_err(io::Error::from_raw_os_error)
    }

    /// `remote` as the socket's own family takes it (an IPv6 socket sends
    /// to IPv4 hosts at their mapped address).
    pub(super) enum Destination {
        V4(SOCKADDR_IN),
        V6(SOCKADDR_IN6),
    }

    pub(super) fn destination(socket: &UdpSocket, remote: SocketAddr) -> io::Result<Destination> {
        let v6 = match (socket.local_addr()?, remote) {
            (SocketAddr::V4(_), SocketAddr::V4(v4)) => {
                // SAFETY: SOCKADDR_IN is plain old data; zero is its unset state.
                let mut addr: SOCKADDR_IN = unsafe { std::mem::zeroed() };
                addr.sin_family = AF_INET;
                addr.sin_port = v4.port().to_be();
                addr.sin_addr.S_un.S_addr = u32::from_ne_bytes(v4.ip().octets());
                return Ok(Destination::V4(addr));
            }
            (SocketAddr::V4(_), SocketAddr::V6(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "IPv6 host on an IPv4 socket",
                ));
            }
            (SocketAddr::V6(_), SocketAddr::V4(v4)) => {
                std::net::SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0)
            }
            (SocketAddr::V6(_), SocketAddr::V6(v6)) => v6,
        };
        // SAFETY: as above.
        let mut addr: SOCKADDR_IN6 = unsafe { std::mem::zeroed() };
        addr.sin6_family = AF_INET6;
        addr.sin6_port = v6.port().to_be();
        addr.sin6_flowinfo = v6.flowinfo().to_be();
        addr.sin6_addr.u.Byte = v6.ip().octets();
        addr.Anonymous.sin6_scope_id = v6.scope_id();
        Ok(Destination::V6(addr))
    }

    pub(super) fn mark(socket: &UdpSocket, remote: SocketAddr) -> io::Result<()> {
        let handle = handle()?;
        let destination = destination(socket, remote)?;
        let address: *const SOCKADDR = match &destination {
            Destination::V4(addr) => (addr as *const SOCKADDR_IN).cast(),
            Destination::V6(addr) => (addr as *const SOCKADDR_IN6).cast(),
        };
        let mut flow = 0u32;
        // SAFETY: the handle lives for the process, the socket is open, and
        // the address outlives the call.
        let added = unsafe {
            QOSAddSocketToFlow(
                handle as _,
                socket.as_raw_socket() as SOCKET,
                address,
                QOSTrafficTypeVoice,
                QOS_NON_ADAPTIVE_FLOW,
                &mut flow,
            )
        };
        if added == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
mod sys {
    use super::*;

    pub(super) fn mark(_socket: &UdpSocket, _remote: IpAddr, _tos: u8) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn local_hosts_join_a_qwave_flow_and_internet_hosts_are_left_alone() {
        let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
        assert!(mark_interactive(&socket, &"192.168.1.20:47999".parse().unwrap()).unwrap());
        let other = UdpSocket::bind("0.0.0.0:0").unwrap();
        for host in ["203.0.113.7:47999", "100.64.0.9:47999"] {
            assert!(!mark_interactive(&other, &host.parse().unwrap()).unwrap(), "{host}");
        }
    }

    #[test]
    fn ipv6_sockets_reach_ipv4_hosts_at_their_mapped_address() {
        if let Ok(socket) = UdpSocket::bind("[::]:0") {
            match sys::destination(&socket, "10.0.0.5:47999".parse().unwrap()).unwrap() {
                sys::Destination::V6(addr) => {
                    assert_eq!(u16::from_be(addr.sin6_port), 47999);
                    let mapped: std::net::Ipv6Addr = "::ffff:10.0.0.5".parse().unwrap();
                    // SAFETY: the address was written as bytes.
                    assert_eq!(unsafe { addr.sin6_addr.u.Byte }, mapped.octets());
                }
                sys::Destination::V4(_) => panic!("an IPv6 socket takes IPv6 addresses"),
            }
        }
        let v4 = UdpSocket::bind("0.0.0.0:0").unwrap();
        match sys::destination(&v4, "192.168.0.9:5".parse().unwrap()).unwrap() {
            sys::Destination::V4(addr) => {
                assert_eq!(u16::from_be(addr.sin_port), 5);
                // SAFETY: as above.
                assert_eq!(unsafe { addr.sin_addr.S_un.S_addr }.to_ne_bytes(), [192, 168, 0, 9]);
            }
            sys::Destination::V6(_) => panic!("an IPv4 socket takes IPv4 addresses"),
        }
        assert!(sys::destination(&v4, "[fe80::1]:1".parse().unwrap()).is_err());
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    fn option(socket: &UdpSocket, level: i32, name: i32) -> i32 {
        unsafe extern "C" {
            fn getsockopt(fd: i32, level: i32, name: i32, value: *mut std::ffi::c_void, len: *mut u32) -> i32;
        }
        let mut value: i32 = -1;
        let mut len: u32 = 4;
        // SAFETY: getsockopt on a socket we own, into an i32.
        assert_eq!(
            unsafe { getsockopt(socket.as_raw_fd(), level, name, (&raw mut value).cast(), &mut len) },
            0
        );
        value
    }

    #[test]
    fn packets_to_the_local_network_are_marked() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let host: SocketAddr = "192.168.1.20:47999".parse().unwrap();
        assert!(mark_interactive(&socket, &host).unwrap());
        assert_eq!(option(&socket, 0, 1), i32::from(DSCP_EXPEDITED_FORWARDING));
        assert_eq!(option(&socket, 1, 12), 6);
    }

    #[test]
    fn packets_to_the_internet_are_not() {
        let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
        for host in ["203.0.113.7:47999", "100.64.0.9:47999", "[2001:db8::1]:47999"] {
            assert!(!mark_interactive(&socket, &host.parse().unwrap()).unwrap(), "{host}");
        }
        assert_eq!(option(&socket, 0, 1), 0);
    }

    #[test]
    fn ipv6_sockets_mark_their_traffic_class() {
        let Ok(socket) = UdpSocket::bind("[::1]:0") else {
            return; // no IPv6 on this machine
        };
        assert!(mark_interactive(&socket, &"[fe80::1]:47999".parse().unwrap()).unwrap());
        assert_eq!(option(&socket, 41, 67), i32::from(DSCP_EXPEDITED_FORWARDING));
    }
}
