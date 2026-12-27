//! Well-known TCP ports: names and the list the port scanner checks.

/// Ports checked by a full device port scan, with service names, most useful first.
pub const SCAN_LIST: &[(u16, &str)] = &[
    // Remote access and file sharing
    (22, "ssh"),
    (80, "http"),
    (443, "https"),
    (445, "smb"),
    (3389, "rdp"),
    (5900, "vnc"),
    (21, "ftp"),
    (23, "telnet"),
    (139, "netbios"),
    (135, "msrpc"),
    (548, "afp"),
    (2049, "nfs"),
    (111, "rpcbind"),
    (873, "rsync"),
    (5985, "winrm"),
    (5986, "winrm-tls"),
    (3283, "apple-remote"),
    (5800, "vnc-http"),
    // Web servers and admin consoles
    (8080, "http-alt"),
    (8443, "https-alt"),
    (8000, "http-alt"),
    (8008, "http-alt"),
    (8081, "http-alt"),
    (8888, "http-alt"),
    (81, "http-alt"),
    (3000, "http-dev"),
    (5000, "upnp"),
    (5001, "dsm-https"),
    (9000, "http-alt"),
    (9090, "cockpit"),
    (9443, "https-alt"),
    (10000, "webmin"),
    (8123, "home-assistant"),
    (8291, "winbox"),
    (7547, "tr-069"),
    (2869, "upnp-host"),
    (5357, "wsd"),
    (49152, "upnp"),
    (49153, "upnp"),
    // Printers and scanners
    (631, "ipp"),
    (9100, "jetdirect"),
    (515, "lpd"),
    // Media, speakers, TVs and streaming
    (554, "rtsp"),
    (8554, "rtsp-alt"),
    (7000, "airplay"),
    (7100, "airplay"),
    (3689, "daap"),
    (8009, "cast"),
    (8060, "roku"),
    (1400, "sonos"),
    (4070, "spotify"),
    (32400, "plex"),
    (32469, "plex-dlna"),
    (8200, "dlna"),
    (10243, "wmp-http"),
    (8001, "samsung-tv"),
    (8002, "samsung-tv"),
    (6466, "androidtv"),
    (6467, "androidtv-pair"),
    (1935, "rtmp"),
    (5555, "adb"),
    (9295, "ps-remote"),
    (3074, "xbox"),
    (62078, "iphone-sync"),
    // Cameras and recorders
    (34567, "dvr"),
    (37777, "dahua"),
    (8899, "onvif"),
    // Smart home and IoT
    (1883, "mqtt"),
    (8883, "mqtt-tls"),
    (51827, "homekit"),
    (6668, "tuya"),
    (9999, "tp-link"),
    (55443, "yeelight"),
    (5683, "coap"),
    (8086, "influxdb"),
    (1880, "node-red"),
    // NAS, backup and sync
    (6690, "synology-drive"),
    (5005, "webdav"),
    (5006, "webdav-tls"),
    (3260, "iscsi"),
    (8384, "syncthing"),
    (22000, "syncthing"),
    (17500, "dropbox"),
    (9091, "transmission"),
    (8112, "deluge"),
    (6881, "bittorrent"),
    // Mail and directory
    (25, "smtp"),
    (110, "pop3"),
    (143, "imap"),
    (465, "smtps"),
    (587, "submission"),
    (993, "imaps"),
    (995, "pop3s"),
    (389, "ldap"),
    (636, "ldaps"),
    (88, "kerberos"),
    (53, "dns"),
    (853, "dns-tls"),
    // Databases and developer services
    (1433, "mssql"),
    (3306, "mysql"),
    (5432, "postgres"),
    (6379, "redis"),
    (27017, "mongodb"),
    (9200, "elasticsearch"),
    (11211, "memcached"),
    (2375, "docker"),
    (2376, "docker-tls"),
    (6443, "kubernetes"),
    (5672, "amqp"),
    // VPN, proxies and remote management
    (1723, "pptp"),
    (1194, "openvpn"),
    (3128, "proxy"),
    (1080, "socks"),
    (8118, "privoxy"),
    (16992, "intel-amt"),
    (16993, "intel-amt-tls"),
    (623, "ipmi"),
    (5060, "sip"),
    (5061, "sips"),
    // Games and desktop apps
    (25565, "minecraft"),
    (27036, "steam"),
    (24800, "synergy"),
    (5938, "teamviewer"),
    (7680, "delivery-opt"),
    (2179, "vmrdp"),
    (902, "vmware"),
    (6000, "x11"),
];

