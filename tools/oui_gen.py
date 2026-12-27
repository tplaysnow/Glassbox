"""Generate src/net/oui_data.rs from the IEEE MA-L registry (oui.csv). Lives in tools/; run it from anywhere.

Usage: python -I oui_gen.py <oui.csv> <out oui_data.rs> <report.txt> <source date YYYY-MM-DD>

Only vendors plausibly seen on a home or office network are kept, under short display names.
RULES is ordered: the first pattern that matches an organization name wins.
"""
import csv
import re
import sys
import unicodedata
from collections import Counter, defaultdict

SOURCE_URL = "https://standards-oui.ieee.org/oui/oui.csv"

# Device-kind hints (only where a brand's LAN devices are overwhelmingly one kind).
R, C, P, T, S, PR, CAM, G, N, I = (
    "Router", "Computer", "Phone", "Tv", "Speaker", "Printer", "Camera", "Console", "Nas", "Iot",
)

# (display name, kind hint or None, regex on the normalized lowercase organization name)
RULES = [
    # ---- routers, mesh Wi-Fi, ISP gateways, office networking
    ("eero", R, r"^eero\b"),
    ("Cisco Meraki", R, r"^cisco meraki"),
    ("Linksys", R, r"linksys"),
    ("Cisco", None, r"^cisco (systems|spvtg)"),
    ("TP-Link", None, r"^tp-link (technologies|systems)"),
    ("Mercusys", R, r"mercury communication technolog|^mercusys"),
    ("Netgear", None, r"^netgear"),
    ("Arlo", CAM, r"^arlo technology"),
    ("ASUS", None, r"^asustek|^asus network"),
    ("Belkin", None, r"^belkin"),
    ("D-Link", None, r"^d-link"),
    ("Ubiquiti", None, r"^ubiquiti"),
    ("MikroTik", R, r"^routerboard|mikrotik"),
    ("HPE", None, r"^hewlett packard enterprise|procurve networking"),
    ("HP", None, r"^hp inc|^hewlett[ -]packard( company)?$"),
    ("Ruckus", R, r"^ruckus wireless"),
    ("Zyxel", R, r"^zyxel"),
    ("Arris", None, r"^arris\b|^commscope"),
    ("Technicolor", None, r"^technicolor|^vantiva|^thomson telecom"),
    ("Sagemcom", None, r"^sagemcom"),
    ("AVM FRITZ!", R, r"^avm (audiovisuelles|gmbh|electronics)|^fritz! technology"),
    ("Actiontec", R, r"^actiontec"),
    ("Calix", R, r"^calix"),
    ("Adtran", R, r"^adtran inc"),
    ("Hitron", R, r"^hitron technolog"),
    ("Ubee", R, r"^ubee ?interactive"),
    ("Askey", None, r"^askey computer"),
    ("Arcadyan", R, r"^arcadyan"),
    ("Sercomm", None, r"^sercomm"),
    ("Gemtek", None, r"^gemtek technology"),
    ("2Wire", R, r"^2wire"),
    ("FiberHome", R, r"fiberhome"),
    ("Huawei", None, r"^huawei (technologies|device)"),
    ("Honor", P, r"^honor device"),
    ("ZTE", None, r"^zte corporation"),
    ("Nokia", None, r"^nokia\b|^hmd global"),
    ("Juniper", R, r"^juniper networks|^mist systems"),
    ("Extreme Networks", R, r"^extreme networks"),
    ("Arista", R, r"^arista networks?\b"),
    ("Fortinet", R, r"^fortinet"),
    ("Palo Alto Networks", R, r"^palo alto networks"),
    ("SonicWall", R, r"sonicwall"),
    ("WatchGuard", R, r"^watchguard technologies"),
    ("Sophos", R, r"^sophos"),
    ("Check Point", R, r"^check ?point software"),
    ("Barracuda", R, r"^barracuda networks"),
    ("H3C", R, r"\bh3c\b"),
    ("Ruijie", R, r"^ruijie|^fujian star-net"),
    ("Tenda", R, r"tenda technology"),
    ("TOTOLINK", R, r"^zioncom"),
    ("Netis", R, r"^netis technology"),
    ("Edimax", None, r"^edimax"),
    ("EnGenius", R, r"^engenius|^senao"),
    ("Cambium", R, r"^cambium networks"),
    ("DrayTek", R, r"^draytek"),
    ("Peplink", R, r"^peplink"),
    ("Teltonika", R, r"teltonika networks|^teltonika$"),
    ("GL.iNet", R, r"^gl technologies"),
    ("Cudy", R, r"cudy technology"),
    ("Plume", R, r"^plume design"),
    ("Starlink", R, r"^space exploration technologies"),
    ("Edgecore", R, r"^edgecore"),
    ("Allied Telesis", R, r"allied telesis"),
    ("Buffalo", None, r"^buffalo"),
    ("ipTIME", R, r"^efm networks"),
    ("Comtrend", R, r"^comtrend"),
    ("MitraStar", R, r"^mitrastar"),
    ("ADB", R, r"^adb broadband"),
    ("Kaon", None, r"^kaon (group|media)"),
    ("Humax", None, r"^humax"),
    ("Sky", None, r"^sky uk"),
    ("Freebox", None, r"^freebox"),
    ("Vodafone", None, r"^vodafone (italia|omnitel|uk)"),
    ("BT", None, r"^british telecommunications"),
    ("Deutsche Telekom", None, r"^deutsche telekom"),
    ("SFR", None, r"^sfr$"),
    ("Verizon", None, r"^verizon$"),
    ("AT&T", None, r"^at&t$"),
    ("Comcast", None, r"^comcast cable"),
    ("China Mobile", None, r"^china mobile (group device|iot|\(hangzhou\))"),
    ("Comheart", R, r"tianyi comheart"),
    ("CIG", R, r"^cambridge industries|^cig shanghai"),
    ("Intelbras", None, r"^intelbras"),
    ("devolo", R, r"^devolo"),
    ("TRENDnet", None, r"^trendnet"),
    ("AirTies", None, r"^airties"),
    ("Genexis", R, r"^genexis"),
    ("Westell", R, r"^westell"),
    ("Inseego", R, r"^inseego"),
    ("SMC Networks", R, r"^smc networks"),
    ("Planex", None, r"^planex communications"),
    ("Elecom", None, r"^elecom co"),
    ("Phicomm", None, r"^phicomm"),
    ("NEC", None, r"^nec (platforms|corporation)"),
    ("Nortel", None, r"^nortel networks"),
    ("3Com", R, r"^3com"),
    ("Alcatel-Lucent", None, r"^alcatel-lucent (enterprise|ipd)$|^alcatel[- ]lucent$"),
    ("Avaya", None, r"^avaya"),
    # ---- PCs, PC parts and the ODMs whose radios ship inside them
    ("Intel", C, r"^intel (corporate|corporation|wireless)"),
    ("Dell", C, r"^dell( inc| emc| technologies)?\.?$"),
    ("Motorola", P, r"^motorola mobility|^motorola ?\(wuhan\) ?mobility"),
    ("Lenovo", C, r"lenovo|^lcfc"),
    ("Acer", C, r"^acer (incorporated|inc|computer)"),
    ("MSI", C, r"micro-star|^msi( technology)?\b"),
    ("Gigabyte", C, r"^giga-?byte technology|^giga-byte$"),
    ("ASRock", C, r"^asrock"),
    ("ECS", C, r"^elitegroup computer"),
    ("Supermicro", C, r"^super micro computer"),
    ("Framework", C, r"^framework computer"),
    ("Clevo", C, r"^clevo co"),
    ("Positivo", C, r"^positivo tecnologia"),
    ("IBM", None, r"^ibm( corp)?$"),
    ("Oracle", None, r"^oracle corporation"),
    ("NetApp", N, r"^netapp$"),
    ("Goertek", None, r"goertek"),
    ("Fujitsu", C, r"^fujitsu limited"),
    ("Toshiba", None, r"^toshiba(?: corp\.?| corporation| client solutions\b.*| visual solutions\b.*)?$|^dynabook"),
    ("Microsoft", None, r"^microsoft\b"),
    ("Apple", None, r"^apple,? inc"),
    ("Samsung", None, r"^samsung (electronics|electro[- ]?mechanics|semiconductor)|^samsung electronics"),
    ("Google", None, r"^google"),
    ("Raspberry Pi", C, r"^raspberry pi"),
    ("Nvidia", None, r"^nvidia|^mellanox"),
    ("AMD", C, r"^amd$|^advanced micro devices"),
    ("Realtek", None, r"^realtek"),
    ("Qualcomm", None, r"qualcomm|^atheros"),
    ("MediaTek", None, r"^mediatek|^ralink"),
    ("Broadcom", None, r"^broadcom"),
    ("Marvell", None, r"^marvell"),
    ("Foxconn", None, r"hon hai|foxconn|^cloud network technology|chongqing fugui"),
    ("Liteon", None, r"\blite-?on\b(?! clean)"),
    ("AzureWave", None, r"azurewave"),
    ("Murata", None, r"^murata manufacturing"),
    ("AMPAK", None, r"^ampak"),
    ("FN-Link", None, r"fn-link"),
    ("Compal", None, r"^compal"),
    ("Quanta", None, r"^quanta (computer|microsystems|network)"),
    ("Wistron", None, r"^wistron"),
    ("WNC", None, r"^wnc corporation"),
    ("Pegatron", None, r"^pegatron"),
    ("Inventec", None, r"^inventec"),
    ("USI", None, r"^universal global scientific"),
    ("Chicony", None, r"^chicony"),
    ("Gaoshengda", None, r"gaoshengda|^gsd viet ?nam"),
    ("LB-Link", None, r"bilian electronic"),
    ("iComm", None, r"icomm semiconductor|^icomm hk"),
    ("AltoBeam", None, r"^altobeam"),
    ("AI-Link", None, r"^sichuan ai-link"),
    ("Bouffalo Lab", I, r"bouffalo lab"),
    ("Beken", I, r"^beken"),
    ("Telink", I, r"^telink (micro|semiconductor)"),
    ("Espressif", I, r"^espressif"),
    ("Tuya", I, r"^tuya"),
    ("Silicon Labs", I, r"^silicon laboratories"),
    ("Texas Instruments", None, r"^texas instruments"),
    ("Nordic Semiconductor", I, r"^nordic semiconductor"),
    ("Microchip", I, r"^microchip technolog"),
    ("u-blox", I, r"^u-blox"),
    ("NXP", None, r"^nxp"),
    ("STMicroelectronics", None, r"^stmicro"),
    ("Renesas", None, r"^renesas"),
    ("Infineon", None, r"^infineon|^cypress semiconductor"),
    ("Allwinner", None, r"^allwinner|^all winner"),
    ("Amlogic", T, r"^amlogic"),
    ("HiSilicon", None, r"^hisilicon"),
    ("Unisoc", None, r"spreadtrum|unisoc"),
    ("Quectel", None, r"^quectel"),
    ("Fibocom", None, r"^fibocom wireless"),
    ("Sierra Wireless", None, r"^sierra wireless"),
    ("Telit", None, r"^telit (communication|wireless)"),
    ("MXCHIP", I, r"mxchip"),
    ("Hi-Flying", I, r"high-flying"),
    ("WCH", None, r"qinheng microelectronics"),
    # ---- phones and tablets
    ("OnePlus", P, r"^oneplus"),
    ("Oppo", P, r"oppo mobile"),
    ("Realme", P, r"^realme"),
    ("vivo", P, r"^vivo mobile"),
    ("Xiaomi", None, r"xiaomi"),
    ("HTC", None, r"^htc corporation"),
    ("Infinix", P, r"^infinix"),
    ("Tecno", P, r"^tecno mobile"),
    ("itel", P, r"^itel mobile"),
    ("BlackBerry", P, r"^blackberry|^rim$|^research in motion"),
    ("TCL", None, r"^tct mobile|\btcl\b"),
    ("Hisense", None, r"hisense"),
    ("Meizu", P, r"^meizu"),
    ("Nubia", P, r"^nubia"),
    ("Coolpad", P, r"^yulong computer"),
    ("Tinno", P, r"tinno mobile"),
    ("BLU", P, r"^blu products"),
    ("Fairphone", P, r"^fairphone"),
    ("Nothing", P, r"^nothing technology"),
    ("Sonim", P, r"^sonim"),
    ("Doro", P, r"^doro ab"),
    ("Lava", P, r"^lava international"),
    ("FCNT", P, r"^fcnt llc"),
    ("VTech", None, r"^vtech telecommunications"),
    ("Baidu", None, r"^baidu online network"),
    ("PlayStation", G, r"^sony (interactive|computer) entertainment"),
    ("Sony", None, r"^sony (corporation|home entertainment|visual products|video & sound|imaging products)"),
    ("LG", None, r"^lg (electronics|electornics|innotek)|^lge$"),
    ("Kyocera", None, r"^kyocera (corporation|document solutions|wireless)"),
    # ---- TV, streaming, audio
    ("Roku", T, r"^roku"),
    ("Vizio", T, r"^vizio"),
    ("Philips TV", T, r"^tp vision"),
    ("Vestel", T, r"^vestel"),
    ("Changhong", None, r"changhong"),
    ("Konka", None, r"konka"),
    ("Skyworth", None, r"skyworth|chuangwei"),
    ("Sharp", None, r"^sharp corporation"),
    ("Panasonic", None, r"^panasonic (corporation|appliances|connect|communications|entertainment|mobile|europe|india|taiwan|do brasil|marketing|electric works networks)"),
    ("TiVo", T, r"^tivo$"),
    ("Dish", T, r"^dish technologies|^echostar"),
    ("DirecTV", T, r"^directv"),
    ("Amazon", None, r"^amazon (technologies|\.com)|^annapurna labs"),
    ("Blink", CAM, r"^blink by amazon"),
    ("Ring", CAM, r"^ring llc"),
    ("Nest", I, r"^nest labs"),
    ("Sonos", S, r"^sonos,? inc"),
    ("Bose", S, r"^bose corporation"),
    ("Denon & Marantz", S, r"^d&m holdings|^sound united"),
    ("Yamaha", None, r"^yamaha corporation"),
    ("Onkyo", S, r"^onkyo"),
    ("Pioneer", S, r"^pioneer ?corporation"),
    ("Harman", S, r"^harman (multimedia|consumer|music|specialty)"),
    ("Bang & Olufsen", S, r"^bang & olufsen a/s"),
    ("Bluesound", S, r"^lenbrook"),
    ("Edifier", S, r"^edifier"),
    ("Tmall Genie", S, r"zhejiang tmall technology"),
    ("Jabra", None, r"^gn (netcom|audio)"),
    ("Sennheiser", None, r"^sennheiser"),
    ("Poly", None, r"^plantronics|^polycom"),
    ("Yealink", None, r"yealink"),
    ("Grandstream", None, r"^grandstream"),
    ("Snom", None, r"^snom"),
    ("Fanvil", None, r"^fanvil"),
    ("Ooma", None, r"^ooma"),
    ("Obihai", None, r"^obihai"),
    ("Meta", None, r"^meta platforms|^facebook inc|^oculus vr"),
    ("GoPro", CAM, r"^gopro"),
    ("DJI", None, r"\bdji\b"),
    ("Nintendo", G, r"^nintendo"),
    ("Valve", G, r"^valve corporation"),
    # ---- wearables, fitness, cars, peripherals
    ("Garmin", None, r"^garmin"),
    ("Fitbit", None, r"^fitbit"),
    ("Amazfit", None, r"huami"),
    ("Polar", None, r"^polar electro"),
    ("Oura", None, r"^oura health"),
    ("Peloton", None, r"^peloton"),
    ("Tesla", None, r"^tesla,? ?inc"),
    ("Logitech", None, r"logitech"),
    ("Razer", None, r"^razer"),
    ("Corsair", None, r"^corsair"),
    ("SteelSeries", None, r"^steelseries"),
    ("Wacom", None, r"^wacom"),
    ("Zebra", None, r"^zebra technologies"),
    ("Prusa", None, r"^prusa research"),
    # ---- cameras and security
    ("Hikvision", CAM, r"hikvision"),
    ("Dahua", CAM, r"dahua"),
    ("Ezviz", CAM, r"ezviz"),
    ("Reolink", CAM, r"^reolink"),
    ("Wyze", CAM, r"^wyze"),
    ("Axis", CAM, r"^axis communications"),
    ("Hanwha Vision", CAM, r"^hanwha vision|^samsung techwin"),
    ("Uniview", CAM, r"uniview"),
    ("Amcrest", CAM, r"^amcrest"),
    ("Canary", CAM, r"^canary connect"),
    ("Nanit", CAM, r"nanit"),
    ("Imou", CAM, r"^hangzhou huacheng network"),
    ("Imilab", CAM, r"imilab technology"),
    ("Anker", None, r"^fantasia trading|anker innovations"),
    ("SimpliSafe", I, r"^simplisafe"),
    ("Vivint", I, r"^vivint"),
    ("Alarm.com", I, r"^alarm\.com"),
    ("ADT", I, r"^adt technology"),
    # ---- printers
    ("Brother", PR, r"^brother industries"),
    ("Canon", PR, r"^canon (inc|korea|imaging|finetech)"),
    ("Epson", PR, r"seiko epson"),
    ("Xerox", PR, r"^xerox corp(oration)?$"),
    ("Lexmark", PR, r"^lexmark"),
    ("Ricoh", PR, r"^ricoh company"),
    ("Konica Minolta", PR, r"^konica minolta"),
    ("OKI", PR, r"^oki electric industry"),
    ("Fujifilm", PR, r"^fujifilm business innovation"),
    ("Pantum", PR, r"pantum"),
    ("Dymo", PR, r"^sanford lp"),
    # ---- storage
    ("Synology", N, r"^synology"),
    ("QNAP", N, r"^qnap"),
    ("Western Digital", N, r"western digital"),
    ("Seagate", N, r"^seagate"),
    # ---- smart home and appliances
    ("Shelly", I, r"shelly|allterco"),
    ("Philips Hue", I, r"^signify|^philips lighting"),
    ("Philips", None, r"^philips (electronics nederland|consumer)"),
    ("LIFX", I, r"^lifi labs"),
    ("WiZ", I, r"^wiz\b"),
    ("Yeelight", I, r"^yeelink"),
    ("Nanoleaf", I, r"^nanoleaf"),
    ("GE Lighting", I, r"^ge lighting"),
    ("Govee", I, r"intellirocks"),
    ("Meross", I, r"meross"),
    ("ecobee", I, r"^ecobee"),
    ("Netatmo", I, r"^netatmo"),
    ("tado", I, r"^tado gmbh"),
    ("Honeywell Home", I, r"^resideo"),
    ("Honeywell", None, r"^honeywell( international inc)?$"),
    ("Lutron", I, r"^lutron electronics"),
    ("Leviton", I, r"^leviton manufacturing"),
    ("Chamberlain", I, r"^the chamberlain group"),
    ("IKEA", I, r"^ikea of sweden"),
    ("Aqara", I, r"^lumi united"),
    ("Eve", I, r"^eve systems"),
    ("SmartThings", I, r"^smartthings"),
    ("Home Assistant", I, r"^nabu casa"),
    ("Insteon", I, r"^smartlabs"),
    ("Savant", I, r"^savant systems"),
    ("BroadLink", I, r"broadlink (technology|pty|\(hangzhou\))"),
    ("August", I, r"^august home"),
    ("Yale", I, r"assa abloy ab - yale"),
    ("Rain Bird", I, r"^rain bird"),
    ("Sense", I, r"^sense labs"),
    ("Enphase", I, r"^enphase energy"),
    ("SolarEdge", I, r"^solaredge"),
    ("iRobot", I, r"^irobot"),
    ("Roborock", I, r"roborock"),
    ("Dreame", I, r"^dreame technology"),
    ("SharkNinja", I, r"^sharkninja"),
    ("Dyson", I, r"^dyson limited"),
    ("Withings", I, r"^withings"),
    ("Eight Sleep", I, r"^eight sleep"),
    ("Midea", I, r"\bmidea\b"),
    ("Haier", I, r"haier (technology|intelligent home|group)|^haier$"),
    ("Gree", I, r"^gree electric"),
    ("Bosch", I, r"^bsh\b|^robert bosch smart home|^bosch thermotechnik"),
    ("Miele", I, r"^miele"),
    ("Whirlpool", I, r"^whirlpool"),
    ("Electrolux", I, r"^electrolux$"),
    ("Arcelik", I, r"^arcelik"),
    ("Mitsubishi Electric", None, r"^mitsubishi electric corporation"),
    ("Schneider Electric", None, r"^schneider electric$"),
    ("Universal Electronics", I, r"^universal electronics,? (inc|bv)"),
    # ---- virtual machines (this PC's own virtual adapters show up as neighbors)
    ("VMware", C, r"^vmware"),
    ("VirtualBox", C, r"^pcs systemtechnik"),
    ("Parallels", C, r"^parallels"),
    ("Xen", C, r"^xensource"),
]

