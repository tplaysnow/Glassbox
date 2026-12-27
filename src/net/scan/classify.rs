//! What kind of device is this, and what does it run? Evidence-weighted guesses.
//!
//! Every signal adds points to one or more kinds; the best score wins (ties go to the earlier kind in
//! `KINDS`), and fewer than 3 points means "Unknown". Rough weights:
//! - 8–10: near-certain (an "iPhone" name, an Apple model identifier, a Sonos UPnP ZonePlayer, a printer queue)
//! - 5–7: strong (UPnP device types, distinctive services and ports like 62078 iOS sync or 1400 Sonos)
//! - 2–4: hints (vendor, generic services like SMB or SSH, a private MAC on a phone-ish device)
//!
//! The OS hint prefers explicit evidence (model names, SSH/HTTP banners, Windows-only ports), then the kind
//! plus vendor, then the reply TTL: Windows starts at 128, Linux, Android, macOS and iOS at 64, network gear at 255.

use crate::net::model::{Device, DeviceKind};

/// Extra evidence gathered during a scan that the Device model doesn't carry.
#[derive(Clone, Debug, Default)]
pub struct Hints {
    /// Model from mDNS TXT records ("AppleTV11,1", "MacBookPro18,3", "Chromecast Ultra", "HP LaserJet …").
    pub model: Option<String>,
    /// SSDP SERVER header ("Linux/4.9 UPnP/1.0 Sonos/63.2").
    pub server: Option<String>,
}

const KINDS: [DeviceKind; 11] = [
    DeviceKind::Router,
    DeviceKind::Computer,
    DeviceKind::Phone,
    DeviceKind::Tablet,
    DeviceKind::Tv,
    DeviceKind::Speaker,
    DeviceKind::Printer,
    DeviceKind::Camera,
    DeviceKind::Console,
    DeviceKind::Nas,
    DeviceKind::Iot,
];

