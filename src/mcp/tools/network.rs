//! The network: this PC's connection, the devices around it, and which app talks to whom.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use super::{drive_letter, mb_per_s, more, sample};
use crate::mcp::json::{json, round, Json};
use crate::mcp::tool::{flag, int, one_of, reason, text, Args, Reply, Risk, Tool};
use crate::mcp::{plain, Ask, Cost, Ctx};
use crate::net::model::{mac_str, Adapter, Conn, Device, LinkKind, Overview, PortScan, Proto, PublicIp, ScanPhase, Scope, TcpState};
use crate::net::{conns, ports, probe, NetHub, Page};
use crate::netui::{conns as conns_ui, devices as devices_ui, overview as overview_ui};
use crate::{fmt, win};

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "get_network",
            title: "Network connection",
            about: "This PC's connection: how it is connected, addresses, router, DNS, speeds now, and response times to the router and the internet. Optional extras: every adapter in detail, the Wi-Fi networks nearby, and the public IP address.",
            risk: Risk::Look,
            destroys: false,
            outside: true,
            args: vec![
                flag("all_adapters", "Also describe every network adapter, not just the one in use."),
                flag("nearby_wifi", "Also scan for Wi-Fi networks nearby (takes a few seconds)."),
                flag("public_ip", "Also look up the public IP address. This asks an outside service (ipify.org), so only when the user wants to know it."),
            ],
            doing: |a| match (a.flag("nearby_wifi"), a.flag("public_ip")) {
                (true, _) => "Scanned for Wi-Fi networks nearby".into(),
                (_, true) => "Looked up the public IP address".into(),
                _ => "Looked at the network connection".into(),
            },
            run: network,
        },
        Tool {
            name: "list_devices",
            title: "Devices on the network",
            about: "The phones, TVs, printers, PCs and other devices on the local network: name, maker, kind, address, whether it is online and since when it is known. The first time, Glassbox scans the network, which takes up to half a minute. With device, everything about that one, including open ports and services.",
            risk: Risk::Look,
            destroys: false,
            outside: true,
            args: vec![
                text("device", "Everything about this one: its name, IP or MAC address."),
                text("search", "Only devices whose name, maker, kind or address matches this."),
                flag("online_only", "Leave out devices that are offline."),
                flag("rescan", "Scan the network again first."),
                int("limit", 1, 300, "How many to list. Default: 60."),
            ],
            doing: |a| match a.text("device") {
                Some(d) => format!("Looked at {d} on the network"),
                None if a.flag("rescan") => "Scanned the network for devices".into(),
                None => "Looked at the devices on the network".into(),
            },
            run: devices,
        },
        Tool {
            name: "scan_ports",
            title: "Scan a device's ports",
            about: "Checks which of 127 common services one device on the local network offers (web page, file sharing, remote login, printing and so on). Takes a few seconds. Only devices on this network can be scanned. The user is asked first.",
            risk: Risk::Change,
            destroys: false,
            outside: true,
            args: vec![text("device", "The device: its name or IP address.").required(), reason().required()],
            doing: |a| format!("Asked to scan the ports of {}", a.text("device").unwrap_or("a device")),
            run: scan_ports,
        },
        Tool {
            name: "wake_device",
            title: "Wake a device",
            about: "Sends a wake-up signal (Wake-on-LAN) to a device on the local network that is asleep or off. The device has to have that switched on. The user is asked first.",
            risk: Risk::Change,
            destroys: false,
            outside: true,
            args: vec![text("device", "The device: its name, IP or MAC address.").required(), reason().required()],
            doing: |a| format!("Asked to wake {}", a.text("device").unwrap_or("a device")),
            run: wake,
        },
        Tool {
            name: "list_connections",
            title: "Connections by app",
            about: "Which app on this PC talks to which address, and which apps wait for incoming connections (listening). by_app adds them up per app. Shows addresses, host names where known, service and state.",
            risk: Risk::Look,
            destroys: false,
            outside: false,
            args: vec![
                one_of("show", &["active", "listening", "udp", "all"], "Default: active (open TCP connections)."),
                one_of("scope", &["internet", "local_network", "this_pc"], "Only connections with this kind of other end."),
                int("pid", 1, u32::MAX as i64, "Only this process."),
                text("search", "Only those whose app, address, host name, port or service matches this."),
                flag("by_app", "Add up per app: how many, to where."),
                int("limit", 1, 300, "How many to list. Default: 40."),
            ],
            doing: |a| match a.text("search") {
                Some(q) => format!("Looked for connections matching \u{201c}{q}\u{201d}"),
                None => "Looked at network connections".into(),
            },
            run: connections,
        },
        Tool {
            name: "close_connection",
            title: "Close a connection",
            about: "Cuts one open TCP connection of an app. The app may simply open it again. Needs Glassbox to run as administrator, and IPv4. Give pid, local and remote exactly as list_connections shows them. The user is asked first.",
            risk: Risk::Change,
            destroys: false,
            outside: false,
            args: vec![
                int("pid", 1, u32::MAX as i64, "The app's PID.").required(),
                text("remote", "The other end, for example 203.0.113.24:443.").required(),
                text("local", "This PC's end, for example 192.168.1.20:52344. Needed if several match."),
                reason().required(),
            ],
            doing: |a| format!("Asked to close a connection to {}", a.text("remote").unwrap_or("an address")),
            run: close,
        },
        Tool {
            name: "rename",
            title: "Rename a device or drive",
            about: "Gives a device on the network a name in Glassbox (kept there; the device doesn't change), or gives a drive a new label in Windows. An empty name puts the old one back. The user is asked first.",
            risk: Risk::Change,
            destroys: false,
            outside: false,
            args: vec![
                text("device", "The device to name: its current name, IP or MAC address."),
                text("drive", "Or the drive to rename, for example E."),
                text("name", "The new name. Left out or empty: the original name."),
                reason().required(),
            ],
            doing: |a| format!("Asked to rename {}", a.text("device").or(a.text("drive")).unwrap_or("something")),
            run: rename,
        },
    ]
}

