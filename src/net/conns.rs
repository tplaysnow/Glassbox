//! This PC's TCP and UDP endpoints with their owning processes (like netstat -ano / TCPView).

use std::ffi::c_void;
use std::mem::{align_of, size_of};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetExtendedTcpTable, GetExtendedUdpTable, GetUnicastIpAddressTable, SetTcpEntry,
    MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_LH, MIB_TCPROW_LH_0, MIB_TCPROW_OWNER_PID, MIB_TCP_STATE_DELETE_TCB,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, MIB_UNICASTIPADDRESS_ROW, MIB_UNICASTIPADDRESS_TABLE,
    TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, IpDadStatePreferred};

use super::model::{Conn, Proto, Scope, TcpState};

/// How often this PC's own addresses and on-link prefixes are re-read.
const LOCAL_REFRESH: Duration = Duration::from_secs(20);

const ERROR_NOT_SUPPORTED: u32 = 50;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_NOT_FOUND: u32 = 1168;

// Rows are read in place from a `Vec<u32>` (4-byte aligned), right after the 4-byte entry count.
const _: () = assert!(align_of::<MIB_TCPROW_OWNER_PID>() <= 4 && size_of::<MIB_TCPROW_OWNER_PID>() == 24);
const _: () = assert!(align_of::<MIB_TCP6ROW_OWNER_PID>() <= 4 && size_of::<MIB_TCP6ROW_OWNER_PID>() == 56);
const _: () = assert!(align_of::<MIB_UDPROW_OWNER_PID>() <= 4 && size_of::<MIB_UDPROW_OWNER_PID>() == 12);
const _: () = assert!(align_of::<MIB_UDP6ROW_OWNER_PID>() <= 4 && size_of::<MIB_UDP6ROW_OWNER_PID>() == 28);
const _: () = assert!(size_of::<MIB_TCPROW_LH>() == 20);

/// This PC's own addresses and the prefixes it is directly attached to.
struct Local {
    addrs: Vec<IpAddr>,
    nets: Vec<(IpAddr, u8)>,
    at: Option<Instant>,
}

struct Cache {
    /// One buffer reused for all four tables (grows to the largest, never shrinks).
    buf: Vec<u32>,
    local: Local,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    buf: Vec::new(),
    local: Local {
        addrs: Vec::new(),
        nets: Vec::new(),
        at: None,
    },
});

/// All TCP (v4+v6) connections and listeners and UDP (v4+v6) endpoints. `remote_host` is left None.
pub fn snapshot() -> Result<Vec<Conn>, String> {
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = &mut *guard;
    if cache.local.at.is_none_or(|t| t.elapsed() >= LOCAL_REFRESH) {
        cache.local = read_local();
    }
    let (buf, me) = (&mut cache.buf, &cache.local);
    let mut out = Vec::new();

    // IPv4 TCP is the core table: failing to read it is an error. The others count as empty when
    // their stack is absent (e.g. IPv6 disabled reports "not supported").
    fetch(buf, |p, n| unsafe { GetExtendedTcpTable(p, n, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_ALL, 0) })
        .map_err(|e| format!("Couldn't read the TCP connection table (error {e})."))?;
    let tcp4 = unsafe { rows::<MIB_TCPROW_OWNER_PID>(buf) };
    out.reserve(tcp4.len() * 2 + 64);
    for r in tcp4 {
        let l = SocketAddr::V4(SocketAddrV4::new(v4(r.dwLocalAddr), port(r.dwLocalPort)));
        let rem = SocketAddr::V4(SocketAddrV4::new(v4(r.dwRemoteAddr), port(r.dwRemotePort)));
        out.push(tcp(l, rem, r.dwState, r.dwOwningPid, me));
    }

    let got = fetch(buf, |p, n| unsafe { GetExtendedTcpTable(p, n, 0, AF_INET6 as u32, TCP_TABLE_OWNER_PID_ALL, 0) });
    if optional(got).map_err(|e| format!("Couldn't read the IPv6 TCP connection table (error {e})."))? {
        for r in unsafe { rows::<MIB_TCP6ROW_OWNER_PID>(buf) } {
            let l = v6sock(r.ucLocalAddr, r.dwLocalPort, r.dwLocalScopeId);
            let rem = v6sock(r.ucRemoteAddr, r.dwRemotePort, r.dwRemoteScopeId);
            out.push(tcp(l, rem, r.dwState, r.dwOwningPid, me));
        }
    }

    let got = fetch(buf, |p, n| unsafe { GetExtendedUdpTable(p, n, 0, AF_INET as u32, UDP_TABLE_OWNER_PID, 0) });
    if optional(got).map_err(|e| format!("Couldn't read the UDP endpoint table (error {e})."))? {
        for r in unsafe { rows::<MIB_UDPROW_OWNER_PID>(buf) } {
            out.push(udp(SocketAddr::V4(SocketAddrV4::new(v4(r.dwLocalAddr), port(r.dwLocalPort))), r.dwOwningPid));
        }
    }

    let got = fetch(buf, |p, n| unsafe { GetExtendedUdpTable(p, n, 0, AF_INET6 as u32, UDP_TABLE_OWNER_PID, 0) });
    if optional(got).map_err(|e| format!("Couldn't read the IPv6 UDP endpoint table (error {e})."))? {
        for r in unsafe { rows::<MIB_UDP6ROW_OWNER_PID>(buf) } {
            out.push(udp(v6sock(r.ucLocalAddr, r.dwLocalPort, r.dwLocalScopeId), r.dwOwningPid));
        }
    }
    drop(guard);

    out.sort_by(|a, b| (a.pid, a.proto as u8, a.local, a.remote).cmp(&(b.pid, b.proto as u8, b.local, b.remote)));
    Ok(out)
}

