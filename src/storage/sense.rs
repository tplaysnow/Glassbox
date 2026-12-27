//! Windows Storage Sense settings (the user's automatic-cleanup configuration).
//!
//! Settings › System › Storage › Storage Sense keeps the user's choices as DWORDs under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\StorageSense\Parameters\StoragePolicy`:
//!
//! | value          | meaning                                                                          |
//! |----------------|----------------------------------------------------------------------------------|
//! | "01"           | Storage Sense on (1) / off (0) ("Automatic user content cleanup")                |
//! | "2048"         | how often it runs, in days: 1, 7, 30; 0 = during low free disk space             |
//! | "04"           | delete temporary files that apps aren't using                                    |
//! | "08" + "256"   | delete Recycle Bin files older than N days (switch + days; 0 days = never)       |
//! | "32" + "512"   | delete Downloads files not opened for N days (switch + days; 0 days = never)     |
//! | "02" + "128"   | make unused cloud files online-only after N days (switch + days); every cloud    |
//! |                | account (OneDrive, iCloud…) also has its own pair in a "Provider!SID!Account" subkey |
//!
//! Microsoft doesn't document these names; the mapping comes from widely used admin scripts and tutorials and
//! matches what Settings shows on a real PC (01=1, 2048=0, 04=1, 08=1/256=30, 32=0/512=0, 02=1/128=30 ⇔ "on,
//! when space is low, temp files on, Recycle Bin 30 days, Downloads never, cloud 30 days"). Other values ("1024",
//! "CloudfilePolicyConsent", "StoragePoliciesLastTrigger"…) are Windows' own bookkeeping and are never written.
//!
//! Organizations enforce Storage Sense through `HKLM\SOFTWARE\Policies\Microsoft\Windows\StorageSense`
//! (StorageSense.admx / Policy CSP "Storage"). When any of those values exist the settings are reported as managed,
//! the effective (enforced) values are shown, and Glassbox refuses to write.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, RRF_RT_REG_DWORD,
};

use super::actions::{reg_subkeys, wide};
use super::model::StorageSense;

const USER_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\StorageSense\Parameters\StoragePolicy";
const POLICY_KEY: &str = r"SOFTWARE\Policies\Microsoft\Windows\StorageSense";

const ENABLED: &str = "01";
const CLOUD_ON: &str = "02";
const TEMP_ON: &str = "04";
const RECYCLE_ON: &str = "08";
const DOWNLOADS_ON: &str = "32";
const CLOUD_DAYS: &str = "128";
const RECYCLE_DAYS: &str = "256";
const DOWNLOADS_DAYS: &str = "512";
const CADENCE: &str = "2048";

/// Every user value Glassbox reads (and the only ones it may write).
const USER_VALUES: [&str; 9] =
    [ENABLED, CADENCE, TEMP_ON, RECYCLE_ON, RECYCLE_DAYS, DOWNLOADS_ON, DOWNLOADS_DAYS, CLOUD_ON, CLOUD_DAYS];

const POL_ALLOW: &str = "AllowStorageSenseGlobal";
const POL_CADENCE: &str = "ConfigStorageSenseGlobalCadence";
const POL_TEMP: &str = "AllowStorageSenseTemporaryFilesCleanup";
const POL_RECYCLE: &str = "ConfigStorageSenseRecycleBinCleanupThreshold";
const POL_DOWNLOADS: &str = "ConfigStorageSenseDownloadsCleanupThreshold";
const POL_CLOUD: &str = "ConfigStorageSenseCloudContentDehydrationThreshold";
const POLICY_VALUES: [&str; 6] = [POL_ALLOW, POL_CADENCE, POL_TEMP, POL_RECYCLE, POL_DOWNLOADS, POL_CLOUD];

/// Longest threshold Windows accepts (days).
const MAX_DAYS: u32 = 365;

