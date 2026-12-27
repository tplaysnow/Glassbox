//! Wire formats used to identify devices: DNS / mDNS, NetBIOS node status, SSDP and UPnP descriptions.
//! Parsers are defensive: every read is bounds-checked and malformed input yields None, never a panic.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::time::{Duration, Instant};

use windows_sys::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, IP_MULTICAST_IF, SIO_UDP_CONNRESET, WSAIoctl};

use crate::net::model::UpnpInfo;

// ------------------------------------------------------------------ sockets

/// UDP socket on the scan interface. Multicast leaves through that interface too (never a VPN or virtual NIC),
/// and ICMP "port unreachable" from silent hosts doesn't abort later reads (SIO_UDP_CONNRESET off).
pub fn udp_on(local: Ipv4Addr, multicast_ttl: Option<u32>) -> Option<UdpSocket> {
    let sock = UdpSocket::bind((local, 0)).ok()?;
    let raw = sock.as_raw_socket() as usize;
    unsafe {
        let off: u32 = 0;
        let mut ret = 0u32;
        WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            (&off as *const u32).cast(),
            4,
            std::ptr::null_mut(),
            0,
            &mut ret,
            std::ptr::null_mut(),
            None,
        );
    }
    if let Some(ttl) = multicast_ttl {
        let addr = u32::from_ne_bytes(local.octets());
        let r = unsafe { setsockopt(raw, IPPROTO_IP, IP_MULTICAST_IF, (&addr as *const u32).cast(), 4) };
        if r != 0 {
            return None;
        }
        let _ = sock.set_multicast_ttl_v4(ttl);
        let _ = sock.set_multicast_loop_v4(false);
    }
    Some(sock)
}

/// Wait for one datagram, at most until `deadline` and at most 150 ms (so callers can check for cancellation).
/// None when nothing arrived in that slice.
pub fn recv_slice(sock: &UdpSocket, deadline: Instant, buf: &mut [u8]) -> Option<(Ipv4Addr, usize)> {
    let left = deadline.checked_duration_since(Instant::now())?;
    let slice = left.min(Duration::from_millis(150)).max(Duration::from_millis(1));
    sock.set_read_timeout(Some(slice)).ok()?;
    match sock.recv_from(buf) {
        Ok((n, SocketAddr::V4(from))) => Some((*from.ip(), n)),
        Ok(_) => None,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => None,
        // ICMP errors and the like: keep listening, without spinning.
        Err(_) => {
            std::thread::sleep(Duration::from_millis(5));
            None
        }
    }
}

/// Receive datagrams until `deadline`, until `stop()`, or until `f` returns true.
pub fn recv_until(
    sock: &UdpSocket,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
    mut f: impl FnMut(Ipv4Addr, &[u8]) -> bool,
) {
    let mut buf = vec![0u8; 9000];
    while Instant::now() < deadline && !stop() {
        if let Some((from, n)) = recv_slice(sock, deadline, &mut buf) {
            if f(from, &buf[..n]) {
                return;
            }
        }
    }
}

// ------------------------------------------------------------------ DNS / mDNS

pub const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
pub const TYPE_A: u16 = 1;
pub const TYPE_PTR: u16 = 12;
pub const TYPE_TXT: u16 = 16;
pub const TYPE_SRV: u16 = 33;

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

fn encode_name(p: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        let b = label.as_bytes();
        let n = b.len().min(63);
        if n > 0 {
            p.push(n as u8);
            p.extend_from_slice(&b[..n]);
        }
    }
    p.push(0);
}

/// A DNS query with the given (name, type) questions.
pub fn dns_query(id: u16, questions: &[(&str, u16)]) -> Vec<u8> {
    let mut p = Vec::with_capacity(64 + questions.len() * 40);
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&[0, 0]); // standard query, no recursion
    p.extend_from_slice(&(questions.len() as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for (name, ty) in questions {
        encode_name(&mut p, name);
        p.extend_from_slice(&ty.to_be_bytes());
        p.extend_from_slice(&1u16.to_be_bytes()); // class IN
    }
    p
}

/// "192.168.1.28" -> "28.1.168.192.in-addr.arpa"
pub fn reverse_name(ip: Ipv4Addr) -> String {
    let o = ip.octets();
    format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0])
}