/// Waits without a call to report to (for work that goes on after the call has returned).
fn until(time: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + time;
    while !done() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// "Wi‑Fi" is written with a hyphen that doesn't break; an AI should see the plain one.
fn dash(s: &str) -> String {
    s.replace('\u{2011}', "-")
}

fn ms(v: Option<f32>) -> Option<Json> {
    v.filter(|v| v.is_finite()).map(|v| round(f64::from(v), 1))
}

// ------------------------------------------------------------------ the connection

fn network(cx: &Ctx, a: &Args) -> Reply {
    let hub = &cx.back.net;
    let asked = Instant::now();
    let before = hub.view().overview.updated;
    hub.want(Page::Overview, Duration::from_secs(6));
    if a.flag("nearby_wifi") {
        hub.wifi_scan();
    }
    if a.flag("public_ip") && !matches!(hub.view().overview.public_ip, PublicIp::Known(_)) {
        hub.fetch_public_ip();
    }
    // After a break the first speed reading is an average over it: the second one is about now.
    let stale = before.is_none_or(|t| t.elapsed() > Duration::from_secs(3));
    let mut polls = 0;
    let mut last = before;
    cx.wait(Duration::from_millis(4500), || {
        let v = hub.view();
        if v.overview.updated != last {
            last = v.overview.updated;
            polls += 1;
        }
        let pinged = v.overview.pinged.is_some_and(|t| t >= asked) || (polls > 0 && v.overview.primary().is_none());
        (pinged && polls >= if stale { 2 } else { 1 }).then_some(())
    });
    let ov = hub.view().overview.clone();
    if ov.updated.is_none() {
        return Err("Glassbox couldn't read the network adapters in time. Try again in a moment.".into());
    }
    let mut j = match ov.primary() {
        Some(p) => connected(&ov, p),
        None => json!({"connected": false, "note": "No adapter has a network connection right now."}),
    };
    let others: Vec<Json> = overview_ui::other_adapters(&ov).iter().map(|o| json!({"name": (&o.name), "kind": (dash(o.kind.label()))}).with_some("ip", o.first_ipv4().map(|(ip, _)| ip.to_string()))).collect();
    if !others.is_empty() && !a.flag("all_adapters") {
        j = j.with("other_active_adapters", others);
    }
    if let Some(w) = &ov.wifi {
        let mut wifi = json!({"connected": (w.connected)});
        if w.connected {
            wifi = wifi
                .with_some("network", w.ssid.as_deref())
                .with("signal_percent", w.signal)
                .with("signal", overview_ui::quality_label(w.signal).0)
                .with_some("signal_dbm", w.rssi)
                .with_some("channel", w.channel)
                .with_some("band_ghz", w.band_ghz)
                .with("standard", dash(&w.phy))
                .with("security", dash(&w.security))
                .with_some("receive_mbps", w.rx_mbps)
                .with_some("send_mbps", w.tx_mbps);
        }
        j = j.with("wifi", wifi.with_some("note", w.note.as_deref().map(dash)));
    }
    if a.flag("all_adapters") {
        j = j.with("adapters", ov.adapters.iter().filter(|x| x.kind != LinkKind::Loopback).map(adapter).collect::<Vec<_>>());
    }
    if a.flag("nearby_wifi") {
        j = j.with("nearby_wifi", nearby(cx, hub, asked));
    }
    if a.flag("public_ip") {
        let ip = cx.wait(Duration::from_secs(10), || match hub.view().overview.public_ip.clone() {
            PublicIp::Known(ip) => Some(ip.to_string()),
            PublicIp::Failed(e) => Some(format!("Couldn't look it up: {e}")),
            _ => None,
        });
        j = j.with("public_ip", ip.unwrap_or_else(|| "The service didn't answer in time.".into()));
    }
    Ok(j.into())
}

fn connected(ov: &Overview, p: &Adapter) -> Json {
    let past: Vec<f32> = ov.internet_hist.iter().copied().collect();
    let loss = overview_ui::loss_jitter(&past[past.len().saturating_sub(ov.ping_run)..]);
    let mut times = Json::obj().with_some("router_ms", ms(ov.gateway_ms)).with_some("dns_server_ms", ms(ov.dns_ms)).with_some("internet_ms", ms(ov.internet_ms));
    if let Some((lost, jitter)) = loss {
        times = times.with("internet_lost_percent", round(f64::from(lost), 0)).with("internet_jitter_ms", round(f64::from(jitter), 1));
    }
    if ov.pinged.is_some() && ov.internet_ms.is_none() {
        times = times.with("note", "The internet didn't answer the last ping. Some networks block pings; repeated failures mean it is down.");
    }
    let router = Json::obj().with_some("ip", p.gateway_v4().map(|g| g.to_string())).with_some("maker", ov.gateway_vendor).with_some("mac", ov.gateway_mac.map(|m| mac_str(&m)));
    json!({"connected": true, "network": (overview_ui::network_name(ov, p)), "computer_name": (&ov.hostname)})
        .with("connection", adapter(p))
        .with("router", router)
        .with("response_times", times)
}

fn adapter(a: &Adapter) -> Json {
    let j = json!({"name": (&a.name), "kind": (dash(a.kind.label())), "up": (a.up), "hardware": (overview_ui::clean_description(&a.description))});
    if !a.up {
        return j.with_some("mac", a.mac.map(|m| mac_str(&m)));
    }
    let list = |v: &[IpAddr]| v.iter().map(ToString::to_string).collect::<Vec<_>>();
    let mut j = j
        .with("down_mb_per_s", mb_per_s(a.rx_ps))
        .with("up_mb_per_s", mb_per_s(a.tx_ps))
        .with_some("link_speed", overview_ui::link_speed(a).map(|s| s.replace('\u{2193}', "down").replace('\u{2191}', "up").replace("  ", " ")))
        .with("ipv4", a.ipv4.iter().map(|(ip, n)| format!("{ip}/{n}")).collect::<Vec<_>>());
    if let Some(v6) = overview_ui::global_v6(a) {
        j = j.with("ipv6", v6.to_string());
    }
    if !a.gateways.is_empty() {
        j = j.with("gateway", list(&a.gateways));
    }
    if !a.dns.is_empty() {
        j = j.with("dns", list(&a.dns));
    }
    j = j.with("address_from", if a.dhcp { "DHCP" } else { "set by hand" }).with_some("lease_ends", a.lease_expires.map(overview_ui::when));
    j.with_some("mac", a.mac.map(|m| mac_str(&m)))
        .with("received_gb", super::gb(a.rx_bytes))
        .with("sent_gb", super::gb(a.tx_bytes))
        .with_some("mtu", (a.mtu > 0).then_some(a.mtu))
}

fn nearby(cx: &Ctx, hub: &NetHub, asked: Instant) -> Json {
    cx.progress(1.0, None, "Scanning for Wi-Fi networks");
    let done = cx.wait(Duration::from_secs(10), || {
        let w = hub.view().wifi.clone();
        (!w.scanning && w.at.is_some_and(|t| t >= asked)).then_some(w)
    });
    let Some(w) = done else {
        return "The Wi-Fi scan didn't finish in time.".into();
    };
    if let Some(e) = &w.error {
        return format!("{} open_in_windows can show the Location settings if that is the reason.", dash(e)).into();
    }
    let mut v: Vec<_> = w.networks.iter().collect();
    v.sort_by_key(|n| -n.rssi);
    let rows: Vec<Json> = v
        .iter()
        .take(60)
        .map(|n| {
            let j = json!({"network": (if n.ssid.is_empty() { "(hidden)" } else { &n.ssid }), "signal_percent": (n.signal), "signal_dbm": (n.rssi), "channel": (n.channel)});
            let j = j.with_some("band_ghz", (n.band_ghz > 0.0).then_some(n.band_ghz)).with("security", dash(&n.security));
            if n.connected { j.with("connected", true) } else { j }
        })
        .collect();
    rows.into()
}

// ------------------------------------------------------------------ devices

/// The device table, after the first scan (or a new one). The flag says whether the scan has finished.
fn table(cx: &Ctx, rescan: bool) -> Result<(Vec<Device>, bool), String> {
    let hub = &cx.back.net;
    hub.want(Page::Devices, Duration::from_secs(40));
    let first = hub.view().devices.finished.is_none();
    if (rescan || first) && !hub.is_scanning() {
        hub.scan();
    }
    if rescan || first {
        let (mut said, mut at) = (0.0f32, Instant::now());
        cx.wait(Duration::from_secs(28), || {
            let t = hub.view().devices.clone();
            if t.progress > said && at.elapsed() > Duration::from_secs(2) {
                (said, at) = (t.progress, Instant::now());
                cx.progress(f64::from(t.progress), Some(1.0), "Scanning the network");
            }
            (!hub.is_scanning()).then_some(())
        });
    }
    let t = hub.view().devices.clone();
    if t.devices.is_empty() {
        if let Some(e) = &t.error {
            return Err(e.clone());
        }
    }
    Ok((t.devices.clone(), t.phase == ScanPhase::Done || (t.finished.is_some() && !hub.is_scanning())))
}

/// The one device `q` means: its address, MAC, or name.
pub fn find_device(cx: &Ctx, q: &str) -> Result<Device, String> {
    let (list, _) = table(cx, false)?;
    let ql = q.trim().to_lowercase();
    let hard = |d: &&Device| d.ip.to_string() == ql || d.key == ql || d.mac.is_some_and(|m| mac_str(&m).eq_ignore_ascii_case(&ql.replace('-', ":")));
    if let Some(d) = list.iter().find(hard) {
        return Ok(d.clone());
    }
    let same: Vec<&Device> = list.iter().filter(|d| d.display_name().to_lowercase() == ql).collect();
    let part: Vec<&Device> = if same.is_empty() { list.iter().filter(|d| d.display_name().to_lowercase().contains(&ql)).collect() } else { same };
    match part.as_slice() {
        [d] => Ok((*d).clone()),
        [] => Err(format!("No device on the network is called \"{}\". list_devices shows them all; with rescan it looks again.", plain(q, 60))),
        many => {
            let names: Vec<String> = many.iter().take(8).map(|d| format!("{} ({})", d.display_name(), d.ip)).collect();
            Err(format!("Several devices match \"{}\": {}. Use the IP address.", plain(q, 60), names.join(", ")))
        }
    }
}

fn brief(d: &Device) -> Json {
    let kind = if d.is_self { "This PC" } else if d.is_gateway { "Router" } else { d.kind.label() };
    let mut j = json!({"name": (d.display_name()), "ip": (d.ip.to_string()), "kind": kind, "online": (d.online)})
        .with_some("maker", d.vendor)
        .with_some("mac", d.mac.map(|m| mac_str(&m)));
    if d.online {
        j = j.with_some("ping_ms", ms(d.rtt_ms));
    } else if d.last_seen > 0 {
        j = j.with("last_seen", fmt::ago(d.last_seen));
    }
    if d.is_new {
        j = j.with("new", "Never seen on this network before");
    }
    if d.randomized_mac {
        j = j.with("private_address", true);
    }
    if !d.ports.is_empty() {
        j = j.with("open_ports", d.ports.iter().map(|p| p.port).collect::<Vec<_>>());
    }
    j
}

fn port_rows(d: &Device) -> Vec<Json> {
    d.ports
        .iter()
        .map(|p| {
            let service = if p.service.is_empty() { ports::name(p.port).unwrap_or("") } else { p.service };
            json!({"port": (p.port)}).with_some("service", (!service.is_empty()).then_some(service)).with_some("says", p.banner.as_deref().map(|b| plain(b, 120)))
        })
        .collect()
}

fn devices(cx: &Ctx, a: &Args) -> Reply {
    if let Some(q) = a.text("device") {
        if a.flag("rescan") {
            table(cx, true)?;
        }
        let d = find_device(cx, q)?;
        return Ok(whole(&d).into());
    }
    let (mut list, done) = table(cx, a.flag("rescan"))?;
    let t = cx.back.net.view().devices.clone();
    let (all, online) = (list.len(), t.online());
    list.retain(|d| d.online || !a.flag("online_only"));
    if let Some(q) = a.text("search").map(str::to_lowercase) {
        list.retain(|d| devices_ui::matches(d, &d.display_name().to_lowercase(), &q));
    }
    // This PC and the router first, then what is online, then by name.
    list.sort_by_cached_key(|d| (!d.is_self, !d.is_gateway, !d.online, d.display_name().to_lowercase()));
    let rows: Vec<Json> = list.iter().take(a.int("limit").unwrap_or(60) as usize).map(brief).collect();
    let mut j = json!({"known": all, "online": online});
    j = j.with_some("network", t.subnet.map(|(n, p)| format!("{n}/{p}"))).with_some("scanned", t.finished.map(fmt::ago)).with_some("note", t.note.as_deref());
    if !done {
        j = j.with("still_scanning", format!("{:.0}% done. Call again in a few seconds for the rest.", t.progress * 100.0));
    }
    if let Some(e) = &t.error {
        j = j.with("problem", e);
    }
    Ok(j.with_some("more", more(list.len(), rows.len())).with("devices", rows).into())
}

/// Everything about one device, with a fresh ping.
fn whole(d: &Device) -> Json {
    let mut j = brief(d);
    let names = Json::obj()
        .with_some("given_by_user", d.custom_name.as_deref())
        .with_some("bonjour", d.mdns.as_deref())
        .with_some("windows", d.netbios.as_deref())
        .with_some("dns", d.hostname.as_deref())
        .with_some("upnp", d.upnp.as_ref().and_then(|u| u.friendly_name.as_deref()));
    if names != Json::obj() {
        j = j.with("names", names);
    }
    if let Some(u) = &d.upnp {
        j = j.with_some("model", u.model.as_deref()).with_some("manufacturer", u.manufacturer.as_deref());
    }
    let services = devices_ui::service_names(&d.services);
    if !services.is_empty() {
        j = j.with("offers", services);
    }
    j = j.with_some("system", d.os_hint);
    if d.first_seen > 0 {
        j = j.with("first_seen", win::format_start(d.first_seen));
    }
    j = match &d.port_scan {
        PortScan::Done { at } => j.with("ports_scanned", fmt::ago(*at)),
        PortScan::Running { done, total } => j.with("ports_scanned", format!("{done} of {total} so far")),
        PortScan::NotScanned => j.with("ports_scanned", "Only a quick check of common ports. scan_ports looks at more."),
    };
    if !d.ports.is_empty() {
        j = j.with("open_ports", port_rows(d));
    }
    if !d.is_self {
        let replies: Vec<Option<f32>> = (0..4).map(|_| probe::ping(IpAddr::V4(d.ip), 700).map(|r| r.rtt_ms)).collect();
        let good: Vec<f32> = replies.iter().flatten().copied().collect();
        j = match good.len() {
            0 => j.with("ping_now", "No answer to 4 pings. Many devices ignore pings, or it is asleep."),
            n => j.with("ping_now", json!({"answered": n, "of": 4, "average_ms": (round(f64::from(good.iter().sum::<f32>() / n as f32), 1))})),
        };
    }
    j.with_some("web_page", devices_ui::web_url(d))
}

fn scan_ports(cx: &Ctx, a: &Args) -> Reply {
    let d = find_device(cx, a.text("device").unwrap_or(""))?;
    let name = d.display_name();
    if d.is_self {
        return Err("That is this PC. list_connections with show \"listening\" tells which ports its apps have open.".into());
    }
    let hub = cx.back.net.clone();
    let ask = Ask { title: format!("Scan the ports of {name}"), detail: format!("{} \u{b7} 127 common services", d.ip), items: vec![], cost: Cost::Free, always: true };
    cx.ask(ask, move || {
        hub.want(Page::Devices, Duration::from_secs(30));
        hub.scan_ports(d.ip);
        until(Duration::from_secs(40), || !hub.ports_scanning(d.ip));
        let now = hub.view().devices.devices.iter().find(|x| x.key == d.key).cloned().ok_or("The device left the list while it was being scanned.")?;
        if !matches!(now.port_scan, PortScan::Done { .. }) {
            return Err(format!("{name} couldn't be scanned: it isn't on this PC's own network, or the scan was stopped."));
        }
        let rows = port_rows(&now);
        let done = match rows.len() {
            0 => format!("Scanned {name}: no open ports among the common ones"),
            n => format!("Scanned {name}: {n} open port{}", if n == 1 { "" } else { "s" }),
        };
        Ok(json!({"done": done, "open_ports": rows}).with_some("web_page", devices_ui::web_url(&now)).into())
    })
}

fn wake(cx: &Ctx, a: &Args) -> Reply {
    let d = find_device(cx, a.text("device").unwrap_or(""))?;
    let name = d.display_name();
    if d.is_self {
        return Err("That is this PC; it is awake.".into());
    }
    let Some(mac) = d.mac else {
        return Err(format!("Glassbox doesn't know {name}'s hardware address, which waking it takes. It learns it when the device is online."));
    };
    if d.online {
        return Err(format!("{name} is online already."));
    }
    let hub = cx.back.net.clone();
    let ask = Ask { title: format!("Wake {name}"), detail: format!("{} \u{b7} {}", d.ip, mac_str(&mac)), items: vec![], cost: Cost::Free, always: true };
    cx.ask(ask, move || {
        hub.wake(mac)?;
        Ok(json!({"done": (format!("Sent {name} a wake-up signal")), "note": "Whether it wakes is up to the device. Give it a minute, then list_devices with rescan."}).into())
    })
}

// ------------------------------------------------------------------ connections

fn state(c: &Conn) -> &'static str {
    c.state.map_or("Open", TcpState::label)
}

