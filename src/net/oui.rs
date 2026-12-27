//! MAC address vendor lookup (IEEE OUI registry, filtered to vendors you'd find on a home or office network).
//!
//! The table is generated into `oui_data.rs` by `tools/oui_gen.py` (registry source and date in its header):
//! 18.5k OUIs under 345 short display names ("Apple", "TP-Link", "Philips Hue"…), about 80 KB of static data.
//! Layout: OUIs bucketed by first octet (`START`), each bucket a sorted run of the low two octets (`LOW`)
//! with a parallel vendor index (`VID`). A lookup is one bucket slice plus a binary search; no allocation.

use super::model::{DeviceKind, Mac, mac_is_random};

#[rustfmt::skip]
#[path = "oui_data.rs"]
mod data;

/// Manufacturer for a MAC address, e.g. "Apple", "Samsung", "TP-Link". None if unknown or randomized.
pub fn vendor(mac: &Mac) -> Option<&'static str> {
    data::VENDORS.get(lookup(mac)?).copied()
}

/// The kind of device this MAC's manufacturer almost always makes: Sonos → Speaker, Brother → Printer,
/// Hikvision → Camera, eero → Router, Espressif / Tuya → smart home… A weak hint for when nothing better
/// (mDNS, UPnP, open ports) identifies the device. None for unknown MACs and for brands that make many kinds
/// of device (Apple, Samsung, TP-Link, Amazon…).
pub fn kind_hint(mac: &Mac) -> Option<DeviceKind> {
    data::KINDS.get(lookup(mac)?).copied().filter(|k| *k != DeviceKind::Unknown)
}

