//! The tools: everything the user can do in Glassbox, for their AI. Each one reads the hubs the window reads and
//! goes through the same guards as its buttons.
//!
//! Conventions: names are verb_noun; keys say their unit (`memory_mb`, `percent`); what Windows or a device
//! doesn't report is left out; lists are short by default and say how much more there is; an error tells the AI
//! what to do next.

mod app;
mod gpu;
mod network;
mod storage;
mod system;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::json::{round, Json};
use super::tool::Tool;
use super::Ctx;
use crate::collector::Snapshot;

/// In a fixed order: AI apps cache the list, and a stable one keeps their prompts cached too.
pub fn all() -> &'static [Tool] {
    static ALL: OnceLock<Vec<Tool>> = OnceLock::new();
    ALL.get_or_init(|| [system::tools(), gpu::tools(), network::tools(), storage::tools(), app::tools()].into_iter().flatten().collect())
}

pub fn find(name: &str) -> Option<&'static Tool> {
    all().iter().find(|t| t.name == name)
}

// ------------------------------------------------------------------ shared by the tools

fn mb(bytes: u64) -> Json {
    round(bytes as f64 / (1u64 << 20) as f64, 1)
}

fn gb(bytes: u64) -> Json {
    round(bytes as f64 / (1u64 << 30) as f64, 2)
}

/// Bytes per second as MB/s.
fn mb_per_s(bps: f64) -> Json {
    round(bps / (1u64 << 20) as f64, 2)
}

/// Worth mentioning: it doesn't round to 0 MB/s.
fn moves(bps: f64) -> bool {
    bps >= 0.005 * (1u64 << 20) as f64
}

fn pct(v: f32) -> Json {
    round(f64::from(v), 1)
}

/// "2 more match. Raise limit or narrow the search." for a list that was cut.
fn more(total: usize, shown: usize) -> Option<String> {
    (total > shown).then(|| format!("{} more. Raise limit, or narrow it down.", total - shown))
}

/// The latest process sample; right after Glassbox opened, waits for the first one.
fn sample(cx: &Ctx) -> Result<(Arc<Snapshot>, Duration), String> {
    cx.wait(Duration::from_secs(5), || cx.back.ctl.live.latest()).ok_or_else(|| "Glassbox has just opened and is still reading the processes. Try again in a moment.".into())
}

/// Says how old readings are when the user has paused the refresh (otherwise they are a second or two old).
fn note_age(j: Json, age: Duration) -> Json {
    if age < Duration::from_secs(6) {
        return j;
    }
    j.with("paused", "The user has paused Glassbox's refresh; these readings are old. change_glassbox can resume it.").with("age_seconds", age.as_secs())
}

/// A path on one of this PC's drives, tidied up. Network paths are refused before anything touches them: just
/// looking at one signs in to whatever server it names.
fn local_path(p: &str) -> Result<String, String> {
    let p = p.trim().trim_matches('"').replace('/', "\\");
    let b = p.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return Err(format!("\"{}\" isn't a full path on a drive. Use one like C:\\Users\\name\\Videos.", super::plain(&p, 120)));
    }
    let rest = &p[2..];
    if !(rest.is_empty() || rest.starts_with('\\')) || rest.contains(['"', '<', '>', '|', '?', '*', ':']) || rest.chars().any(char::is_control) {
        return Err(format!("\"{}\" isn't a valid path.", super::plain(&p, 120)));
    }
    if rest.split('\\').any(|part| part == "." || part == "..") {
        return Err("Give the full path, without . or .. in it.".into());
    }
    let mut out = format!("{}:", (b[0] as char).to_ascii_uppercase());
    for part in rest.split('\\').filter(|s| !s.is_empty()) {
        out.push('\\');
        out.push_str(part);
    }
    if out.len() == 2 {
        out.push('\\');
    }
    Ok(out)
}

/// "C", "c:", "C:\" -> 'C'.
fn drive_letter(s: &str) -> Result<char, String> {
    let mut c = s.trim().chars();
    match (c.next(), c.as_str()) {
        (Some(l), "" | ":" | ":\\" | ":/") if l.is_ascii_alphabetic() => Ok(l.to_ascii_uppercase()),
        _ => Err(format!("\"{}\" isn't a drive letter. Use one like C.", super::plain(s, 40))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tool::{Kind, Risk};

    /// Limits AI apps are known to have: tool names with the server's in front stay under 64 characters, a
    /// schema under 5,000 bytes, and the whole list small enough not to crowd a conversation.
    #[test]
    fn tools_fit_the_apps_that_use_them() {
        let mut names = std::collections::HashSet::new();
        for t in all() {
            assert!(names.insert(t.name), "{} twice", t.name);
            assert!(t.name.len() <= 40 && t.name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'), "{}", t.name);
            assert!((3..=40).contains(&t.title.len()), "{}: {}", t.name, t.title);
            assert!((40..=900).contains(&t.about.len()), "{}: description of {}", t.name, t.about.len());
            let d = t.describe();
            assert!(d.text().len() < 4_000, "{}: {} bytes", t.name, d.text().len());
            assert!(!d.text().contains("anyOf") && !d.text().contains("$ref"));
            for a in &t.args {
                assert!(a.name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') && a.about.len() > 8, "{}.{}", t.name, a.name);
                if let Kind::OneOf(w) = a.kind {
                    assert!(!w.is_empty() && w.iter().all(|w| *w == w.to_ascii_lowercase()), "{}.{}", t.name, a.name);
                }
            }
            // What changes the PC says why, so the user can decide; what only looks never claims to destroy.
            assert_eq!(t.risk == Risk::Change, t.args.iter().any(|a| a.name == "reason"), "{}", t.name);
            assert!(!(t.destroys && t.risk != Risk::Change), "{}", t.name);
        }
        let list: usize = all().iter().map(|t| t.describe().text().len()).sum();
        assert!(list < 40_000, "the tool list is {list} bytes");
        assert!((20..=30).contains(&all().len()), "{} tools", all().len());
    }

    #[test]
    fn paths_stay_on_local_drives() {
        let ok = |p: &str| local_path(p).unwrap();
        assert_eq!(ok(r"c:\Users\me\"), r"C:\Users\me");
        assert_eq!(ok("D:/Games//Steam/"), r"D:\Games\Steam");
        assert_eq!(ok("e:"), r"E:\");
        assert_eq!(ok(r#""C:\Program Files\x""#), r"C:\Program Files\x");
        for bad in [
            "", "x", "Videos", r"\Users", r"\\server\share", r"\\?\C:\x", r"\\.\PhysicalDrive0", "//evil/x", r"C:x", r"C:\a\..\Windows", r"C:\a\.\b", r"C:\a?b", r"C:\a*",
            "C:\\a\"b", r"C:\a:stream", "C:\\a\nb", r"shell:startup", "ms-settings:", "http://x",
        ] {
            assert!(local_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn drive_letters() {
        assert_eq!((drive_letter("c"), drive_letter("D:"), drive_letter(" e:\\ ")), (Ok('C'), Ok('D'), Ok('E')));
        assert!(drive_letter("").is_err() && drive_letter("CD").is_err() && drive_letter("1:").is_err() && drive_letter(r"C:\x").is_err());
    }
}
