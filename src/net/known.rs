//! Devices remembered across runs: first-seen time and user-given names.
//! Stored in %APPDATA%\Glassbox\devices.tsv, one device per line:
//! `key \t first_seen \t last_seen \t custom_name \t label` (unix seconds; `\t`, `\n`, `\r`, `\\` escaped).
//! Unreadable lines are skipped; saving writes a temp file and renames it over the old one.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Keep the file small: beyond this, the longest-unseen unnamed devices are forgotten
/// (phones with rotating private MACs would otherwise grow it forever).
const MAX_ENTRIES: usize = 2000;
const HEADER: &str = "# Glassbox devices v1: key\tfirst_seen\tlast_seen\tcustom_name\tlabel";

#[derive(Clone, Debug, Default, PartialEq)]
struct Entry {
    first_seen: u64,
    last_seen: u64,
    name: Option<String>,
    label: Option<String>,
}

pub struct Store {
    map: HashMap<String, Entry>,
    /// None when %APPDATA% is unavailable: names still work for this session.
    path: Option<PathBuf>,
    /// Generation of the latest `snapshot`.
    taken: u64,
    /// Generation last written to disk. Held for the whole write, so writes never overlap and an older
    /// snapshot finishing late can't overwrite a newer file. Never taken on the UI thread.
    written: Arc<Mutex<u64>>,
}

/// The file's contents at one moment, to be written outside the store's lock (see `Store::snapshot`).
pub struct Snapshot {
    path: PathBuf,
    text: String,
    generation: u64,
    written: Arc<Mutex<u64>>,
}

impl Snapshot {
    /// Write the file (temp file + rename). Blocking file I/O: call it off the UI thread, without the store's
    /// lock held. Skipped when a newer snapshot was already written.
    pub fn write(self) {
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if *written >= self.generation {
            return;
        }
        *written = self.generation;
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("tsv.tmp");
        if std::fs::write(&tmp, self.text.as_bytes()).is_ok() && std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn store_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let mut p = PathBuf::from(appdata);
    p.push("Glassbox");
    p.push("devices.tsv");
    Some(p)
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

fn opt(s: &str) -> Option<String> {
    let s = unescape(s);
    (!s.trim().is_empty()).then_some(s)
}

fn parse(text: &str) -> HashMap<String, Entry> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        let key = unescape(f[0]).trim().to_owned();
        if key.is_empty() || key.len() > 64 {
            continue;
        }
        let num = |i: usize| f.get(i).and_then(|v| v.trim().parse::<u64>().ok());
        let (Some(first_seen), Some(last_seen)) = (num(1), num(2)) else {
            continue;
        };
        let entry = Entry {
            first_seen,
            last_seen: last_seen.max(first_seen),
            name: f.get(3).and_then(|v| opt(v)),
            label: f.get(4).and_then(|v| opt(v)),
        };
        map.insert(key, entry);
    }
    map
}

fn render(map: &HashMap<String, Entry>) -> String {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    let mut out = String::with_capacity(64 * (keys.len() + 1));
    out.push_str(HEADER);
    out.push('\n');
    for k in keys {
        let e = &map[k];
        out.push_str(&escape(k));
        out.push('\t');
        out.push_str(&e.first_seen.to_string());
        out.push('\t');
        out.push_str(&e.last_seen.to_string());
        out.push('\t');
        out.push_str(&escape(e.name.as_deref().unwrap_or("")));
        out.push('\t');
        out.push_str(&escape(e.label.as_deref().unwrap_or("")));
        out.push('\n');
    }
    out
}

impl Store {
    pub fn load() -> Self {
        let path = store_path();
        let map = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .map(|bytes| parse(&String::from_utf8_lossy(&bytes)))
            .unwrap_or_default();
        Store { map, path, taken: 0, written: Arc::default() }
    }

    /// Name the user gave this device, if any.
    pub fn name(&self, key: &str) -> Option<String> {
        self.map.get(key).and_then(|e| e.name.clone())
    }

    /// When the device was first ever seen (unix secs), if known.
    /// The best automatic name an earlier scan found for this device.
    pub fn label(&self, key: &str) -> Option<String> {
        self.map.get(key).and_then(|e| e.label.clone())
    }