/// Read a (possibly compressed) name at `pos`. Returns its labels and the offset just past it.
fn read_labels(msg: &[u8], mut pos: usize) -> Option<(Vec<String>, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    let mut jumps = 0;
    let mut total = 0;
    loop {
        let len = *msg.get(pos)? as usize;
        match len & 0xC0 {
            0xC0 => {
                let ptr = ((len & 0x3F) << 8) | *msg.get(pos + 1)? as usize;
                end.get_or_insert(pos + 2);
                jumps += 1;
                if jumps > 32 || ptr >= msg.len() {
                    return None;
                }
                pos = ptr;
            }
            0 => {
                if len == 0 {
                    return Some((labels, end.unwrap_or(pos + 1)));
                }
                let bytes = msg.get(pos + 1..pos + 1 + len)?;
                total += len + 1;
                if total > 255 {
                    return None;
                }
                labels.push(String::from_utf8_lossy(bytes).into_owned());
                pos += 1 + len;
            }
            _ => return None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RData {
    A(Ipv4Addr),
    /// Target labels, e.g. ["Living Room", "_airplay", "_tcp", "local"].
    Ptr(Vec<String>),
    Srv { port: u16, target: String },
    Txt(Vec<String>),
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub name: Vec<String>,
    pub data: RData,
}

pub fn join(labels: &[String]) -> String {
    labels.join(".")
}

/// Every resource record (answers, authority, additional) of a DNS response.
pub fn dns_records(msg: &[u8]) -> Option<Vec<Record>> {
    if msg.len() < 12 || msg[2] & 0x80 == 0 {
        return None;
    }
    let qd = be16(msg, 4)? as usize;
    let rr = be16(msg, 6)? as usize + be16(msg, 8)? as usize + be16(msg, 10)? as usize;
    let mut pos = 12;
    for _ in 0..qd.min(64) {
        let (_, p) = read_labels(msg, pos)?;
        pos = p + 4;
    }
    let mut out = Vec::new();
    for _ in 0..rr.min(256) {
        let Some((name, p)) = read_labels(msg, pos) else { break };
        let (Some(rtype), Some(rdlen)) = (be16(msg, p), be16(msg, p + 8)) else { break };
        let rd = p + 10;
        let end = rd + rdlen as usize;
        if end > msg.len() {
            break;
        }
        let data = match rtype {
            TYPE_A if rdlen == 4 => RData::A(Ipv4Addr::new(msg[rd], msg[rd + 1], msg[rd + 2], msg[rd + 3])),
            TYPE_PTR => read_labels(msg, rd).map_or(RData::Other, |(l, _)| RData::Ptr(l)),
            TYPE_SRV if rdlen >= 7 => match (be16(msg, rd + 4), read_labels(msg, rd + 6)) {
                (Some(port), Some((t, _))) => RData::Srv { port, target: join(&t) },
                _ => RData::Other,
            },
            TYPE_TXT => RData::Txt(parse_txt(&msg[rd..end])),
            _ => RData::Other,
        };
        out.push(Record { name, data });
        pos = end;
    }
    Some(out)
}

fn parse_txt(mut b: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    while let Some((&n, rest)) = b.split_first() {
        let n = (n as usize).min(rest.len());
        if n > 0 {
            out.push(String::from_utf8_lossy(&rest[..n]).into_owned());
        }
        b = &rest[n..];
    }
    out
}

/// Value of `key=` in a TXT record (case-insensitive key).
pub fn txt_get<'a>(txt: &'a [String], key: &str) -> Option<&'a str> {
    txt.iter().find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k.eq_ignore_ascii_case(key) && !v.trim().is_empty()).then(|| v.trim())
    })
}

