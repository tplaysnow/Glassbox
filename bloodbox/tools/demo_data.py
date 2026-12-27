"""The made-up PC, once, for both programs.

    python -I demo_data.py [--rust <folder>] [--blood <folder>]

Writes `data.rs` and `space.txt` for the Rust reference and `data.blood` for Bloodbox. What moves with the clock is
not here: `lab/*.rs` and `demo/*.blood` hold the same formulas in both languages, and `dump` proves they agree.
Everything is fictional; addresses are private ones or from the documentation ranges.
"""
import argparse, pathlib, random

HERE = pathlib.Path(__file__).resolve().parent
GB, MB, KB = 1 << 30, 1 << 20, 1 << 10
UNIX = 1773325800  # Thu 2026-03-12 14:30:00 UTC: what the lab's clock starts at


# ------------------------------------------------------------------ rendering one value in either language

class Opt:
    def __init__(self, t): self.t = t


class Lst:
    def __init__(self, t): self.t = t


class Tup:
    def __init__(self, *t): self.t = t


class En:
    def __init__(self, name): self.name = name


class St:
    """A struct type. `skip`: fields that a formula fills in later. `dflt`: the Rust type has a Default."""
    def __init__(self, rust, blood, fields, dflt=True):
        self.rust, self.blood, self.fields, self.dflt = rust, blood, fields, dflt


def esc(s):
    return s.replace("\\", "\\\\").replace('"', '\\"')


def octets(ip): return [int(x) for x in ip.split(".")]


def v6bytes(ip):
    head, _, tail = ip.partition("::")
    h = [int(x, 16) for x in head.split(":") if x]
    t = [int(x, 16) for x in tail.split(":") if x]
    w = h + [0] * (8 - len(h) - len(t)) + t if "::" in ip else h
    return [b for x in w for b in (x >> 8, x & 255)]


def mac(m): return [int(x, 16) for x in m.split(":")]


def rust(t, v):
    if isinstance(t, Opt): return "None" if v is None else f"Some({rust(t.t, v)})"
    if isinstance(t, Lst): return "vec![" + ", ".join(rust(t.t, x) for x in v) + "]"
    if isinstance(t, Tup): return "(" + ", ".join(rust(a, b) for a, b in zip(t.t, v)) + ")"
    if isinstance(t, En): return f"{t.name}::{v}" if isinstance(v, str) else f'{t.name}::{v[0]}({rust("str", v[1])})'
    if isinstance(t, St):
        body = ", ".join(f"{k}: {rust(t.fields[k], v[k])}" for k in t.fields if k in v)
        left = [k for k in t.fields if k not in v]
        return f"{t.rust} {{ {body}{', ..Default::default()' if t.dflt else ''} }}" if t.dflt or not left else 1 / 0
    if t == "str": return f'"{esc(v)}".into()'
    if t == "lit": return f'"{esc(v)}"'
    if t == "bool": return "true" if v else "false"
    if t in ("f32", "f64"): return repr(float(v))
    if t == "char": return f"'{v}'"
    if t == "mac": return "[" + ", ".join(f"0x{b:02X}" for b in mac(v)) + "]"
    if t == "v4": return "Ipv4Addr::new({}, {}, {}, {})".format(*octets(v))
    if t == "v6":
        b = v6bytes(v)
        return "Ipv6Addr::new(" + ", ".join(f"0x{b[i] << 8 | b[i + 1]:x}" for i in range(0, 16, 2)) + ")"
    if t == "ip": return f"IpAddr::V6({rust('v6', v)})" if ":" in v else f"IpAddr::V4({rust('v4', v)})"
    if t == "sock":
        ip, _, port = v.rpartition(":")
        return f"SocketAddr::new({rust('ip', ip.strip('[]'))}, {port})"
    return str(v)


def blood(t, v):
    if isinstance(t, Opt): return ".None" if v is None else f".Some({blood(t.t, v)})"
    if isinstance(t, Lst): return "[" + ", ".join(blood(t.t, x) for x in v) + "]"
    if isinstance(t, Tup): return "(" + ", ".join(blood(a, b) for a, b in zip(t.t, v)) + ")"
    if isinstance(t, En): return f".{v}" if isinstance(v, str) else f'.{v[0]}({blood("str", v[1])})'
    if isinstance(t, St): return f"{t.blood} {{ " + ", ".join(f"{k}: {blood(t.fields[k], v[k])}" for k in t.fields if k in v) + " }"
    if t in ("str", "lit"): return '"' + esc(v).replace("$", "$$") + '"'
    if t == "bool": return "true" if v else "false"
    if t in ("f32", "f64"): return repr(float(v))
    if t == "char": return str(ord(v))
    if t == "mac": return "[" + ", ".join(f"0x{b:02X}" for b in mac(v)) + "]"
    if t == "v4": return "v4({}, {}, {}, {})".format(*octets(v))
    if t == "v6": return "std.sys.Ipv6Addr.from_octets([" + ", ".join(str(b) for b in v6bytes(v)) + "])"
    if t == "ip": return f".V6({blood('v6', v)})" if ":" in v else f".V4({blood('v4', v)})"
    if t == "sock":
        ip, _, port = v.rpartition(":")
        return f"std.sys.SocketAddr.from_ip({blood('ip', ip.strip('[]'))}, {port})"
    return str(v)


# ------------------------------------------------------------------ processes

SEED = St("Seed", "Seed", dict(pid="u32", ppid=Opt("u32"), name="lit", exe=Opt("lit"), cmd="lit", user=Opt("lit"), cpu="f64", swing="f64",
                               mem="u64", grow="u64", read="f64", write="f64", age="u64", spent="u64", every="u32", icon="u32"), dflt=False)
SYS, LS, NS, ME = "SYSTEM", "LOCAL SERVICE", "NETWORK SERVICE", "alex"
S32 = "C:\\Windows\\System32\\"
PF, PF86, LAD = "C:\\Program Files\\", "C:\\Program Files (x86)\\", "C:\\Users\\alex\\AppData\\Local\\"
UP = 3 * 86400 + 4 * 3600 + 17 * 60  # up this long when the lab starts


