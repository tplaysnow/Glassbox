//! Interfaces, the primary connection, Wi‑Fi and the public address.
//!
//! `Poller::poll` runs once a second on the "glassbox-net" thread. Each call reads byte counters and up/down state
//! with one GetIfEntry2 per adapter (~0.4 ms for 15 adapters). The full configuration (GetAdaptersAddresses, ~4 ms
//! here) is cached and re-read when Windows signals an interface/address/route change, an adapter goes up or
//! down, or every 15 s. The hostname is read once, DHCP leases every 30 s and Wi‑Fi status every 3 s.
//! `wifi_scan` and `public_ip` are blocking, on-demand calls for short-lived worker threads.
//!
//! Classification: an adapter is `hardware` only if Windows flags it as a hardware interface AND its name and
//! description don't look like a hypervisor switch, tunnel, overlay or VPN. Overlays that join remote peers
//! (ZeroTier, Tailscale, WireGuard, OpenVPN, commercial VPNs, PPP dial-in) are `LinkKind::Vpn`; hypervisor and WSL
//! adapters, Wi‑Fi Direct and system tunnels (Teredo, 6to4, IP‑HTTPS) are `LinkKind::Virtual`.
//!
//! Primary: the interface Windows routes 1.1.1.1 through. If that is a VPN/virtual adapter while a physical
//! adapter with a gateway is up, the physical one is primary: it is the local network the user is actually on
//! (the scan and the router card need it); the VPN still shows as its own up adapter. A VPN is never primary
//! (ZeroTier installs a default route with a dummy gateway). A virtual adapter is primary only when no physical
//! one has a gateway and it carries the LAN itself: a Hyper-V external switch, Network Bridge or NIC team, whose
//! gateway is a private address on its own subnet. Otherwise `primary` is None.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{Read, Write};
use std::mem::{offset_of, size_of};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::ptr::{addr_of, null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BUFFER_OVERFLOW, ERROR_BUSY, ERROR_INVALID_DATA, ERROR_INVALID_STATE,
    ERROR_NDIS_DOT11_POWER_STATE_INVALID, ERROR_NO_DATA, ERROR_NOT_READY, ERROR_SERVICE_DISABLED,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE, HANDLE, NO_ERROR,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST,
    GetAdaptersAddresses, GetAdaptersInfo, GetBestInterfaceEx, GetIfEntry2, IF_TYPE_ETHERNET_CSMACD,
    IF_TYPE_IEEE80211, IF_TYPE_PPP, IF_TYPE_PROP_VIRTUAL, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, IF_TYPE_WWANPP,
    IF_TYPE_WWANPP2, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_DHCP_ENABLED, IP_ADAPTER_INFO, MIB_IF_ROW2,
    MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW,
    NotifyIpInterfaceChange, NotifyRouteChange2, NotifyUnicastIpAddressChange,
};
use windows_sys::Win32::NetworkManagement::Ndis::{IfOperStatusNotPresent, IfOperStatusUp, NET_LUID_LH};
use windows_sys::Win32::NetworkManagement::WiFi::{
    DOT11_AUTH_ALGO_80211_OPEN, DOT11_AUTH_ALGO_80211_SHARED_KEY, DOT11_AUTH_ALGO_OWE, DOT11_AUTH_ALGO_RSNA,
    DOT11_AUTH_ALGO_RSNA_PSK, DOT11_AUTH_ALGO_WPA, DOT11_AUTH_ALGO_WPA_NONE, DOT11_AUTH_ALGO_WPA_PSK,
    DOT11_AUTH_ALGO_WPA3_ENT, DOT11_AUTH_ALGO_WPA3_ENT_192, DOT11_AUTH_ALGO_WPA3_SAE, DOT11_CIPHER_ALGO_WEP,
    DOT11_CIPHER_ALGO_WEP40, DOT11_CIPHER_ALGO_WEP104, DOT11_SSID, L2_NOTIFICATION_DATA, WLAN_AVAILABLE_NETWORK,
    WLAN_AVAILABLE_NETWORK_CONNECTED, WLAN_AVAILABLE_NETWORK_LIST, WLAN_BSS_ENTRY, WLAN_BSS_LIST,
    WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO, WLAN_INTERFACE_INFO_LIST, WLAN_INTF_OPCODE,
    WLAN_NOTIFICATION_SOURCE_ACM, WLAN_NOTIFICATION_SOURCE_NONE, WLAN_PHY_RADIO_STATE, WLAN_RATE_SET,
    WLAN_RADIO_STATE, WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanGetAvailableNetworkList,
    WlanGetNetworkBssList, WlanOpenHandle, WlanQueryInterface, WlanRegisterNotification, WlanScan,
    dot11_BSS_type_any, dot11_phy_type_dmg, dot11_phy_type_dsss,
    dot11_phy_type_eht, dot11_phy_type_erp, dot11_phy_type_he, dot11_phy_type_hrdsss, dot11_phy_type_ht,
    dot11_phy_type_ofdm, dot11_phy_type_vht, dot11_radio_state_off, wlan_interface_state_connected,
    wlan_intf_opcode_channel_number, wlan_intf_opcode_current_connection, wlan_intf_opcode_radio_state,
    wlan_intf_opcode_rssi, wlan_notification_acm_scan_complete, wlan_notification_acm_scan_fail,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, IN_ADDR, IN_ADDR_0, IpDadStateDuplicate, IpDadStateInvalid, IpDadStatePreferred,
    SOCKADDR, SOCKADDR_IN, SOCKET_ADDRESS,
};
use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows_sys::core::GUID;

use super::model::{Adapter, LinkKind, Mac, WifiNetwork, WifiStatus};

/// One poll of the machine's network configuration.
#[derive(Clone, Debug, Default)]
pub struct InfoSample {
    pub hostname: String,
    /// All interfaces, primary first, then up hardware, then the rest. Rates (rx_ps/tx_ps) are filled.
    pub adapters: Vec<Adapter>,
    /// Index into `adapters` of the interface carrying the IPv4 default route to the internet (always 0 when
    /// set). When that route runs through a VPN/overlay, the physical adapter underneath; never a VPN. A virtual
    /// switch / bridge holding the LAN (Hyper-V external switch) when no physical adapter has a gateway.
    pub primary: Option<usize>,
    /// None = no Wi‑Fi hardware.
    pub wifi: Option<WifiStatus>,
}

/// Shown when Windows withholds Wi‑Fi names/BSSIDs (location privacy, Windows 11 24H2+).
pub const LOCATION_NOTE: &str = "Windows hides Wi\u{2011}Fi names until location access is on: Settings \u{203a} Privacy & security \u{203a} Location \u{203a} Let desktop apps access your location.";
/// `ms-settings:` page with the location switches, for a "Open settings" button.
pub const LOCATION_SETTINGS_URI: &str = "ms-settings:privacy-location";

const WIFI_EVERY: Duration = Duration::from_secs(3);
const LEASE_EVERY: Duration = Duration::from_secs(30);
const WLAN_RETRY: Duration = Duration::from_secs(30);
/// Re-read the adapter list at least this often (DNS server changes raise no notification).
const CONFIG_EVERY: Duration = Duration::from_secs(15);
/// …or this often when change notifications couldn't be registered.
const CONFIG_EVERY_UNNOTIFIED: Duration = Duration::from_secs(3);

/// Bumped by the IP Helper change callbacks (interfaces, addresses, routes). Static, so a late callback
/// can never touch freed memory.
static CONFIG_CHANGES: AtomicU64 = AtomicU64::new(0);

/// Keeps the previous byte counters so `poll` can report per-second rates.
pub struct Poller {
    /// GetAdaptersAddresses buffer (u64 for the struct's 8-byte alignment), reused between polls.
    gaa: Vec<u64>,
    /// Adapter list from the last GetAdaptersAddresses (~4 ms on a PC with many adapters, so it is cached and
    /// re-read only when Windows reports a change, an adapter goes up/down, or `CONFIG_EVERY` passes).
    config: Vec<Raw>,
    config_at: Option<Instant>,
    config_gen: u64,
    notify: Notifications,
    /// LUID -> (in, out) octets at `prev_at`.
    prev: HashMap<u64, (u64, u64)>,
    prev_at: Option<Instant>,
    hostname: Option<String>,
    /// IfIndex -> (lease obtained, lease expires), unix seconds.
    leases: HashMap<u32, (u64, u64)>,
    /// DHCP adapters and their addresses when `leases` was read: a change triggers a re-read.
    lease_key: Vec<(u32, Option<Ipv4Addr>)>,
    lease_at: Option<Instant>,
    wlan: Option<Wlan>,
    wlan_failed: Option<(u32, Instant)>,
    wifi: Option<WifiStatus>,
    wifi_at: Option<Instant>,
    /// Up state of the Wi‑Fi adapter at the last Wi‑Fi refresh (a change refreshes early).
    wifi_link_up: Option<bool>,
}