// ------------------------------------------------------------------ NetBIOS

/// NetBIOS node-status request ("*" wildcard name, NBSTAT).
pub fn netbios_query(id: u16) -> Vec<u8> {
    let mut p = Vec::with_capacity(50);
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    p.push(32);
    // "*" padded with NULs to 16 bytes, first-level encoded (each nibble + 'A').
    let mut name = [0u8; 16];
    name[0] = b'*';
    for b in name {
        p.push(b'A' + (b >> 4));
        p.push(b'A' + (b & 0x0F));
    }
    p.push(0);
    p.extend_from_slice(&[0x00, 0x21, 0x00, 0x01]); // NBSTAT, IN
    p
}

/// The machine name from a node-status response: the unique <00> (workstation) name, else the unique <20>.
pub fn netbios_name(msg: &[u8]) -> Option<String> {
    if msg.len() < 12 || msg[2] & 0x80 == 0 {
        return None;
    }
    let qd = be16(msg, 4)? as usize;
    let mut pos = 12;
    for _ in 0..qd.min(4) {
        let (_, p) = read_labels(msg, pos)?;
        pos = p + 4;
    }
    let (_, p) = read_labels(msg, pos)?;
    if be16(msg, p)? != 0x21 {
        return None;
    }
    let rdlen = be16(msg, p + 8)? as usize;
    let rd = p + 10;
    let data = msg.get(rd..(rd + rdlen).min(msg.len()))?;
    let count = *data.first()? as usize;
    let mut best: Option<(u8, String)> = None;
    for i in 0..count {
        let Some(e) = data.get(1 + i * 18..1 + i * 18 + 18) else { break };
        let suffix = e[15];
        let group = e[16] & 0x80 != 0;
        if group || !(suffix == 0x00 || suffix == 0x20) {
            continue;
        }
        let raw: String = e[..15].iter().map(|&c| c as char).collect();
        let name = raw.trim_end_matches([' ', '\0']).trim().to_owned();
        if name.is_empty() || name.chars().any(|c| c.is_control()) {
            continue;
        }
        if best.as_ref().is_none_or(|(s, _)| *s != 0x00 && suffix == 0x00) {
            best = Some((suffix, name));
        }
    }
    best.map(|(_, n)| n)
}

// ------------------------------------------------------------------ SSDP / UPnP

pub const SSDP_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
pub const SSDP_PORT: u16 = 1900;

pub fn ssdp_search() -> &'static [u8] {
    b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: ssdp:all\r\nUSER-AGENT: Windows/10.0 UPnP/1.1 Glassbox/1.0\r\n\r\n"
}

#[derive(Clone, Debug, Default)]
pub struct SsdpReply {
    pub location: Option<String>,
    pub st: Option<String>,
    pub server: Option<String>,
}

pub fn ssdp_parse(b: &[u8]) -> Option<SsdpReply> {
    let text = std::str::from_utf8(b).ok()?;
    let mut lines = text.split("\r\n");
    let first = lines.next()?;
    if !first.starts_with("HTTP/1.") && !first.starts_with("NOTIFY") {
        return None;
    }
    let mut r = SsdpReply::default();
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        if v.is_empty() || v.len() > 512 {
            continue;
        }
        match k.trim().to_ascii_lowercase().as_str() {
            "location" => r.location = Some(v.to_owned()),
            "st" | "nt" => r.st = Some(v.to_owned()),
            "server" => r.server = Some(v.to_owned()),
            _ => {}
        }
    }
    Some(r)
}