def procs():
    out = []

    def p(pid, ppid, name, exe, user, cpu, swing, mem, grow=0, read=0, write=0, age=UP - 40, spent=60, every=0, icon=0, args=""):
        path = None if exe is None else exe + name
        cmd = "" if path is None else (f'"{path}"' if " " in path else path) + (" " + args if args else "")
        out.append(dict(pid=pid, ppid=ppid, name=name, exe=path, cmd=cmd, user=user, cpu=cpu, swing=swing, mem=int(mem * 1024) << 10, grow=int(grow * 1024) << 10,
                        read=read * KB, write=write * KB, age=age, spent=spent * 1000, every=every, icon=icon))

    p(4, None, "System", None, SYS, 0.42, 0.25, 0.1, 0, 180, 420, UP, 9120)
    p(148, 4, "Registry", None, SYS, 0.0, 0.0, 84.2, 2, 0, 0, UP + 3, 41)
    p(620, 4, "smss.exe", S32, SYS, 0, 0, 1.1, age=UP)
    p(884, 868, "csrss.exe", S32, SYS, 0.05, 0.04, 6.3, age=UP - 6, spent=212)
    p(976, 868, "wininit.exe", S32, SYS, 0, 0, 7.4, age=UP - 6, spent=1)
    p(1048, 976, "services.exe", S32, SYS, 0.08, 0.06, 12.6, age=UP - 6, spent=388)
    p(1072, 976, "lsass.exe", S32, SYS, 0.03, 0.03, 26.8, age=UP - 6, spent=240, icon=12)
    p(1188, 1048, "svchost.exe", S32, SYS, 0.11, 0.1, 38.4, 1, age=UP - 7, spent=690, icon=12, args="-k DcomLaunch -p")
    p(1252, 1048, "svchost.exe", S32, NS, 0.06, 0.05, 19.7, age=UP - 7, spent=310, icon=12, args="-k RPCSS -p")
    p(1420, 1048, "svchost.exe", S32, LS, 0.02, 0.02, 14.9, age=UP - 8, spent=120, icon=12, args="-k LocalServiceNetworkRestricted -p")
    p(1512, 1364, "dwm.exe", S32, "DWM-1", 1.35, 0.9, 214.0, 12, age=UP - 8, spent=7420, icon=12)
    p(1688, 1048, "svchost.exe", S32, SYS, 0.09, 0.08, 61.2, 3, 12, 30, UP - 9, 840, icon=12, args="-k netsvcs -p")
    p(1904, 1048, "svchost.exe", S32, LS, 0.0, 0.0, 9.8, age=UP - 9, spent=33, icon=12, args="-k LocalService -p")
    p(2116, 1048, "spoolsv.exe", S32, SYS, 0, 0, 17.3, age=UP - 12, spent=9, icon=12)
    p(2284, 1048, "MsMpEng.exe", "C:\\ProgramData\\Microsoft\\Windows Defender\\Platform\\4.18\\", SYS, 0.85, 1.1, 286.5, 22, 640, 110, UP - 12, 5230, icon=13)
    p(2460, 1048, "SearchIndexer.exe", S32, SYS, 0.22, 0.4, 74.8, 6, 210, 160, UP - 30, 910, icon=14, args="/Embedding")
    p(2604, 1048, "WmiPrvSE.exe", S32 + "wbem\\", NS, 0.14, 0.3, 22.4, 1, age=UP - 44, spent=402, icon=12)
    p(2792, 1048, "vaultsync.exe", PF + "Harbor Backup\\", SYS, 0.31, 0.5, 58.1, 4, 90, 2400, UP - 20, 1710, icon=15, args="--service")
    p(3016, 1048, "nightingaled.exe", PF + "Nightingale DB\\bin\\", NS, 0.44, 0.3, 412.7, 9, 320, 510, UP - 21, 2960, icon=16, args='-D "C:\\ProgramData\\Nightingale\\data"')
    p(3148, 3016, "nightingaled.exe", PF + "Nightingale DB\\bin\\", NS, 0.12, 0.1, 96.3, 5, 40, 85, UP - 23, 640, icon=16, args="--checkpointer")
    p(3152, 3016, "nightingaled.exe", PF + "Nightingale DB\\bin\\", NS, 0.07, 0.07, 44.0, 2, 10, 60, UP - 23, 420, icon=16, args="--writer")
    p(3388, 1048, "audiodg.exe", S32, LS, 0.38, 0.12, 24.6, age=9400, spent=88, icon=12)
    p(4276, 1364, "winlogon.exe", S32, SYS, 0, 0, 11.2, age=UP - 8, spent=2, icon=12)
    p(4920, 4880, "explorer.exe", "C:\\Windows\\", ME, 0.52, 0.6, 268.4, 14, 60, 22, UP - 95, 3120, icon=1)
    p(5104, 1188, "StartMenuExperienceHost.exe", "C:\\Windows\\SystemApps\\StartMenu\\", ME, 0.0, 0.0, 88.6, age=UP - 97, spent=24, icon=12)
    p(5236, 1188, "SearchHost.exe", "C:\\Windows\\SystemApps\\Search\\", ME, 0.0, 0.0, 142.9, age=UP - 97, spent=61, icon=14)
    p(5480, 1188, "RuntimeBroker.exe", S32, ME, 0.01, 0.01, 31.5, age=UP - 98, spent=18, icon=12, args="-Embedding")
    p(5612, 1048, "sihost.exe", S32, ME, 0.02, 0.02, 33.2, age=UP - 96, spent=29, icon=12)
    p(5760, 5612, "ctfmon.exe", S32, ME, 0.03, 0.04, 18.8, age=UP - 96, spent=47, icon=12)
    p(6120, 4920, "Slate Notes.exe", LAD + "Programs\\Slate Notes\\", ME, 0.24, 0.2, 318.2, 12, 8, 14, 21400, 386, icon=2)
    p(6148, 6120, "Slate Notes.exe", LAD + "Programs\\Slate Notes\\", ME, 0.18, 0.2, 204.7, 8, 0, 0, 21398, 240, icon=2, args="--type=renderer")
    p(6172, 6120, "Slate Notes.exe", LAD + "Programs\\Slate Notes\\", ME, 0.06, 0.05, 92.1, 3, 0, 0, 21398, 77, icon=2, args="--type=gpu-process")
    p(6804, 4920, "Kestrel.exe", PF + "Kestrel Browser\\", ME, 1.9, 1.3, 486.3, 24, 240, 620, 17820, 2210, icon=3)
    p(6832, 6804, "Kestrel.exe", PF + "Kestrel Browser\\", ME, 0.72, 0.6, 338.8, 18, 20, 60, 17818, 1190, icon=3, args="--type=gpu-process")
    p(6856, 6804, "Kestrel.exe", PF + "Kestrel Browser\\", ME, 0.41, 0.4, 78.4, 4, 160, 310, 17818, 540, icon=3, args="--type=utility --service=network")
    p(6980, 6804, "Kestrel.exe", PF + "Kestrel Browser\\", ME, 2.6, 2.4, 742.5, 60, 0, 0, 5410, 980, icon=3, args="--type=renderer --tab=1")
    p(7004, 6804, "Kestrel.exe", PF + "Kestrel Browser\\", ME, 0.33, 0.6, 412.0, 20, 0, 0, 5400, 260, icon=3, args="--type=renderer --tab=2")
    p(7032, 6804, "Kestrel.exe", PF + "Kestrel Browser\\", ME, 0.05, 0.1, 188.6, 6, 0, 0, 3300, 44, icon=3, args="--type=renderer --tab=3")
    p(7056, 6804, "Kestrel.exe", PF + "Kestrel Browser\\", ME, 0.0, 0.0, 131.9, 0, 0, 0, 3290, 21, icon=3, args="--type=renderer --tab=4")
    p(7788, 4920, "glassbox.exe", PF + "Glassbox\\", ME, 0.08, 0.04, 96.8, 1, 0, 0, 240, 4, icon=11)
    p(8216, 4920, "Quill Code.exe", PF + "Quill Code\\", ME, 0.96, 0.9, 402.6, 16, 45, 90, 12880, 1420, icon=4)
    p(8244, 8216, "Quill Code.exe", PF + "Quill Code\\", ME, 1.24, 1.6, 618.4, 30, 210, 60, 12878, 1830, icon=4, args="--type=extension-host")
    p(8292, 8216, "Quill Code.exe", PF + "Quill Code\\", ME, 0.31, 0.3, 224.9, 8, 0, 0, 12878, 410, icon=4, args="--type=renderer")
    p(9544, 8216, "pwsh.exe", PF + "PowerShell\\7\\", ME, 0.02, 0.03, 88.2, 1, 0, 0, 12600, 12, icon=5, args="-NoLogo")
    p(9832, 9544, "node.exe", PF + "nodejs\\", ME, 4.17, 0.25, 1433.6, 36, 30, 220, 1260, 1310, icon=6, args="server.js --port 5173")
    p(9860, 9832, "esbuild.exe", "C:\\Users\\alex\\Projects\\lantern\\node_modules\\esbuild\\bin\\", ME, 0.0, 1.8, 64.3, 9, 0, 340, 1258, 92, icon=7, args="--service=0.24 --ping")
    p(9908, 9544, "git.exe", PF + "Git\\cmd\\", ME, 0.6, 0.8, 12.7, 2, 900, 40, 3, 1, every=7, icon=7, args="status --porcelain")
    p(10412, 4920, "Murmur.exe", LAD + "Murmur\\app\\", ME, 0.38, 0.5, 296.0, 10, 6, 18, 20150, 720, icon=8)
    p(10440, 10412, "Murmur.exe", LAD + "Murmur\\app\\", ME, 0.52, 0.5, 361.7, 14, 0, 0, 20148, 910, icon=8, args="--type=renderer")
    p(11308, 4920, "Tempo Player.exe", PF + "Tempo Player\\", ME, 0.64, 0.3, 188.4, 6, 380, 4, 7300, 330, icon=9)
    p(11720, 4920, "steamwheel.exe", PF86 + "Steamwheel\\", ME, 0.21, 0.3, 164.5, 5, 0, 12, UP - 140, 1480, icon=10)
    p(11764, 11720, "steamwheelhelper.exe", PF86 + "Steamwheel\\bin\\", ME, 0.12, 0.2, 302.3, 9, 0, 0, UP - 142, 770, icon=10)
    p(14220, 11720, "Aurora Drift.exe", PF86 + "Steamwheel\\games\\Aurora Drift\\", ME, 9.4, 4.2, 3891.2, 120, 5200, 160, 2930, 4120, icon=0, args="-windowed -dx12")
    p(14388, 14220, "CrashReporter.exe", PF86 + "Steamwheel\\games\\Aurora Drift\\", ME, 0, 0, 21.4, age=2928, spent=1)
    p(15012, 4920, "Harbor Tray.exe", PF + "Harbor Backup\\", ME, 0.02, 0.03, 42.2, age=UP - 150, spent=66, icon=15)
    p(15520, 1048, "backgroundTaskHost.exe", S32, ME, 0.3, 0.5, 26.1, 1, 70, 10, 2, 1, every=11, icon=12)
    p(16084, 9544, "claude.exe", LAD + "Programs\\claude\\", ME, 0.7, 1.0, 236.8, 12, 25, 40, 2600, 160, icon=17)
    p(16400, 1188, "dllhost.exe", S32, ME, 0.0, 0.02, 13.6, age=880, spent=2, icon=12, args="/Processid:{7A1C}")
    p(17208, 4920, "7zFM.exe", PF + "7-Zip\\", ME, 0.0, 0.0, 19.9, age=640, spent=1, icon=18)
    p(18244, 1048, "vmmemPond", None, "pond", 0.9, 1.2, 2048.0, 40, 0, 0, 30600, 2210)
    return out