impl Default for Poller {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-adapter data that only matters while building the list.
#[derive(Clone)]
struct Raw {
    a: Adapter,
    if_type: u32,
    /// MIB_IF_ROW2 HardwareInterface flag; None if the row wasn't read.
    hw_flag: Option<bool>,
}

/// IP Helper change-notification registrations, cancelled on drop.
struct Notifications {
    handles: Vec<HANDLE>,
    complete: bool,
}

// SAFETY: notification handles are plain kernel-object references, usable from any thread.
unsafe impl Send for Notifications {}

unsafe extern "system" fn on_interface_change(_: *const c_void, _: *const MIB_IPINTERFACE_ROW, _: MIB_NOTIFICATION_TYPE) {
    CONFIG_CHANGES.fetch_add(1, Ordering::Relaxed);
}
unsafe extern "system" fn on_address_change(_: *const c_void, _: *const MIB_UNICASTIPADDRESS_ROW, _: MIB_NOTIFICATION_TYPE) {
    CONFIG_CHANGES.fetch_add(1, Ordering::Relaxed);
}
unsafe extern "system" fn on_route_change(_: *const c_void, _: *const MIB_IPFORWARD_ROW2, _: MIB_NOTIFICATION_TYPE) {
    CONFIG_CHANGES.fetch_add(1, Ordering::Relaxed);
}

impl Notifications {
    fn register() -> Self {
        let mut handles = Vec::with_capacity(3);
        let mut ok = 0;
        unsafe {
            let mut h: HANDLE = null_mut();
            if NotifyIpInterfaceChange(AF_UNSPEC, Some(on_interface_change), null(), false, &mut h) == NO_ERROR {
                handles.push(h);
                ok += 1;
            }
            let mut h: HANDLE = null_mut();
            if NotifyUnicastIpAddressChange(AF_UNSPEC, Some(on_address_change), null(), false, &mut h) == NO_ERROR {
                handles.push(h);
                ok += 1;
            }
            // IPv4 only: the default gateway and the primary interface follow IPv4 routes.
            let mut h: HANDLE = null_mut();
            if NotifyRouteChange2(AF_INET, Some(on_route_change), null(), false, &mut h) == NO_ERROR {
                handles.push(h);
                ok += 1;
            }
        }
        Notifications { handles, complete: ok == 3 }
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        for &h in &self.handles {
            // Blocks until a running callback returns.
            unsafe { CancelMibChangeNotify2(h) };
        }
    }
}

impl Poller {
    pub fn new() -> Self {
        Poller {
            gaa: Vec::new(),
            config: Vec::new(),
            config_at: None,
            config_gen: 0,
            notify: Notifications::register(),
            prev: HashMap::new(),
            prev_at: None,
            hostname: None,
            leases: HashMap::new(),
            lease_key: Vec::new(),
            lease_at: None,
            wlan: None,
            wlan_failed: None,
            wifi: None,
            wifi_at: None,
            wifi_link_up: None,
        }
    }

    /// Cheap enough to call once a second.
    pub fn poll(&mut self) -> InfoSample {
        let hostname = self.hostname.get_or_insert_with(computer_name).clone();
        let max_age = if self.notify.complete { CONFIG_EVERY } else { CONFIG_EVERY_UNNOTIFIED };
        let mut reread = self.config_at.is_none_or(|t| t.elapsed() >= max_age)
            || CONFIG_CHANGES.load(Ordering::Relaxed) != self.config_gen;
        let mut raws;
        loop {
            if reread {
                // Generation first: a change during the read triggers another one next poll.
                let gen_before = CONFIG_CHANGES.load(Ordering::Relaxed);
                // On a (rare, transient) failure keep the last good list and try again next poll.
                if let Some(list) = read_adapters(&mut self.gaa) {
                    self.config = list;
                    self.config_gen = gen_before;
                    self.config_at = Some(Instant::now());
                }
            }
            raws = self.config.clone();
            let changed = read_counters(&mut raws);
            if !changed || reread {
                break;
            }
            // An adapter went up/down or vanished since the list was read: refresh it now.
            reread = true;
        }
        // Remember the live up/down state so a lasting disagreement can't force a re-read every poll.
        for (c, r) in self.config.iter_mut().zip(&raws) {
            c.a.up = r.a.up;
        }
        self.rates(&mut raws);
        for r in &mut raws {
            classify(r);
        }
        self.apply_leases(&mut raws);

        let mut adapters: Vec<Adapter> = raws.into_iter().map(|r| r.a).collect();
        let primary_if = pick_primary(&adapters, best_interface_v4());
        adapters.sort_by(|a, b| {
            let ka = (rank(a, primary_if), a.gateway_v4().is_none(), a.metric, &a.name);
            let kb = (rank(b, primary_if), b.gateway_v4().is_none(), b.metric, &b.name);
            ka.cmp(&kb)
        });
        let primary = primary_if.and_then(|i| adapters.iter().position(|a| a.index == i));

        let wifi_link = adapters.iter().find(|a| a.kind == LinkKind::WiFi && a.hardware);
        let wifi_up = wifi_link.map(|a| a.up);
        let wifi_desc = wifi_link.map(|a| a.description.clone());
        let due = self.wifi_at.is_none_or(|t| t.elapsed() >= WIFI_EVERY) || wifi_up != self.wifi_link_up;
        if due {
            self.wifi_link_up = wifi_up;
            self.wifi_at = Some(Instant::now());
            self.wifi = self.read_wifi(wifi_desc);
        }

        InfoSample {
            hostname,
            adapters,
            primary,
            wifi: self.wifi.clone(),
        }
    }

    /// Per-second rates from the counters `read_counters` just filled.
    fn rates(&mut self, raws: &mut [Raw]) {
        let now = Instant::now();
        let dt = self.prev_at.map(|t| now.duration_since(t).as_secs_f64()).filter(|d| *d >= 0.05);
        let mut next = HashMap::with_capacity(raws.len());
        for r in raws.iter_mut().filter(|r| r.hw_flag.is_some()) {
            let (rx, tx) = (r.a.rx_bytes, r.a.tx_bytes);
            if let (Some(dt), Some(&(prx, ptx))) = (dt, self.prev.get(&r.a.luid)) {
                // A counter that went backwards was reset (driver restart): report 0 for this interval.
                r.a.rx_ps = if rx >= prx { (rx - prx) as f64 / dt } else { 0.0 };
                r.a.tx_ps = if tx >= ptx { (tx - ptx) as f64 / dt } else { 0.0 };
            }
            next.insert(r.a.luid, (rx, tx));
        }
        self.prev = next;
        self.prev_at = Some(now);
    }

    fn apply_leases(&mut self, raws: &mut [Raw]) {
        let key: Vec<(u32, Option<Ipv4Addr>)> =
            raws.iter().filter(|r| r.a.dhcp && r.a.up).map(|r| (r.a.index, r.a.first_ipv4().map(|v| v.0))).collect();
        let stale = self.lease_at.is_none_or(|t| t.elapsed() >= LEASE_EVERY) || key != self.lease_key;
        if stale {
            self.leases = read_leases();
            self.lease_key = key;
            self.lease_at = Some(Instant::now());
        }
        // Disconnected adapters keep stale lease times in GetAdaptersInfo: only trust a live lease.
        for r in raws.iter_mut().filter(|r| r.a.dhcp && r.a.up && r.a.dhcp_server.is_some()) {
            if let Some(&(obtained, expires)) = self.leases.get(&r.a.index) {
                r.a.lease_obtained = Some(obtained);
                r.a.lease_expires = Some(expires);
            }
        }
    }

