//! Reverse DNS: a blocking lookup plus a non-blocking cached resolver for the UI.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::mem::size_of;
use std::net::IpAddr;
use std::ptr::null_mut;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use windows_sys::Win32::Networking::WinSock::{
    GetNameInfoW, WSAStartup, AF_INET, AF_INET6, IN6_ADDR, IN6_ADDR_0, IN_ADDR, IN_ADDR_0, NI_MAXHOST, NI_NAMEREQD,
    SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_IN6_0, WSADATA, WSAHOST_NOT_FOUND, WSANO_DATA,
};

use super::conns::unmap;

/// How long a found name is trusted before it is looked up again (it keeps showing meanwhile).
const NAME_TTL: Duration = Duration::from_secs(10 * 60);
/// How long "no name" (or a failed lookup) is remembered.
const FAIL_TTL: Duration = Duration::from_secs(2 * 60);
const QUEUE_CAP: usize = 512;
const CACHE_CAP: usize = 4096;
const MAX_WORKERS: usize = 4;
/// Idle workers exit after this long, so nothing lingers once the Connections page is closed.
const IDLE_EXIT: Duration = Duration::from_secs(60);

static WINSOCK: Once = Once::new();

fn winsock() {
    // Deliberately never WSACleanup'd: the reference lives as long as the process (as std's own does).
    WINSOCK.call_once(|| unsafe {
        let mut data: WSADATA = std::mem::zeroed();
        WSAStartup(0x0202, &mut data);
    });
}

/// Addresses worth a PTR query.
fn resolvable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => !(v.is_loopback() || v.is_unspecified() || v.is_multicast() || v.is_broadcast()),
        // Link-local IPv6 has no meaning without its interface scope, which a bare IpAddr lacks.
        IpAddr::V6(v) => {
            !(v.is_loopback() || v.is_unspecified() || v.is_multicast() || (v.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// Private / link-local / ULA: names may come from NetBIOS, LLMNR or mDNS rather than DNS.
fn local_net(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_link_local(),
        IpAddr::V6(v) => (v.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Ok(Some) = name; Ok(None) = the address has no name; Err = the lookup itself failed (try again later).
fn ptr(ip: IpAddr) -> Result<Option<String>, i32> {
    let ip = unmap(ip);
    if !resolvable(ip) {
        return Ok(None);
    }
    // Plain DNS first: the full Windows resolution path (GetNameInfoW) also waits on multicast
    // name resolution and takes ~4.6 s per address even when DNS answers in 40 ms.
    let dns = dns_ptr(ip);
    match dns {
        Ok(Some(_)) => dns,
        // Devices on the LAN often only answer NetBIOS / LLMNR / mDNS: worth the slow path.
        _ if local_net(ip) => match name_info(ip) {
            Ok(None) => dns.and(Ok(None)),
            r => r,
        },
        _ => dns,
    }
}

// dnsapi.dll, declared here (the windows-sys Dns feature isn't enabled).
#[link(name = "dnsapi.dll", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "system" {
    fn DnsQuery_W(
        name: *const u16,
        rtype: u16,
        options: u32,
        extra: *mut c_void,
        results: *mut *mut DnsRecordW,
        reserved: *mut *mut c_void,
    ) -> i32;
    fn DnsFree(data: *const c_void, free_type: i32);
}

/// Leading fields of DNS_RECORDW (x64 layout); `ptr_host` is DNS_PTR_DATAW::pNameHost at Data's offset 32.
#[repr(C)]
struct DnsRecordW {
    next: *mut DnsRecordW,
    name: *const u16,
    rtype: u16,
    data_len: u16,
    flags: u32,
    ttl: u32,
    reserved: u32,
    ptr_host: *const u16,
}
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::offset_of!(DnsRecordW, ptr_host) == 32);

const DNS_TYPE_PTR: u16 = 12;
const DNS_QUERY_NO_NETBT: u32 = 0x80;
const DNS_QUERY_NO_MULTICAST: u32 = 0x800;
const DNS_FREE_RECORD_LIST: i32 = 1;
const DNS_SECTION_ANSWER: u32 = 1;
const DNS_ERROR_RCODE_NAME_ERROR: i32 = 9003;
const DNS_INFO_NO_RECORDS: i32 = 9501;
const DNS_ERROR_RECORD_DOES_NOT_EXIST: i32 = 9701;

/// "4.3.2.1.in-addr.arpa" / nibble-reversed "….ip6.arpa".
fn arpa(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, d] = v.octets();
            format!("{d}.{c}.{b}.{a}.in-addr.arpa")
        }
        IpAddr::V6(v) => {
            let mut s = String::with_capacity(72);
            for byte in v.octets().iter().rev() {
                let _ = write!(s, "{:x}.{:x}.", byte & 0xf, byte >> 4);
            }
            s.push_str("ip6.arpa");
            s
        }
    }
}

