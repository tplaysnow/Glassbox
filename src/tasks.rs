//! Process families and ending processes, with the guards that every way of doing it shares: the Processes tab
//! and AI apps.

use std::collections::HashSet;

use crate::collector::{is_critical, ProcInfo, Snapshot};
use crate::win;

/// Ending these crashes or locks Windows, so Glassbox refuses.
const PROTECTED: &[&str] = &[
    "system",
    "registry",
    "secure system",
    "memory compression",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "lsaiso.exe",
    "winlogon.exe",
];

/// Windows can't run without it.
pub fn is_protected(p: &ProcInfo) -> bool {
    p.pid == 4 || PROTECTED.contains(&p.name.to_lowercase().as_str())
}

/// The process that started `p`, if it still runs. (A parent is older than its child; a younger process with
/// the parent's PID only reused the number.)
pub fn parent<'a>(snap: &'a Snapshot, p: &ProcInfo) -> Option<&'a ProcInfo> {
    p.ppid.and_then(|pp| snap.procs.iter().find(|q| q.pid == pp && q.pid != p.pid && q.start_time <= p.start_time))
}

/// The processes `p` started that still run.
pub fn children<'a>(snap: &'a Snapshot, p: &ProcInfo) -> impl Iterator<Item = &'a ProcInfo> {
    let (pid, start) = (p.pid, p.start_time);
    snap.procs.iter().filter(move |c| c.ppid == Some(pid) && c.pid != pid && c.start_time >= start)
}

/// Every descendant of `root`, deepest first.
pub fn descendants(snap: &Snapshot, root: u32) -> Vec<&ProcInfo> {
    let mut out = Vec::new();
    let mut stack: Vec<&ProcInfo> = snap.procs.iter().filter(|p| p.pid == root).collect();
    let mut seen = HashSet::from([root]);
    while let Some(cur) = stack.pop() {
        for c in children(snap, cur) {
            if seen.insert(c.pid) {
                out.push(c);
                stack.push(c);
            }
        }
    }
    out.reverse(); // deepest first
    out
}

/// Why `p` (with `tree`: and everything it started) can't be ended, if it can't.
pub fn refusal(snap: &Snapshot, p: &ProcInfo, tree: bool) -> Option<String> {
    // By name, and what Windows itself says it can't do without (some svchost.exe are, most aren't).
    let needed = |p: &ProcInfo| is_protected(p) || is_critical(p.pid);
    if needed(p) {
        return Some(format!("{} is critical to Windows. Glassbox won't end it.", p.name));
    }
    let bad = if tree { descendants(snap, p.pid).into_iter().find(|c| needed(c)) } else { None };
    bad.map(|c| format!("{} started {}, which is critical to Windows. Glassbox won't end that tree.", p.name, c.name))
}

