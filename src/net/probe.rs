//! Low-level probes: ICMP echo, ARP resolution and the neighbor (ARP) cache.
//! All functions are blocking, thread-safe and work without administrator rights.

use std::mem::size_of_val;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIpNetTable2, Icmp6CreateFile, Icmp6SendEcho2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho,
    ResolveIpNetEntry2, SendARP, ICMPV6_ECHO_REPLY_LH, ICMP_ECHO_REPLY, IP_SUCCESS, MIB_IPNET_ROW2, MIB_IPNET_TABLE2,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, NlnsDelay, NlnsIncomplete, NlnsPermanent, NlnsProbe, NlnsReachable, NlnsStale,
    NlnsUnreachable, SOCKADDR_IN6, SOCKADDR_INET,
};

use super::model::Mac;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PingReply {
    pub rtt_ms: f32,
    /// TTL of the reply (0 for IPv6, where Windows doesn't report the hop limit).
    pub ttl: u8,
}

/// 32 bytes, like Windows' own ping.
const PAYLOAD: &[u8; 32] = b"abcdefghijklmnopqrstuvwabcdefghi";

/// Closes an ICMP handle on drop.
struct Icmp(HANDLE);

impl Icmp {
    fn open(v6: bool) -> Option<Icmp> {
        let h = unsafe { if v6 { Icmp6CreateFile() } else { IcmpCreateFile() } };
        (!h.is_null() && h != INVALID_HANDLE_VALUE).then_some(Icmp(h))
    }
}

impl Drop for Icmp {
    fn drop(&mut self) {
        unsafe {
            IcmpCloseHandle(self.0);
        }
    }
}

/// One ICMP echo. Blocking for at most `timeout_ms`. IPv4 and IPv6.
pub fn ping(ip: IpAddr, timeout_ms: u32) -> Option<PingReply> {
    let timeout_ms = timeout_ms.clamp(1, 10_000);
    match ip {
        IpAddr::V4(v4) => ping4(v4, timeout_ms),
        IpAddr::V6(v6) => ping6(v6, 0, timeout_ms),
    }
}

/// `ping` for an address learned on interface `if_index` (a DNS server, a neighbor): an IPv6 link-local
/// address (fe80::/10) is only reachable with that interface as its zone, like `ping fe80::1%22`.
pub fn ping_on(ip: IpAddr, if_index: u32, timeout_ms: u32) -> Option<PingReply> {
    match ip {
        IpAddr::V6(v6) if v6.is_unicast_link_local() => ping6(v6, if_index, timeout_ms.clamp(1, 10_000)),
        _ => ping(ip, timeout_ms),
    }
}

fn elapsed_ms(t: Instant) -> f32 {
    // Never report 0: sub-0.01 ms is noise anyway.
    (t.elapsed().as_secs_f64() * 1000.0).max(0.01) as f32
}

fn ping4(ip: Ipv4Addr, timeout_ms: u32) -> Option<PingReply> {
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        return None;
    }
    let icmp = Icmp::open(false)?;
    // Room for the reply struct, the echoed payload, an 8-byte ICMP error and options; 8-byte aligned.
    let mut buf = [0u64; 64];
    let dest = u32::from_ne_bytes(ip.octets());
    let t = Instant::now();
    let n = unsafe {
        IcmpSendEcho(
            icmp.0,
            dest,
            PAYLOAD.as_ptr().cast(),
            PAYLOAD.len() as u16,
            null(),
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            timeout_ms,
        )
    };
    let rtt_ms = elapsed_ms(t);
    if n == 0 {
        return None;
    }
    // SAFETY: n >= 1 means the buffer starts with a filled ICMP_ECHO_REPLY; the buffer is larger and aligned.
    let reply = unsafe { std::ptr::read(buf.as_ptr().cast::<ICMP_ECHO_REPLY>()) };
    if reply.Status != IP_SUCCESS || reply.Address != dest {
        return None;
    }
    Some(PingReply { rtt_ms, ttl: reply.Options.Ttl })
}

/// `scope_id`: the zone (interface index) for a link-local destination, 0 otherwise.
fn ping6(ip: Ipv6Addr, scope_id: u32, timeout_ms: u32) -> Option<PingReply> {
    if ip.is_unspecified() || ip.is_multicast() {
        return None;
    }
    let icmp = Icmp::open(true)?;
    let mut src: SOCKADDR_IN6 = unsafe { std::mem::zeroed() };
    src.sin6_family = AF_INET6;
    let mut dst: SOCKADDR_IN6 = unsafe { std::mem::zeroed() };
    dst.sin6_family = AF_INET6;
    dst.sin6_addr.u.Byte = ip.octets();
    dst.Anonymous.sin6_scope_id = scope_id;
    // Reply struct + payload + 8-byte ICMP error + an IO_STATUS_BLOCK, per the API contract.
    let mut buf = [0u64; 64];
    let t = Instant::now();
    let n = unsafe {
        Icmp6SendEcho2(
            icmp.0,
            null_mut(),
            None,
            null(),
            &src,
            &dst,
            PAYLOAD.as_ptr().cast(),
            PAYLOAD.len() as u16,
            null(),
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            timeout_ms,
        )
    };
    let rtt_ms = elapsed_ms(t);
    if n == 0 {
        return None;
    }
    let reply = unsafe { std::ptr::read(buf.as_ptr().cast::<ICMPV6_ECHO_REPLY_LH>()) };
    if reply.Status != IP_SUCCESS {
        return None;
    }
    Some(PingReply { rtt_ms, ttl: 0 })
}