/// Split "http://192.168.1.1:1900/desc.xml" into (ip, port, path). Only IPv4 literals: no DNS, no outside hosts.
pub fn parse_http_url(url: &str) -> Option<(Ipv4Addr, u16, String)> {
    let rest = url.trim().strip_prefix("http://").or_else(|| url.trim().strip_prefix("HTTP://"))?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (hostport, 80),
    };
    let ip: Ipv4Addr = host.parse().ok()?;
    if port == 0 || path.chars().any(|c| c.is_control() || c == ' ') {
        return None;
    }
    Some((ip, port, path.to_owned()))
}

/// Tiny HTTP/1.0 GET. Returns the body of a 200 response, at most `cap` bytes.
pub fn http_get(ip: Ipv4Addr, port: u16, path: &str, timeout: Duration, cap: usize) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout * 2;
    let mut s = TcpStream::connect_timeout(&SocketAddr::from((ip, port)), timeout).ok()?;
    s.set_write_timeout(Some(timeout)).ok()?;
    let req = format!("GET {path} HTTP/1.0\r\nHost: {ip}:{port}\r\nConnection: close\r\nAccept: */*\r\n\r\n");
    s.write_all(req.as_bytes()).ok()?;
    let mut data = Vec::with_capacity(8192);
    let mut buf = [0u8; 8192];
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        s.set_read_timeout(Some(left.min(timeout).max(Duration::from_millis(1)))).ok()?;
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if data.len() >= cap {
                    data.truncate(cap);
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let head_end = data.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&data[..head_end]).to_ascii_lowercase();
    let status = head.lines().next()?;
    if !status.split_whitespace().nth(1).is_some_and(|c| c == "200") {
        return None;
    }
    let body = &data[head_end + 4..];
    if head.lines().any(|l| l.starts_with("transfer-encoding:") && l.contains("chunked")) {
        return Some(dechunk(body));
    }
    Some(body.to_vec())
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    loop {
        let Some(eol) = b.windows(2).position(|w| w == b"\r\n") else { break };
        let size_str = String::from_utf8_lossy(&b[..eol]);
        let size_str = size_str.split(';').next().unwrap_or("").trim().to_owned();
        let Ok(size) = usize::from_str_radix(&size_str, 16) else { break };
        b = &b[eol + 2..];
        if size == 0 {
            break;
        }
        let n = size.min(b.len());
        out.extend_from_slice(&b[..n]);
        b = &b[n..];
        if b.starts_with(b"\r\n") {
            b = &b[2..];
        }
    }
    out
}