fn connections(cx: &Ctx, a: &Args) -> Reply {
    let hub = &cx.back.net;
    let asked = Instant::now();
    let stale = hub.view().conns.updated.is_none_or(|t| t.elapsed() > Duration::from_secs(20));
    hub.want(Page::Connections, Duration::from_secs(6));
    // Host names are looked up in the background; after a break the second reading has most of them.
    let (mut last, mut reads) = (hub.view().conns.updated, 0);
    cx.wait(Duration::from_millis(3000), || {
        let now = hub.view().conns.updated;
        if now != last && now.is_some_and(|t| t >= asked) {
            last = now;
            reads += 1;
        }
        (reads >= if stale { 2 } else { 1 }).then_some(())
    });
    let t = hub.view().conns.clone();
    if let (Some(e), true) = (&t.error, t.conns.is_empty()) {
        return Err(e.clone());
    }
    let (snap, _) = sample(cx)?;
    let names: HashMap<u32, &str> = snap.procs.iter().map(|p| (p.pid, p.name.as_str())).collect();
    let app = |pid: u32| names.get(&pid).copied().unwrap_or(match pid {
        0 => "(closing)",
        4 => "System",
        _ => "(exited)",
    });
    let show = a.text("show").unwrap_or("active");
    let scope = match a.text("scope") {
        Some("internet") => Some(Scope::Internet),
        Some("local_network") => Some(Scope::Lan),
        Some("this_pc") => Some(Scope::Loopback),
        _ => None,
    };
    // A connection to a port this PC listens on came in; the others went out.
    let listening: BTreeSet<(bool, u16)> = t.conns.iter().filter(|c| c.state == Some(TcpState::Listen)).map(|c| (c.local.is_ipv4(), c.local.port())).collect();
    let q = a.text("search").map(str::to_lowercase);
    let mut v: Vec<&Conn> = t
        .conns
        .iter()
        .filter(|c| match show {
            "active" => c.proto == Proto::Tcp && c.state.is_some_and(conns_ui::is_active),
            "listening" => c.state == Some(TcpState::Listen),
            "udp" => c.proto == Proto::Udp,
            _ => true,
        })
        .filter(|c| a.int("pid").is_none_or(|p| i64::from(c.pid) == p))
        .filter(|c| scope.is_none_or(|s| c.remote.is_some() && conns_ui::remote_scope(c) == s))
        .filter(|c| {
            q.as_deref().is_none_or(|q| {
                let port = c.remote.unwrap_or(c.local).port();
                let hay = format!("{} {} {} {} {} {}", app(c.pid), c.local, c.remote.map_or_else(String::new, |r| r.to_string()), c.remote_host.as_deref().unwrap_or(""), ports::name(port).unwrap_or(""), state(c));
                hay.to_lowercase().contains(q)
            })
        })
        .collect();
    let limit = a.int("limit").unwrap_or(40) as usize;
    let total = v.len();
    let j = json!({"showing": show, "matching": total});

    if a.flag("by_app") {
        struct Sum {
            name: String,
            pids: BTreeSet<u32>,
            open: usize,
            to: HashMap<String, usize>,
            listens: BTreeSet<u16>,
        }
        let mut sums: Vec<Sum> = Vec::new();
        for c in v {
            let name = app(c.pid);
            let i = sums.iter().position(|s| s.name.eq_ignore_ascii_case(name)).unwrap_or_else(|| {
                sums.push(Sum { name: name.to_owned(), pids: BTreeSet::new(), open: 0, to: HashMap::new(), listens: BTreeSet::new() });
                sums.len() - 1
            });
            let s = &mut sums[i];
            s.pids.insert(c.pid);
            match c.remote {
                Some(r) => {
                    s.open += 1;
                    let to = c.remote_host.as_deref().map_or_else(|| r.ip().to_string(), |h| conns_ui::site_of(h).to_owned());
                    *s.to.entry(to).or_default() += 1;
                }
                None => {
                    s.listens.insert(c.local.port());
                }
            }
        }
        sums.sort_by(|a, b| b.open.cmp(&a.open).then(b.listens.len().cmp(&a.listens.len())));
        let n = sums.len();
        let rows: Vec<Json> = sums
            .iter()
            .take(limit)
            .map(|s| {
                let mut to: Vec<(&String, &usize)> = s.to.iter().collect();
                to.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
                let mut r = json!({"app": (&s.name), "pids": (s.pids.iter().take(12).copied().collect::<Vec<_>>())});
                if s.open > 0 {
                    r = r.with("connections", s.open).with("to", to.iter().take(10).map(|(h, n)| if **n > 1 { format!("{} ({n})", plain(h, 80)) } else { plain(h, 80) }).collect::<Vec<_>>());
                }
                if !s.listens.is_empty() {
                    r = r.with("listens_on", s.listens.iter().take(20).copied().collect::<Vec<_>>());
                }
                r
            })
            .collect();
        return Ok(j.with("apps", n).with_some("more", more(n, rows.len())).with("list", rows).into());
    }

    v.sort_by_cached_key(|c| (app(c.pid).to_lowercase(), c.pid, c.remote.is_none(), c.local.port()));
    let rows: Vec<Json> = v
        .iter()
        .take(limit)
        .map(|c| {
            let mut r = json!({"app": (app(c.pid)), "pid": (c.pid), "protocol": (c.proto.label()), "local": (c.local.to_string())});
            match c.remote {
                Some(rem) => {
                    let came = listening.contains(&(c.local.is_ipv4(), c.local.port()));
                    let port = if came { c.local.port() } else { rem.port() };
                    r = r
                        .with("remote", rem.to_string())
                        .with_some("host", c.remote_host.as_deref().map(|h| plain(h, 120)))
                        .with_some("service", ports::name(port))
                        .with("where", conns_ui::remote_scope(c).label())
                        .with("direction", if came { "incoming" } else { "outgoing" });
                }
                None => r = r.with_some("service", ports::name(c.local.port())).with("reachable_from", conns_ui::reach(c.local).1),
            }
            r.with("state", state(c))
        })
        .collect();
    Ok(j.with_some("more", more(total, rows.len())).with("list", rows).into())
}