fn usable_mac(m: &Mac) -> bool {
    // Not all-zero, not broadcast, not multicast (bit 0 of the first octet).
    *m != [0; 6] && m[0] & 0x01 == 0
}

/// Resolve a neighbor's MAC with an ARP request (SendARP). Blocking, ~1–3 s for absent hosts.
/// Note: Windows answers from its cache when it already has an entry.
pub fn arp(ip: Ipv4Addr) -> Option<Mac> {
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || ip.is_loopback() {
        return None;
    }
    let mut out = [0u32; 2];
    let mut len: u32 = 6;
    let r = unsafe { SendARP(u32::from_ne_bytes(ip.octets()), 0, out.as_mut_ptr().cast(), &mut len) };
    if r != NO_ERROR || len < 6 {
        return None;
    }
    let b = out[0].to_ne_bytes();
    let c = out[1].to_ne_bytes();
    let mac: Mac = [b[0], b[1], b[2], b[3], c[0], c[1]];
    usable_mac(&mac).then_some(mac)
}

/// Fresh ARP resolution on one interface: flushes the cached entry and asks the wire (ResolveIpNetEntry2).
/// Unlike `arp`, a stale cache entry is not trusted. Blocking, ~3 s for absent hosts.
/// Err carries the Win32 error (e.g. ERROR_BAD_NET_NAME = 67 when nobody answered).
pub fn resolve(if_index: u32, ip: Ipv4Addr) -> Result<Mac, u32> {
    let mut row: MIB_IPNET_ROW2 = unsafe { std::mem::zeroed() };
    row.InterfaceIndex = if_index;
    row.Address = sockaddr_v4(ip);
    let r = unsafe { ResolveIpNetEntry2(&mut row, null()) };
    if r != NO_ERROR {
        return Err(r);
    }
    row_mac(&row).filter(usable_mac).ok_or(0)
}

fn sockaddr_v4(ip: Ipv4Addr) -> SOCKADDR_INET {
    let mut a: SOCKADDR_INET = unsafe { std::mem::zeroed() };
    a.Ipv4.sin_family = AF_INET;
    a.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
    a
}

fn row_mac(row: &MIB_IPNET_ROW2) -> Option<Mac> {
    if row.PhysicalAddressLength != 6 {
        return None;
    }
    let p = &row.PhysicalAddress;
    Some([p[0], p[1], p[2], p[3], p[4], p[5]])
}

/// Neighbor-cache state of an entry (NL_NEIGHBOR_STATE).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeighborState {
    /// Resolution failed: nobody answered ARP.
    Unreachable,
    /// ARP request sent, no answer yet.
    Incomplete,
    /// Kernel is re-confirming a cached entry.
    Probe,
    Delay,
    /// Cached, but not confirmed recently.
    Stale,
    /// Answered ARP recently.
    Reachable,
    /// Static entry.
    Permanent,
}

/// One IPv4 neighbor-cache entry.
#[derive(Clone, Copy, Debug)]
pub struct Neighbor {
    pub if_index: u32,
    pub ip: Ipv4Addr,
    /// None for entries without a usable unicast MAC (incomplete, unreachable, multicast…).
    pub mac: Option<Mac>,
    pub state: NeighborState,
}

/// The whole IPv4 neighbor cache, every state, every interface. Cheap (one GetIpNetTable2 call).
pub fn neighbor_table() -> Vec<Neighbor> {
    let mut table: *mut MIB_IPNET_TABLE2 = null_mut();
    let r = unsafe { GetIpNetTable2(AF_INET, &mut table) };
    if r != NO_ERROR || table.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    unsafe {
        let n = (*table).NumEntries as usize;
        let rows = std::ptr::addr_of!((*table).Table).cast::<MIB_IPNET_ROW2>();
        out.reserve(n);
        for i in 0..n {
            let row = &*rows.add(i);
            if row.Address.si_family != AF_INET {
                continue;
            }
            let ip = Ipv4Addr::from(row.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes());
            #[allow(non_upper_case_globals)]
            let state = match row.State {
                NlnsUnreachable => NeighborState::Unreachable,
                NlnsIncomplete => NeighborState::Incomplete,
                NlnsProbe => NeighborState::Probe,
                NlnsDelay => NeighborState::Delay,
                NlnsStale => NeighborState::Stale,
                NlnsReachable => NeighborState::Reachable,
                NlnsPermanent => NeighborState::Permanent,
                _ => continue,
            };
            // Incomplete / unreachable rows can carry a stale address from an earlier resolution.
            let resolved = !matches!(state, NeighborState::Incomplete | NeighborState::Unreachable);
            let mac = row_mac(row).filter(|m| resolved && usable_mac(m));
            out.push(Neighbor { if_index: row.InterfaceIndex, ip, mac, state });
        }
        FreeMibTable(table as *const _);
    }
    out
}

/// Current IPv4 neighbor cache entries (reachable / stale / permanent) as (interface index, ip, mac).
pub fn neighbors() -> Vec<(u32, Ipv4Addr, Mac)> {
    neighbor_table()
        .into_iter()
        .filter(|n| !matches!(n.state, NeighborState::Unreachable | NeighborState::Incomplete))
        .filter(|n| !n.ip.is_multicast() && !n.ip.is_broadcast() && !n.ip.is_unspecified())
        .filter_map(|n| Some((n.if_index, n.ip, n.mac?)))
        .collect()
}