    fn read_wifi(&mut self, hw_desc: Option<String>) -> Option<WifiStatus> {
        if self.wlan.is_none() {
            let retry = self.wlan_failed.is_none_or(|(_, t)| t.elapsed() >= WLAN_RETRY);
            if retry {
                match Wlan::open() {
                    Ok(w) => {
                        self.wlan = Some(w);
                        self.wlan_failed = None;
                    }
                    Err(e) => self.wlan_failed = Some((e, Instant::now())),
                }
            }
        }
        if let Some(w) = &self.wlan {
            match wifi_status(w.0) {
                Ok(s) => return s,
                // The WLAN service went away (or restarted): reopen later.
                Err(e) => {
                    self.wlan = None;
                    self.wlan_failed = Some((e, Instant::now()));
                }
            }
        }
        // A Wi‑Fi card is installed but the WLAN service can't be reached.
        hw_desc.map(|interface| WifiStatus {
            interface,
            note: Some(match self.wlan_failed.map(|e| e.0) {
                Some(ERROR_SERVICE_NOT_ACTIVE | ERROR_SERVICE_DISABLED | ERROR_SERVICE_DOES_NOT_EXIST) => {
                    "The WLAN AutoConfig service isn't running, so Wi\u{2011}Fi details are unavailable.".into()
                }
                _ => "Wi\u{2011}Fi details are unavailable right now.".into(),
            }),
            ..Default::default()
        })
    }
}

// ------------------------------------------------------------------ adapters

/// All present adapters with their configuration (no counters yet). None if the call failed.
fn read_adapters(buf: &mut Vec<u64>) -> Option<Vec<Raw>> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    if buf.is_empty() {
        buf.resize(32 * 1024 / 8, 0);
    }
    let mut ok = false;
    for _ in 0..4 {
        let mut size = (buf.len() * 8) as u32;
        let r = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                flags,
                null(),
                buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut size,
            )
        };
        match r {
            NO_ERROR => {
                ok = true;
                break;
            }
            // The list can grow between calls (an adapter appearing): retry with the new size plus slack.
            ERROR_BUFFER_OVERFLOW => buf.resize((size as usize).div_ceil(8) + 512, 0),
            ERROR_NO_DATA => return Some(Vec::new()),
            _ => return None,
        }
    }
    if !ok {
        return None;
    }

    let mut out = Vec::with_capacity(24);
    let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    let mut guard = 0;
    while !p.is_null() && guard < 512 {
        guard += 1;
        // SAFETY: the list lives in `buf`, which GetAdaptersAddresses just filled.
        let aa = unsafe { &*p };
        p = aa.Next;
        if aa.OperStatus == IfOperStatusNotPresent {
            continue; // hidden placeholders (6to4, IP-HTTPS, Teredo without a driver…)
        }
        let mut a = Adapter {
            index: unsafe { aa.Anonymous1.Anonymous.IfIndex },
            luid: unsafe { aa.Luid.Value },
            name: unsafe { pwstr(aa.FriendlyName) },
            description: unsafe { pwstr(aa.Description) },
            up: aa.OperStatus == IfOperStatusUp,
            dns_suffix: unsafe { pwstr(aa.DnsSuffix) },
            dhcp: unsafe { aa.Anonymous2.Flags } & IP_ADAPTER_DHCP_ENABLED != 0,
            mtu: if aa.Mtu == u32::MAX { 0 } else { aa.Mtu },
            link_rx_bps: speed(aa.ReceiveLinkSpeed),
            link_tx_bps: speed(aa.TransmitLinkSpeed),
            metric: aa.Ipv4Metric,
            ..Default::default()
        };
        if aa.PhysicalAddressLength == 6 {
            let m = &aa.PhysicalAddress;
            let mac: Mac = [m[0], m[1], m[2], m[3], m[4], m[5]];
            if mac != [0; 6] {
                a.mac = Some(mac);
            }
        }
        if a.dhcp {
            a.dhcp_server = match unsafe { sock_ip(&aa.Dhcpv4Server) } {
                Some(IpAddr::V4(v)) if !v.is_unspecified() && !v.is_broadcast() => Some(v),
                _ => None,
            };
        }
        unsafe {
            let mut u = aa.FirstUnicastAddress;
            while !u.is_null() {
                let ua = &*u;
                u = ua.Next;
                let prefix = ua.OnLinkPrefixLength;
                match sock_ip(&ua.Address) {
                    Some(IpAddr::V4(v)) if ua.DadState != IpDadStateDuplicate && ua.DadState != IpDadStateInvalid => {
                        a.ipv4.push((v, prefix.min(32)))
                    }
                    // Only preferred v6: skips tentative, duplicate and deprecated (expired privacy) addresses.
                    Some(IpAddr::V6(v)) if ua.DadState == IpDadStatePreferred => a.ipv6.push((v, prefix.min(128))),
                    _ => {}
                }
                if a.ipv4.len() + a.ipv6.len() > 64 {
                    break;
                }
            }
            // Global addresses before link-local.
            a.ipv6.sort_by_key(|(v, _)| v.is_unicast_link_local());

            let mut g = aa.FirstGatewayAddress;
            while !g.is_null() && a.gateways.len() < 16 {
                let ga = &*g;
                g = ga.Next;
                if let Some(ip) = sock_ip(&ga.Address).filter(|ip| !ip.is_unspecified()) {
                    if !a.gateways.contains(&ip) {
                        a.gateways.push(ip);
                    }
                }
            }
            let mut d = aa.FirstDnsServerAddress;
            while !d.is_null() && a.dns.len() < 16 {
                let da = &*d;
                d = da.Next;
                if let Some(ip) = sock_ip(&da.Address).filter(|ip| !ip.is_unspecified() && !is_placeholder_dns(ip)) {
                    if !a.dns.contains(&ip) {
                        a.dns.push(ip);
                    }
                }
            }
        }
        out.push(Raw {
            a,
            if_type: aa.IfType,
            hw_flag: None,
        });
    }
    Some(out)
}

/// Byte counters, oper status, link speed and the hardware flag: one GetIfEntry2 per adapter (much cheaper
/// than GetIfTable2, which also returns every filter-driver row, ~90 here). True if the cached list is out of
/// date (an adapter changed up/down state or disappeared).
fn read_counters(raws: &mut [Raw]) -> bool {
    let mut changed = false;
    for r in raws.iter_mut() {
        let mut row = MIB_IF_ROW2 {
            InterfaceLuid: NET_LUID_LH { Value: r.a.luid },
            ..Default::default()
        };
        if unsafe { GetIfEntry2(&mut row) } != NO_ERROR {
            changed = true;
            continue;
        }
        r.a.rx_bytes = row.InOctets;
        r.a.tx_bytes = row.OutOctets;
        r.a.link_rx_bps = speed(row.ReceiveLinkSpeed);
        r.a.link_tx_bps = speed(row.TransmitLinkSpeed);
        r.hw_flag = Some(row.InterfaceAndOperStatusFlags._bitfield & 1 != 0);
        let up = row.OperStatus == IfOperStatusUp;
        if up != r.a.up || row.OperStatus == IfOperStatusNotPresent {
            r.a.up = up;
            changed = true;
        }
    }
    changed
}

/// Link speed in bit/s; u64::MAX means unknown.
fn speed(v: u64) -> u64 {
    if v == u64::MAX { 0 } else { v }
}

/// fec0:0:0:ffff::1..3: the site-local "well-known DNS" Windows lists on adapters without real IPv6 DNS.
fn is_placeholder_dns(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V6(v) => {
            let s = v.segments();
            s[0] == 0xfec0 && s[1] == 0 && s[2] == 0 && s[3] == 0xffff && s[4..7] == [0, 0, 0] && (1..=3).contains(&s[7])
        }
        IpAddr::V4(_) => false,
    }
}

/// Read a NUL-terminated UTF-16 string (bounded).
unsafe fn pwstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while n < 1024 && unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

fn wstr(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// SOCKET_ADDRESS -> IpAddr (sockaddr_in / sockaddr_in6, bytes already in network order).
unsafe fn sock_ip(sa: &SOCKET_ADDRESS) -> Option<IpAddr> {
    let p = sa.lpSockaddr as *const u8;
    let len = sa.iSockaddrLength;
    if p.is_null() || len < 8 {
        return None;
    }
    let fam = u16::from_ne_bytes(unsafe { [*p, *p.add(1)] });
    if fam == AF_INET {
        let b = unsafe { std::slice::from_raw_parts(p.add(4), 4) };
        Some(IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3])))
    } else if fam == AF_INET6 && len >= 24 {
        let mut o = [0u8; 16];
        o.copy_from_slice(unsafe { std::slice::from_raw_parts(p.add(8), 16) });
        Some(IpAddr::V6(Ipv6Addr::from(o)))
    } else {
        None
    }
}

/// Name/description patterns: (pattern, kind). Matched case-insensitively; short tokens must be whole words.
const VIRTUAL_HINTS: &[(&str, LinkKind)] = &[
    // System tunnels and debug/loopback adapters.
    ("teredo", LinkKind::Virtual),
    ("isatap", LinkKind::Virtual),
    ("6to4", LinkKind::Virtual),
    ("ip-https", LinkKind::Virtual),
    ("kernel debug", LinkKind::Virtual),
    ("loopback", LinkKind::Loopback),
    ("npcap", LinkKind::Virtual),
    // Hypervisors, containers, WSL.
    ("hyper-v virtual", LinkKind::Virtual),
    ("vethernet", LinkKind::Virtual),
    ("vswitch", LinkKind::Virtual),
    ("wsl", LinkKind::Virtual),
    ("vmware", LinkKind::Virtual),
    ("virtualbox", LinkKind::Virtual),
    ("vbox", LinkKind::Virtual),
    ("parallels", LinkKind::Virtual),
    ("docker", LinkKind::Virtual),
    ("wi-fi direct", LinkKind::Virtual),
    // Overlays and VPNs (before the generic "virtual" patterns: "SSL VPN Virtual Ethernet Adapter" is a VPN).
    ("zerotier", LinkKind::Vpn),
    ("tailscale", LinkKind::Vpn),
    ("wireguard", LinkKind::Vpn),
    ("wintun", LinkKind::Vpn),
    ("openvpn", LinkKind::Vpn),
    ("tap-windows", LinkKind::Vpn),
    ("tap", LinkKind::Vpn),
    ("tun", LinkKind::Vpn),
    ("vpn", LinkKind::Vpn),
    ("surfshark", LinkKind::Vpn),
    ("nordlynx", LinkKind::Vpn),
    ("nordvpn", LinkKind::Vpn),
    ("expressvpn", LinkKind::Vpn),
    ("protonvpn", LinkKind::Vpn),
    ("mullvad", LinkKind::Vpn),
    ("anyconnect", LinkKind::Vpn),
    ("globalprotect", LinkKind::Vpn),
    ("pangp", LinkKind::Vpn),
    ("fortinet", LinkKind::Vpn),
    ("forticlient", LinkKind::Vpn),
    ("hamachi", LinkKind::Vpn),
    ("cloudflare warp", LinkKind::Vpn),
    ("netbird", LinkKind::Vpn),
    ("wan miniport", LinkKind::Vpn),
    // Generic.
    ("virtual adapter", LinkKind::Virtual),
    ("virtual ethernet", LinkKind::Virtual),
    ("virtual port", LinkKind::Virtual),
    ("virtual miniport", LinkKind::Virtual),
];