fn close(cx: &Ctx, a: &Args) -> Reply {
    if !cx.back.admin {
        return Err("Closing connections needs administrator rights, which Glassbox doesn't have right now. If the user wants that, use restart_as_admin first.".into());
    }
    let pid = a.int("pid").unwrap_or(0);
    let end = |k: &str| -> Result<Option<SocketAddr>, String> {
        a.text(k).map(|s| s.parse().map_err(|_| format!("\"{k}\" must be an address with a port, for example 203.0.113.24:443."))).transpose()
    };
    let (remote, local) = (end("remote")?.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0))), end("local")?);
    let hits: Vec<Conn> = conns::snapshot()?
        .into_iter()
        .filter(|c| i64::from(c.pid) == pid && c.remote == Some(remote) && local.is_none_or(|l| c.local == l) && c.state == Some(TcpState::Established))
        .collect();
    let c = match hits.as_slice() {
        [c] => c.clone(),
        [] => return Err(format!("PID {pid} has no open connection to {remote} (any more). list_connections shows what is open now.")),
        many => return Err(format!("PID {pid} has {} connections to {remote}. Say which one with local: {}.", many.len(), many.iter().take(8).map(|c| c.local.to_string()).collect::<Vec<_>>().join(", "))),
    };
    let (snap, _) = sample(cx)?;
    let app = snap.procs.iter().find(|p| p.pid == c.pid).map_or_else(|| format!("PID {pid}"), |p| p.name.clone());
    let host = cx.back.net.view().conns.conns.iter().find(|x| x.remote == c.remote).and_then(|x| x.remote_host.clone());
    let to = host.map_or_else(|| remote.to_string(), |h| format!("{h} ({remote})"));
    let ask = Ask { title: format!("Close a connection of {app}"), detail: format!("To {to}"), items: vec![], cost: Cost::Care("Whatever it is transferring stops.".into()), always: true };
    cx.ask(ask, move || {
        conns::close(&c)?;
        Ok(json!({"done": (format!("Closed {app}'s connection to {remote}"))}).into())
    })
}