# Prefix-specific names that beat the organization rules.
OVERRIDES = {
    0x00155D: "Hyper-V",  # Microsoft's prefix for Hyper-V / WSL virtual NICs
}
EXTRA_KINDS = {"Hyper-V": C}
# 00:00:00 (Xerox, 1980s) is what zeroed / garbage MACs look like; never report it.
SKIP = {0x000000}


def norm(s):
    s = unicodedata.normalize("NFKC", s)
    return " ".join(s.split()).lower()


def rust_str(s):
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def wrap(items, per_line, indent="    "):
    lines = []
    for i in range(0, len(items), per_line):
        lines.append(indent + ", ".join(items[i:i + per_line]) + ",")
    return "\n".join(lines)


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    csv_path, out_path, report_path, date = sys.argv[1:5]
    rules = [(d, k, re.compile(p)) for d, k, p in RULES]
    kinds = {}
    for d, k, _ in RULES:
        if d in kinds and kinds[d] != k:
            raise SystemExit(f"conflicting kinds for {d}")
        kinds[d] = k
    kinds.update(EXTRA_KINDS)

    total = 0
    table = {}  # prefix -> display
    matched_orgs = defaultdict(Counter)
    unmatched = Counter()
    rule_hits = Counter()
    with open(csv_path, newline="", encoding="utf-8", errors="replace") as f:
        r = csv.reader(f)
        header = next(r, None)
        if not header or header[:3] != ["Registry", "Assignment", "Organization Name"]:
            raise SystemExit(f"unexpected header: {header}")
        for row in r:
            if len(row) < 3 or row[0] != "MA-L":
                continue
            a = row[1].strip()
            if not re.fullmatch(r"[0-9A-Fa-f]{6}", a):
                continue
            total += 1
            prefix = int(a, 16)
            # Legacy assignments with the local / group bit set can't be told apart from random MACs.
            if prefix in SKIP or (prefix >> 16) & 0x03:
                continue
            org = norm(row[2])
            name = OVERRIDES.get(prefix)
            if name is None:
                for i, (d, _, rx) in enumerate(rules):
                    if rx.search(org):
                        name = d
                        rule_hits[i] += 1
                        break
            if name is None:
                unmatched[org] += 1
                continue
            if prefix in table:
                raise SystemExit(f"duplicate prefix {a}")
            table[prefix] = name
            matched_orgs[name][org] += 1

    dead = [RULES[i][0] for i in range(len(RULES)) if rule_hits[i] == 0]
    names = sorted(set(table.values()), key=lambda s: (s.lower(), s))
    if len(names) > 65535 or len(table) > 65535:
        raise SystemExit("too many entries for u16 tables")
    idx = {n: i for i, n in enumerate(names)}
    prefixes = sorted(table)
    vid_ty = "u8" if len(names) <= 256 else "u16"

    # Bucket by first octet: START[b]..START[b+1] covers prefixes whose first octet is b.
    start = [0] * 257
    for p in prefixes:
        start[(p >> 16) + 1] += 1
    for b in range(256):
        start[b + 1] += start[b]

    kind_of = {n: kinds.get(n) for n in names}
    out = []
    out.append("//! GENERATED by tools/oui_gen.py - do not edit by hand; re-run the generator instead.")
    out.append(f"//! Source: IEEE MA-L registry, {SOURCE_URL}, downloaded {date}")
    out.append(f"//! ({total:,} assignments; kept {len(prefixes):,} OUIs of {len(names)} vendors seen on home and office networks).")
    out.append("")
    out.append("use super::super::model::DeviceKind as K;")
    out.append("")
    out.append(f"pub(super) const COUNT: usize = {len(prefixes)};")
    out.append("")
    out.append("/// Display names, sorted; indexed by `VID`.")
    out.append(f"pub(super) static VENDORS: [&str; {len(names)}] = [")
    out.append(wrap([rust_str(n) for n in names], 8))
    out.append("];")
    out.append("")
    out.append("/// Typical device kind per vendor (`K::Unknown` = no hint).")
    out.append("#[allow(dead_code)] // read only by oui::kind_hint()")
    out.append(f"pub(super) static KINDS: [K; {len(names)}] = [")
    out.append(wrap([f"K::{kind_of[n] or 'Unknown'}" for n in names], 8))
    out.append("];")
    out.append("")
    out.append("/// `START[b]..START[b + 1]` indexes the `LOW` / `VID` entries whose OUI starts with octet `b`.")
    out.append("pub(super) static START: [u16; 257] = [")
    out.append(wrap([str(v) for v in start], 16))
    out.append("];")
    out.append("")
    out.append("/// Low two octets of each OUI, ascending within each first-octet bucket.")
    out.append(f"pub(super) static LOW: [u16; COUNT] = [")
    out.append(wrap([f"0x{p & 0xFFFF:04X}" for p in prefixes], 14))
    out.append("];")
    out.append("")
    out.append("/// Index into `VENDORS` for each `LOW` entry.")
    out.append(f"pub(super) static VID: [{vid_ty}; COUNT] = [")
    out.append(wrap([str(idx[table[p]]) for p in prefixes], 24))
    out.append("];")
    out.append("")
    with open(out_path, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(out))

    by_count = Counter(table.values())
    with open(report_path, "w", encoding="utf-8") as f:
        f.write(f"registry entries: {total}\nkept: {len(prefixes)}\nvendors: {len(names)} (VID {vid_ty})\n")
        f.write(f"rules: {len(RULES)}  dead rules: {dead}\n")
        est = len(prefixes) * (2 + (1 if vid_ty == 'u8' else 2)) + 257 * 2 + sum(len(n) + 16 for n in names) + len(names)
        f.write(f"estimated static bytes: {est}\n\n")
        for n, c in by_count.most_common():
            f.write(f"{c:5d}  {n}  [{kind_of[n] or '-'}]\n")
            for o, k in matched_orgs[n].most_common():
                f.write(f"         {k:4d}  {o}\n")
        f.write("\n==== top unmatched organizations\n")
        for o, k in unmatched.most_common(300):
            f.write(f"{k:5d}  {o}\n")
    print(f"kept {len(prefixes)} OUIs, {len(names)} vendors, dead rules: {dead}")


if __name__ == "__main__":
    main()