/// Ok(None) when the key or value doesn't exist (or isn't a DWORD); Err(win32 error) when it can't be read.
fn get_dword(root: HKEY, key: &str, name: &str) -> Result<Option<u32>, u32> {
    let (k, n) = (wide(key), wide(name));
    let mut v = 0u32;
    let mut cb = 4u32;
    let r = unsafe {
        RegGetValueW(root, k.as_ptr(), n.as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as *mut c_void, &mut cb)
    };
    match r {
        0 => Ok(Some(v)),
        // Not found (key or value), or a value of another type.
        2 | 3 | 1630 => Ok(None),
        e => Err(e),
    }
}

/// Raw registry state: user values, enforced policy values, and the first read error.
#[derive(Clone, Debug, Default)]
struct Raw {
    user: Vec<(&'static str, u32)>,
    policy: Vec<(&'static str, u32)>,
    error: Option<u32>,
}

fn read_raw() -> Raw {
    let mut raw = Raw::default();
    for name in USER_VALUES {
        match get_dword(HKEY_CURRENT_USER, USER_KEY, name) {
            Ok(Some(v)) => raw.user.push((name, v)),
            Ok(None) => {}
            Err(e) => {
                raw.error.get_or_insert(e);
            }
        }
    }
    // No global cloud setting yet: use the first cloud account's.
    if !raw.user.iter().any(|(k, _)| *k == CLOUD_ON) {
        if let Some(sub) = cloud_subkeys().first() {
            let key = format!(r"{USER_KEY}\{sub}");
            for name in [CLOUD_ON, CLOUD_DAYS] {
                if let Ok(Some(v)) = get_dword(HKEY_CURRENT_USER, &key, name) {
                    raw.user.push((name, v));
                }
            }
        }
    }
    for name in POLICY_VALUES {
        if let Ok(Some(v)) = get_dword(HKEY_LOCAL_MACHINE, POLICY_KEY, name) {
            raw.policy.push((name, v));
        }
    }
    raw
}

/// Per-cloud-account subkeys ("OneDrive!S-1-5-21-…!Personal|…", "iCloudDrive!…").
fn cloud_subkeys() -> Vec<String> {
    reg_subkeys(HKEY_CURRENT_USER, USER_KEY).into_iter().filter(|k| k.contains('!')).collect()
}

/// Effective settings from raw values. Defaults are Windows' own when a value was never written.
fn interpret(raw: &Raw) -> StorageSense {
    let u = |n: &str, default: u32| raw.user.iter().find(|(k, _)| *k == n).map_or(default, |(_, v)| *v);
    let p = |n: &str| raw.policy.iter().find(|(k, _)| *k == n).map(|(_, v)| *v);
    let days = |on: &str, days: &str, on_default: u32, days_default: u32| {
        if u(on, on_default) != 0 { u(days, days_default).min(MAX_DAYS) } else { 0 }
    };
    let mut s = StorageSense {
        available: raw.error.is_none(),
        managed: !raw.policy.is_empty(),
        enabled: u(ENABLED, 0) != 0,
        cadence_days: u(CADENCE, 0),
        delete_temp_files: u(TEMP_ON, 1) != 0,
        recycle_bin_days: days(RECYCLE_ON, RECYCLE_DAYS, 1, 30),
        downloads_days: days(DOWNLOADS_ON, DOWNLOADS_DAYS, 0, 0),
        cloud_days: days(CLOUD_ON, CLOUD_DAYS, 0, 0),
        error: raw.error.map(|e| format!("Storage Sense settings couldn't be read (error {e}).")),
    };
    match p(POL_ALLOW) {
        // Turned off by policy: the other policies have no effect.
        Some(0) => s.enabled = false,
        allow => {
            if allow.is_some() {
                s.enabled = true;
            }
            if let Some(v) = p(POL_CADENCE) {
                s.cadence_days = v;
            }
            if let Some(v) = p(POL_TEMP) {
                s.delete_temp_files = v != 0;
            }
            if let Some(v) = p(POL_RECYCLE) {
                s.recycle_bin_days = v.min(MAX_DAYS);
            }
            if let Some(v) = p(POL_DOWNLOADS) {
                s.downloads_days = v.min(MAX_DAYS);
            }
            if let Some(v) = p(POL_CLOUD) {
                s.cloud_days = v.min(MAX_DAYS);
            }
        }
    }
    s
}

pub fn read() -> StorageSense {
    interpret(&read_raw())
}

/// Registry writes that turn `cur` into `new`: (top-level values, cloud pair for every cloud account if changed).
/// Only what changed is written; a "never" choice writes the switch off and 0 days, like Settings does.
fn changes(cur: &StorageSense, new: &StorageSense) -> (Vec<(&'static str, u32)>, Option<[(&'static str, u32); 2]>) {
    let mut top = Vec::new();
    if new.enabled != cur.enabled {
        top.push((ENABLED, new.enabled as u32));
    }
    if new.cadence_days != cur.cadence_days {
        top.push((CADENCE, new.cadence_days));
    }
    if new.delete_temp_files != cur.delete_temp_files {
        top.push((TEMP_ON, new.delete_temp_files as u32));
    }
    if new.recycle_bin_days != cur.recycle_bin_days {
        top.push((RECYCLE_ON, (new.recycle_bin_days > 0) as u32));
        top.push((RECYCLE_DAYS, new.recycle_bin_days));
    }
    if new.downloads_days != cur.downloads_days {
        top.push((DOWNLOADS_ON, (new.downloads_days > 0) as u32));
        top.push((DOWNLOADS_DAYS, new.downloads_days));
    }
    let cloud = (new.cloud_days != cur.cloud_days).then(|| {
        let pair = [(CLOUD_ON, (new.cloud_days > 0) as u32), (CLOUD_DAYS, new.cloud_days)];
        top.extend(pair);
        pair
    });
    (top, cloud)
}

/// Writes DWORD values under HKCU\`key` (creating the key if needed). Only names from USER_VALUES.
fn write_values(key: &str, values: &[(&'static str, u32)]) -> Result<(), String> {
    if values.is_empty() {
        return Ok(());
    }
    let k = wide(key);
    let mut h: HKEY = null_mut();
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            k.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            std::ptr::null(),
            &mut h,
            null_mut(),
        )
    };
    if r != 0 {
        return Err(format!("Couldn't open the Storage Sense settings (error {r})."));
    }
    let mut result = Ok(());
    for (name, value) in values {
        if !USER_VALUES.contains(name) {
            continue;
        }
        let n = wide(name);
        let bytes = value.to_le_bytes();
        let r = unsafe { RegSetValueExW(h, n.as_ptr(), 0, REG_DWORD, bytes.as_ptr(), 4) };
        if r != 0 {
            result = Err(format!("Couldn't save the Storage Sense settings (error {r})."));
            break;
        }
    }
    unsafe { RegCloseKey(h) };
    result
}

/// `cur` with the settings the user changed between `base` and `new` (and only those) taken from `new`.
/// Everything else keeps `cur`'s value, so a change made meanwhile in Windows Settings isn't reverted.
fn rebase(cur: &StorageSense, base: &StorageSense, new: &StorageSense) -> StorageSense {
    let mut out = cur.clone();
    if new.enabled != base.enabled {
        out.enabled = new.enabled;
    }
    if new.cadence_days != base.cadence_days {
        out.cadence_days = new.cadence_days;
    }
    if new.delete_temp_files != base.delete_temp_files {
        out.delete_temp_files = new.delete_temp_files;
    }
    if new.recycle_bin_days != base.recycle_bin_days {
        out.recycle_bin_days = new.recycle_bin_days;
    }
    if new.downloads_days != base.downloads_days {
        out.downloads_days = new.downloads_days;
    }
    if new.cloud_days != base.cloud_days {
        out.cloud_days = new.cloud_days;
    }
    out
}

/// Write the user's Storage Sense changes: `base` is the settings as last read (what the user saw) and `new`
/// the same with the user's edits. Only the settings that differ between the two are written, on top of a
/// fresh read. Refuses when Storage Sense is managed by policy.
pub fn write(base: &StorageSense, new: &StorageSense) -> Result<(), String> {
    let cur = read();
    if cur.managed {
        return Err("Storage Sense is managed by your organization, so it can't be changed here.".into());
    }
    if !cur.available {
        return Err(cur.error.unwrap_or_else(|| "Storage Sense settings couldn't be read.".into()));
    }
    let want = rebase(&cur, base, new);
    let (top, cloud) = changes(&cur, &want);
    if top.is_empty() {
        return Ok(());
    }
    // Only values that are about to be written need to be valid.
    if want.cadence_days != cur.cadence_days && !matches!(want.cadence_days, 0 | 1 | 7 | 30) {
        return Err("Storage Sense can run every day, week or month, or when disk space is low.".into());
    }
    if top.iter().any(|(k, d)| [RECYCLE_DAYS, DOWNLOADS_DAYS, CLOUD_DAYS].contains(k) && *d > MAX_DAYS) {
        return Err(format!("Choose {MAX_DAYS} days or fewer."));
    }
    write_values(USER_KEY, &top)?;
    if let Some(pair) = cloud {
        for sub in cloud_subkeys() {
            write_values(&format!(r"{USER_KEY}\{sub}"), &pair)?;
        }
    }
    // Kept if every value written reads back as written (others may change meanwhile; they aren't ours).
    let after = read();
    if rebase(&after, &cur, &want) == after { Ok(()) } else { Err("Windows didn't keep the new Storage Sense settings.".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(user: &[(&'static str, u32)], policy: &[(&'static str, u32)]) -> Raw {
        Raw {
            user: user.to_vec(),
            policy: policy.to_vec(),
            error: None,
        }
    }

    /// Values as Settings writes them.
    const TYPICAL: [(&str, u32); 10] = [
        ("01", 1),
        ("2048", 0),
        ("04", 1),
        ("08", 1),
        ("256", 30),
        ("32", 0),
        ("512", 0),
        ("02", 1),
        ("128", 30),
        ("1024", 1),
    ];

    #[test]
    fn interprets_typical_values() {
        let s = interpret(&raw(&TYPICAL, &[]));
        assert!(s.available && !s.managed && s.enabled && s.delete_temp_files);
        assert_eq!((s.cadence_days, s.recycle_bin_days, s.downloads_days, s.cloud_days), (0, 30, 0, 30));
    }

    #[test]
    fn switches_and_defaults() {
        // Switch off ⇒ never, whatever the days say.
        let s = interpret(&raw(&[("08", 0), ("256", 60), ("32", 1), ("512", 14)], &[]));
        assert_eq!((s.recycle_bin_days, s.downloads_days), (0, 14));
        // Nothing configured: Windows' defaults.
        let s = interpret(&raw(&[], &[]));
        assert!(!s.enabled && s.delete_temp_files);
        assert_eq!((s.cadence_days, s.recycle_bin_days, s.downloads_days, s.cloud_days), (0, 30, 0, 0));
    }

    #[test]
    fn policies_override() {
        let s = interpret(&raw(&TYPICAL, &[(POL_ALLOW, 1), (POL_CADENCE, 7), (POL_DOWNLOADS, 60), (POL_TEMP, 0)]));
        assert!(s.managed && s.enabled && !s.delete_temp_files);
        assert_eq!((s.cadence_days, s.downloads_days, s.recycle_bin_days), (7, 60, 30));
        // Disabled globally: off, and the other policies don't apply.
        let s = interpret(&raw(&TYPICAL, &[(POL_ALLOW, 0), (POL_CADENCE, 1)]));
        assert!(s.managed && !s.enabled);
        assert_eq!(s.cadence_days, 0);
        // A single threshold policy also makes it managed.
        let s = interpret(&raw(&TYPICAL, &[(POL_RECYCLE, 0)]));
        assert!(s.managed && s.enabled);
        assert_eq!(s.recycle_bin_days, 0);
    }

    #[test]
    fn writes_only_changes() {
        let cur = interpret(&raw(&TYPICAL, &[]));
        assert_eq!(changes(&cur, &cur), (vec![], None));
        let mut new = cur.clone();
        new.recycle_bin_days = 0;
        new.cadence_days = 7;
        new.cloud_days = 60;
        let (top, cloud) = changes(&cur, &new);
        assert_eq!(top, vec![("2048", 7), ("08", 0), ("256", 0), ("02", 1), ("128", 60)]);
        assert_eq!(cloud, Some([("02", 1), ("128", 60)]));
    }

    /// A value changed in Windows Settings after Glassbox read the settings is never written back.
    #[test]
    fn writes_only_the_users_edit() {
        // Glassbox read Downloads = 30 days; the user then set it to Never in Settings.
        let base = interpret(&raw(&[("01", 1), ("04", 1), ("32", 1), ("512", 30), ("08", 1), ("256", 30)], &[]));
        let fresh = interpret(&raw(&[("01", 1), ("04", 1), ("32", 0), ("512", 0), ("08", 1), ("256", 60)], &[]));
        assert_eq!((base.downloads_days, fresh.downloads_days), (30, 0));
        // Back in Glassbox (stale copy on screen) the user turns temporary-file cleanup off.
        let mut new = base.clone();
        new.delete_temp_files = false;
        let want = rebase(&fresh, &base, &new);
        assert_eq!(changes(&fresh, &want), (vec![("04", 0)], None));
        assert_eq!((want.downloads_days, want.recycle_bin_days), (0, 60));
        // Unchanged settings write nothing, whatever the registry holds now.
        assert_eq!(changes(&fresh, &rebase(&fresh, &base, &base)), (vec![], None));
        // An edit that matches the registry already writes nothing either.
        let mut new = base.clone();
        new.recycle_bin_days = 60;
        assert_eq!(changes(&fresh, &rebase(&fresh, &base, &new)), (vec![], None));
        // Several queued edits on the same base are all applied, and only they are.
        let mut new = base.clone();
        new.cadence_days = 7;
        new.cloud_days = 14;
        let (top, cloud) = changes(&fresh, &rebase(&fresh, &base, &new));
        assert_eq!(top, vec![("2048", 7), ("02", 1), ("128", 14)]);
        assert_eq!(cloud, Some([("02", 1), ("128", 14)]));
    }

    /// The read-back check looks only at the values that were written.
    #[test]
    fn kept_checks_written_values_only() {
        let cur = interpret(&raw(&TYPICAL, &[]));
        let mut want = cur.clone();
        want.delete_temp_files = false;
        // Written value kept, another one changed meanwhile by Settings: still kept.
        let mut after = want.clone();
        after.downloads_days = 14;
        assert_eq!(rebase(&after, &cur, &want), after);
        // Written value not kept.
        let after = cur.clone();
        assert_ne!(rebase(&after, &cur, &want), after);
    }

    /// Round trip on the real registry with identical values only. Run explicitly:
    /// `cargo test sense -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn identical_round_trip() {
        let before = read_raw();
        println!("before: {:?}", before);
        assert!(before.error.is_none());
        // 1. The public API with unchanged settings writes nothing.
        let s = read();
        assert_eq!(write(&s, &s), Ok(()));
        // 2. Write back exactly the top-level values that exist, byte for byte.
        let existing: Vec<(&'static str, u32)> = USER_VALUES
            .iter()
            .filter_map(|n| get_dword(HKEY_CURRENT_USER, USER_KEY, n).ok().flatten().map(|v| (*n, v)))
            .collect();
        write_values(USER_KEY, &existing).expect("identical write");
        let after = read_raw();
        println!("after:  {:?}", after);
        let again: Vec<(&'static str, u32)> = USER_VALUES
            .iter()
            .filter_map(|n| get_dword(HKEY_CURRENT_USER, USER_KEY, n).ok().flatten().map(|v| (*n, v)))
            .collect();
        assert_eq!(existing, again);
        assert_eq!(read(), s);
    }
}