// ------------------------------------------------------------------ names

fn rename(cx: &Ctx, a: &Args) -> Reply {
    let new = plain(a.text("name").unwrap_or(""), 64);
    match (a.text("device"), a.text("drive")) {
        (Some(_), Some(_)) => Err("Rename a device or a drive, not both at once.".into()),
        (Some(q), None) => {
            let d = find_device(cx, q)?;
            let (old, hub) = (d.display_name(), cx.back.net.clone());
            let title = if new.is_empty() { format!("Forget the name you gave {old}") } else { format!("Rename {old} to {new}") };
            cx.ask(Ask { title, detail: format!("{} \u{b7} only in Glassbox", d.ip), items: vec![], cost: Cost::Free, always: true }, move || {
                hub.rename(&d.key, (!new.is_empty()).then(|| new.clone()));
                let now = hub.view().devices.devices.iter().find(|x| x.key == d.key).map_or_else(|| new.clone(), Device::display_name);
                Ok(json!({"done": (format!("{old} is called {now} in Glassbox now"))}).into())
            })
        }
        (None, Some(q)) => {
            let l = drive_letter(q)?;
            let v = super::storage::volume(cx, l)?;
            let (old, hub) = (v.display_name(), cx.back.stor.clone());
            let title = if new.is_empty() { format!("Remove the name of drive {l}:") } else { format!("Rename drive {l}: to {new}") };
            cx.ask(Ask { title, detail: format!("Now {old}"), items: vec![], cost: Cost::Free, always: true }, move || {
                hub.rename_now(&v.root, &new)?;
                Ok(json!({"done": (if new.is_empty() { format!("Drive {l}: has no name of its own now") } else { format!("Drive {l}: is called {new} now") })}).into())
            })
        }
        _ => Err("Say what to rename: device or drive.".into()),
    }
}