# ------------------------------------------------------------------ network

ADAPTER = St("Adapter", "net.Adapter", dict(
    index="u32", luid="u64", name="str", description="str", kind=En("LinkKind"), up="bool", hardware="bool", mac=Opt("mac"), ipv4=Lst(Tup("v4", "u8")),
    ipv6=Lst(Tup("v6", "u8")), gateways=Lst("ip"), dns=Lst("ip"), dns_suffix="str", dhcp="bool", dhcp_server=Opt("v4"), lease_obtained=Opt("u64"),
    lease_expires=Opt("u64"), mtu="u32", link_rx_bps="u64", link_tx_bps="u64", rx_bytes="u64", tx_bytes="u64", metric="u32"))


def adapters():
    G = 10**9
    base = dict(luid=0, ipv4=[], ipv6=[], gateways=[], dns=[], dns_suffix="", dhcp=False, dhcp_server=None, lease_obtained=None, lease_expires=None, mtu=1500,
                link_rx_bps=0, link_tx_bps=0, rx_bytes=0, tx_bytes=0, metric=0, mac=None, hardware=False, up=True)

    def a(**k): return {**base, **k}
    return [
        a(index=9, luid=1688849860263936, name="Ethernet", description="Tideline 2.5G Ethernet Controller", kind="Ethernet", hardware=True, mac="02:1A:4B:7C:20:0A",
          ipv4=[("192.168.1.20", 24)], ipv6=[("fd12:3456:789a:1::14", 64), ("fe80::1a:4bff:fe7c:200a", 64)], gateways=["192.168.1.1"], dns=["192.168.1.1", "192.0.2.53"],
          dns_suffix="lan", dhcp=True, dhcp_server="192.168.1.1", lease_obtained=UNIX - 31500, lease_expires=UNIX + 54900, link_rx_bps=5 * G // 2, link_tx_bps=5 * G // 2,
          rx_bytes=187 * GB + 412 * MB, tx_bytes=23 * GB + 90 * MB, metric=25),
        a(index=14, luid=19985273102270464, name="Wi-Fi", description="Skylark Wi-Fi 6E 160MHz", kind="WiFi", hardware=True, mac="02:1A:4B:7C:20:0B", ipv4=[("192.168.1.21", 24)],
          ipv6=[("fe80::1a:4bff:fe7c:200b", 64)], gateways=["192.168.1.1"], dns=["192.168.1.1"], dns_suffix="lan", dhcp=True, dhcp_server="192.168.1.1", lease_obtained=UNIX - 7200,
          lease_expires=UNIX + 79200, link_rx_bps=2402 * 10**6, link_tx_bps=1921 * 10**6, rx_bytes=3 * GB, tx_bytes=640 * MB, metric=50),
        a(index=21, name="Pond VPN", description="Pond Secure Tunnel", kind="Vpn", ipv4=[("10.77.0.6", 24)], dns=["10.77.0.1"], mtu=1420, link_rx_bps=G, link_tx_bps=G, rx_bytes=812 * MB,
          tx_bytes=96 * MB, metric=5),
        a(index=33, name="vEthernet (Pond Switch)", description="Pond Virtual Ethernet Adapter", kind="Virtual", mac="02:15:5D:00:41:01", ipv4=[("172.24.16.1", 20)], mtu=1500, link_rx_bps=10 * G,
          link_tx_bps=10 * G, rx_bytes=41 * MB, tx_bytes=73 * MB, metric=5000),
        a(index=12, name="Ethernet 2", description="Tideline 1G Ethernet Controller", kind="Ethernet", hardware=True, up=False, mac="02:1A:4B:7C:20:0C", dhcp=True, metric=5),
        a(index=18, name="Bluetooth Network Connection", description="Bluetooth Device (Personal Area Network)", kind="Bluetooth", hardware=True, up=False, mac="02:1A:4B:7C:20:0F", dhcp=True, metric=65),
        a(index=1, name="Loopback Pseudo-Interface 1", description="Software Loopback Interface 1", kind="Loopback", ipv4=[("127.0.0.1", 8)], ipv6=[("::1", 128)], mtu=65535, metric=75),
    ]


WIFI = St("WifiStatus", "net.WifiStatus", dict(interface="str", connected="bool", ssid=Opt("str"), bssid=Opt("mac"), signal="u8", rssi=Opt("i32"), channel=Opt("u32"), band_ghz=Opt("f32"),
                                               phy="str", security="str", rx_mbps=Opt("f32"), tx_mbps=Opt("f32"), note=Opt("str")))
WIFI_NOW = dict(interface="Skylark Wi-Fi 6E 160MHz", connected=True, ssid="Maple House", bssid="02:50:F1:00:00:15", signal=88, rssi=-51, channel=37, band_ghz=6.0, phy="Wi\u2011Fi 6E (802.11ax)",
                security="WPA3\u2011Personal", rx_mbps=2402.0, tx_mbps=1921.0, note=None)
WNET = St("WifiNetwork", "net.WifiNetwork", dict(ssid="str", bssid="mac", rssi="i32", signal="u8", channel="u32", band_ghz="f32", security="str", connected="bool"))


def wifi_networks():
    rows = [("Maple House", "02:50:F1:00:00:15", -51, 88, 37, 6.0, "WPA3\u2011Personal", True), ("Maple House", "02:50:F1:00:00:14", -55, 82, 44, 5.0, "WPA2\u2011Personal", False),
            ("Maple House", "02:50:F1:00:00:13", -49, 92, 6, 2.4, "WPA2\u2011Personal", False), ("Maple Guests", "02:50:F1:00:00:16", -50, 90, 6, 2.4, "Open", False),
            ("Lighthouse 5G", "02:7B:22:41:9C:01", -67, 62, 100, 5.0, "WPA2\u2011Personal", False), ("Lighthouse", "02:7B:22:41:9C:00", -63, 70, 1, 2.4, "WPA2\u2011Personal", False),
            ("", "02:7B:22:41:9C:02", -68, 58, 100, 5.0, "WPA2\u2011Personal", False), ("Finch Printer Setup", "02:4E:11:7A:03:90", -72, 50, 11, 2.4, "Open", False),
            ("Cafe Juniper", "02:91:0C:55:12:77", -79, 38, 149, 5.0, "Open", False), ("Second Floor Flat", "02:64:8D:2B:70:31", -81, 34, 11, 2.4, "WPA2\u2011Personal", False),
            ("Orchard-Mesh", "02:A8:40:16:EE:05", -84, 28, 36, 5.0, "WPA3\u2011Personal", False), ("workshop", "02:C1:9A:08:44:D2", -88, 20, 1, 2.4, "WEP", False)]
    return [dict(zip(WNET.fields, r)) for r in rows]


PORT = St("OpenPort", "net.OpenPort", dict(port="u16", service="lit", banner=Opt("str")), dflt=False)
UPNP = St("UpnpInfo", "net.UpnpInfo", dict(friendly_name=Opt("str"), manufacturer=Opt("str"), model=Opt("str"), device_type=Opt("str")))
DEVICE = St("Device", "net.Device", dict(
    key="str", ip="v4", mac=Opt("mac"), vendor=Opt("lit"), randomized_mac="bool", hostname=Opt("str"), mdns=Opt("str"), netbios=Opt("str"), upnp=Opt(UPNP), services=Lst("str"),
    custom_name=Opt("str"), remembered=Opt("str"), kind=En("DeviceKind"), is_gateway="bool", is_self="bool", online="bool", rtt_ms=Opt("f32"), ttl=Opt("u8"), os_hint=Opt("lit"),
    first_seen="u64", last_seen="u64", is_new="bool", ports=Lst(PORT)))
DAY = 86400