    pub fn first_seen(&self, key: &str) -> Option<u64> {
        self.map.get(key).map(|e| e.first_seen).filter(|&t| t > 0)
    }

    /// True until the first device is remembered.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Set or clear the user's name for a device. Save with `snapshot` + `Snapshot::write` afterwards.
    pub fn set_name(&mut self, key: &str, name: Option<String>) {
        let name = name.map(|n| n.trim().replace(['\t', '\r', '\n'], " ")).filter(|n| !n.is_empty());
        match self.map.get_mut(key) {
            Some(e) => e.name = name,
            None if name.is_some() => {
                let now = crate::win::now_unix();
                self.map.insert(key.to_owned(), Entry { first_seen: now, last_seen: now, name, label: None });
            }
            None => {}
        }
    }

    /// Record a sighting. Returns true if the device had never been seen before.
    /// `label` is the best automatic name, kept so the file stays human-readable.
    pub fn seen(&mut self, key: &str, now: u64, label: Option<&str>) -> bool {
        let label = label.map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned);
        match self.map.get_mut(key) {
            Some(e) => {
                if e.first_seen == 0 {
                    e.first_seen = now;
                }
                e.last_seen = e.last_seen.max(now);
                if label.is_some() {
                    e.label = label;
                }
                false
            }
            None => {
                self.map.insert(key.to_owned(), Entry { first_seen: now, last_seen: now, name: None, label });
                true
            }
        }
    }

    /// Render the file's contents now (in memory, quick: call it under the lock); write it with
    /// `Snapshot::write` after releasing the lock. None when there is no file to save to.
    pub fn snapshot(&mut self) -> Option<Snapshot> {
        let path = self.path.clone()?;
        self.taken += 1;
        let text = if self.map.len() > MAX_ENTRIES {
            // Forget the longest-unseen unnamed devices.
            let mut unnamed: Vec<(&String, u64)> =
                self.map.iter().filter(|(_, e)| e.name.is_none()).map(|(k, e)| (k, e.last_seen)).collect();
            unnamed.sort_by_key(|&(_, t)| t);
            let drop: std::collections::HashSet<&String> =
                unnamed.iter().take(self.map.len() - MAX_ENTRIES).map(|&(k, _)| k).collect();
            let kept: HashMap<String, Entry> =
                self.map.iter().filter(|(k, _)| !drop.contains(k)).map(|(k, e)| (k.clone(), e.clone())).collect();
            render(&kept)
        } else {
            render(&self.map)
        };
        Some(Snapshot { path, text, generation: self.taken, written: self.written.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_tolerance() {
        let mut m = HashMap::new();
        m.insert(
            "aa:bb:cc:dd:ee:ff".to_owned(),
            Entry { first_seen: 10, last_seen: 20, name: Some("Tab\there\\x\nnl".into()), label: Some("Label".into()) },
        );
        m.insert("ip:192.168.1.5".to_owned(), Entry { first_seen: 5, last_seen: 6, name: None, label: None });
        let text = render(&m);
        let back = parse(&(text + "garbage line\n\tno key\t1\t2\nkey\tx\ty\n\u{0}\u{1}\n"));
        assert_eq!(back, m);
    }

    #[test]
    fn snapshots_write_in_order() {
        // A file this test creates inside the crate's own target folder, never %APPDATA%.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("known-test");
        let path = dir.join("devices.tsv");
        let _ = std::fs::remove_file(&path);
        let mut s = Store { map: HashMap::new(), path: Some(path.clone()), taken: 0, written: Arc::default() };
        s.set_name("aa:bb:cc:dd:ee:01", Some("Older".into()));
        let older = s.snapshot().unwrap();
        s.set_name("aa:bb:cc:dd:ee:01", Some("Newer".into()));
        let newer = s.snapshot().unwrap();
        // The newer write lands first; the older one, finishing late, must not replace it.
        newer.write();
        older.write();
        let back = parse(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(back["aa:bb:cc:dd:ee:01"].name.as_deref(), Some("Newer"));
        assert!(!path.with_extension("tsv.tmp").exists());
        // No file to save to: nothing to write.
        assert!(Store { map: HashMap::new(), path: None, taken: 0, written: Arc::default() }.snapshot().is_none());
        let _ = std::fs::remove_file(&path);
    }
}