fn wstr(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    // Host names are at most 255 characters; the cap guards against a missing terminator.
    while n < 1024 && unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) }))
}

/// A PTR query over unicast DNS only (still uses the DNS client cache and the hosts file).
fn dns_ptr(ip: IpAddr) -> Result<Option<String>, i32> {
    let name: Vec<u16> = arpa(ip).encode_utf16().chain(Some(0)).collect();
    let mut list: *mut DnsRecordW = std::ptr::null_mut();
    let opts = DNS_QUERY_NO_MULTICAST | DNS_QUERY_NO_NETBT;
    let rc = unsafe { DnsQuery_W(name.as_ptr(), DNS_TYPE_PTR, opts, null_mut(), &mut list, null_mut()) };
    let mut found = None;
    let mut rec = list;
    // Walk the list (a CNAME can precede the PTR for classless delegations).
    while !rec.is_null() && found.is_none() {
        let r = unsafe { &*rec };
        if r.rtype == DNS_TYPE_PTR && r.flags & 0x3 == DNS_SECTION_ANSWER {
            found = wstr(r.ptr_host).and_then(|n| clean(&n));
        }
        rec = r.next;
    }
    if !list.is_null() {
        unsafe { DnsFree(list.cast_const().cast(), DNS_FREE_RECORD_LIST) };
    }
    match rc {
        0 => Ok(found),
        DNS_ERROR_RCODE_NAME_ERROR | DNS_INFO_NO_RECORDS | DNS_ERROR_RECORD_DOES_NOT_EXIST => Ok(None),
        e => Err(e),
    }
}

/// A usable host name, or None for empty / numeric answers.
fn clean(name: &str) -> Option<String> {
    let name = name.trim().trim_end_matches('.');
    // Some resolvers answer with the address itself.
    (!name.is_empty() && name.parse::<IpAddr>().is_err()).then(|| name.to_owned())
}

/// The full Windows reverse resolution (DNS, then LLMNR / mDNS / NetBIOS). Slow when nothing answers.
fn name_info(ip: IpAddr) -> Result<Option<String>, i32> {
    winsock();
    let mut host = [0u16; NI_MAXHOST as usize];
    let flags = NI_NAMEREQD as i32;
    let rc = unsafe {
        match ip {
            IpAddr::V4(v) => {
                let sa = SOCKADDR_IN {
                    sin_family: AF_INET,
                    sin_port: 0,
                    sin_addr: IN_ADDR {
                        S_un: IN_ADDR_0 {
                            S_addr: u32::from_ne_bytes(v.octets()),
                        },
                    },
                    sin_zero: [0; 8],
                };
                let len = size_of::<SOCKADDR_IN>() as i32;
                let sa = (&raw const sa).cast::<SOCKADDR>();
                GetNameInfoW(sa, len, host.as_mut_ptr(), host.len() as u32, null_mut(), 0, flags)
            }
            IpAddr::V6(v) => {
                let sa = SOCKADDR_IN6 {
                    sin6_family: AF_INET6,
                    sin6_port: 0,
                    sin6_flowinfo: 0,
                    sin6_addr: IN6_ADDR {
                        u: IN6_ADDR_0 { Byte: v.octets() },
                    },
                    Anonymous: SOCKADDR_IN6_0 { sin6_scope_id: 0 },
                };
                let len = size_of::<SOCKADDR_IN6>() as i32;
                let sa = (&raw const sa).cast::<SOCKADDR>();
                GetNameInfoW(sa, len, host.as_mut_ptr(), host.len() as u32, null_mut(), 0, flags)
            }
        }
    };
    match rc {
        0 => {
            let end = host.iter().position(|&c| c == 0).unwrap_or(host.len());
            Ok(clean(&String::from_utf16_lossy(&host[..end])))
        }
        WSAHOST_NOT_FOUND | WSANO_DATA => Ok(None),
        e => Err(e),
    }
}

/// Reverse DNS (PTR) for one address. Blocking; None when there is no name.
pub fn reverse(ip: IpAddr) -> Option<String> {
    ptr(ip).ok().flatten()
}