fn virtual_hint(name: &str, desc: &str) -> Option<LinkKind> {
    let text = format!("{} | {}", name.to_lowercase(), desc.to_lowercase());
    let words: Vec<&str> = text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    VIRTUAL_HINTS.iter().find_map(|&(pat, kind)| {
        let hit = if pat.len() <= 3 { words.contains(&pat) } else { text.contains(pat) };
        hit.then_some(kind)
    })
}

fn classify(r: &mut Raw) {
    let a = &mut r.a;
    let hint = virtual_hint(&a.name, &a.description);
    let bluetooth = a.description.to_lowercase().contains("bluetooth");
    a.kind = if r.if_type == IF_TYPE_SOFTWARE_LOOPBACK {
        LinkKind::Loopback
    } else if bluetooth {
        LinkKind::Bluetooth
    } else if let Some(k) = hint {
        k
    } else {
        match r.if_type {
            IF_TYPE_ETHERNET_CSMACD => LinkKind::Ethernet,
            IF_TYPE_IEEE80211 => LinkKind::WiFi,
            IF_TYPE_WWANPP | IF_TYPE_WWANPP2 => LinkKind::Cellular,
            IF_TYPE_PPP => LinkKind::Vpn,
            IF_TYPE_TUNNEL | IF_TYPE_PROP_VIRTUAL => LinkKind::Virtual,
            _ => LinkKind::Other,
        }
    };
    let physical_type = matches!(r.if_type, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211 | IF_TYPE_WWANPP | IF_TYPE_WWANPP2);
    a.hardware = hint.is_none() && r.hw_flag.unwrap_or(physical_type) && a.kind != LinkKind::Loopback;
    // An unrecognised Ethernet/Wi‑Fi interface that Windows says isn't hardware is some virtual NIC.
    if !a.hardware && matches!(a.kind, LinkKind::Ethernet | LinkKind::WiFi) && r.hw_flag == Some(false) {
        a.kind = LinkKind::Virtual;
    }
}

/// IfIndex Windows would use to reach the internet over IPv4.
fn best_interface_v4() -> Option<u32> {
    let dest = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_port: 0,
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 {
                S_addr: u32::from_ne_bytes(super::INTERNET_PROBE.octets()),
            },
        },
        sin_zero: [0; 8],
    };
    let mut idx = 0u32;
    let r = unsafe { GetBestInterfaceEx(&dest as *const SOCKADDR_IN as *const SOCKADDR, &mut idx) };
    (r == NO_ERROR && idx != 0).then_some(idx)
}

/// A virtual adapter that carries the LAN itself: a Hyper-V external switch ("vEthernet (External)"), a
/// Network Bridge or a NIC team, which take over the physical NIC's addresses. Its default gateway is a private
/// address on its own subnet; overlays don't qualify (they are `Vpn`, and ZeroTier's dummy gateway is public).
fn lan_virtual(a: &Adapter) -> bool {
    a.kind == LinkKind::Virtual
        && a.gateway_v4().is_some_and(|g| {
            g.is_private()
                && a.ipv4.iter().any(|&(ip, p)| {
                    (1..32).contains(&p) && ip.is_private() && {
                        let m = u32::MAX << (32 - p as u32);
                        u32::from(ip) & m == u32::from(g) & m
                    }
                })
        })
}

fn pick_primary(adapters: &[Adapter], best: Option<u32>) -> Option<u32> {
    let usable = |a: &&Adapter| a.up && a.kind != LinkKind::Loopback && a.first_ipv4().is_some();
    let best_adapter = best.and_then(|i| adapters.iter().find(|a| a.index == i)).filter(usable);
    if let Some(b) = best_adapter.filter(|b| b.hardware) {
        return Some(b.index);
    }
    // The default route goes through a VPN/overlay (or there is none): the LAN is the physical adapter with a
    // gateway. Never an overlay on its own: ZeroTier, for one, installs a 0.0.0.0/0 route with a dummy gateway.
    adapters
        .iter()
        .filter(usable)
        .filter(|a| a.hardware && a.gateway_v4().is_some())
        .min_by_key(|a| (a.metric, a.index))
        .map(|a| a.index)
        // No physical adapter has a gateway: a virtual switch / bridge / team may hold the LAN in its place.
        .or_else(|| best_adapter.filter(|b| lan_virtual(b)).map(|b| b.index))
        .or_else(|| {
            adapters.iter().filter(usable).filter(|a| lan_virtual(a)).min_by_key(|a| (a.metric, a.index)).map(|a| a.index)
        })
        .or_else(|| best_adapter.filter(|b| !matches!(b.kind, LinkKind::Vpn | LinkKind::Virtual)).map(|b| b.index))
}

/// Sort group: primary, up hardware, up virtual/VPN, loopback, down hardware, down rest.
fn rank(a: &Adapter, primary: Option<u32>) -> u8 {
    if Some(a.index) == primary {
        0
    } else if a.up && a.kind == LinkKind::Loopback {
        3
    } else if a.up {
        if a.hardware { 1 } else { 2 }
    } else if a.hardware {
        4
    } else {
        5
    }
}

fn computer_name() -> String {
    unsafe {
        let mut len = 0u32;
        GetComputerNameExW(ComputerNameDnsHostname, null_mut(), &mut len);
        if len > 0 && len < 4096 {
            let mut buf = vec![0u16; len as usize + 1];
            let mut n = buf.len() as u32;
            if GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &mut n) != 0 {
                return wstr(&buf[..(n as usize).min(buf.len())]);
            }
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// DHCP lease times by IfIndex (IPv4 only), from the legacy GetAdaptersInfo.
fn read_leases() -> HashMap<u32, (u64, u64)> {
    let mut out = HashMap::new();
    let mut buf: Vec<u64> = vec![0; 16 * 1024 / 8];
    let mut ok = false;
    for _ in 0..4 {
        let mut size = (buf.len() * 8) as u32;
        let r = unsafe { GetAdaptersInfo(buf.as_mut_ptr() as *mut IP_ADAPTER_INFO, &mut size) };
        match r {
            NO_ERROR => {
                ok = true;
                break;
            }
            ERROR_BUFFER_OVERFLOW => buf.resize((size as usize).div_ceil(8) + 256, 0),
            _ => return out,
        }
    }
    if !ok {
        return out;
    }
    let mut p = buf.as_ptr() as *const IP_ADAPTER_INFO;
    let mut guard = 0;
    while !p.is_null() && guard < 512 {
        guard += 1;
        let ai = unsafe { &*p };
        p = ai.Next;
        let (obtained, expires) = (ai.LeaseObtained, ai.LeaseExpires);
        if ai.DhcpEnabled != 0 && obtained > 0 && expires > obtained {
            out.insert(ai.Index, (obtained as u64, expires as u64));
        }
    }
    out
}

// ------------------------------------------------------------------ Wi‑Fi

/// WLAN client handle.
struct Wlan(HANDLE);

// SAFETY: WLAN client handles are not thread-affine.
unsafe impl Send for Wlan {}

impl Wlan {
    fn open() -> Result<Wlan, u32> {
        let mut ver = 0u32;
        let mut h: HANDLE = null_mut();
        let r = unsafe { WlanOpenHandle(2, null(), &mut ver, &mut h) };
        if r == NO_ERROR && !h.is_null() { Ok(Wlan(h)) } else { Err(if r == NO_ERROR { ERROR_INVALID_DATA } else { r }) }
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.0, null());
        }
    }
}

/// Memory returned by the WLAN API.
struct WlanMem(*mut c_void);

impl Drop for WlanMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WlanFreeMemory(self.0) };
        }
    }
}

struct WlanIf {
    guid: GUID,
    desc: String,
    state: i32,
}

fn interfaces(h: HANDLE) -> Result<Vec<WlanIf>, u32> {
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = null_mut();
    let r = unsafe { WlanEnumInterfaces(h, null(), &mut list) };
    let _mem = WlanMem(list as *mut c_void);
    if r != NO_ERROR {
        return Err(r);
    }
    if list.is_null() {
        return Ok(Vec::new());
    }
    unsafe {
        let n = ((*list).dwNumberOfItems as usize).min(64);
        let items = addr_of!((*list).InterfaceInfo) as *const WLAN_INTERFACE_INFO;
        Ok((0..n)
            .map(|i| {
                let it = &*items.add(i);
                WlanIf {
                    guid: it.InterfaceGuid,
                    desc: wstr(&it.strInterfaceDescription),
                    state: it.isState,
                }
            })
            .collect())
    }
}

