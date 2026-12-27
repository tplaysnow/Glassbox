//! Network data model shared by the collectors (`net::*`) and the UI (`netui::*`).
//!
//! Collectors fill these types on background threads; the UI only ever reads `Arc` snapshots of them
//! (see `NetHub::view`). Keep everything here plain data: no handles, no locks.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Instant;

pub type Mac = [u8; 6];

/// History length for the network sparklines (one sample per second).
pub const NET_HIST: usize = 90;

/// "AA:BB:CC:DD:EE:FF"
pub fn mac_str(m: &Mac) -> String {
    format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", m[0], m[1], m[2], m[3], m[4], m[5])
}

/// A MAC with the locally-administered bit set: phones and laptops use these as private, randomized addresses.
pub fn mac_is_random(m: &Mac) -> bool {
    m[0] & 0x02 != 0
}

pub fn push_hist(h: &mut VecDeque<f32>, v: f32) {
    while h.len() >= NET_HIST {
        h.pop_front();
    }
    h.push_back(v);
}

// ------------------------------------------------------------------ interfaces

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LinkKind {
    Ethernet,
    WiFi,
    Cellular,
    Vpn,
    Virtual,
    Bluetooth,
    Loopback,
    #[default]
    Other,
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            LinkKind::Ethernet => "Ethernet",
            LinkKind::WiFi => "Wi\u{2011}Fi",
            LinkKind::Cellular => "Cellular",
            LinkKind::Vpn => "VPN",
            LinkKind::Virtual => "Virtual",
            LinkKind::Bluetooth => "Bluetooth",
            LinkKind::Loopback => "Loopback",
            LinkKind::Other => "Other",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Adapter {
    /// IfIndex.
    pub index: u32,
    pub luid: u64,
    /// Friendly name, e.g. "Ethernet 2".
    pub name: String,
    /// Driver description, e.g. "Intel(R) Ethernet Controller (3) I225-V".
    pub description: String,
    pub kind: LinkKind,
    /// Operationally up (cable in / associated).
    pub up: bool,
    /// A physical NIC, not a virtual switch, tunnel or VPN adapter.
    pub hardware: bool,
    pub mac: Option<Mac>,
    /// Unicast addresses with their on-link prefix length.
    pub ipv4: Vec<(Ipv4Addr, u8)>,
    pub ipv6: Vec<(Ipv6Addr, u8)>,
    pub gateways: Vec<IpAddr>,
    pub dns: Vec<IpAddr>,
    pub dns_suffix: String,
    pub dhcp: bool,
    pub dhcp_server: Option<Ipv4Addr>,
    /// Unix seconds.
    pub lease_obtained: Option<u64>,
    pub lease_expires: Option<u64>,
    pub mtu: u32,
    /// Negotiated link speed, bits per second.
    pub link_rx_bps: u64,
    pub link_tx_bps: u64,
    /// Byte counters since boot.
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    /// Bytes per second, measured between polls.
    pub rx_ps: f64,
    pub tx_ps: f64,
    /// IPv4 interface metric (lower wins).
    pub metric: u32,
}

impl Adapter {
    pub fn first_ipv4(&self) -> Option<(Ipv4Addr, u8)> {
        self.ipv4.iter().copied().find(|(ip, _)| !ip.is_link_local()).or_else(|| self.ipv4.first().copied())
    }
    pub fn gateway_v4(&self) -> Option<Ipv4Addr> {
        self.gateways.iter().find_map(|g| match g {
            IpAddr::V4(v) if !v.is_unspecified() => Some(*v),
            _ => None,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct WifiStatus {
    /// Adapter description, e.g. "Intel(R) Wi-Fi 6E AX210 160MHz".
    pub interface: String,
    pub connected: bool,
    /// None when Windows hides it (location privacy) or when disconnected.
    pub ssid: Option<String>,
    pub bssid: Option<Mac>,
    /// Signal quality 0..=100.
    pub signal: u8,
    /// dBm, e.g. -54.
    pub rssi: Option<i32>,
    pub channel: Option<u32>,
    /// 2.4, 5 or 6.
    pub band_ghz: Option<f32>,
    /// "Wi‑Fi 6E (802.11ax)".
    pub phy: String,
    /// "WPA3‑Personal".
    pub security: String,
    pub rx_mbps: Option<f32>,
    pub tx_mbps: Option<f32>,
    /// User-facing hint, e.g. how to allow location access so the network name can be shown.
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct WifiNetwork {
    /// Empty for hidden networks.
    pub ssid: String,
    pub bssid: Mac,
    pub rssi: i32,
    pub signal: u8,
    pub channel: u32,
    pub band_ghz: f32,
    pub security: String,
    /// The network this PC is associated with.
    pub connected: bool,
}

#[derive(Clone, Debug, Default)]
pub struct WifiScan {
    pub networks: Vec<WifiNetwork>,
    pub scanning: bool,
    pub error: Option<String>,
    pub at: Option<Instant>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum PublicIp {
    /// Not requested. Looking it up contacts an outside service, so it only happens on request.
    #[default]
    Unknown,
    Loading,
    Known(IpAddr),
    Failed(String),
}

#[derive(Clone, Debug, Default)]
pub struct Overview {
    pub hostname: String,
    /// All interfaces, primary first, then up hardware, then the rest.
    pub adapters: Vec<Adapter>,
    /// Index into `adapters` of the physical interface carrying the IPv4 default route (the network "you are
    /// on"). When that route runs through a VPN/overlay, the physical adapter underneath; never a VPN. A virtual
    /// switch / bridge that holds the LAN (Hyper-V external switch) when no physical adapter has a gateway.
    pub primary: Option<usize>,
    /// None = no Wi‑Fi hardware at all.
    pub wifi: Option<WifiStatus>,
    pub gateway_mac: Option<Mac>,
    pub gateway_vendor: Option<&'static str>,
    /// When the round-trip times below were last measured.
    pub pinged: Option<Instant>,
    /// Rounds of pings in a row, without a longer break: the histories may go back to long before that.
    pub ping_run: usize,
    /// Latest round-trip times in ms (None = timed out / not measured yet).
    pub gateway_ms: Option<f32>,
    pub dns_ms: Option<f32>,
    pub internet_ms: Option<f32>,
    /// RTT histories, ms; NaN marks a timeout.
    pub gateway_hist: VecDeque<f32>,
    pub internet_hist: VecDeque<f32>,
    /// Primary adapter throughput history, bytes/s.
    pub rx_hist: VecDeque<f32>,
    pub tx_hist: VecDeque<f32>,
    pub public_ip: PublicIp,
    pub updated: Option<Instant>,
    pub error: Option<String>,
}

impl Overview {
    pub fn primary(&self) -> Option<&Adapter> {
        self.primary.and_then(|i| self.adapters.get(i))
    }
}

// ------------------------------------------------------------------ devices

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum DeviceKind {
    ThisPc,
    Router,
    Computer,
    Phone,
    Tablet,
    Tv,
    Speaker,
    Printer,
    Camera,
    Console,
    Nas,
    Iot,
    #[default]
    Unknown,
}

impl DeviceKind {
    pub fn label(self) -> &'static str {
        match self {
            DeviceKind::ThisPc => "This PC",
            DeviceKind::Router => "Router",
            DeviceKind::Computer => "Computer",
            DeviceKind::Phone => "Phone",
            DeviceKind::Tablet => "Tablet",
            DeviceKind::Tv => "TV & streaming",
            DeviceKind::Speaker => "Speaker",
            DeviceKind::Printer => "Printer",
            DeviceKind::Camera => "Camera",
            DeviceKind::Console => "Game console",
            DeviceKind::Nas => "Storage (NAS)",
            DeviceKind::Iot => "Smart home",
            DeviceKind::Unknown => "Device",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpenPort {
    pub port: u16,
    /// "http", "ssh", "smb"… ("" when unknown).
    pub service: &'static str,
    /// First line the service volunteered (SSH version, HTTP Server header…).
    pub banner: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum PortScan {
    #[default]
    NotScanned,
    Running {
        done: u16,
        total: u16,
    },
    Done {
        /// Unix seconds.
        at: u64,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpnpInfo {
    pub friendly_name: Option<String>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    /// e.g. "urn:schemas-upnp-org:device:MediaRenderer:1".
    pub device_type: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Device {
    /// Stable identity: lowercase MAC "aa:bb:cc:dd:ee:ff", or "ip:192.168.1.20" when the MAC is unknown.
    pub key: String,
    pub ip: Ipv4Addr,
    pub mac: Option<Mac>,
    pub vendor: Option<&'static str>,
    /// Private (locally administered) MAC: the vendor can't be known.
    pub randomized_mac: bool,
    /// Reverse DNS name.
    pub hostname: Option<String>,
    /// mDNS / Bonjour name, e.g. "Living-Room.local".
    pub mdns: Option<String>,
    pub netbios: Option<String>,
    pub upnp: Option<UpnpInfo>,
    /// Advertised services: mDNS service types ("_airplay._tcp") and SSDP device types.
    pub services: Vec<String>,
    /// Name the user gave the device (persisted).
    pub custom_name: Option<String>,
    /// Name an earlier scan discovered (persisted), shown when this scan hears no name.
    pub remembered: Option<String>,
    pub kind: DeviceKind,
    pub is_gateway: bool,
    pub is_self: bool,
    pub online: bool,
    pub rtt_ms: Option<f32>,
    pub ttl: Option<u8>,
    /// "Windows", "Linux / Unix", "Apple", "Network device"…
    pub os_hint: Option<&'static str>,
    /// Unix seconds (persisted across runs).
    pub first_seen: u64,
    pub last_seen: u64,
    /// Never seen on this network before this session.
    pub is_new: bool,
    pub ports: Vec<OpenPort>,
    pub port_scan: PortScan,
    /// Live RTT while the device is selected (ms; NaN = timeout).
    pub ping_hist: VecDeque<f32>,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            key: String::new(),
            ip: Ipv4Addr::UNSPECIFIED,
            mac: None,
            vendor: None,
            randomized_mac: false,
            hostname: None,
            mdns: None,
            netbios: None,
            upnp: None,
            services: Vec::new(),
            custom_name: None,
            remembered: None,
            kind: DeviceKind::Unknown,
            is_gateway: false,
            is_self: false,
            online: false,
            rtt_ms: None,
            ttl: None,
            os_hint: None,
            first_seen: 0,
            last_seen: 0,
            is_new: false,
            ports: Vec::new(),
            port_scan: PortScan::NotScanned,
            ping_hist: VecDeque::new(),
        }
    }
}

/// Trim a discovered name: whitespace, a trailing dot and a .local suffix; None when nothing is left.
fn clean_name(s: &str) -> Option<String> {
    let s = s.trim().trim_end_matches('.');
    let s = s.strip_suffix(".local").unwrap_or(s);
    (!s.is_empty()).then(|| s.to_owned())
}

impl Device {
    /// Best human name: custom > discovered (mDNS > UPnP > NetBIOS > DNS) > remembered > vendor > IP.
    pub fn display_name(&self) -> String {
        if let Some(n) = self.custom_name.as_deref().and_then(clean_name) {
            return n;
        }
        if let Some(n) = self.discovered_name() {
            return n;
        }
        if let Some(n) = self.remembered.as_deref().and_then(clean_name) {
            return n;
        }
        if let Some(v) = self.vendor {
            return format!("{v} device");
        }
        self.ip.to_string()
    }

    /// The best name this scan heard from the device itself (no user name, memory or vendor fallback).
    pub fn discovered_name(&self) -> Option<String> {
        let clean = clean_name;
        if self.is_self {
            if let Some(n) = self.netbios.as_deref().or(self.hostname.as_deref()).and_then(clean) {
                return Some(n);
            }
        }
        if let Some(n) = self.mdns.as_deref().and_then(clean) {
            return Some(n);
        }
        if let Some(n) = self.upnp.as_ref().and_then(|u| u.friendly_name.as_deref()).and_then(clean) {
            return Some(n);
        }
        if let Some(n) = self.netbios.as_deref().and_then(clean) {
            return Some(n);
        }
        if let Some(h) = self.hostname.as_deref().and_then(clean) {
            // Strip the search domain: "printer.lan" -> "printer", but keep dotted IPs-as-names whole.
            if h.parse::<IpAddr>().is_err() {
                return h.split('.').next().map(str::to_owned);
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScanPhase {
    #[default]
    Idle,
    /// Finding who is on the network (ARP / ping).
    Discovering,
    /// Asking each device who it is (names, services, quick port probe).
    Identifying,
    Done,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceTable {
    pub devices: Vec<Device>,
    /// Network address and prefix scanned, e.g. (192.168.0.0, 22).
    pub subnet: Option<(Ipv4Addr, u8)>,
    /// Friendly name of the adapter the scan ran on.
    pub interface: Option<String>,
    pub phase: ScanPhase,
    /// 0..=1 while scanning.
    pub progress: f32,
    pub hosts_total: u32,
    pub started: Option<Instant>,
    /// Unix seconds of the last completed scan.
    pub finished: Option<u64>,
    /// e.g. "This network has 65,534 addresses; scanned the 1,024 nearest this PC".
    pub note: Option<String>,
    pub error: Option<String>,
}

impl DeviceTable {
    pub fn scanning(&self) -> bool {
        matches!(self.phase, ScanPhase::Discovering | ScanPhase::Identifying)
    }
    pub fn online(&self) -> usize {
        self.devices.iter().filter(|d| d.online).count()
    }
}

// ------------------------------------------------------------------ connections

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Proto {
    Tcp,
    Udp,
}

impl Proto {
    pub fn label(self) -> &'static str {
        match self {
            Proto::Tcp => "TCP",
            Proto::Udp => "UDP",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum TcpState {
    Listen,
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
    DeleteTcb,
    Closed,
    Unknown,
}

impl TcpState {
    pub fn label(self) -> &'static str {
        match self {
            TcpState::Listen => "Listening",
            TcpState::SynSent => "Connecting",
            TcpState::SynReceived => "Accepting",
            TcpState::Established => "Established",
            TcpState::FinWait1 | TcpState::FinWait2 => "Closing",
            TcpState::CloseWait => "Close wait",
            TcpState::Closing => "Closing",
            TcpState::LastAck => "Last ACK",
            TcpState::TimeWait => "Time wait",
            TcpState::DeleteTcb => "Deleting",
            TcpState::Closed => "Closed",
            TcpState::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Scope {
    /// 127.0.0.0/8, ::1.
    Loopback,
    /// Private, link-local or on a local subnet.
    Lan,
    Internet,
    /// Listening on all addresses / no remote end.
    Any,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::Loopback => "This PC",
            Scope::Lan => "Local network",
            Scope::Internet => "Internet",
            Scope::Any => "Any",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Conn {
    pub proto: Proto,
    pub local: SocketAddr,
    /// None for UDP endpoints and listening TCP sockets.
    pub remote: Option<SocketAddr>,
    /// None for UDP.
    pub state: Option<TcpState>,
    pub pid: u32,
    pub scope: Scope,
    /// Reverse DNS of the remote address, filled in asynchronously.
    pub remote_host: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ConnTable {
    pub conns: Vec<Conn>,
    pub updated: Option<Instant>,
    pub error: Option<String>,
}