// ------------------------------------------------------------------ cached resolver

struct Entry {
    name: Option<String>,
    expires: Instant,
    /// In the queue or being looked up right now.
    queued: bool,
}

#[derive(Default)]
struct Inner {
    cache: HashMap<IpAddr, Entry>,
    queue: VecDeque<IpAddr>,
    workers: usize,
    idle: usize,
    closed: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    wake: Condvar,
    ctx: egui::Context,
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Background resolver with a cache. `lookup` never blocks: it returns the cached name (or None) and queues
/// unknown addresses for a worker thread, which calls `ctx.request_repaint()` when names arrive.
pub struct Resolver {
    shared: Arc<Shared>,
}

impl Resolver {
    pub fn new(ctx: egui::Context) -> Self {
        Resolver {
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner::default()),
                wake: Condvar::new(),
                ctx,
            }),
        }
    }

    /// The cached name (a stale one keeps showing while it is refreshed). Only takes a short lock; no I/O.
    pub fn lookup(&self, ip: IpAddr) -> Option<String> {
        let ip = unmap(ip);
        if !resolvable(ip) {
            return None;
        }
        let now = Instant::now();
        let (name, spawn) = {
            let mut g = lock(&self.shared.inner);
            let inner = &mut *g;
            let (name, enqueue) = match inner.cache.get_mut(&ip) {
                Some(e) => {
                    let due = !e.queued && e.expires <= now;
                    e.queued |= due;
                    (e.name.clone(), due)
                }
                None => {
                    let e = Entry {
                        name: None,
                        expires: now,
                        queued: true,
                    };
                    inner.cache.insert(ip, e);
                    (None, true)
                }
            };
            if !enqueue {
                return name;
            }
            if inner.queue.len() >= QUEUE_CAP {
                // Drop the oldest request; its next lookup() queues it again.
                if let Some(old) = inner.queue.pop_front() {
                    if let Some(e) = inner.cache.get_mut(&old) {
                        e.queued = false;
                    }
                }
            }
            inner.queue.push_back(ip);
            if inner.idle > 0 {
                self.shared.wake.notify_one();
            }
            let spawn = inner.queue.len() > inner.idle && inner.workers < MAX_WORKERS;
            if spawn {
                inner.workers += 1;
            }
            (name, spawn)
        };
        if spawn {
            // Thread creation happens outside the lock.
            let shared = self.shared.clone();
            let started = std::thread::Builder::new().name("glassbox-dns".into()).spawn(move || work(&shared));
            if started.is_err() {
                lock(&self.shared.inner).workers -= 1;
            }
        }
        name
    }
}

impl Drop for Resolver {
    fn drop(&mut self) {
        lock(&self.shared.inner).closed = true;
        self.shared.wake.notify_all();
    }
}

fn work(shared: &Shared) {
    loop {
        let ip = {
            let mut g = lock(&shared.inner);
            loop {
                if g.closed {
                    g.workers -= 1;
                    return;
                }
                if let Some(ip) = g.queue.pop_front() {
                    break ip;
                }
                g.idle += 1;
                let (ng, wait) = shared.wake.wait_timeout(g, IDLE_EXIT).unwrap_or_else(|e| e.into_inner());
                g = ng;
                g.idle -= 1;
                if wait.timed_out() && g.queue.is_empty() {
                    g.workers -= 1;
                    return;
                }
            }
        };

        let res = ptr(ip);

        let landed = {
            let mut g = lock(&shared.inner);
            let now = Instant::now();
            let e = g.cache.entry(ip).or_insert(Entry {
                name: None,
                expires: now,
                queued: false,
            });
            e.queued = false;
            let landed = match res {
                Ok(Some(n)) => {
                    e.expires = now + NAME_TTL;
                    let new = e.name.as_deref() != Some(n.as_str());
                    e.name = Some(n);
                    new
                }
                Ok(None) => {
                    e.expires = now + FAIL_TTL;
                    e.name = None;
                    false
                }
                // Transient failure (DNS unreachable…): keep any name we had, retry later.
                Err(_) => {
                    e.expires = now + FAIL_TTL;
                    false
                }
            };
            if g.cache.len() > CACHE_CAP {
                g.cache.retain(|_, e| e.queued || e.expires > now);
                if g.cache.len() > CACHE_CAP {
                    g.cache.retain(|_, e| e.queued);
                }
            }
            landed
        };
        if landed {
            shared.ctx.request_repaint();
        }
    }
}