/// Ports probed for every device during a sweep: cheap telltales of what the device is, most telling first
/// (large networks only get the first few). All of them are in `SCAN_LIST`.
pub const QUICK_LIST: &[u16] =
    &[62078, 8009, 9100, 445, 3389, 1400, 22, 80, 443, 631, 554, 5000, 5001, 7000, 8008, 8080, 548, 32400, 53];

/// Ports that speak HTTP (the scanner sends `HEAD /` to read the Server header).
pub fn is_http(port: u16) -> bool {
    matches!(
        port,
        80 | 81
            | 1400
            | 1880
            | 2869
            | 3000
            | 5000
            | 5005
            | 5357
            | 5800
            | 7000
            | 7100
            | 8000
            | 8001
            | 8008
            | 8060
            | 8080
            | 8081
            | 8086
            | 8112
            | 8123
            | 8200
            | 8384
            | 8888
            | 9000
            | 9090
            | 9091
            | 9200
            | 10000
            | 10243
            | 32400
            | 32469
            | 49152
            | 49153
            | 7547
    )
}

/// Ports that speak RTSP (the scanner sends `OPTIONS` to read the Server header).
pub fn is_rtsp(port: u16) -> bool {
    matches!(port, 554 | 8554)
}

/// Ports that start with a TLS handshake: nothing to read without one.
pub fn is_tls(port: u16) -> bool {
    matches!(
        port,
        443 | 465
            | 636
            | 853
            | 993
            | 995
            | 2376
            | 5001
            | 5006
            | 5061
            | 5986
            | 6443
            | 8443
            | 8883
            | 9443
            | 16993
    )
}

/// Service name for a TCP/UDP port number, e.g. 443 -> "https". None when unknown.
pub fn name(port: u16) -> Option<&'static str> {
    if let Some(&(_, n)) = SCAN_LIST.iter().find(|(p, _)| *p == port) {
        return Some(n);
    }
    // Common remote ports seen in this PC's own connections, plus UDP services.
    Some(match port {
        20 => "ftp-data",
        67 | 68 => "dhcp",
        69 => "tftp",
        123 => "ntp",
        137 => "netbios-ns",
        138 => "netbios-dgm",
        161 | 162 => "snmp",
        179 => "bgp",
        500 => "isakmp",
        514 => "syslog",
        520 => "rip",
        1119 => "battle.net",
        1688 => "kms",
        1701 => "l2tp",
        1812 | 1813 => "radius",
        1900 => "ssdp",
        2195 | 2197 => "apns",
        3268 | 3269 => "gc-ldap",
        3343 => "cluster",
        3478..=3481 => "stun",
        3544 => "teredo",
        3659 => "apple-sasl",
        3702 => "ws-discovery",
        4500 => "ipsec-nat",
        4789 => "vxlan",
        5222 => "xmpp",
        5223 => "apple-push",
        5228..=5230 => "google-push",
        5353 => "mdns",
        5355 => "llmnr",
        5349 => "turns",
        5631 | 5632 => "pcanywhere",
        6112 => "battle.net",
        6566 => "sane",
        6881..=6889 => "bittorrent",
        7001 => "airplay",
        57621 => "spotify",
        8200..=8210 => "dlna",
        8801..=8810 => "zoom",
        9993 => "zerotier",
        10001 => "ubiquiti",
        19302..=19309 => "google-stun",
        27000..=27050 => "steam",
        41641 => "tailscale",
        50000..=50059 => "ms-teams",
        51820 => "wireguard",
        _ => return None,
    })
}