/// Index into `data::VENDORS` for a globally administered unicast MAC whose OUI is in the table.
fn lookup(mac: &Mac) -> Option<usize> {
    // Randomized (locally administered), multicast / broadcast, or zeroed: there is no manufacturer to find.
    if mac_is_random(mac) || mac[0] & 0x01 != 0 || mac.iter().all(|&b| b == 0) {
        return None;
    }
    let b = mac[0] as usize;
    let (lo, hi) = (*data::START.get(b)? as usize, *data::START.get(b + 1)? as usize);
    let i = data::LOW.get(lo..hi)?.binary_search(&u16::from_be_bytes([mac[1], mac[2]])).ok()?;
    data::VID.get(lo + i).map(|&v| v as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac(s: &str) -> Mac {
        let mut m = [0u8; 6];
        let parts: Vec<u8> = s.split([':', '-']).map(|p| u8::from_str_radix(p, 16).unwrap()).collect();
        m.copy_from_slice(&parts);
        m
    }

    fn v(s: &str) -> Option<&'static str> {
        vendor(&mac(s))
    }

    #[test]
    fn well_known_prefixes() {
        assert_eq!(v("00:1C:B3:12:34:56"), Some("Apple"));
        assert_eq!(v("B8:27:EB:01:02:03"), Some("Raspberry Pi"));
        assert_eq!(v("DC:A6:32:01:02:03"), Some("Raspberry Pi"));
        assert_eq!(v("24:0A:C4:01:02:03"), Some("Espressif"));
        assert_eq!(v("00:50:56:C0:00:08"), Some("VMware"));
        assert_eq!(v("08:00:27:11:22:33"), Some("VirtualBox"));
        assert_eq!(v("00:15:5D:00:00:01"), Some("Hyper-V"));
        assert_eq!(v("3C:5A:B4:00:00:01"), Some("Google"));
        assert_eq!(v("00:17:88:00:00:01"), Some("Philips Hue"));
        assert_eq!(v("00:0E:58:00:00:01"), Some("Sonos"));
        assert_eq!(v("00:1B:63:00:00:01"), Some("Apple"));
        assert_eq!(v("F4:F5:D8:00:00:01"), Some("Google"));
        assert_eq!(v("FC:A6:67:00:00:01"), Some("Amazon"));
    }

    #[test]
    fn a_typical_pc_and_lan() {
        // Only the first three bytes name the maker; the rest is made up.
        // A Wi-Fi card and its Bluetooth PAN adapter.
        assert_eq!(v("BC:09:1B:00:00:01"), Some("Intel"));
        assert_eq!(v("BC:09:1B:00:00:05"), Some("Intel"));
        // Onboard Ethernet carries the motherboard maker's OUI, not the chip's.
        assert_eq!(v("D8:BB:C1:00:00:01"), Some("MSI"));
        // A Realtek card sold under TP-Link's OUI.
        assert_eq!(v("E4:C3:2A:00:00:01"), Some("TP-Link"));
        // A mesh router and speakers.
        assert_eq!(v("68:4A:76:00:00:01"), Some("eero"));
        assert_eq!(v("38:42:0B:00:00:01"), Some("Sonos"));
        assert_eq!(v("F0:F6:C1:00:00:01"), Some("Sonos"));
    }

    #[test]
    fn no_vendor_for_random_group_or_blank() {
        // Private (randomized) addresses, and VirtualBox / ZeroTier style locally administered ones.
        assert_eq!(v("02:00:00:00:00:01"), None);
        assert_eq!(v("06:11:22:00:00:01"), None);
        assert_eq!(v("0A:00:27:00:00:01"), None);
        assert_eq!(v("0E:AA:BB:00:00:01"), None);
        // Locally administered bit set on an otherwise-Apple prefix.
        assert_eq!(v("02:1C:B3:12:34:56"), None);
        // Multicast, broadcast, zero.
        assert_eq!(v("01:00:5E:7F:FF:FA"), None);
        assert_eq!(v("33:33:00:00:00:01"), None);
        assert_eq!(v("FF:FF:FF:FF:FF:FF"), None);
        assert_eq!(v("00:00:00:00:00:00"), None);
        assert_eq!(v("00:00:00:12:34:56"), None);
        // IEEE Registration Authority block (subdivided into MA-M / MA-S, not in the table).
        assert_eq!(v("70:B3:D5:00:00:01"), None);
    }

    #[test]
    fn kind_hints() {
        assert_eq!(kind_hint(&mac("F0:F6:C1:00:00:01")), Some(DeviceKind::Speaker));
        assert_eq!(kind_hint(&mac("68:4A:76:00:00:01")), Some(DeviceKind::Router));
        assert_eq!(kind_hint(&mac("24:0A:C4:01:02:03")), Some(DeviceKind::Iot));
        assert_eq!(kind_hint(&mac("B8:27:EB:01:02:03")), Some(DeviceKind::Computer));
        assert_eq!(kind_hint(&mac("00:1C:B3:12:34:56")), None);
        assert_eq!(kind_hint(&mac("02:00:00:00:00:01")), None);
    }

    #[test]
    fn table_is_well_formed() {
        assert!(data::COUNT >= 8_000, "only {} OUIs", data::COUNT);
        assert_eq!(data::START[0], 0);
        assert_eq!(data::START[256] as usize, data::COUNT);
        for b in 0..256 {
            let (lo, hi) = (data::START[b] as usize, data::START[b + 1] as usize);
            assert!(lo <= hi);
            // MA-L assignments are always globally administered unicast.
            assert!(b & 0x03 == 0 || lo == hi, "bucket {b:02X} not empty");
            assert!(data::LOW[lo..hi].windows(2).all(|w| w[0] < w[1]), "bucket {b:02X} unsorted");
        }
        assert!(data::VID.iter().all(|&i| (i as usize) < data::VENDORS.len()));
        let mut names: Vec<&str> = data::VENDORS.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), data::VENDORS.len(), "duplicate vendor names");
        assert!(data::VENDORS.iter().all(|n| !n.is_empty() && n.len() <= 24 && n.trim() == *n));
        // Every vendor is used by at least one OUI.
        let mut used = vec![false; data::VENDORS.len()];
        for &i in data::VID.iter() {
            used[i as usize] = true;
        }
        assert!(used.iter().all(|&u| u));
    }

    #[test]
    fn exhaustive_lookup_never_panics() {
        let mut hits = 0usize;
        for p in 0u32..(1 << 24) {
            let [_, a, b, c] = p.to_be_bytes();
            if vendor(&[a, b, c, 0x12, 0x34, 0x56]).is_some() {
                hits += 1;
            }
        }
        assert_eq!(hits, data::COUNT);
    }
}