fn xml_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest.find(';').filter(|&j| j <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Text of the first `<tag>…</tag>` in `doc` (namespace prefixes tolerated), trimmed and unescaped.
fn xml_tag(doc: &str, tag: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = doc[from..].find('<').map(|i| i + from) {
        from = i + 1;
        let rest = &doc[i + 1..];
        let name_end = rest.find(['>', ' ', '/', '\t', '\r', '\n'])?;
        let name = &rest[..name_end];
        let local = name.rsplit(':').next().unwrap_or(name);
        if local != tag || rest[name_end..].starts_with('/') {
            continue;
        }
        let open_end = i + 1 + rest.find('>')? + 1;
        let close = doc[open_end..].find("</")? + open_end;
        let v = xml_unescape(doc[open_end..close].trim());
        let v = v.trim();
        if v.is_empty() || v.len() > 200 || v.contains('<') {
            return None;
        }
        return Some(v.to_owned());
    }
    None
}

/// friendlyName / manufacturer / modelName / deviceType of the root device in a UPnP description.
pub fn upnp_info(xml: &[u8]) -> Option<UpnpInfo> {
    let doc = String::from_utf8_lossy(xml);
    // Fields of the root <device> come before its <deviceList> of embedded devices.
    let start = doc.find("<device>").or_else(|| doc.find("<device "))?;
    let end = doc[start..].find("<deviceList").map_or(doc.len(), |i| start + i);
    let root = &doc[start..end];
    // Sonos names rooms separately; its friendlyName is "IP - Model - RINCON_…".
    let room = xml_tag(root, "roomName");
    let info = UpnpInfo {
        friendly_name: room.or_else(|| xml_tag(root, "friendlyName")),
        manufacturer: xml_tag(root, "manufacturer"),
        // "Sonos One" + "S18" reads well; "eero 6" + "0.0.1" (a version) doesn't.
        model: xml_tag(root, "modelName").map(|m| match xml_tag(root, "modelNumber") {
            Some(n) if !m.contains(&n) && n.len() <= 24 && n.chars().any(|c| c.is_ascii_alphabetic()) => {
                format!("{m} {n}")
            }
            _ => m,
        }),
        device_type: xml_tag(root, "deviceType"),
    };
    (info != UpnpInfo::default()).then_some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_roundtrip_and_garbage() {
        let q = dns_query(7, &[("_services._dns-sd._udp.local", TYPE_PTR)]);
        assert_eq!(&q[..2], &[0, 7]);
        // Response: one PTR answer with a compressed pointer back to the question name.
        let mut r = q.clone();
        r[2] = 0x84;
        r[6..8].copy_from_slice(&1u16.to_be_bytes());
        r.extend_from_slice(&[0xC0, 12, 0, 12, 0, 1, 0, 0, 0, 10]);
        let mut rd = Vec::new();
        rd.extend_from_slice(&[8]);
        rd.extend_from_slice(b"_airplay");
        rd.extend_from_slice(&[4]);
        rd.extend_from_slice(b"_tcp");
        rd.extend_from_slice(&[0xC0, 12 + (1 + 9) + (1 + 7) + (1 + 4)]); // ".local" of the question
        r.extend_from_slice(&(rd.len() as u16).to_be_bytes());
        r.extend_from_slice(&rd);
        let recs = dns_records(&r).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].data, RData::Ptr(vec!["_airplay".into(), "_tcp".into(), "local".into()]));
        // Truncations and pointer loops never panic.
        for n in 0..r.len() {
            let _ = dns_records(&r[..n]);
            let _ = netbios_name(&r[..n]);
        }
        let mut lp = r.clone();
        let l = lp.len();
        lp[l - 2] = 0xC0;
        lp[l - 1] = (l - 2) as u8;
        let _ = dns_records(&lp);
    }

    #[test]
    fn netbios_parse() {
        let mut r = vec![0, 1, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 32];
        r.extend(std::iter::repeat_n(b'A', 32));
        r.extend_from_slice(&[0, 0, 0x21, 0, 1, 0, 0, 0, 0]);
        let mut names = vec![2u8];
        let mut e1 = *b"WORKGROUP      \x00\x80\x00";
        e1[16] = 0x80;
        names.extend_from_slice(&e1);
        names.extend_from_slice(b"DESKTOP-ABC    \x00\x04\x00");
        names.extend_from_slice(&[0; 6]);
        r.extend_from_slice(&(names.len() as u16).to_be_bytes());
        r.extend_from_slice(&names);
        assert_eq!(netbios_name(&r).as_deref(), Some("DESKTOP-ABC"));
    }

    #[test]
    fn upnp_and_urls() {
        let xml = br#"<?xml version="1.0"?><root><device><deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType><friendlyName>Living Room &amp; Den</friendlyName><manufacturer>Sonos, Inc.</manufacturer><modelName>Sonos One</modelName><modelNumber>1.0</modelNumber><deviceList><device><friendlyName>inner</friendlyName></device></deviceList></device></root>"#;
        let u = upnp_info(xml).unwrap();
        assert_eq!(u.friendly_name.as_deref(), Some("Living Room & Den"));
        assert_eq!(u.model.as_deref(), Some("Sonos One"));
        assert_eq!(parse_http_url("http://192.168.1.1:1900/x.xml"), Some((Ipv4Addr::new(192, 168, 1, 1), 1900, "/x.xml".into())));
        assert_eq!(parse_http_url("http://example.com/x.xml"), None);
        assert_eq!(dechunk(b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n"), b"Wikipedia");
    }
}