/// WlanQueryInterface into a copy of `T` (requires at least size_of::<T>() bytes back).
fn query<T: Copy>(h: HANDLE, guid: &GUID, op: WLAN_INTF_OPCODE) -> Result<T, u32> {
    let (mem, size) = query_raw(h, guid, op)?;
    if (size as usize) < size_of::<T>() {
        return Err(ERROR_INVALID_DATA);
    }
    Ok(unsafe { std::ptr::read_unaligned(mem.0 as *const T) })
}

fn query_raw(h: HANDLE, guid: &GUID, op: WLAN_INTF_OPCODE) -> Result<(WlanMem, u32), u32> {
    let mut size = 0u32;
    let mut data: *mut c_void = null_mut();
    let r = unsafe { WlanQueryInterface(h, guid, op, null(), &mut size, &mut data, null_mut()) };
    let mem = WlanMem(data);
    if r != NO_ERROR {
        return Err(r);
    }
    if data.is_null() {
        return Err(ERROR_NO_DATA);
    }
    Ok((mem, size))
}

/// wlan_intf_opcode_realtime_connection_quality (wlanapi.h, SDK 10.0.26100; Windows 11 24H2+).
const OPCODE_REALTIME_QUALITY: WLAN_INTF_OPCODE = 19;

/// WLAN_REALTIME_CONNECTION_QUALITY_LINK_INFO (not in windows-sys 0.61). Mirrors the C layout.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct RtLink {
    link_id: u8,
    center_mhz: u32,
    bandwidth_mhz: u32,
    rssi: i32,
    rates: WLAN_RATE_SET,
}

/// WLAN_REALTIME_CONNECTION_QUALITY header; `links` holds ulNumLinks entries. Mirrors the C layout.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct RtQuality {
    phy: i32,
    link_quality: u32,
    rx_kbps: u32,
    tx_kbps: u32,
    is_mlo: i32,
    num_links: u32,
    links: [RtLink; 1],
}

struct Realtime {
    phy: i32,
    quality: u32,
    rx_kbps: u32,
    tx_kbps: u32,
    /// First link's center frequency and RSSI.
    mhz: Option<u32>,
    rssi: Option<i32>,
}

fn realtime_quality(h: HANDLE, guid: &GUID) -> Option<Realtime> {
    let (mem, size) = query_raw(h, guid, OPCODE_REALTIME_QUALITY).ok()?;
    let head = offset_of!(RtQuality, links);
    if (size as usize) < head {
        return None;
    }
    let q = mem.0 as *const RtQuality;
    unsafe {
        let links = std::ptr::read_unaligned(addr_of!((*q).num_links));
        let link = if links >= 1 && size as usize >= head + size_of::<RtLink>() {
            Some(std::ptr::read_unaligned(addr_of!((*q).links) as *const RtLink))
        } else {
            None
        };
        Some(Realtime {
            phy: std::ptr::read_unaligned(addr_of!((*q).phy)),
            quality: std::ptr::read_unaligned(addr_of!((*q).link_quality)).min(100),
            rx_kbps: std::ptr::read_unaligned(addr_of!((*q).rx_kbps)),
            tx_kbps: std::ptr::read_unaligned(addr_of!((*q).tx_kbps)),
            mhz: link.map(|l| l.center_mhz).filter(|f| *f > 0),
            rssi: link.map(|l| l.rssi).filter(|r| (-120..0).contains(r)),
        })
    }
}

/// kbps -> Mbps; None for 0 or nonsense (> 100 Gbps).
fn mbps(kbps: u32) -> Option<f32> {
    (kbps > 0 && kbps < 100_000_000).then(|| kbps as f32 / 1000.0)
}

/// Every PHY's radio is switched off (software or hardware switch).
fn radio_off(h: HANDLE, guid: &GUID) -> bool {
    let Ok((mem, size)) = query_raw(h, guid, wlan_intf_opcode_radio_state) else {
        return false;
    };
    let first = offset_of!(WLAN_RADIO_STATE, PhyRadioState);
    if (size as usize) < first {
        return false;
    }
    let rs = mem.0 as *const WLAN_RADIO_STATE;
    let n = unsafe { std::ptr::read_unaligned(addr_of!((*rs).dwNumberOfPhys)) } as usize;
    let fits = (size as usize - first) / size_of::<WLAN_PHY_RADIO_STATE>();
    let n = n.min(fits).min(64);
    let phys = unsafe { addr_of!((*rs).PhyRadioState) } as *const WLAN_PHY_RADIO_STATE;
    n > 0
        && (0..n).all(|k| {
            let p = unsafe { std::ptr::read_unaligned(phys.add(k)) };
            p.dot11SoftwareRadioState == dot11_radio_state_off || p.dot11HardwareRadioState == dot11_radio_state_off
        })
}

/// Ok(None) = no WLAN interfaces. Err = the handle is unusable.
fn wifi_status(h: HANDLE) -> Result<Option<WifiStatus>, u32> {
    let ifs = interfaces(h)?;
    let Some(i) = ifs.iter().find(|i| i.state == wlan_interface_state_connected).or(ifs.first()) else {
        return Ok(None);
    };
    let mut w = WifiStatus {
        interface: i.desc.clone(),
        ..Default::default()
    };
    if i.state != wlan_interface_state_connected {
        if radio_off(h, &i.guid) {
            w.note = Some("Wi\u{2011}Fi is turned off.".into());
        }
        return Ok(Some(w));
    }
    w.connected = true;
    let mut phy_type = 0;
    match query::<WLAN_CONNECTION_ATTRIBUTES>(h, &i.guid, wlan_intf_opcode_current_connection) {
        Ok(c) => {
            let assoc = &c.wlanAssociationAttributes;
            let sec = &c.wlanSecurityAttributes;
            let ssid = ssid_str(&assoc.dot11Ssid);
            if !ssid.is_empty() {
                w.ssid = Some(ssid);
            }
            if assoc.dot11Bssid != [0; 6] {
                w.bssid = Some(assoc.dot11Bssid);
            }
            w.signal = assoc.wlanSignalQuality.min(100) as u8;
            w.rx_mbps = mbps(assoc.ulRxRate);
            w.tx_mbps = mbps(assoc.ulTxRate);
            phy_type = assoc.dot11PhyType;
            w.security = security_label(sec.dot11AuthAlgorithm, sec.dot11CipherAlgorithm, sec.bSecurityEnabled != 0);
            // Connected but no SSID and no BSSID: Windows redacted them (location privacy).
            if w.ssid.is_none() && w.bssid.is_none() {
                w.note = Some(LOCATION_NOTE.into());
            }
        }
        Err(ERROR_ACCESS_DENIED) => w.note = Some(LOCATION_NOTE.into()),
        Err(_) => {}
    }
    let mut freq = None;
    if let Some(rt) = realtime_quality(h, &i.guid) {
        if phy_type == 0 {
            phy_type = rt.phy;
        }
        if w.signal == 0 {
            w.signal = rt.quality as u8;
        }
        if w.rx_mbps.is_none() {
            w.rx_mbps = mbps(rt.rx_kbps);
        }
        if w.tx_mbps.is_none() {
            w.tx_mbps = mbps(rt.tx_kbps);
        }
        freq = rt.mhz;
        w.rssi = rt.rssi;
    }
    if w.rssi.is_none() {
        w.rssi = query::<i32>(h, &i.guid, wlan_intf_opcode_rssi).ok().filter(|r| (-120..0).contains(r));
    }
    if w.signal == 0 {
        if let Some(r) = w.rssi {
            w.signal = rssi_quality(r);
        }
    }
    w.channel = query::<u32>(h, &i.guid, wlan_intf_opcode_channel_number).ok().filter(|c| *c > 0 && *c < 256);
    if freq.is_none() {
        // Older Windows: look the BSS up in the adapter's cached scan list for its center frequency.
        if let Some(bssid) = w.bssid {
            freq = bss_list(h, &i.guid).ok().and_then(|l| l.into_iter().find(|b| b.bssid == bssid)).map(|b| b.freq_mhz);
        }
    }
    w.band_ghz = match freq {
        Some(f) => band_of(f),
        // Channel number alone: 2.4 GHz for 1–14, else assume 5 GHz (6 GHz can't be told apart).
        None => w.channel.map(|c| if c <= 14 { 2.4 } else { 5.0 }),
    };
    if w.channel.is_none() {
        w.channel = freq.map(channel_of).filter(|c| *c > 0);
    }
    w.phy = phy_label(phy_type, w.band_ghz);
    Ok(Some(w))
}

fn ssid_str(s: &DOT11_SSID) -> String {
    let n = (s.uSSIDLength as usize).min(32);
    let b = &s.ucSSID[..n];
    if b.iter().all(|&c| c == 0) {
        return String::new();
    }
    String::from_utf8_lossy(b).into_owned()
}

/// Windows' own mapping: -100 dBm = 0 %, -50 dBm = 100 %.
fn rssi_quality(rssi: i32) -> u8 {
    ((rssi + 100) * 2).clamp(0, 100) as u8
}

fn band_of(mhz: u32) -> Option<f32> {
    match mhz {
        2400..=2500 => Some(2.4),
        4900..=5924 => Some(5.0),
        5925..=7125 => Some(6.0),
        57_000..=71_000 => Some(60.0),
        _ => None,
    }
}