def devices():
    out = []

    def d(host, m, kind, vendor, rtt=2.0, days=200, host_name=None, mdns=None, netbios=None, upnp=None, services=(), custom=None, remembered=None, ttl=64, os=None, ports=(), online=True,
          seen=0, new=False, gw=False, me=False):
        m2 = m.lower() if m else None
        random_mac = bool(m) and bool(mac(m)[0] & 2) and vendor is None
        out.append(dict(key=m2 or f"ip:192.168.1.{host}", ip=f"192.168.1.{host}", mac=m, vendor=vendor, randomized_mac=random_mac, hostname=host_name, mdns=mdns, netbios=netbios,
                        upnp=None if upnp is None else dict(zip(UPNP.fields, upnp)), services=list(services), custom_name=custom, remembered=remembered, kind=kind, is_gateway=gw, is_self=me,
                        online=online, rtt_ms=rtt if online else None, ttl=ttl if online else None, os_hint=os, first_seen=UNIX - days * DAY - host * 977, last_seen=UNIX - seen,
                        is_new=new, ports=[dict(port=a, service=b, banner=c) for a, b, c in ports]))

    d(1, "00:50:F1:00:00:01", "Router", "Tideline", 0.7, 611, "gateway.lan", None, None, ("Maple House", "Tideline Networks", "TL-BE800", "urn:schemas-upnp-org:device:InternetGatewayDevice:1"),
      ["urn:schemas-upnp-org:device:InternetGatewayDevice:1"], ttl=64, os="Network device", ports=[(53, "dns", None), (80, "http", "TL-Web 4.2"), (443, "https", None)], gw=True)
    d(20, "02:1A:4B:7C:20:0A", "ThisPc", "Tideline", 0.1, 611, "LARKSPUR", None, "LARKSPUR", ttl=128, os="Windows", ports=[(445, "smb", None), (5173, "http-alt", None)], me=True)
    d(12, "00:11:32:4A:9E:12", "Nas", "Synthesia", 0.6, 540, "attic-nas.lan", "Attic NAS.local", "ATTIC-NAS", ("Attic NAS", "Synthesia Inc.", "DS-920", "urn:schemas-upnp-org:device:MediaServer:1"),
      ["_smb._tcp", "_http._tcp", "_afpovertcp._tcp"], custom="Attic NAS", os="Linux / Unix",
      ports=[(22, "ssh", "SSH-2.0-OpenSSH_9.6"), (80, "http", "nginx"), (445, "smb", None), (5000, "http-alt", "nginx"), (5001, "https-alt", None)])
    d(23, "3C:22:FB:10:44:A1", "Computer", "Pomelo", 3.4, 320, "juniper-book.lan", "Juniper\u2019s Book.local", None, None, ["_airplay._tcp", "_companion-link._tcp", "_ssh._tcp"], os="Apple",
      ports=[(22, "ssh", "SSH-2.0-OpenSSH_9.8"), (7000, "airplay", None)])
    d(31, "DA:41:77:0C:3E:52", "Phone", None, 41.0, 95, None, "Alex-Phone.local", None, None, ["_companion-link._tcp"], ttl=64, os="Apple", ports=[(62078, "iphone-sync", None)])
    d(32, "9E:08:5B:61:F2:17", "Phone", None, 58.2, 41, "pixelthing-8.lan", ttl=64, os="Linux / Unix")
    d(35, "F2:9C:14:AA:07:3D", "Tablet", None, 27.5, 230, None, "Reading Tablet.local", None, None, ["_companion-link._tcp"], os="Apple", online=False, seen=5 * 3600)
    d(40, "CC:B8:A8:3F:55:20", "Tv", "Panorama", 5.2, 402, "livingroom-tv.lan", "Living Room TV.local", None,
      ("Living Room TV", "Panorama Electronics", "OLED-55C", "urn:schemas-upnp-org:device:MediaRenderer:1"), ["_airplay._tcp", "_googlecast._tcp"], os="Linux / Unix",
      ports=[(3000, "http-alt", None), (8008, "http-alt", None), (8009, "castv2", None)])
    d(41, "6C:AD:F8:91:22:0E", "Tv", "Beacon", 4.4, 300, None, "Bedroom Stick.local", None, None, ["_googlecast._tcp"], ports=[(8008, "http-alt", None), (8009, "castv2", None)])
    d(44, "48:A6:B8:70:1D:C3", "Speaker", "Sonnet", 6.1, 388, None, None, None, ("Kitchen Speaker", "Sonnet Audio", "One SL", "urn:schemas-upnp-org:device:ZonePlayer:1"),
      ["urn:schemas-upnp-org:device:ZonePlayer:1"], os="Linux / Unix", ports=[(1400, "sonos", "Linux UPnP/1.0 Sonnet/80.1"), (1443, "https-alt", None)])
    d(45, "48:A6:B8:70:1D:D9", "Speaker", "Sonnet", 7.8, 388, None, None, None, ("Study Speaker", "Sonnet Audio", "One SL", "urn:schemas-upnp-org:device:ZonePlayer:1"),
      ["urn:schemas-upnp-org:device:ZonePlayer:1"], os="Linux / Unix", ports=[(1400, "sonos", "Linux UPnP/1.0 Sonnet/80.1")])
    d(50, "30:CD:A7:12:6B:84", "Printer", "Finch", 9.7, 510, "FINCH126B84.lan", "Finch LaserPro M4.local", "FINCH126B84", None, ["_ipp._tcp", "_printer._tcp", "_pdl-datastream._tcp"], os="Network device",
      ports=[(80, "http", "FinchHTTP/1.1"), (631, "ipp", None), (9100, "jetdirect", None)])
    d(60, "9C:8E:CD:05:71:3A", "Camera", "Osprey", 12.4, 150, "porch-cam.lan", None, None, ("Porch Camera", "Osprey Vision", "C225", "urn:schemas-upnp-org:device:Basic:1"),
      ["urn:schemas-upnp-org:device:Basic:1"], custom="Porch camera", ports=[(80, "http", None), (554, "rtsp", "RTSP/1.0 200 OK")])
    d(61, "9C:8E:CD:05:71:9F", "Camera", "Osprey", 14.9, 150, "garage-cam.lan", online=False, seen=2 * DAY, remembered="Garage Camera")
    d(66, "7C:BB:8A:44:D0:16", "Console", "Nimbus", 3.9, 260, "nimbus-deck.lan", None, None, None, [], ttl=64)
    d(70, "B4:E6:2D:19:80:A0", "Iot", "Espresso Systems", 22.0, 420, "esp-19-80-a0.lan", custom="Hallway lamp", ttl=255, os="Network device", ports=[(80, "http", None)])
    d(71, "B4:E6:2D:19:80:B7", "Iot", "Espresso Systems", 24.6, 420, "esp-19-80-b7.lan", custom="Desk lamp", ttl=255, os="Network device", ports=[(80, "http", None)])
    d(72, "00:17:88:6A:31:04", "Iot", "Lumen", 2.6, 505, None, "Lumen Bridge.local", None, ("Lumen Bridge", "Lumen Lighting", "BSB002", "urn:schemas-upnp-org:device:Basic:1"), ["_hue._tcp"],
      os="Linux / Unix", ports=[(80, "http", "nginx"), (443, "https", None)])
    d(73, "18:B4:30:C7:5E:21", "Iot", "Nestling", 35.7, 377, None, None, None, None, [], remembered="Thermostat")
    d(80, "AC:15:A2:0E:77:41", "Router", "Tideline", 1.4, 288, "upstairs-ap.lan", None, None, ("Upstairs Access Point", "Tideline Networks", "EAP-670", "urn:schemas-upnp-org:device:WFADevice:1"), [],
      os="Network device", ports=[(22, "ssh", "SSH-2.0-dropbear"), (80, "http", None), (443, "https", None)])
    d(101, "D8:3A:DD:52:0B:66", "Computer", "Brambleberry", 0.9, 77, "bramble.lan", "bramble.local", None, None, ["_ssh._tcp", "_http._tcp"], os="Linux / Unix",
      ports=[(22, "ssh", "SSH-2.0-OpenSSH_9.2p1"), (80, "http", "lighttpd/1.4"), (8123, "home-assistant", None)])
    d(118, "46:3B:E0:97:15:AC", "Unknown", None, 71.3, 0, None, ttl=64, new=True)
    d(124, "58:EF:68:21:9A:0D", "Unknown", "Quayside", 18.2, 12, None)
    d(130, None, "Unknown", None, None, 60, None, online=False, seen=9 * DAY)
    d(142, "2C:F0:5D:77:31:88", "Computer", "Mossy", 1.8, 33, "den-pc.lan", None, "DEN-PC", None, [], ttl=128, os="Windows", ports=[(135, "msrpc", None), (445, "smb", None), (3389, "rdp", None)])
    # Turns up only in a scan that is started by hand.
    d(150, "EE:4D:20:18:CB:73", "Phone", None, 49.0, 0, None, "Juniper-Phone.local", None, None, ["_companion-link._tcp"], os="Apple", new=True)
    return out