/// Reset an established IPv4 TCP connection (SetTcpEntry DELETE_TCB). Needs administrator rights.
pub fn close(c: &Conn) -> Result<(), String> {
    let (Proto::Tcp, SocketAddr::V4(l)) = (c.proto, c.local) else {
        return Err("Only IPv4 TCP connections can be closed.".into());
    };
    let r = match c.remote {
        Some(SocketAddr::V4(r)) => r,
        Some(SocketAddr::V6(_)) => return Err("Only IPv4 TCP connections can be closed.".into()),
        None => return Err("A listening port can't be closed; end its process instead.".into()),
    };
    let row = MIB_TCPROW_LH {
        Anonymous: MIB_TCPROW_LH_0 {
            State: MIB_TCP_STATE_DELETE_TCB,
        },
        dwLocalAddr: u32::from_ne_bytes(l.ip().octets()),
        dwLocalPort: l.port().to_be() as u32,
        dwRemoteAddr: u32::from_ne_bytes(r.ip().octets()),
        dwRemotePort: r.port().to_be() as u32,
    };
    match unsafe { SetTcpEntry(&row) } {
        NO_ERROR => Ok(()),
        5 | 317 => Err(
            "Closing connections needs administrator rights. Use Run as administrator on the Processes tab.".into(),
        ),
        ERROR_NOT_FOUND => Err("That connection has already closed.".into()),
        ERROR_INVALID_PARAMETER => {
            Err("Windows couldn't find that connection (error 87); it may have just closed.".into())
        }
        e => Err(format!("Windows couldn't close the connection (error {e}).")),
    }
}

/// "::ffff:a.b.c.d" -> a.b.c.d (dual-stack sockets report IPv4 peers this way).
pub(super) fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v) => v.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

// ------------------------------------------------------------------ table plumbing

/// Run a GetExtended*Table call into `buf`, growing it on ERROR_INSUFFICIENT_BUFFER.
fn fetch(buf: &mut Vec<u32>, call: impl Fn(*mut c_void, *mut u32) -> u32) -> Result<(), u32> {
    for _ in 0..6 {
        let bytes = buf.len().saturating_mul(4).min(u32::MAX as usize);
        let mut size = bytes as u32;
        let ptr = if buf.is_empty() { std::ptr::null_mut() } else { buf.as_mut_ptr().cast::<c_void>() };
        match call(ptr, &mut size) {
            NO_ERROR if !buf.is_empty() => return Ok(()),
            // Only possible for an empty table queried without a buffer.
            NO_ERROR => {
                buf.push(0);
                return Ok(());
            }
            ERROR_INSUFFICIENT_BUFFER => {
                // Headroom so a table that grows between the two calls doesn't need a third.
                let want = (size as usize).max(bytes + 4);
                let want = want + want / 8 + 4096;
                buf.resize(want.div_ceil(4), 0);
            }
            e => return Err(e),
        }
    }
    Err(ERROR_INSUFFICIENT_BUFFER)
}

/// Ok(true) = the table is in the buffer; Ok(false) = this protocol isn't available on this PC.
fn optional(r: Result<(), u32>) -> Result<bool, u32> {
    match r {
        Ok(()) => Ok(true),
        Err(ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The rows of a MIB_*TABLE_OWNER_PID held in `buf`: the entry count, then the rows at byte offset 4.
///
/// Safety: `buf` must hold such a table whose rows are `T` (plain data, alignment <= 4).
unsafe fn rows<T>(buf: &[u32]) -> &[T] {
    let Some((&n, rest)) = buf.split_first() else {
        return &[];
    };
    let n = (n as usize).min(rest.len() * 4 / size_of::<T>());
    if n == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(rest.as_ptr().cast::<T>(), n) }
}

/// IPv4 address stored in network byte order.
fn v4(raw: u32) -> Ipv4Addr {
    Ipv4Addr::from(raw.to_ne_bytes())
}

/// Port in network byte order in the low 16 bits.
fn port(raw: u32) -> u16 {
    u16::from_be(raw as u16)
}

fn v6sock(addr: [u8; 16], raw_port: u32, scope: u32) -> SocketAddr {
    SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(addr), port(raw_port), 0, scope))
}