fn channel_of(mhz: u32) -> u32 {
    match mhz {
        2484 => 14,
        2407..=2483 => (mhz - 2407) / 5,
        4910..=4980 => (mhz - 4000) / 5,
        5000..=5924 => (mhz - 5000) / 5,
        5935 => 2,
        5950..=7125 => (mhz - 5950) / 5,
        58_320..=70_200 => (mhz - 56_160) / 2160,
        _ => 0,
    }
}

fn phy_label(phy: i32, band: Option<f32>) -> String {
    let six = band == Some(6.0);
    match phy {
        p if p == dot11_phy_type_eht => "Wi\u{2011}Fi 7 (802.11be)",
        p if p == dot11_phy_type_he && six => "Wi\u{2011}Fi 6E (802.11ax)",
        p if p == dot11_phy_type_he => "Wi\u{2011}Fi 6 (802.11ax)",
        p if p == dot11_phy_type_vht => "Wi\u{2011}Fi 5 (802.11ac)",
        p if p == dot11_phy_type_ht => "Wi\u{2011}Fi 4 (802.11n)",
        p if p == dot11_phy_type_erp => "802.11g",
        p if p == dot11_phy_type_ofdm => "802.11a",
        p if p == dot11_phy_type_hrdsss => "802.11b",
        p if p == dot11_phy_type_dsss => "802.11",
        p if p == dot11_phy_type_dmg => "802.11ad (WiGig)",
        _ => "",
    }
    .into()
}

fn security_label(auth: i32, cipher: i32, enabled: bool) -> String {
    let wep = matches!(cipher, DOT11_CIPHER_ALGO_WEP | DOT11_CIPHER_ALGO_WEP40 | DOT11_CIPHER_ALGO_WEP104);
    match auth {
        DOT11_AUTH_ALGO_80211_OPEN if wep || enabled => "WEP",
        DOT11_AUTH_ALGO_80211_OPEN => "Open",
        DOT11_AUTH_ALGO_80211_SHARED_KEY => "WEP",
        DOT11_AUTH_ALGO_WPA => "WPA\u{2011}Enterprise",
        DOT11_AUTH_ALGO_WPA_PSK => "WPA\u{2011}Personal",
        DOT11_AUTH_ALGO_WPA_NONE => "WPA",
        DOT11_AUTH_ALGO_RSNA => "WPA2\u{2011}Enterprise",
        DOT11_AUTH_ALGO_RSNA_PSK => "WPA2\u{2011}Personal",
        DOT11_AUTH_ALGO_WPA3_ENT_192 => "WPA3\u{2011}Enterprise 192\u{2011}bit",
        DOT11_AUTH_ALGO_WPA3_SAE => "WPA3\u{2011}Personal",
        DOT11_AUTH_ALGO_OWE => "OWE",
        DOT11_AUTH_ALGO_WPA3_ENT => "WPA3\u{2011}Enterprise",
        _ if enabled => "Secured",
        _ => "",
    }
    .into()
}

/// Security from the beacon's RSN / WPA information elements: for hidden networks and SSIDs Windows lists with
/// conflicting security, where its per-network answer can't be matched to this BSS.
fn ie_security(ies: &[u8], privacy: bool) -> String {
    const RSN_OUI: [u8; 3] = [0x00, 0x0f, 0xac];
    let (mut rsn, mut wpa1) = (false, false);
    let (mut psk, mut sae, mut ent, mut ent192, mut owe) = (false, false, false, false, false);
    let mut truncated = false;
    let mut i = 0;
    while i + 2 <= ies.len() {
        let (id, len) = (ies[i], ies[i + 1] as usize);
        let Some(body) = ies.get(i + 2..i + 2 + len) else {
            truncated = true;
            break;
        };
        i += 2 + len;
        if id == 48 {
            rsn = true;
            // version(2) group(4) pairwise count(2) + 4n, AKM count(2) + 4m
            let Some(pc) = body.get(6..8).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize) else { continue };
            let akm_at = 8 + 4 * pc;
            let Some(ac) = body.get(akm_at..akm_at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize) else {
                continue;
            };
            for k in 0..ac.min(16) {
                let Some(s) = body.get(akm_at + 2 + 4 * k..akm_at + 6 + 4 * k) else { break };
                if s[..3] != RSN_OUI {
                    continue;
                }
                match s[3] {
                    1 | 3 | 5 => ent = true,
                    2 | 4 | 6 => psk = true,
                    8 | 9 | 24 | 25 => sae = true,
                    12 | 13 => ent192 = true,
                    18 => owe = true,
                    _ => {}
                }
            }
        } else if id == 221 && body.len() >= 4 && body[..4] == [0x00, 0x50, 0xf2, 0x01] {
            wpa1 = true;
        }
    }
    let s = if ent192 {
        "WPA3\u{2011}Enterprise 192\u{2011}bit"
    } else if sae && psk {
        "WPA2/WPA3\u{2011}Personal"
    } else if sae {
        "WPA3\u{2011}Personal"
    } else if ent {
        "WPA2\u{2011}Enterprise"
    } else if psk {
        "WPA2\u{2011}Personal"
    } else if owe {
        "OWE"
    } else if rsn {
        "WPA2"
    } else if wpa1 {
        "WPA"
    } else if privacy && truncated {
        // Encrypted, but the beacon was cut short before saying how.
        "Secured"
    } else if privacy {
        "WEP"
    } else {
        "Open"
    };
    s.into()
}

struct Bss {
    ssid: String,
    ssid_raw: Vec<u8>,
    bssid: Mac,
    rssi: i32,
    quality: u32,
    freq_mhz: u32,
    ie_security: String,
}

/// Every BSS in the adapter's scan cache (doesn't trigger a scan).
fn bss_list(h: HANDLE, guid: &GUID) -> Result<Vec<Bss>, u32> {
    let mut list: *mut WLAN_BSS_LIST = null_mut();
    // With no SSID the BSS type and security arguments are ignored.
    let r = unsafe { WlanGetNetworkBssList(h, guid, null(), dot11_BSS_type_any, 0, null(), &mut list) };
    let _mem = WlanMem(list as *mut c_void);
    if r != NO_ERROR {
        return Err(r);
    }
    if list.is_null() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    unsafe {
        let total = (*list).dwTotalSize as usize;
        let n = (*list).dwNumberOfItems as usize;
        let first = offset_of!(WLAN_BSS_LIST, wlanBssEntries);
        let entries = addr_of!((*list).wlanBssEntries) as *const WLAN_BSS_ENTRY;
        let base = list as *const u8;
        for k in 0..n.min(1024) {
            let off = first + k * size_of::<WLAN_BSS_ENTRY>();
            if off + size_of::<WLAN_BSS_ENTRY>() > total {
                break;
            }
            let e = &*entries.add(k);
            let ies = {
                let (io, is) = (e.ulIeOffset as usize, e.ulIeSize as usize);
                if is > 0 && off + io + is <= total {
                    std::slice::from_raw_parts(base.add(off + io), is)
                } else {
                    &[][..]
                }
            };
            let privacy = e.usCapabilityInformation & 0x10 != 0;
            let n = (e.dot11Ssid.uSSIDLength as usize).min(32);
            out.push(Bss {
                ssid: ssid_str(&e.dot11Ssid),
                ssid_raw: e.dot11Ssid.ucSSID[..n].to_vec(),
                bssid: e.dot11Bssid,
                rssi: e.lRssi,
                quality: e.uLinkQuality.min(100),
                freq_mhz: e.ulChCenterFrequency / 1000,
                ie_security: ie_security(ies, privacy),
            });
        }
    }
    Ok(out)
}

/// Raw SSID -> (security, connected) from WlanGetAvailableNetworkList. Security is None when entries for the
/// same SSID disagree (two networks sharing a name; all hidden networks share the empty one).
fn available_networks(h: HANDLE, guid: &GUID) -> Result<HashMap<Vec<u8>, (Option<String>, bool)>, u32> {
    let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = null_mut();
    let r = unsafe { WlanGetAvailableNetworkList(h, guid, 0, null(), &mut list) };
    let _mem = WlanMem(list as *mut c_void);
    if r != NO_ERROR {
        return Err(r);
    }
    let mut out = HashMap::new();
    if list.is_null() {
        return Ok(out);
    }
    unsafe {
        let n = ((*list).dwNumberOfItems as usize).min(1024);
        let items = addr_of!((*list).Network) as *const WLAN_AVAILABLE_NETWORK;
        for k in 0..n {
            let it = &*items.add(k);
            let len = (it.dot11Ssid.uSSIDLength as usize).min(32);
            let key = it.dot11Ssid.ucSSID[..len].to_vec();
            let connected = it.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0;
            let sec = security_label(
                it.dot11DefaultAuthAlgorithm,
                it.dot11DefaultCipherAlgorithm,
                it.bSecurityEnabled != 0,
            );
            let e = out.entry(key).or_insert_with(|| (Some(sec.clone()), false));
            if e.0.as_ref().is_some_and(|s| *s != sec) {
                e.0 = None;
            }
            e.1 |= connected;
        }
    }
    Ok(out)
}