CONN = St("Conn", "net.Conn", dict(proto=En("Proto"), local="sock", remote=Opt("sock"), state=Opt(En("TcpState")), pid="u32", scope=En("Scope"), remote_host=Opt("str")), dflt=False)
CROW = St("ConnSeed", "ConnSeed", dict(every="u32", phase="u32", conn=CONN), dflt=False)


def conns():
    out = []
    ME4, ME6 = "192.168.1.20", "[fd12:3456:789a:1::14]"

    def c(proto, local, remote, state, pid, scope, host=None, every=0, phase=0):
        out.append(dict(every=every, phase=phase, conn=dict(proto=proto, local=local, remote=remote, state=state, pid=pid, scope=scope, remote_host=host)))

    for port, pid in [(135, 1252), (445, 4), (5432, 3016), (7680, 1688), (49664, 1072), (49665, 976), (49666, 1688), (49668, 1048)]:
        c("Tcp", f"0.0.0.0:{port}", None, "Listen", pid, "Any")
    c("Tcp", "[::]:135", None, "Listen", 1252, "Any")
    c("Tcp", "[::]:445", None, "Listen", 4, "Any")
    c("Tcp", "127.0.0.1:5173", None, "Listen", 9832, "Loopback")
    c("Tcp", "127.0.0.1:42814", None, "Listen", 7788, "Loopback")
    c("Tcp", "192.168.1.20:139", None, "Listen", 4, "Lan")
    c("Tcp", "127.0.0.1:52011", "127.0.0.1:5173", "Established", 6804, "Loopback")
    c("Tcp", "127.0.0.1:5173", "127.0.0.1:52011", "Established", 9832, "Loopback")
    c("Tcp", "127.0.0.1:52040", "127.0.0.1:5432", "Established", 9832, "Loopback")
    c("Tcp", "127.0.0.1:5432", "127.0.0.1:52040", "Established", 3016, "Loopback")
    c("Tcp", f"{ME4}:50112", "192.168.1.12:445", "Established", 4, "Lan", "attic-nas.lan")
    c("Tcp", f"{ME4}:50220", "192.168.1.12:5001", "Established", 2792, "Lan", "attic-nas.lan")
    c("Tcp", f"{ME4}:50318", "192.168.1.40:8009", "Established", 6804, "Lan", "livingroom-tv.lan")
    c("Tcp", f"{ME4}:50771", "192.168.1.101:22", "Established", 9544, "Lan", "bramble.lan")
    port = 51200
    for i, (host, ip, pid) in enumerate([
            ("cdn-3.kestrel.example", "203.0.113.10", 6856), ("cdn-7.kestrel.example", "203.0.113.17", 6856), ("sync.kestrel.example", "203.0.113.80", 6856), ("news.lantern.example", "198.51.100.24", 6856),
            ("images.lantern.example", "198.51.100.25", 6856), ("video.lantern.example", "198.51.100.40", 6856), ("video.lantern.example", "198.51.100.41", 6856), ("maps.meadow.example", "192.0.2.77", 6856),
            ("gateway.murmur.example", "203.0.113.140", 10412), ("voice-eu2.murmur.example", "203.0.113.152", 10412), ("media.murmur.example", "203.0.113.160", 10412),
            ("sync.slatenotes.example", "198.51.100.90", 6120), ("stream-12.tempo.example", "198.51.100.133", 11308), ("api.tempo.example", "198.51.100.130", 11308),
            ("cm3.steamwheel.example", "192.0.2.201", 11720), ("match-9.auroradrift.example", "192.0.2.214", 14220), ("telemetry.auroradrift.example", "192.0.2.220", 14220),
            ("api.claude.example", "203.0.113.200", 16084), ("updates.quillcode.example", "198.51.100.180", 8244), ("registry.packages.example", "198.51.100.201", 9832),
            ("backup.harbor.example", "203.0.113.230", 2792), (None, "192.0.2.9", 1688), (None, "203.0.113.99", 6856)]):
        port += 7 + i % 5 * 13
        c("Tcp", f"{ME4}:{port}", f"{ip}:443", "Established", pid, "Internet", host)
    c("Tcp", f"{ME6}:51990", "[2001:db8:40::5a]:443", "Established", 6856, "Internet", "v6.kestrel.example")
    c("Tcp", f"{ME6}:52016", "[2001:db8:90:2::11]:443", "Established", 10412, "Internet", "v6.murmur.example")
    # These come and go, so rows appear, move and leave.
    c("Tcp", f"{ME4}:52300", "198.51.100.24:443", "SynSent", 6856, "Internet", "news.lantern.example", 5, 0)
    c("Tcp", f"{ME4}:52301", "198.51.100.61:443", "Established", 6856, "Internet", "ads.lantern.example", 6, 2)
    c("Tcp", f"{ME4}:52302", "198.51.100.62:80", "TimeWait", 0, "Internet", "fonts.lantern.example", 7, 3)
    c("Tcp", f"{ME4}:52303", "203.0.113.140:443", "CloseWait", 10412, "Internet", "gateway.murmur.example", 9, 4)
    c("Tcp", f"{ME4}:52304", "192.0.2.77:443", "FinWait2", 6856, "Internet", "maps.meadow.example", 8, 1)
    c("Tcp", f"{ME4}:52290", "203.0.113.17:443", "TimeWait", 0, "Internet", "cdn-7.kestrel.example")
    for ip, port, pid, scope in [("0.0.0.0", 123, 1420, "Any"), ("0.0.0.0", 500, 1688, "Any"), ("0.0.0.0", 5353, 1420, "Any"), ("0.0.0.0", 5353, 6804, "Any"), ("0.0.0.0", 5355, 1420, "Any"),
                                 (ME4, 137, 4, "Lan"), (ME4, 138, 4, "Lan"), (ME4, 1900, 1904, "Lan"), ("127.0.0.1", 1900, 1904, "Loopback"), ("0.0.0.0", 51820, 1688, "Any"), ("0.0.0.0", 61044, 10412, "Any"),
                                 ("0.0.0.0", 27036, 11720, "Any"), ("0.0.0.0", 60201, 14220, "Any"), ("[::]", 5353, 1420, "Any"), ("[::1]", 1900, 1904, "Loopback")]:
        c("Udp", f"{ip}:{port}", None, None, pid, scope)
    return out


# ------------------------------------------------------------------ storage

VOLUME = St("Volume", "storage.Volume", dict(letter=Opt("char"), root="str", guid_path="str", label="str", fs="str", kind=En("DriveKind"), total="u64", free="u64", cluster="u32", serial="u32",
                                             read_only="bool", compressed="bool", is_system="bool", has_pagefile="bool", disks=Lst("u32")))


def volumes():
    def v(letter, label, fs, kind, total, free, disks, n, cluster=4096, **k):
        guid = f"{{{n:08x}-0000-4000-8000-0000000000{n:02x}}}"
        r = dict(letter=letter, root=f"{letter}:\\" if letter else f"\\\\?\\Volume{guid}\\", guid_path=f"\\\\?\\Volume{guid}\\", label=label, fs=fs, kind=kind, total=total, free=free, cluster=cluster,
                 serial=0x5A10C000 + n, read_only=False, compressed=False, is_system=False, has_pagefile=False, disks=disks)
        return {**r, **k}
    return [
        v("C", "Windows", "NTFS", "Fixed", 1999 * 10**9, 1999 * 10**9 - SPACE_TOTAL - 38 * GB, [0], 1, is_system=True, has_pagefile=True),
        v("G", "Games", "NTFS", "Fixed", 3999 * 10**9, 412 * GB, [1], 2),
        v("M", "Media", "NTFS", "Fixed", 7999 * 10**9, 296 * GB, [2], 3),
        v("S", "Scratch", "ReFS", "Fixed", 499 * 10**9, 371 * GB, [3], 4, cluster=65536),
        v("U", "CAMERA", "exFAT", "Removable", 127 * 10**9, 88 * GB, [4], 5, cluster=131072),
        v("X", "Install", "UDF", "Optical", 4700 * 10**6, 0, [], 6, cluster=2048, read_only=True),
        v("Z", "Attic NAS", "NTFS", "Network", 15998 * 10**9, 5210 * GB, [], 7),
    ]


PART = St("Partition", "storage.Partition", dict(number="u32", offset="u64", length="u64", kind=En("PartKind"), letter=Opt("char"), label="str"))
HEALTH = St("Health", "storage.Health", dict(status=En("HealthStatus"), wear_percent=Opt("u8"), available_spare=Opt("u8"), power_on_hours=Opt("u64"), power_cycles=Opt("u64"),
                                             unsafe_shutdowns=Opt("u64"), media_errors=Opt("u64"), data_read=Opt("u64"), data_written=Opt("u64"), needs_admin="bool", unread="bool", note=Opt("str")))