fn tcp_state(s: u32) -> TcpState {
    match s {
        1 => TcpState::Closed,
        2 => TcpState::Listen,
        3 => TcpState::SynSent,
        4 => TcpState::SynReceived,
        5 => TcpState::Established,
        6 => TcpState::FinWait1,
        7 => TcpState::FinWait2,
        8 => TcpState::CloseWait,
        9 => TcpState::Closing,
        10 => TcpState::LastAck,
        11 => TcpState::TimeWait,
        12 => TcpState::DeleteTcb,
        _ => TcpState::Unknown,
    }
}

fn tcp(local: SocketAddr, remote: SocketAddr, state: u32, pid: u32, me: &Local) -> Conn {
    let state = tcp_state(state);
    let no_peer = state == TcpState::Listen || (remote.ip().is_unspecified() && remote.port() == 0);
    let remote = (!no_peer).then_some(remote);
    Conn {
        proto: Proto::Tcp,
        local,
        remote,
        state: Some(state),
        pid,
        scope: remote.map_or_else(|| bound_scope(local.ip()), |r| remote_scope(r.ip(), me)),
        remote_host: None,
    }
}

fn udp(local: SocketAddr, pid: u32) -> Conn {
    Conn {
        proto: Proto::Udp,
        local,
        remote: None,
        state: None,
        pid,
        scope: bound_scope(local.ip()),
        remote_host: None,
    }
}

// ------------------------------------------------------------------ scope

/// Who can reach a listener / UDP endpoint, judged by the address it is bound to.
fn bound_scope(ip: IpAddr) -> Scope {
    let ip = unmap(ip);
    if ip.is_unspecified() {
        Scope::Any
    } else if ip.is_loopback() {
        Scope::Loopback
    } else if private(ip) {
        Scope::Lan
    } else {
        Scope::Internet
    }
}

/// Where the other end of a connection is.
fn remote_scope(ip: IpAddr, me: &Local) -> Scope {
    let ip = unmap(ip);
    if ip.is_unspecified() {
        Scope::Any
    } else if ip.is_loopback() || me.addrs.contains(&ip) {
        // A connection to one of this PC's own addresses never leaves the machine.
        Scope::Loopback
    } else if private(ip) || me.nets.iter().any(|&(net, len)| in_prefix(ip, net, len)) {
        Scope::Lan
    } else {
        Scope::Internet
    }
}

/// RFC 1918, link-local, ULA and multicast/broadcast: never routed past the local network.
fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_link_local() || v.is_multicast() || v.is_broadcast(),
        IpAddr::V6(v) => {
            let s = v.segments()[0];
            (s & 0xfe00) == 0xfc00 || (s & 0xffc0) == 0xfe80 || v.is_multicast()
        }
    }
}

fn in_prefix(ip: IpAddr, net: IpAddr, len: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(len.min(32))).unwrap_or(0);
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(len.min(128))).unwrap_or(0);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// This PC's unicast addresses and the on-link prefixes narrow enough to be a real link
/// (so a public IPv6 /64 or a directly attached public subnet counts as the local network).
fn read_local() -> Local {
    let mut local = Local {
        addrs: Vec::new(),
        nets: Vec::new(),
        at: Some(Instant::now()),
    };
    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = std::ptr::null_mut();
    if unsafe { GetUnicastIpAddressTable(AF_UNSPEC, &mut table) } != NO_ERROR || table.is_null() {
        return local;
    }
    unsafe {
        let n = (*table).NumEntries as usize;
        let first = std::ptr::addr_of!((*table).Table).cast::<MIB_UNICASTIPADDRESS_ROW>();
        for row in std::slice::from_raw_parts(first, n) {
            let ip = match row.Address.si_family {
                AF_INET => IpAddr::V4(Ipv4Addr::from(row.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes())),
                AF_INET6 => IpAddr::V6(Ipv6Addr::from(row.Address.Ipv6.sin6_addr.u.Byte)),
                _ => continue,
            };
            if ip.is_loopback() || ip.is_unspecified() {
                continue;
            }
            local.addrs.push(ip);
            let len = row.OnLinkPrefixLength;
            let real_link = match ip {
                IpAddr::V4(_) => (8..32).contains(&len),
                IpAddr::V6(_) => (48..128).contains(&len),
            };
            if row.DadState == IpDadStatePreferred && real_link && !private(ip) {
                local.nets.push((ip, len));
            }
        }
        FreeMibTable(table.cast_const().cast());
    }
    local
}