#[derive(Default)]
struct Score {
    pts: [i32; KINDS.len()],
    os: Option<(i32, &'static str)>,
}

impl Score {
    fn add(&mut self, k: DeviceKind, w: i32) {
        if let Some(i) = KINDS.iter().position(|x| *x == k) {
            self.pts[i] += w;
        }
    }
    fn os(&mut self, os: &'static str, w: i32) {
        if self.os.is_none_or(|(cur, _)| w > cur) {
            self.os = Some((w, os));
        }
    }
    fn best(&self) -> DeviceKind {
        let mut best = (DeviceKind::Unknown, 2);
        for (i, &p) in self.pts.iter().enumerate() {
            if p > best.1 {
                best = (KINDS[i], p);
            }
        }
        best.0
    }
}

use DeviceKind::*;

/// Lowercase, words separated by single spaces: "Johns-iPhone.local" -> "johns iphone local".
fn words(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push(' ');
    let mut prev_space = true;
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if !prev_space {
        out.push(' ');
    }
    out
}

/// Name patterns: (needle, kind, weight, os). Needles are matched against " word word " text;
/// a leading/trailing space anchors to a word boundary.
const NAME_RULES: &[(&str, DeviceKind, i32, Option<&str>)] = &[
    // Apple
    ("iphone", Phone, 9, Some("iOS")),
    ("ipad", Tablet, 9, Some("iPadOS")),
    ("macbook", Computer, 9, Some("macOS")),
    ("imac", Computer, 9, Some("macOS")),
    (" mac mini", Computer, 9, Some("macOS")),
    ("macmini", Computer, 9, Some("macOS")),
    (" mac pro", Computer, 9, Some("macOS")),
    (" mac studio", Computer, 9, Some("macOS")),
    (" mac14 ", Computer, 9, Some("macOS")),
    (" mac15 ", Computer, 9, Some("macOS")),
    (" mac16 ", Computer, 9, Some("macOS")),
    ("apple tv", Tv, 10, Some("tvOS")),
    ("appletv", Tv, 10, Some("tvOS")),
    ("homepod", Speaker, 10, Some("Apple")),
    ("audioaccessory", Speaker, 10, Some("Apple")),
    // Android & other phones / tablets
    ("android tv", Tv, 11, Some("Android TV")),
    ("androidtv", Tv, 11, Some("Android TV")),
    ("galaxy tab", Tablet, 10, Some("Android")),
    ("galaxy", Phone, 7, Some("Android")),
    ("pixel", Phone, 7, Some("Android")),
    (" android", Phone, 7, Some("Android")),
    ("oneplus", Phone, 7, Some("Android")),
    ("redmi", Phone, 7, Some("Android")),
    (" moto ", Phone, 6, Some("Android")),
    ("motorola", Phone, 5, Some("Android")),
    (" sm g", Phone, 5, Some("Android")),
    (" sm s9", Phone, 5, Some("Android")),
    (" sm a", Phone, 4, Some("Android")),
    ("xperia", Phone, 7, Some("Android")),
    (" kindle", Tablet, 8, Some("Fire OS")),
    (" fire hd", Tablet, 8, Some("Fire OS")),
    // Computers
    (" desktop ", Computer, 8, Some("Windows")),
    (" laptop ", Computer, 8, Some("Windows")),
    (" workstation ", Computer, 5, None),
    (" pc ", Computer, 5, None),
    (" windows", Computer, 5, Some("Windows")),
    (" surface", Computer, 5, Some("Windows")),
    ("thinkpad", Computer, 7, None),
    ("chromebook", Computer, 8, Some("ChromeOS")),
    ("raspberrypi", Computer, 6, Some("Linux")),
    ("raspberry", Computer, 6, Some("Linux")),
    (" ubuntu", Computer, 5, Some("Linux")),
    (" debian", Computer, 4, Some("Linux")),
    (" fedora", Computer, 5, Some("Linux")),
    (" linux", Computer, 4, Some("Linux")),
    // TVs & streaming
    ("chromecast", Tv, 9, Some("Google Cast")),
    ("google tv", Tv, 9, Some("Google TV")),
    ("googletv", Tv, 9, Some("Google TV")),
    (" roku", Tv, 9, Some("Roku OS")),
    ("fire tv", Tv, 9, Some("Fire OS")),
    ("firetv", Tv, 9, Some("Fire OS")),
    ("bravia", Tv, 9, None),
    ("webos", Tv, 8, Some("webOS")),
    ("tizen", Tv, 8, Some("Tizen")),
    (" vizio", Tv, 8, None),
    ("hisense", Tv, 7, None),
    ("smarttv", Tv, 8, None),
    ("smart tv", Tv, 8, None),
    (" shield", Tv, 6, Some("Android TV")),
    (" tv ", Tv, 7, None),
    // Speakers
    (" sonos", Speaker, 9, None),
    ("zoneplayer", Speaker, 9, None),
    ("google home", Speaker, 10, Some("Google Cast")),
    ("googlehome", Speaker, 10, Some("Google Cast")),
    ("nest mini", Speaker, 10, Some("Google Cast")),
    ("nest audio", Speaker, 10, Some("Google Cast")),
    ("home mini", Speaker, 10, Some("Google Cast")),
    ("nest hub", Speaker, 10, Some("Google Cast")),
    (" echo", Speaker, 7, Some("Fire OS")),
    (" alexa", Speaker, 7, Some("Fire OS")),
    ("speaker", Speaker, 7, None),
    ("soundbar", Speaker, 8, None),
    (" bose", Speaker, 7, None),
    (" denon", Speaker, 7, None),
    ("marantz", Speaker, 7, None),
    (" heos", Speaker, 7, None),
    ("bluesound", Speaker, 8, None),
    (" receiver", Speaker, 4, None),
    // Consoles
    (" xbox", Console, 10, Some("Xbox OS")),
    ("playstation", Console, 10, Some("PlayStation OS")),
    (" ps4", Console, 9, Some("PlayStation OS")),
    (" ps5", Console, 9, Some("PlayStation OS")),
    ("nintendo", Console, 10, Some("Nintendo OS")),
    ("steamdeck", Console, 8, Some("Linux")),
    ("steam deck", Console, 8, Some("Linux")),
    // Printers
    ("printer", Printer, 9, None),
    ("laserjet", Printer, 10, None),
    ("officejet", Printer, 10, None),
    ("deskjet", Printer, 10, None),
    ("pagewide", Printer, 10, None),
    (" envy ", Printer, 6, None),
    (" epson", Printer, 8, None),
    ("ecotank", Printer, 10, None),
    ("workforce", Printer, 9, None),
    (" brother", Printer, 8, None),
    (" mfc ", Printer, 8, None),
    (" canon", Printer, 6, None),
    ("pixma", Printer, 10, None),
    ("imageclass", Printer, 10, None),
    ("lexmark", Printer, 9, None),
    (" xerox", Printer, 9, None),
    ("kyocera", Printer, 9, None),
    (" ricoh", Printer, 9, None),
    ("bizhub", Printer, 10, None),
    // Storage
    ("synology", Nas, 10, Some("Linux")),
    ("diskstation", Nas, 10, Some("Linux")),
    ("rackstation", Nas, 10, Some("Linux")),
    (" qnap", Nas, 10, Some("Linux")),
    (" nas ", Nas, 8, None),
    (" nas", Nas, 5, None),
    ("truenas", Nas, 10, None),
    ("freenas", Nas, 10, None),
    ("unraid", Nas, 10, Some("Linux")),
    ("readynas", Nas, 10, Some("Linux")),
    ("mycloud", Nas, 9, Some("Linux")),
    ("my cloud", Nas, 9, Some("Linux")),
    ("terramaster", Nas, 10, Some("Linux")),
    ("asustor", Nas, 10, Some("Linux")),
    // Cameras
    ("camera", Camera, 9, None),
    (" cam ", Camera, 7, None),
    ("ipcam", Camera, 9, None),
    ("webcam", Camera, 8, None),
    ("doorbell", Camera, 9, None),
    ("reolink", Camera, 9, None),
    ("hikvision", Camera, 9, None),
    (" dahua", Camera, 9, None),
    ("amcrest", Camera, 9, None),
    (" wyze", Camera, 7, None),
    (" arlo", Camera, 8, None),
    (" eufy", Camera, 6, None),
    ("foscam", Camera, 9, None),
    (" ezviz", Camera, 9, None),
    // Network gear (mesh nodes, access points, switches)
    (" router", Router, 9, Some("Network device")),
    (" gateway", Router, 6, Some("Network device")),
    (" eero", Router, 9, Some("Network device")),
    (" orbi", Router, 9, Some("Network device")),
    (" deco ", Router, 8, Some("Network device")),
    (" unifi", Router, 7, Some("Network device")),
    (" ubnt", Router, 7, Some("Network device")),
    ("mikrotik", Router, 9, Some("Network device")),
    ("openwrt", Router, 9, Some("Linux")),
    (" mesh", Router, 5, Some("Network device")),
    ("extender", Router, 8, Some("Network device")),
    ("repeater", Router, 8, Some("Network device")),
    ("access point", Router, 9, Some("Network device")),
    (" switch ", Router, 4, Some("Network device")),
    // Smart home
    ("homeassistant", Iot, 9, Some("Linux")),
    ("home assistant", Iot, 9, Some("Linux")),
    ("hassio", Iot, 9, Some("Linux")),
    (" esp ", Iot, 7, None),
    (" esp32", Iot, 9, None),
    (" esp8266", Iot, 9, None),
    ("espressif", Iot, 8, None),
    ("tasmota", Iot, 9, None),
    (" shelly", Iot, 9, None),
    (" tuya", Iot, 8, None),
    (" wled", Iot, 9, None),
    (" plug", Iot, 7, None),
    (" bulb", Iot, 8, None),
    (" lamp", Iot, 6, None),
    (" light", Iot, 5, None),
    (" hue ", Iot, 7, None),
    ("hue bridge", Iot, 10, None),
    (" lifx", Iot, 9, None),
    ("nanoleaf", Iot, 9, None),
    (" kasa", Iot, 8, None),
    (" wemo", Iot, 9, None),
    ("meross", Iot, 9, None),
    (" myq", Iot, 9, None),
    ("ecobee", Iot, 9, None),
    ("thermostat", Iot, 9, None),
    (" nest ", Iot, 5, None),
    ("smartthings", Iot, 9, None),
    ("hubitat", Iot, 9, None),
    ("switchbot", Iot, 9, None),
    (" aqara", Iot, 9, None),
    (" roomba", Iot, 9, None),
    ("irobot", Iot, 9, None),
    ("roborock", Iot, 9, None),
    (" vacuum", Iot, 7, None),
    ("sprinkler", Iot, 8, None),
    ("rachio", Iot, 9, None),
    (" sensor", Iot, 6, None),
    ("tibber", Iot, 8, None),
    ("doorlock", Iot, 8, None),
];

/// mDNS service types (without ".local") and SSDP/UPnP device types (lowercase substrings).
const SERVICE_RULES: &[(&str, DeviceKind, i32, Option<&str>)] = &[
    ("_apple-mobdev2._tcp", Phone, 7, Some("iOS")),
    ("_companion-link._tcp", Phone, 2, Some("Apple")),
    ("_rdlink._tcp", Phone, 2, Some("Apple")),
    ("_airplay._tcp", Tv, 3, None),
    ("_raop._tcp", Speaker, 3, None),
    ("_sleep-proxy._udp", Tv, 2, None),
    ("_googlecast._tcp", Tv, 6, Some("Google Cast")),
    ("_androidtvremote", Tv, 9, Some("Android TV")),
    ("_amzn-wplay._tcp", Tv, 8, Some("Fire OS")),
    ("_amzn-alexa._tcp", Speaker, 7, Some("Fire OS")),
    ("_viziocast._tcp", Tv, 9, None),
    ("_sonos._tcp", Speaker, 10, None),
    ("_spotify-connect._tcp", Speaker, 4, None),
    ("_bose", Speaker, 8, None),
    ("_ipp._tcp", Printer, 7, None),
    ("_ipps._tcp", Printer, 7, None),
    ("_printer._tcp", Printer, 8, None),
    ("_pdl-datastream._tcp", Printer, 9, None),
    ("_uscan._tcp", Printer, 6, None),
    ("_scanner._tcp", Printer, 6, None),
    ("_hap._tcp", Iot, 7, None),
    ("_hap._udp", Iot, 8, None),
    ("_matter._tcp", Iot, 3, None),
    ("_matterc._udp", Iot, 6, None),
    ("_hue._tcp", Iot, 10, None),
    ("_esphomelib._tcp", Iot, 10, None),
    ("_shelly._tcp", Iot, 10, None),
    ("_wled._tcp", Iot, 10, None),
    ("_arduino._tcp", Iot, 8, None),
    ("_nanoleafapi._tcp", Iot, 10, None),
    ("_lutron._tcp", Iot, 10, None),
    ("_miio._udp", Iot, 7, None),
    ("_elg._tcp", Iot, 7, None),
    ("_home-assistant._tcp", Iot, 9, Some("Linux")),
    ("_axis-video._tcp", Camera, 10, None),
    ("_psia._tcp", Camera, 7, None),
    ("_rtsp._tcp", Camera, 4, None),
    ("_adisk._tcp", Nas, 5, None),
    ("_afpovertcp._tcp", Nas, 3, None),
    ("_nfs._tcp", Nas, 4, None),
    ("_smb._tcp", Computer, 3, None),
    ("_workstation._tcp", Computer, 3, Some("Linux")),
    ("_ssh._tcp", Computer, 3, None),
    ("_sftp-ssh._tcp", Computer, 2, None),
    ("_rfb._tcp", Computer, 4, None),
    ("_nvstream", Computer, 6, Some("Windows")),
    // UPnP device types
    (":device:internetgatewaydevice", Router, 9, Some("Network device")),
    (":device:wandevice", Router, 8, Some("Network device")),
    (":device:wfadevice", Router, 7, Some("Network device")),
    (":device:zoneplayer", Speaker, 10, None),
    (":device:mediarenderer", Tv, 5, None),
    (":device:mediaserver", Nas, 3, None),
    (":device:printer", Printer, 10, None),
    (":device:scanner", Printer, 6, None),
    (":device:digitalsecuritycamera", Camera, 10, None),
    ("dial-multiscreen-org:device:dial", Tv, 6, None),
    ("roku-com:device", Tv, 10, Some("Roku OS")),
    ("belkin:device", Iot, 9, None),
    (":device:binarylight", Iot, 9, None),
    (":device:dimmablelight", Iot, 9, None),
    (":device:hvac", Iot, 9, None),
    ("samsung.com:device:remotecontrolreceiver", Tv, 9, Some("Tizen")),
    ("schemas-sony-com", Tv, 4, None),
];

/// Open TCP ports (from the quick probe or a full scan).
const PORT_RULES: &[(u16, DeviceKind, i32, Option<&str>)] = &[
    (62078, Phone, 7, Some("iOS")),
    (8009, Tv, 4, Some("Google Cast")),
    (8008, Tv, 2, None),
    (8060, Tv, 9, Some("Roku OS")),
    (8001, Tv, 3, Some("Tizen")),
    (8002, Tv, 3, Some("Tizen")),
    (6466, Tv, 6, Some("Android TV")),
    (7000, Tv, 2, None),
    (1400, Speaker, 8, None),
    (9100, Printer, 7, None),
    (631, Printer, 4, None),
    (515, Printer, 5, None),
    (554, Camera, 4, None),
    (8554, Camera, 3, None),
    (34567, Camera, 8, None),
    (37777, Camera, 8, None),
    (8899, Camera, 3, None),
    (5001, Nas, 4, None),
    (5000, Nas, 1, None),
    (548, Nas, 3, None),
    (6690, Nas, 6, None),
    (32400, Nas, 3, None),
    (3389, Computer, 6, Some("Windows")),
    (135, Computer, 4, Some("Windows")),
    (139, Computer, 2, None),
    (445, Computer, 3, None),
    (5985, Computer, 5, Some("Windows")),
    (22, Computer, 2, None),
    (5900, Computer, 3, None),
    (3283, Computer, 5, Some("macOS")),
    (53, Router, 3, None),
    (7547, Router, 4, Some("Network device")),
    (8291, Router, 9, Some("Network device")),
    (8123, Iot, 7, Some("Linux")),
    (1883, Iot, 2, None),
    (9999, Iot, 3, None),
    (6668, Iot, 7, None),
    (55443, Iot, 8, None),
    (9295, Console, 6, None),
    (3074, Console, 4, None),
];

/// Vendor substrings (lowercase) from the OUI registry.
const VENDOR_RULES: &[(&str, DeviceKind, i32)] = &[
    ("sonos", Speaker, 7),
    ("bose", Speaker, 6),
    ("harman", Speaker, 4),
    ("sound united", Speaker, 5),
    ("denon", Speaker, 5),
    ("bang & olufsen", Speaker, 5),
    ("roku", Tv, 7),
    ("vizio", Tv, 6),
    ("hisense", Tv, 5),
    ("tcl", Tv, 4),
    ("lg electronics", Tv, 3),
    ("nintendo", Console, 7),
    ("sony interactive", Console, 7),
    ("valve", Console, 5),
    ("samsung", Phone, 2),
    ("google", Tv, 2),
    ("amazon", Speaker, 3),
    ("motorola", Phone, 4),
    ("oneplus", Phone, 5),
    ("xiaomi", Phone, 3),
    ("oppo", Phone, 4),
    ("vivo", Phone, 4),
    ("huawei", Phone, 3),
    ("honor", Phone, 3),
    ("realme", Phone, 4),
    ("zte", Phone, 2),
    ("espressif", Iot, 6),
    ("tuya", Iot, 7),
    ("shelly", Iot, 7),
    ("allterco", Iot, 7),
    ("signify", Iot, 7),
    ("philips lighting", Iot, 7),
    ("lifx", Iot, 7),
    ("nanoleaf", Iot, 7),
    ("ecobee", Iot, 7),
    ("nest", Iot, 5),
    ("belkin", Iot, 4),
    ("chamberlain", Iot, 7),
    ("irobot", Iot, 7),
    ("ecovacs", Iot, 7),
    ("roborock", Iot, 7),
    ("broadlink", Iot, 7),
    ("itead", Iot, 7),
    ("lutron", Iot, 7),
    ("leviton", Iot, 6),
    ("meross", Iot, 7),
    ("govee", Iot, 7),
    ("tado", Iot, 7),
    ("netatmo", Iot, 6),
    ("ring", Camera, 5),
    ("wyze", Camera, 5),
    ("arlo", Camera, 6),
    ("hikvision", Camera, 7),
    ("dahua", Camera, 7),
    ("reolink", Camera, 7),
    ("amcrest", Camera, 7),
    ("axis communications", Camera, 7),
    ("hanwha", Camera, 6),
    ("ezviz", Camera, 7),
    ("synology", Nas, 7),
    ("qnap", Nas, 7),
    ("western digital", Nas, 4),
    ("buffalo", Nas, 4),
    ("asustor", Nas, 7),
    ("terramaster", Nas, 7),
    ("epson", Printer, 5),
    ("brother", Printer, 6),
    ("canon", Printer, 4),
    ("lexmark", Printer, 6),
    ("xerox", Printer, 6),
    ("kyocera", Printer, 6),
    ("ricoh", Printer, 6),
    ("konica", Printer, 6),
    ("hewlett", Printer, 2),
    ("hp inc", Printer, 2),
    ("eero", Router, 6),
    ("ubiquiti", Router, 5),
    ("netgear", Router, 4),
    ("tp-link", Router, 2),
    ("linksys", Router, 5),
    ("arris", Router, 5),
    ("technicolor", Router, 5),
    ("sagemcom", Router, 5),
    ("zyxel", Router, 5),
    ("mikrotik", Router, 6),
    ("cisco", Router, 4),
    ("meraki", Router, 5),
    ("aruba", Router, 5),
    ("ruckus", Router, 5),
    ("juniper", Router, 5),
    ("fortinet", Router, 5),
    ("draytek", Router, 5),
    ("avm", Router, 4),
    ("plume", Router, 5),
    ("d-link", Router, 3),
    ("tenda", Router, 3),
    ("raspberry", Computer, 5),
    ("intel", Computer, 4),
    ("realtek", Computer, 2),
    ("dell", Computer, 4),
    ("lenovo", Computer, 3),
    ("micro-star", Computer, 4),
    ("asrock", Computer, 4),
    ("gigabyte", Computer, 4),
    ("giga-byte", Computer, 4),
    ("asustek", Computer, 3),
    ("framework", Computer, 4),
    ("liteon", Computer, 3),
    ("lite on", Computer, 3),
    ("azurewave", Computer, 2),
    ("vmware", Computer, 5),
    ("parallels", Computer, 5),
    ("microsoft", Computer, 2),
];

fn apply_rules(text: &str, s: &mut Score, rules: &[(&str, DeviceKind, i32, Option<&'static str>)]) {
    for &(needle, kind, w, os) in rules {
        if text.contains(needle) {
            s.add(kind, w);
            if let Some(os) = os {
                s.os(os, w);
            }
        }
    }
}

/// Apple model identifiers ("iPhone14,2", "AppleTV11,1", "AudioAccessory5,1", "MacBookPro18,3", "Mac14,2").
fn apple_model(model: &str, s: &mut Score) {
    let m = model.to_ascii_lowercase();
    let rule: Option<(DeviceKind, &'static str)> = if m.starts_with("iphone") {
        Some((Phone, "iOS"))
    } else if m.starts_with("ipad") {
        Some((Tablet, "iPadOS"))
    } else if m.starts_with("appletv") || m.starts_with("j305") || m.starts_with("j255") {
        Some((Tv, "tvOS"))
    } else if m.starts_with("audioaccessory") {
        Some((Speaker, "Apple"))
    } else if m.starts_with("mac") || m.starts_with("imac") {
        Some((Computer, "macOS"))
    } else {
        None
    };
    if let Some((k, os)) = rule {
        s.add(k, 10);
        s.os(os, 10);
    }
}

/// Recompute `kind` and `os_hint` from everything known about the device.
pub fn apply(d: &mut Device, h: &Hints) {
    if d.is_self {
        d.kind = DeviceKind::ThisPc;
        d.os_hint = Some("Windows");
        return;
    }
    let mut s = Score::default();
    let vendor = d.vendor.unwrap_or("").to_ascii_lowercase();
    let apple = words(&vendor).contains(" apple ");

    // Names, including the user's own label.
    let mut text = String::new();
    for n in [
        d.custom_name.as_deref(),
        d.remembered.as_deref(),
        d.hostname.as_deref(),
        d.mdns.as_deref(),
        d.netbios.as_deref(),
        d.upnp.as_ref().and_then(|u| u.friendly_name.as_deref()),
        d.upnp.as_ref().and_then(|u| u.model.as_deref()),
        d.upnp.as_ref().and_then(|u| u.manufacturer.as_deref()),
        h.model.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        text.push_str(&words(n));
    }
    apply_rules(&text, &mut s, NAME_RULES);
    // Run-together names ("KitchenSonos", "MyDesktop"): anchored needles found inside a longer word count a
    // little less. Short needles are skipped ("arlo" is in "carlos", "nest" in "honest").
    for &(needle, kind, w, os) in NAME_RULES {
        let n = needle.trim();
        let anchored = needle.starts_with(' ') || needle.ends_with(' ');
        let long_enough = n.len() >= 5 || matches!(n, "xbox" | "roku" | "eero" | "orbi");
        if anchored && long_enough && !n.contains(' ') && !text.contains(needle) && text.contains(n) {
            s.add(kind, w - 2);
            if let Some(os) = os {
                s.os(os, w - 2);
            }
        }
    }
    if let Some(m) = &h.model {
        apple_model(m, &mut s);
    }
    // A device that calls itself Ubuntu or Linux is, whatever model its AirPlay emulator claims.
    if [" ubuntu", " debian", " fedora", " linux", "raspberry", " raspbian"].iter().any(|n| text.contains(n)) {
        s.os("Linux", 11);
    }
    if let Some(m) = d.upnp.as_ref().and_then(|u| u.model.as_deref()) {
        apple_model(m, &mut s);
    }

    // Advertised services and UPnP device types.
    let mut svc = String::new();
    for x in d.services.iter().chain(d.upnp.as_ref().and_then(|u| u.device_type.as_ref())) {
        svc.push_str(&x.to_ascii_lowercase());
        svc.push(' ');
    }
    apply_rules(&svc, &mut s, SERVICE_RULES);
    // A Cast device that calls itself a speaker / display is a speaker; an AirPlay target with only
    // audio (RAOP but no video) too.
    if svc.contains("_googlecast._tcp") && (text.contains(" home ") || text.contains(" nest ")) {
        s.add(Speaker, 6);
    }

    // Open ports.
    for p in &d.ports {
        for &(port, kind, w, os) in PORT_RULES {
            if p.port == port {
                s.add(kind, w);
                if let Some(os) = os {
                    s.os(os, w);
                }
            }
        }
    }
    let has_port = |n: u16| d.ports.iter().any(|p| p.port == n);
    // 5000 + 7000 is macOS's AirPlay receiver, not a NAS.
    if apple && has_port(5000) && has_port(7000) {
        s.add(Computer, 3);
        s.add(Nas, -1);
    }

    // Vendor.
    // Whole words only: "ring" must not match "Engineering".
    if !vendor.is_empty() {
        let vw = words(&vendor);
        let mut matched = false;
        for &(needle, kind, w) in VENDOR_RULES {
            if vw.contains(&words(needle)) {
                s.add(kind, w);
                matched = true;
            }
        }
        // The OUI table's own cautious hint, weaker than names, services and ports.
        if !matched {
            if let Some(kind) = d.mac.as_ref().and_then(crate::net::oui::kind_hint) {
                s.add(kind, 3);
            }
        }
    }
    // Private (randomized) MACs are mostly phones, tablets and laptops on Wi-Fi.
    if d.randomized_mac {
        s.add(Phone, 2);
    }
    let ttl = d.ttl.unwrap_or(0);
    // Unnamed Windows boxes: TTL 128 plus SMB/RDP.
    if (65..=128).contains(&ttl) && (has_port(445) || has_port(3389) || has_port(135)) {
        s.add(Computer, 3);
        s.os("Windows", 6);
    }

    // Banners: SSH and HTTP servers often name the OS.
    for p in &d.ports {
        let Some(b) = p.banner.as_deref() else { continue };
        let b = b.to_ascii_lowercase();
        if b.contains("windows") || b.contains("microsoft-httpapi") || b.contains("microsoft-iis") {
            s.os("Windows", 7);
        } else if b.contains("ubuntu") || b.contains("debian") || b.contains("raspbian") || b.contains("fedora") {
            s.os("Linux", 7);
        } else if b.contains("dropbear") || b.contains("openwrt") || b.contains("lighttpd") || b.contains("busybox") {
            s.os("Linux", 4);
        }
    }
    if let Some(server) = &h.server {
        let sv = server.to_ascii_lowercase();
        if sv.contains("windows") || sv.contains("microsoft") {
            s.os("Windows", 5);
        } else if sv.contains("linux") {
            s.os("Linux", 3);
        }
    }

    let mut kind = s.best();
    if d.is_gateway {
        kind = Router;
    }
    d.kind = kind;

    // OS: explicit evidence first, then what the kind and vendor imply, then TTL.
    let explicit = s.os.filter(|(w, _)| *w >= 4).map(|(_, o)| o);
    let implied = match (kind, apple) {
        (Phone, true) => Some("iOS"),
        (Tablet, true) => Some("iPadOS"),
        (Computer, true) => Some("macOS"),
        (Tv, true) => Some("tvOS"),
        (_, true) => Some("Apple"),
        (Phone | Tablet, false) if ttl <= 64 => Some("Android"),
        (Router, false) => Some("Network device"),
        _ => None,
    };
    let by_ttl = match ttl {
        0 => None,
        1..=64 => Some("Linux / Unix"),
        65..=128 => Some("Windows"),
        // Plugs, bulbs and cameras run tiny stacks that also start at 255.
        _ if matches!(kind, Router | Unknown) => Some("Network device"),
        _ => Some("Embedded"),
    };
    d.os_hint = explicit.or(implied).or(s.os.map(|(_, o)| o)).or(by_ttl);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::model::{OpenPort, UpnpInfo};

    fn dev() -> Device {
        Device::default()
    }

    #[test]
    fn typical_devices() {
        let mut d = dev();
        d.mdns = Some("Johns-iPhone.local".into());
        apply(&mut d, &Hints::default());
        assert_eq!((d.kind, d.os_hint), (Phone, Some("iOS")));

        let mut d = dev();
        d.netbios = Some("DESKTOP-4K2J9".into());
        d.ttl = Some(128);
        apply(&mut d, &Hints::default());
        assert_eq!((d.kind, d.os_hint), (Computer, Some("Windows")));

        let mut d = dev();
        d.upnp = Some(UpnpInfo {
            device_type: Some("urn:schemas-upnp-org:device:ZonePlayer:1".into()),
            ..Default::default()
        });
        d.ports.push(OpenPort { port: 1400, service: "sonos", banner: None });
        apply(&mut d, &Hints::default());
        assert_eq!(d.kind, Speaker);

        let mut d = dev();
        d.services = vec!["_googlecast._tcp".into()];
        apply(&mut d, &Hints { model: Some("Google Nest Mini".into()), server: None });
        assert_eq!(d.kind, Speaker);

        let mut d = dev();
        d.services = vec!["_airplay._tcp".into(), "_raop._tcp".into()];
        d.vendor = Some("Apple");
        apply(&mut d, &Hints { model: Some("AppleTV11,1".into()), server: None });
        assert_eq!((d.kind, d.os_hint), (Tv, Some("tvOS")));

        let mut d = dev();
        d.ttl = Some(64);
        apply(&mut d, &Hints::default());
        assert_eq!((d.kind, d.os_hint), (Unknown, Some("Linux / Unix")));

        let mut d = dev();
        d.is_gateway = true;
        d.ttl = Some(64);
        apply(&mut d, &Hints::default());
        assert_eq!((d.kind, d.os_hint), (Router, Some("Network device")));
    }
}