DISK = St("Disk", "storage.Disk", dict(number="u32", model="str", serial="str", firmware="str", bus=En("Bus"), media=En("Media"), size="u64", removable="bool", trim=Opt("bool"),
                                       style=En("PartStyle"), partitions=Lst(PART), temperature_c=Opt("f32"), temperature_warn_c=Opt("f32"), health=HEALTH))
DROW = St("DiskSeed", "DiskSeed", dict(read="f64", write="f64", busy="f64", latency="f64", disk=DISK), dflt=False)


def disks():
    TB = 10**12

    def parts(size, rows):
        out, at = [], MB
        for i, (kind, length, letter, label) in enumerate(rows):
            length = size - at - MB if length is None else length
            out.append(dict(number=0 if kind == "Unallocated" else i + 1, offset=at, length=length, kind=kind, letter=letter, label=label))
            at += length
        return out

    def h(status, wear=None, spare=None, hours=None, cycles=None, unsafe=None, errors=None, read=None, written=None, admin=False, unread=False, note=None):
        return dict(zip(HEALTH.fields, (status, wear, spare, hours, cycles, unsafe, errors, read, written, admin, unread, note)))

    def d(number, model, serial, fw, bus, media, size, rows, health, temp, warn, trim, live, style="Gpt", removable=False):
        return dict(read=live[0] * MB, write=live[1] * MB, busy=live[2], latency=live[3],
                    disk=dict(number=number, model=model, serial=serial, firmware=fw, bus=bus, media=media, size=size, removable=removable, trim=trim, style=style, partitions=parts(size, rows),
                              temperature_c=temp, temperature_warn_c=warn, health=health))
    return [
        d(0, "Corvid NV90 2TB", "CV90-0042-7718", "3B2QGXA7", "Nvme", "Ssd", 2 * TB,
          [("Efi", 260 * MB, None, "SYSTEM"), ("Msr", 16 * MB, None, ""), ("Data", 1999 * 10**9, "C", "Windows"), ("Recovery", None, None, "Recovery")],
          h("Healthy", 7, 100, 6240, 812, 21, 0, 48 * TB, 61 * TB), 46.0, 82.0, True, (38.0, 14.0, 21.0, 0.3)),
        d(1, "Corvid NV70 4TB", "CV70-0117-2093", "2B0QEXM7", "Nvme", "Ssd", 4 * TB, [("Msr", 16 * MB, None, ""), ("Data", None, "G", "Games")],
          h("Healthy", 3, 100, 2810, 402, 9, 0, 91 * TB, 22 * TB), 41.0, 82.0, True, (5.5, 0.4, 4.0, 0.2)),
        d(2, "Granite Archive 8TB", "GA8-55120X", "0A14", "Sata", "Hdd", 8 * TB, [("Data", None, "M", "Media")],
          h("Warning", None, None, 38120, 96, 14, None, note="42 sectors are waiting to be checked. Back up what matters."), 38.0, 60.0, False, (1.2, 0.1, 6.0, 9.8)),
        d(3, "Pebble SX500 1TB", "PSX5-88-1204", "M3CR046", "Sata", "Ssd", TB,
          [("Data", 499 * 10**9, "S", "Scratch"), ("Other", None, None, ""), ("Unallocated", 180 * GB, None, "")],
          h("Healthy", 18, None, 21904, 1630, 77, 0, None, 140 * TB, admin=True), 33.0, 70.0, True, (0.3, 6.5, 3.0, 0.6)),
        d(4, "Fern USB Reader", "FR-0001", "1.00", "Usb", "Unknown", 128 * 10**9, [("Data", None, "U", "CAMERA")], h("Unknown", note="This drive doesn\u2019t report its health."), None, None, None,
          (0.0, 0.0, 0.0, 0.0), style="Mbr", removable=True),
        d(5, "Granite Desktop 3TB", "GD3-10077Z", "CC26", "Sata", "Hdd", 3 * TB, [("Unallocated", None, None, "")],
          h("Failing", None, None, 61233, 2210, 188, 4096, note="The drive says it is about to fail. Copy your files off it now."), 52.0, 55.0, False, (0.0, 0.0, 0.0, 0.0), style="Raw"),
    ]


# DiskSeed "Other" partitions carry their name.
def fix_other(rows):
    for r in rows:
        ps = r["disk"]["partitions"]
        for p in ps:
            if p["kind"] == "Other":
                p["kind"] = ("Other", "Linux")
                p["length"] = r["disk"]["size"] - p["offset"] - 180 * GB - MB
        for a, b in zip(ps, ps[1:]):
            b["offset"] = a["offset"] + a["length"]
        if ps[-1]["kind"] == "Unallocated" and len(ps) > 1:
            ps[-1]["length"] = r["disk"]["size"] - ps[-1]["offset"] - MB
    return rows


ITEM = St("CleanItem", "storage.CleanItem", dict(id="str", title="str", detail="str", paths=Lst("str"), size=Opt("u64"), files="u64", action=En("CleanAction"), safety=En("Safety"),
                                                 needs_admin="bool", busy="bool", result=Opt("str"), result_ok="bool"), dflt=False)


def items():
    L = "C:\\Users\\alex\\AppData\\Local\\"

    def i(id, title, detail, paths, size, files, action="DeleteOld", safety="Safe", admin=False, result=None, ok=False):
        return dict(id=id, title=title, detail=detail, paths=paths, size=int(size), files=files, action=action, safety=safety, needs_admin=admin, busy=False, result=result, result_ok=ok)
    return [
        i("recycle-bin", "Recycle Bin", "Files you deleted. Emptying the Recycle Bin removes them for good.", ["shell:RecycleBinFolder"], 31.7 * GB, 2184, "EmptyRecycleBin"),
        i("temp", "Temporary files", "Leftovers from apps and installers. Only files untouched for a day are removed; anything in use is skipped.", [L + "Temp"], 6.42 * GB, 14210),
        i("windows-temp", "Windows temporary files", "Temporary files from Windows and its services. Needs administrator rights; files in use are skipped.", ["C:\\Windows\\Temp"], 812 * MB, 640, admin=True,
          result="Access was denied to 212 files. Run Glassbox as administrator to clean them.", ok=False),
        i("browser-cache", "Browser caches", "Cached pages and images from Kestrel. Sites load a little slower the first time.", [L + "Kestrel\\Cache", L + "Kestrel\\Code Cache", L + "Kestrel\\GPUCache"], 2.88 * GB, 38112),
        i("thumbnails", "Thumbnail cache", "Picture and icon previews File Explorer rebuilds when needed. Files Explorer is using are skipped.", [L + "Microsoft\\Windows\\Explorer"], 214 * MB, 31,
          result="Freed 96.4 MB (12 files in use were skipped)", ok=True),
        i("shader-cache", "Shader caches", "Precompiled graphics shaders. Games and apps rebuild them, so a first launch may stutter briefly.", [L + "D3DSCache", L + "NVIDIA\\DXCache"], 3.31 * GB, 2470),
        i("app-caches", "App caches", "Web caches of Murmur, Slate Notes and Quill Code. The apps rebuild them when needed.", [L + "Murmur\\Cache", L + "Slate Notes\\Cache", L + "Quill Code\\CachedData"], 1.76 * GB, 22904),
        i("error-reports", "Error reports", "Problem reports Windows has already sent or queued. Reports less than a day old are kept.", [L + "Microsoft\\Windows\\WER"], 38.5 * MB, 77),
        i("crash-dumps", "Crash dumps", "Memory dumps apps left behind when they crashed; only useful for debugging those crashes.", [L + "CrashDumps"], 0, 0),
        i("npm-cache", "npm cache", "Packages npm downloaded before. npm downloads them again when a project needs them.", [L + "npm-cache"], 4.05 * GB, 91822),
        i("pip-cache", "pip cache", "Python packages pip downloaded before. pip downloads them again when needed.", [L + "pip\\Cache"], 690 * MB, 1204),
        i("downloads", "Downloads", "Files you downloaded. Look through them and delete what you don\u2019t need.", ["C:\\Users\\alex\\Downloads"], 48.2 * GB, 316, "Open", "Review"),
        i("node-modules", "Old project packages", "node_modules folders of projects untouched for 90 days. Moved to the Recycle Bin.", ["C:\\Users\\alex\\Projects\\tidepool\\node_modules", "C:\\Users\\alex\\Projects\\orchard\\node_modules"],
          5.6 * GB, 128400, "Recycle", "Review"),
        i("ai-models", "AI models", "Language models that apps downloaded. They are large and take a while to download again.", ["C:\\Users\\alex\\.models"], 38.9 * GB, 14, "Open", "Review"),
        i("windows-update", "Windows Update files", "Installers Windows keeps after updating. Windows Disk Cleanup removes them safely.", ["C:\\Windows\\SoftwareDistribution\\Download"], 9.73 * GB, 5120, "DiskCleanup", "System", True),
        i("windows-old", "Previous Windows version", "The Windows that was here before the last upgrade. After removing it you can\u2019t go back.", ["C:\\Windows.old"], 21.4 * GB, 184220, "DiskCleanup", "System", True),
    ]