// Scan-complete notifications. A static target means a late callback can never touch freed memory.
static SCAN_EVENTS: Mutex<Vec<(u128, u32)>> = Mutex::new(Vec::new());
static SCAN_SIGNAL: Condvar = Condvar::new();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn guid_key(g: &GUID) -> u128 {
    ((g.data1 as u128) << 96) | ((g.data2 as u128) << 80) | ((g.data3 as u128) << 64) | u64::from_be_bytes(g.data4) as u128
}

unsafe extern "system" fn on_wlan_event(data: *mut L2_NOTIFICATION_DATA, _ctx: *mut c_void) {
    if data.is_null() {
        return;
    }
    let d = unsafe { &*data };
    let code = d.NotificationCode as i32;
    if d.NotificationSource == WLAN_NOTIFICATION_SOURCE_ACM
        && (code == wlan_notification_acm_scan_complete || code == wlan_notification_acm_scan_fail)
    {
        let mut ev = lock(&SCAN_EVENTS);
        if ev.len() < 64 {
            ev.push((guid_key(&d.InterfaceGuid), d.NotificationCode));
        }
        SCAN_SIGNAL.notify_all();
    }
}

const LOCATION_SCAN_ERROR: &str = "Windows only shows nearby Wi\u{2011}Fi networks to apps allowed to use your location. Turn on Settings \u{203a} Privacy & security \u{203a} Location \u{203a} Location services and \u{201c}Let desktop apps access your location\u{201d}, then scan again.";

fn scan_error(code: u32) -> String {
    match code {
        ERROR_ACCESS_DENIED => LOCATION_SCAN_ERROR.into(),
        ERROR_SERVICE_NOT_ACTIVE | ERROR_SERVICE_DISABLED | ERROR_SERVICE_DOES_NOT_EXIST => {
            "The WLAN AutoConfig service isn't running, so Wi\u{2011}Fi can't scan.".into()
        }
        ERROR_NDIS_DOT11_POWER_STATE_INVALID | ERROR_NOT_READY | ERROR_INVALID_STATE => {
            "The Wi\u{2011}Fi adapter isn't ready. Make sure Wi\u{2011}Fi is turned on, then scan again.".into()
        }
        ERROR_BUSY => "The Wi\u{2011}Fi adapter is busy. Try again in a moment.".into(),
        c => format!("The Wi\u{2011}Fi scan failed (Windows error {c})."),
    }
}

/// Nearby Wi‑Fi networks (asks the Wi‑Fi adapter to scan, then reads its BSS list). Blocking, up to ~4 s.
pub fn wifi_scan() -> Result<Vec<WifiNetwork>, String> {
    let wlan = Wlan::open().map_err(|e| match e {
        ERROR_SERVICE_NOT_ACTIVE | ERROR_SERVICE_DISABLED | ERROR_SERVICE_DOES_NOT_EXIST => {
            "No Wi\u{2011}Fi: the WLAN AutoConfig service isn't running.".to_string()
        }
        e => scan_error(e),
    })?;
    let h = wlan.0;
    let ifs = interfaces(h).map_err(scan_error)?;
    let Some(i) = ifs.iter().find(|i| i.state == wlan_interface_state_connected).or(ifs.first()) else {
        return Err("This PC has no Wi\u{2011}Fi adapter.".into());
    };
    if radio_off(h, &i.guid) {
        return Err("Wi\u{2011}Fi is turned off. Turn it on in Quick Settings (Win + A) to see nearby networks.".into());
    }

    let key = guid_key(&i.guid);
    lock(&SCAN_EVENTS).clear();
    let registered = unsafe {
        WlanRegisterNotification(
            h,
            WLAN_NOTIFICATION_SOURCE_ACM,
            1,
            Some(on_wlan_event),
            null(),
            null(),
            null_mut(),
        )
    } == NO_ERROR;
    let scan = unsafe { WlanScan(h, &i.guid, null(), null(), null()) };
    if scan == NO_ERROR {
        let deadline = Instant::now() + Duration::from_secs(4);
        if registered {
            let mut ev = lock(&SCAN_EVENTS);
            while !ev.iter().any(|(g, _)| *g == key) {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                ev = match SCAN_SIGNAL.wait_timeout(ev, deadline - now) {
                    Ok((g, _)) => g,
                    Err(e) => e.into_inner().0,
                };
            }
        } else {
            std::thread::sleep(Duration::from_millis(3500));
        }
    }
    if registered {
        unsafe {
            WlanRegisterNotification(h, WLAN_NOTIFICATION_SOURCE_NONE, 0, None, null(), null(), null_mut());
        }
    }
    if scan == ERROR_ACCESS_DENIED {
        return Err(LOCATION_SCAN_ERROR.into());
    }

    // Even if the scan request failed (busy…), the adapter's cached list is still worth showing.
    let bss = bss_list(h, &i.guid).map_err(scan_error)?;
    let available = available_networks(h, &i.guid);
    // Location privacy may also show up as a redacted list (every BSSID zeroed) or as an empty one.
    let redacted = !bss.is_empty() && bss.iter().all(|b| b.bssid == [0; 6]);
    if redacted || (bss.is_empty() && matches!(available, Err(ERROR_ACCESS_DENIED))) {
        return Err(LOCATION_SCAN_ERROR.into());
    }
    if bss.is_empty() && scan != NO_ERROR {
        return Err(scan_error(scan));
    }
    let known = available.unwrap_or_default();
    let current = if i.state == wlan_interface_state_connected {
        query::<WLAN_CONNECTION_ATTRIBUTES>(h, &i.guid, wlan_intf_opcode_current_connection)
            .ok()
            .map(|c| c.wlanAssociationAttributes.dot11Bssid)
            .filter(|b| *b != [0; 6])
    } else {
        None
    };

    let mut nets: Vec<WifiNetwork> = bss
        .into_iter()
        .map(|b| {
            let entry = known.get(&b.ssid_raw);
            let connected = match current {
                Some(cur) => cur == b.bssid,
                None => !b.ssid.is_empty() && entry.is_some_and(|e| e.1),
            };
            // Windows' per-network verdict for named networks; this BSS's own beacon otherwise.
            let listed = entry.and_then(|e| e.0.clone()).filter(|s| !s.is_empty() && !b.ssid.is_empty());
            WifiNetwork {
                security: listed.unwrap_or(b.ie_security),
                ssid: b.ssid,
                bssid: b.bssid,
                rssi: b.rssi,
                signal: if b.quality > 0 { b.quality as u8 } else { rssi_quality(b.rssi) },
                channel: channel_of(b.freq_mhz),
                band_ghz: band_of(b.freq_mhz).unwrap_or(0.0),
                connected,
            }
        })
        .collect();
    nets.sort_by(|a, b| b.rssi.cmp(&a.rssi).then_with(|| a.ssid.cmp(&b.ssid)));
    Ok(nets)
}

// ------------------------------------------------------------------ public IP

const PUBLIC_IP_SERVICES: [&str; 2] = ["api.ipify.org", "icanhazip.com"];
const NET_TIMEOUT: Duration = Duration::from_secs(4);

/// This network's public address. Contacts an outside service, so only call it when the user asks. Blocking.
pub fn public_ip() -> Result<IpAddr, String> {
    let mut last = String::new();
    for host in PUBLIC_IP_SERVICES {
        match fetch_ip(host) {
            Ok(ip) => return Ok(ip),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// DNS lookup bounded by `NET_TIMEOUT` (the system resolver itself can take much longer to give up).
fn resolve(host: &'static str) -> Result<Vec<SocketAddr>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("glassbox-dns".into()).spawn(move || {
        let _ = tx.send((host, 80).to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
    });
    if spawned.is_err() {
        return Err("Couldn't start the lookup.".into());
    }
    match rx.recv_timeout(NET_TIMEOUT) {
        Ok(Ok(mut v)) if !v.is_empty() => {
            // IPv4 first: that's the address people expect to see.
            v.sort_by_key(|a| !a.is_ipv4());
            Ok(v)
        }
        Ok(_) => Err(format!("Couldn't find {host}. Check your internet connection.")),
        Err(_) => Err(format!("Looking up {host} timed out. Check your internet connection.")),
    }
}

fn fetch_ip(host: &'static str) -> Result<IpAddr, String> {
    let addrs = resolve(host)?;
    let mut stream = None;
    for a in addrs.iter().take(4) {
        if let Ok(s) = TcpStream::connect_timeout(a, NET_TIMEOUT) {
            stream = Some(s);
            break;
        }
    }
    let mut s = stream.ok_or_else(|| format!("Couldn't connect to {host}. Check your internet connection."))?;
    let io = |_| format!("{host} didn't answer in time.");
    s.set_read_timeout(Some(NET_TIMEOUT)).map_err(io)?;
    s.set_write_timeout(Some(NET_TIMEOUT)).map_err(io)?;
    let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Glassbox\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).map_err(io)?;

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut resp = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => resp.extend_from_slice(&chunk[..n]),
            Err(_) if !resp.is_empty() => break,
            Err(e) => return Err(io(e)),
        }
        if resp.len() > 16 * 1024 || Instant::now() >= deadline {
            break;
        }
    }
    parse_ip_response(&resp).ok_or_else(|| format!("{host} sent an unexpected answer."))
}