/// Ends the process `snap` recorded as (`pid`, `create`), and with `tree` everything it started. Each one is
/// only ended if its PID still belongs to the process the snapshot recorded. Ok when all of them ended; the
/// message says what happened either way.
pub fn end(snap: &Snapshot, pid: u32, create: i64, tree: bool) -> Result<String, String> {
    let Some(p) = snap.procs.iter().find(|p| p.pid == pid && p.create == create) else {
        return Err("That process has already exited.".into());
    };
    if let Some(why) = refusal(snap, p, tree) {
        return Err(why);
    }
    let name = &p.name;
    let mut targets: Vec<(u32, i64)> = if tree { descendants(snap, pid).iter().map(|c| (c.pid, c.create)).collect() } else { Vec::new() };
    targets.push((pid, create));
    // Glassbox may be in that tree itself (Explorer starts most apps): it goes last, or it couldn't finish.
    let me = std::process::id();
    targets.sort_by_key(|t| t.0 == me);
    let (mut failures, mut last_err) = (0, String::new());
    for &(t, created) in &targets {
        if let Err(e) = win::kill(t, created) {
            failures += 1;
            last_err = e;
        }
    }
    let extra = targets.len() - 1;
    if failures == 0 {
        Ok(match extra {
            0 => format!("Ended {name}"),
            1 => format!("Ended {name} and 1 child process"),
            n => format!("Ended {name} and {n} child processes"),
        })
    } else if failures == targets.len() {
        Err(format!("Couldn't end {name}: {last_err}"))
    } else {
        Err(format!("Ended some of {name}'s tree; {failures} failed: {last_err}"))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// (pid, parent, name, start time), all fictional.
    pub fn snap(list: &[(u32, u32, &str, u64)]) -> Snapshot {
        let procs = list
            .iter()
            .map(|&(pid, ppid, name, start)| ProcInfo {
                pid,
                ppid: (ppid != 0).then_some(ppid),
                name: name.into(),
                exe: Some(format!(r"C:\Apps\{name}")),
                cmd: name.into(),
                user: Some("alex".into()),
                cpu: pid as f32 % 7.0,
                cores: 0.1,
                mem: u64::from(pid) << 20,
                read_ps: 0.0,
                write_ps: 0.0,
                start_time: start,
                create: start as i64 * 10_000_000,
                cpu_time_ms: 5,
            })
            .collect();
        Snapshot {
            procs,
            cpu_total: 12.0,
            per_core: vec![12.0; 4],
            logical: 4,
            physical: Some(2),
            cpu_brand: "Test CPU".into(),
            mem_used: 6 << 30,
            mem_total: 16 << 30,
            net_rx_ps: 0.0,
            net_tx_ps: 0.0,
            io_read_ps: 0.0,
            io_write_ps: 0.0,
            uptime: 100,
        }
    }

    #[test]
    fn families() {
        // 30's "child" 31 is older than it: 30 only reused its real parent's PID. 40 names itself as parent.
        let s = snap(&[(10, 0, "a.exe", 1), (11, 10, "b.exe", 2), (12, 11, "c.exe", 3), (13, 10, "d.exe", 2), (30, 10, "e.exe", 9), (31, 30, "f.exe", 5), (40, 40, "g.exe", 1)]);
        let by = |pid: u32| s.procs.iter().find(|p| p.pid == pid).unwrap();
        assert_eq!(parent(&s, by(12)).map(|p| p.pid), Some(11));
        assert!(parent(&s, by(31)).is_none() && parent(&s, by(40)).is_none() && parent(&s, by(10)).is_none());
        assert_eq!(children(&s, by(10)).map(|p| p.pid).collect::<Vec<_>>(), vec![11, 13, 30]);
        let d: Vec<u32> = descendants(&s, 10).iter().map(|p| p.pid).collect();
        assert_eq!(d.len(), 4);
        assert!(!d.contains(&31) && !d.contains(&10));
        let at = |pid: u32| d.iter().position(|&x| x == pid).unwrap();
        assert!(at(12) < at(11), "children end before their parents: {d:?}");
        assert!(descendants(&s, 40).is_empty() && descendants(&s, 999).is_empty());
    }

    #[test]
    fn critical_processes_are_refused() {
        let s = snap(&[(4, 0, "System", 1), (500, 4, "smss.exe", 2), (600, 0, "LSASS.exe", 2), (700, 0, "app.exe", 3), (701, 700, "winlogon.exe", 4), (800, 0, "ok.exe", 5)]);
        for pid in [4, 500, 600] {
            let p = s.procs.iter().find(|p| p.pid == pid).unwrap();
            let e = end(&s, pid, p.create, false).unwrap_err();
            assert!(e.contains("critical to Windows"), "{e}");
        }
        // A tree that holds one is refused as a whole; the process alone wouldn't be.
        let app = s.procs.iter().find(|p| p.pid == 700).unwrap();
        assert!(refusal(&s, app, true).unwrap().contains("winlogon.exe"));
        assert!(refusal(&s, app, false).is_none());
        // Not the process that was seen, or not there at all: nothing is touched.
        assert!(end(&s, 800, 1, false).unwrap_err().contains("already exited"));
        assert!(end(&s, 12345, 1, true).unwrap_err().contains("already exited"));
    }
}