SENSE = St("StorageSense", "storage.StorageSense", dict(available="bool", managed="bool", enabled="bool", cadence_days="u32", delete_temp_files="bool", recycle_bin_days="u32", downloads_days="u32",
                                                        cloud_days="u32", error=Opt("str")))
SENSE_NOW = dict(available=True, managed=False, enabled=True, cadence_days=30, delete_temp_files=True, recycle_bin_days=30, downloads_days=0, cloud_days=60, error=None)

# --- the folders and files of C: (depth|kind|category|size|files|days|name; D dir, X dir that can't be read, F file, S many small files)

CATS = ["Video", "Image", "Audio", "Document", "Archive", "DiskImage", "App", "Code", "Model", "Game", "System", "Other"]


def space():
    r = random.Random(20260312)
    out = []

    def days(): return r.choice([0, 1, 3, 9, 20, 41, 77, 130, 210, 365, 700])

    def line(depth, kind, cat, size, files, name, d=None): out.append((depth, kind, CATS.index(cat), int(size), files, days() if d is None else d, name))

    def D(depth, name, *kids, denied=False):
        line(depth, "X" if denied else "D", "Other", 0, 0, name)
        for k in kids: k(depth + 1)

    def folder(name, *kids, denied=False): return lambda depth: D(depth, name, *kids, denied=denied)

    def f(name, cat, size): return lambda depth: line(depth, "F", cat, size, 1, name)

    def small(cat, size, files): return lambda depth: line(depth, "S", cat, size, files, f"{files:,} smaller files")

    def many(names, cat, lo, hi):
        rows = [(n, int(lo + (hi - lo) * r.random() ** 2)) for n in names]
        return [f(n, cat, s) for n, s in rows]

    def spread(name, cat, total, parts, ext, k=6):
        """A folder with `parts` sub-folders holding files of one kind."""
        w = [r.random() ** 2 + 0.05 for _ in parts]
        kids = []
        for p, x in zip(parts, w):
            t = total * x / sum(w)
            n = r.randint(2, k)
            fw = [r.random() + 0.1 for _ in range(n)]
            fs = [f(f"{p.lower().replace(' ', '-')}-{i + 1:02}{ext}", cat, t * 0.92 * y / sum(fw)) for i, y in enumerate(fw)]
            kids.append(folder(p, *fs, small("Other", t * 0.08, r.randint(12, 900))))
        return folder(name, *kids)

    games = ["Aurora Drift", "Paper Kingdoms", "Deep Current", "Rook and Ruin", "Hollow Lantern", "Starling Station"]
    line(0, "D", "Other", 0, 0, "")
    kids = [
        folder("Users",
               folder("alex",
                      folder("Videos", folder("Captures", *many([f"2026-{m:02}-{d:02} match.mp4" for m, d in [(11, 2), (11, 9), (10, 18), (9, 5), (8, 30), (7, 12), (6, 1), (1, 25)]], "Video", 2 * GB, 15 * GB)),
                             folder("Holiday 2025", *many([f"GX01{i:04}.MP4" for i in range(214, 226)], "Video", 400 * MB, 5 * GB), small("Image", 48 * MB, 96)),
                             folder("Edits", *many(["harbor-final.mov", "harbor-draft-3.mov", "garden timelapse.mp4"], "Video", GB, 9 * GB), small("Other", 90 * MB, 40))),
                      folder("Pictures", spread("Camera Roll", "Image", 61 * GB, ["2021", "2022", "2023", "2024", "2025", "2026"], ".raw", 7), folder("Screenshots", small("Image", 1.9 * GB, 1840)),
                             folder("Wallpapers", *many(["dunes.png", "harbor-night.png", "aurora.jpg"], "Image", 8 * MB, 60 * MB))),
                      folder("Documents", *many(["Taxes 2025.pdf", "Manual (scan).pdf", "Lease.pdf", "Garden plan.pptx"], "Document", 2 * MB, 180 * MB), folder("Archive", small("Document", 3.1 * GB, 4120)),
                             folder("Mail", f("alex.pst", "Document", 7.4 * GB))),
                      folder("Downloads", f("ubuntu-24.04.iso", "DiskImage", 5.7 * GB), f("meadow-maps-full.zip", "Archive", 11.2 * GB), f("quillcode-setup.exe", "App", 142 * MB), f("fonts-pack.7z", "Archive", 880 * MB),
                             f("dataset-birds.tar.gz", "Archive", 18.6 * GB), f("demo-reel.mkv", "Video", 6.3 * GB), small("Other", 3.4 * GB, 310)),
                      folder("Music", spread("Albums", "Audio", 38 * GB, ["Night Ferry", "Paper Lanterns", "The Quiet Mile", "Ostinato", "Field Notes", "Copper Sun", "Low Tide"], ".flac", 9), small("Audio", 2.1 * GB, 402)),
                      folder("Projects",
                             folder("lantern", folder("node_modules", small("Code", 1.9 * GB, 48210), folder("esbuild", f("esbuild.exe", "App", 9.4 * MB), small("Code", 2 * MB, 12))), folder("dist", small("Code", 210 * MB, 640)),
                                    folder(".git", folder("objects", f("pack-7f3a.pack", "Code", 1.3 * GB), small("Code", 44 * MB, 3300))), small("Code", 18 * MB, 412)),
                             folder("tidepool", folder("node_modules", small("Code", 3.2 * GB, 71004)), folder("target", folder("release", f("tidepool.exe", "App", 38 * MB), f("tidepool.pdb", "Code", 412 * MB), small("Code", 5.9 * GB, 8200)))),
                             folder("orchard", folder("node_modules", small("Code", 2.4 * GB, 57396)), small("Code", 61 * MB, 1207)), folder("notebooks", *many(["birdsong.ipynb", "tides.ipynb"], "Code", 3 * MB, 90 * MB))),
                      folder(".models", *many(["wren-7b-q4.gguf", "wren-13b-q5.gguf", "finch-vision.safetensors", "whisperling-large.bin"], "Model", 3 * GB, 16 * GB)),
                      folder("AppData",
                             folder("Local", folder("Temp", small("Other", 6.4 * GB, 14210)), folder("Kestrel", folder("Cache", small("Other", 2.1 * GB, 30110)), folder("Profile", f("History.db", "Other", 210 * MB), small("Other", 940 * MB, 7002))),
                                    folder("npm-cache", small("Archive", 4.0 * GB, 91822)), folder("Murmur", small("App", 1.3 * GB, 2210)), folder("D3DSCache", small("Other", 2.2 * GB, 1980)),
                                    folder("Pond", f("ext4.vhdx", "DiskImage", 64 * GB)), folder("Packages", small("Other", 5.8 * GB, 21040))),
                             folder("Roaming", folder("Quill Code", small("Other", 1.4 * GB, 9804)), folder("Slate Notes", f("notes.sqlite", "Other", 640 * MB), small("Other", 220 * MB, 811)), small("Other", 700 * MB, 5100))),
                      f("NTUSER.DAT", "System", 12 * MB), small("Other", 4 * MB, 31)),
               folder("Public", folder("Videos", f("sample.mp4", "Video", 96 * MB)), small("Other", 2 * MB, 9)), folder("pond", denied=True)),
        folder("Program Files (x86)", folder("Steamwheel", folder("games", *[folder(g, *many([f"data{i}.pak" for i in range(r.randint(2, 6))], "Game", 2 * GB, 22 * GB), folder("movies", *many(["intro.bk2", "credits.bk2"], "Video", 200 * MB, 2 * GB)),
                                                                                     f(g + ".exe", "Game", 48 * MB), small("Game", 1.1 * GB, 860)) for g in games]), small("App", 780 * MB, 1920)),
               folder("Common Files", small("App", 310 * MB, 940)), small("App", 620 * MB, 2002)),
        folder("Program Files", *[folder(n, *([f(e, "App", s * 0.4)] if e else []), small("App", s * 0.6, c)) for n, e, s, c in [
            ("Kestrel Browser", "kestrel.dll", 720 * MB, 410), ("Quill Code", "Quill Code.exe", 460 * MB, 2210), ("Nightingale DB", "nightingaled.exe", 910 * MB, 1804), ("Harbor Backup", None, 240 * MB, 312),
            ("Tempo Player", "tempo.dll", 380 * MB, 220), ("nodejs", "node.exe", 96 * MB, 2100), ("Git", None, 390 * MB, 5210), ("Darkroom Suite", "darkroom.exe", 6.8 * GB, 8104), ("Meadow Studio", "meadow.dll", 11.4 * GB, 12044),
            ("PowerShell", None, 270 * MB, 980), ("7-Zip", "7z.dll", 6 * MB, 90)]], folder("WindowsApps", denied=True), small("App", 88 * MB, 190)),
        folder("Windows", folder("WinSxS", small("System", 11.8 * GB, 98110)), folder("System32", *many(["mrt.exe", "imageres.dll", "shell32.dll"], "System", 9 * MB, 210 * MB), folder("DriverStore", small("System", 5.2 * GB, 7402)), small("System", 4.4 * GB, 18230)),
               folder("SoftwareDistribution", folder("Download", small("System", 9.7 * GB, 5120))), folder("Installer", *many(["1a7c02.msi", "9be311.msp", "44d0ea.msi"], "App", 90 * MB, 900 * MB), small("App", 1.7 * GB, 410)),
               folder("Fonts", small("System", 390 * MB, 1104)), folder("assembly", small("System", 2.1 * GB, 6011)), folder("Temp", small("Other", 812 * MB, 640)), small("System", 540 * MB, 3010)),
        folder("Windows.old", folder("Windows", small("System", 15.2 * GB, 120400)), folder("Program Files", small("App", 6.2 * GB, 63820))),
        folder("ProgramData", folder("Nightingale", folder("data", f("base.dat", "Other", 22.4 * GB), f("wal-000113.log", "Other", GB), small("Other", 1.2 * GB, 2210))), folder("Package Cache", small("App", 3.3 * GB, 910)),
               folder("Harbor", *many(["index-01.hbk", "index-02.hbk", "index-03.hbk"], "Archive", GB, 6 * GB)), small("Other", 940 * MB, 4100)),
        folder("Recovery", denied=True), folder("System Volume Information", denied=True), folder("$Recycle.Bin", folder("S-1-5-21", small("Other", 31.7 * GB, 2184))),
        f("pagefile.sys", "System", 19 * GB), f("hiberfil.sys", "System", 25.6 * GB), f("swapfile.sys", "System", 16 * MB), small("Other", 6 * MB, 14),
    ]
    for k in kids: k(1)
    return out