fn parse_ip_response(resp: &[u8]) -> Option<IpAddr> {
    let split = resp.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&resp[..split]).ok()?;
    let mut body = resp[split + 4..].to_vec();
    let mut lines = head.lines();
    let status = lines.next()?;
    if status.split_whitespace().nth(1) != Some("200") {
        return None;
    }
    let chunked = lines.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    if chunked {
        body = dechunk(&body)?;
    }
    std::str::from_utf8(&body).ok()?.trim().parse::<IpAddr>().ok()
}

fn dechunk(mut b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = b.windows(2).position(|w| w == b"\r\n")?;
        let size_txt = std::str::from_utf8(&b[..eol]).ok()?;
        let size = usize::from_str_radix(size_txt.split(';').next()?.trim(), 16).ok()?;
        b = &b[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(b.get(..size)?);
        b = b.get(size..)?;
        b = b.strip_prefix(b"\r\n").unwrap_or(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An adapter as `poll` would classify it.
    fn nic(index: u32, name: &str, desc: &str, if_type: u32, hw: bool, v4: Option<([u8; 4], u8)>, gw: Option<[u8; 4]>) -> Adapter {
        let mut r = Raw {
            a: Adapter {
                index,
                name: name.into(),
                description: desc.into(),
                up: true,
                ipv4: v4.map(|(ip, p)| (Ipv4Addr::from(ip), p)).into_iter().collect(),
                gateways: gw.map(|g| IpAddr::V4(Ipv4Addr::from(g))).into_iter().collect(),
                metric: 25,
                ..Default::default()
            },
            if_type,
            hw_flag: Some(hw),
        };
        classify(&mut r);
        r.a
    }

    /// A busy PC (made-up addresses): the Ethernet card carries the LAN; ZeroTier (with its dummy public gateway), VirtualBox, VMware and
    /// WSL adapters are up but must never become primary.
    fn busy_pc() -> Vec<Adapter> {
        vec![
            nic(12, "Ethernet 3", "VirtualBox Host-Only Ethernet Adapter", IF_TYPE_ETHERNET_CSMACD, false, Some(([192, 168, 56, 1], 24)), None),
            nic(8, "VMware Network Adapter VMnet8", "VMware Virtual Ethernet Adapter for VMnet8", IF_TYPE_ETHERNET_CSMACD, false, Some(([192, 168, 80, 1], 24)), None),
            nic(6, "ZeroTier One [00000000000000a1]", "ZeroTier Virtual Port", IF_TYPE_ETHERNET_CSMACD, false, Some(([192, 168, 192, 10], 24)), Some([25, 255, 255, 254])),
            nic(5, "ZeroTier One [00000000000000b2]", "ZeroTier Virtual Port #2", IF_TYPE_ETHERNET_CSMACD, false, Some(([169, 254, 10, 20], 16)), Some([25, 255, 255, 254])),
            nic(3, "Ethernet", "Contoso 2.5G Ethernet Controller", IF_TYPE_ETHERNET_CSMACD, true, Some(([192, 168, 1, 20], 24)), Some([192, 168, 1, 1])),
            nic(15, "vEthernet (WSL (Hyper-V firewall))", "Hyper-V Virtual Ethernet Adapter", IF_TYPE_ETHERNET_CSMACD, false, Some(([172, 20, 0, 1], 20)), None),
            nic(11, "OpenVPN Data Channel Offload", "OpenVPN Data Channel Offload", IF_TYPE_PROP_VIRTUAL, false, Some(([10, 8, 0, 6], 24)), Some([10, 8, 0, 5])),
        ]
    }

    #[test]
    fn classifies_busy_pc() {
        let a = busy_pc();
        let kind = |i: u32| a.iter().find(|a| a.index == i).map(|a| (a.kind, a.hardware)).unwrap();
        assert_eq!(kind(3), (LinkKind::Ethernet, true));
        assert_eq!(kind(6), (LinkKind::Vpn, false));
        assert_eq!(kind(11), (LinkKind::Vpn, false));
        assert_eq!(kind(15), (LinkKind::Virtual, false));
        assert_eq!(kind(12), (LinkKind::Virtual, false));
        assert_eq!(kind(8), (LinkKind::Virtual, false));
    }

    #[test]
    fn primary_on_busy_pc() {
        let mut a = busy_pc();
        assert_eq!(pick_primary(&a, Some(3)), Some(3));
        // The default route through an overlay or VPN: still the LAN NIC.
        assert_eq!(pick_primary(&a, Some(6)), Some(3));
        assert_eq!(pick_primary(&a, Some(11)), Some(3));
        assert_eq!(pick_primary(&a, None), Some(3));
        // Cable out: nothing left is a LAN (ZeroTier's gateway is public, the VPN is a VPN, WSL has no gateway).
        a.iter_mut().find(|a| a.index == 3).unwrap().up = false;
        for best in [Some(6), Some(5), Some(11), Some(15), None] {
            assert_eq!(pick_primary(&a, best), None, "best {best:?}");
        }
    }

    #[test]
    fn primary_behind_a_virtual_switch() {
        let mut ext = busy_pc();
        ext.retain(|a| a.index != 3);
        // Hyper-V external switch: the physical NIC is bound to the switch and has no IPv4 of its own.
        ext.push(nic(3, "Ethernet", "Contoso 2.5G Ethernet Controller", IF_TYPE_ETHERNET_CSMACD, true, None, None));
        ext.push(nic(40, "vEthernet (External)", "Hyper-V Virtual Ethernet Adapter #2", IF_TYPE_ETHERNET_CSMACD, false, Some(([192, 168, 1, 50], 24)), Some([192, 168, 1, 1])));
        assert_eq!(ext.last().unwrap().kind, LinkKind::Virtual);
        assert_eq!(pick_primary(&ext, Some(40)), Some(40));
        // …also when an overlay grabs the default route.
        assert_eq!(pick_primary(&ext, Some(6)), Some(40));
        assert_eq!(pick_primary(&ext, Some(11)), Some(40));
        // A physical adapter with a gateway still wins.
        ext.push(nic(13, "Wi-Fi", "Contoso Wi-Fi 7 Card", IF_TYPE_IEEE80211, true, Some(([10, 0, 0, 7], 24)), Some([10, 0, 0, 1])));
        assert_eq!(pick_primary(&ext, Some(40)), Some(13));

        // Network Bridge / NIC team: Ethernet that Windows says isn't hardware.
        let bridge = vec![
            nic(5, "Ethernet", "Realtek PCIe GbE Family Controller", IF_TYPE_ETHERNET_CSMACD, true, None, None),
            nic(9, "Network Bridge", "MAC Bridge Miniport", IF_TYPE_ETHERNET_CSMACD, false, Some(([192, 168, 0, 20], 24)), Some([192, 168, 0, 1])),
        ];
        assert_eq!(bridge[1].kind, LinkKind::Virtual);
        assert_eq!(pick_primary(&bridge, Some(9)), Some(9));

        // Gateway off the adapter's subnet, or public: not a LAN.
        let odd = vec![nic(9, "vEthernet (X)", "Hyper-V Virtual Ethernet Adapter", IF_TYPE_ETHERNET_CSMACD, false, Some(([192, 168, 0, 20], 24)), Some([192, 168, 7, 1]))];
        assert_eq!(pick_primary(&odd, Some(9)), None);
        let public = vec![nic(9, "vEthernet (X)", "Hyper-V Virtual Ethernet Adapter", IF_TYPE_ETHERNET_CSMACD, false, Some(([25, 1, 2, 3], 8)), Some([25, 255, 255, 254]))];
        assert_eq!(pick_primary(&public, Some(9)), None);
        // VPNs and overlays with a private on-link gateway are still never primary.
        let vpns = vec![
            nic(3, "Tailscale", "Tailscale Tunnel", IF_TYPE_PROP_VIRTUAL, false, Some(([10, 0, 0, 2], 24)), Some([10, 0, 0, 1])),
            nic(4, "WireGuard", "WireGuard Tunnel", IF_TYPE_PROP_VIRTUAL, false, Some(([10, 1, 0, 2], 24)), Some([10, 1, 0, 1])),
            nic(6, "Local Area Connection", "TAP-Windows Adapter V9", IF_TYPE_ETHERNET_CSMACD, false, Some(([10, 8, 0, 6], 24)), Some([10, 8, 0, 5])),
            nic(7, "ZeroTier One [x]", "ZeroTier Virtual Port", IF_TYPE_ETHERNET_CSMACD, false, Some(([192, 168, 9, 2], 24)), Some([192, 168, 9, 1])),
            nic(8, "Surfshark", "Surfshark Tunnel", IF_TYPE_PROP_VIRTUAL, false, Some(([10, 14, 0, 2], 16)), Some([10, 14, 0, 1])),
        ];
        assert!(vpns.iter().all(|a| a.kind == LinkKind::Vpn));
        for a in &vpns {
            assert_eq!(pick_primary(&vpns, Some(a.index)), None, "{}", a.name);
        }
    }
}