SPACE = space()
SPACE_TOTAL = sum(s[3] for s in SPACE)
SPACE_TXT = "\n".join("|".join(str(x) for x in s) for s in SPACE)


# ------------------------------------------------------------------ output

def rust_file():
    o = ["//! The made-up PC. Written by bloodbox's `tools/demo_data.py`: change that, not this.", "#![allow(clippy::all)]", "",
         "use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};", "", "use crate::net::model::*;", "use crate::storage::model::*;", "",
         "/// What the lab's clock starts at: Thu 2026-03-12 14:30:00 UTC.", f"pub const UNIX: u64 = {UNIX};", "/// The PC has been on this long by then.", f"pub const UP: u64 = {UP};",
         "/// depth|kind|category|bytes|files|days since it changed|name", 'pub const SPACE: &str = include_str!("space.txt");', "",
         "/// One process: what it is, and how it behaves (see `sys.rs`).", "pub struct Seed {"]
    ty = {"u32": "u32", "u64": "u64", "f64": "f64", "lit": "&'static str"}
    for k, t in SEED.fields.items(): o.append(f"    pub {k}: {'Option<' + ty[t.t] + '>' if isinstance(t, Opt) else ty[t]},")
    o += ["}", "", "/// A connection that is there all the time (`every` 0) or for some seconds out of every few.", "pub struct ConnSeed {", "    pub every: u32,", "    pub phase: u32,", "    pub conn: Conn,", "}", "",
          "/// A disk and how busy it is.", "pub struct DiskSeed {", "    pub read: f64,", "    pub write: f64,", "    pub busy: f64,", "    pub latency: f64,", "    pub disk: Disk,", "}", ""]

    def fn(name, t, rows, ret):
        o.append(f"pub fn {name}() -> Vec<{ret}> {{\n    vec![")
        o.extend(f"        {rust(t, x)}," for x in rows)
        o.append("    ]\n}\n")
    o.append(f"pub const PROCS: [Seed; {len(procs())}] = [")
    o.extend(f"    {rust(SEED, p)}," for p in procs())
    o.append("];\n")
    fn("adapters", ADAPTER, adapters(), "Adapter")
    fn("wifi_networks", WNET, wifi_networks(), "WifiNetwork")
    fn("devices", DEVICE, devices(), "Device")
    fn("conns", CROW, conns(), "ConnSeed")
    fn("volumes", VOLUME, volumes(), "Volume")
    fn("disks", DROW, fix_other(disks()), "DiskSeed")
    fn("clean_items", ITEM, items(), "CleanItem")
    o.append(f"pub fn wifi() -> WifiStatus {{\n    {rust(WIFI, WIFI_NOW)}\n}}\n")
    o.append(f"pub fn sense() -> StorageSense {{\n    {rust(SENSE, SENSE_NOW)}\n}}")
    return "\n".join(o) + "\n"


def blood_file():
    o = ["/// The made-up PC. Written by `tools/demo_data.py`: change that, not this.", "namespace demo", "",
         "/// What the lab's clock starts at: Thu 2026-03-12 14:30:00 UTC.", f"pub const UNIX: u64 = {UNIX}", "/// The PC has been on this long by then.", f"pub const UP: u64 = {UP}", "", "priv fn v4(a: u8, b: u8, c: u8, d: u8) -> std.sys.Ipv4Addr { std.sys.Ipv4Addr.from_octets([a, b, c, d]) }", "",
         "/// One process: what it is, and how it behaves (see `sys.blood`).", "pub struct Seed {"]
    ty = {"u32": "u32", "u64": "u64", "f64": "f64", "lit": "str"}
    for k, t in SEED.fields.items(): o.append(f"    pub {k}: {'Option<' + ty[t.t] + '>' if isinstance(t, Opt) else ty[t]}")
    o += ["}", "", "/// A connection that is there all the time (`every` 0) or for some seconds out of every few.", "pub struct ConnSeed { pub every: u32, pub phase: u32, pub conn: net.Conn }", "",
          "/// A disk and how busy it is.", "pub struct DiskSeed { pub read: f64, pub write: f64, pub busy: f64, pub latency: f64, pub disk: storage.Disk }", ""]

    def fn(name, t, rows, ret):
        o.append(f"pub fn {name}() -> Vec<{ret}> {{\n    [")
        o.extend(f"        {blood(t, x)}" for x in rows)
        o.append("    ]\n}\n")
    fn("seeds", SEED, procs(), "Seed")
    fn("adapters", ADAPTER, adapters(), "net.Adapter")
    fn("wifi_networks", WNET, wifi_networks(), "net.WifiNetwork")
    fn("devices", DEVICE, devices(), "net.Device")
    fn("conn_seeds", CROW, conns(), "ConnSeed")
    fn("volumes", VOLUME, volumes(), "storage.Volume")
    fn("disk_seeds", DROW, fix_other(disks()), "DiskSeed")
    fn("clean_items", ITEM, items(), "storage.CleanItem")
    o.append(f"pub fn wifi_now() -> net.WifiStatus {{\n    {blood(WIFI, WIFI_NOW)}\n}}\n")
    o.append(f"pub fn sense_now() -> storage.StorageSense {{\n    {blood(SENSE, SENSE_NOW)}\n}}")
    space_file = "\n".join(["/// The folders and files of the made-up C: drive. Written by `tools/demo_data.py`.", "namespace demo", "", "/// depth|kind|category|bytes|files|days since it changed|name",
                            'pub const SPACE: str = r#"' + SPACE_TXT + '"#']) + "\n"
    return "\n".join(o) + "\n", space_file


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust", default=str(HERE.parent.parent / "reference" / "src" / "lab"))
    ap.add_argument("--blood", default=str(HERE.parent / "app" / "demo"))
    a = ap.parse_args()
    r, b = pathlib.Path(a.rust), pathlib.Path(a.blood)

    def put(p, text): p.write_text(text, encoding="utf-8", newline="\n")
    put(r / "data.rs", rust_file())
    put(r / "space.txt", SPACE_TXT)
    d, s = blood_file()
    put(b / "data.blood", d)
    put(b / "space_data.blood", s)
    print(f"{len(procs())} processes, {len(devices())} devices, {len(conns())} connections, {len(SPACE)} folders and files, {SPACE_TOTAL / GB:.0f} GB")
