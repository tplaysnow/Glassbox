//! The AI apps Glassbox can set up: how to tell that they are on this PC, where their settings are, and what our
//! entry looks like in them.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{jsonc, toml, Fail};
use crate::mcp::json::{json, Json};

/// What our entry is called everywhere.
const NAME: &str = "glassbox";
/// Turns Glassbox.exe into the bridge (see `mcp::bridge`).
const FLAG: &str = "--mcp";

/// How an app is set up.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum By {
    /// Its own command does it.
    Command,
    /// By changing its settings file.
    File,
    /// A link opens the app, which asks the user.
    Link,
}

pub struct App {
    pub id: &'static str,
    pub name: &'static str,
    pub by: By,
    /// What the user does once it is set up.
    pub next: &'static str,
}

/// In the order they are listed.
pub static APPS: [App; 9] = [
    App { id: "claude-code", name: "Claude Code", by: By::Command, next: "Start a new Claude Code session to use it." },
    App { id: "claude-desktop", name: "Claude", by: By::File, next: "Quit Claude completely and open it again." },
    App { id: "codex", name: "Codex", by: By::File, next: "Restart Codex to use it." },
    App { id: "opencode", name: "OpenCode", by: By::File, next: "Ready to use in OpenCode." },
    App { id: "lm-studio", name: "LM Studio", by: By::File, next: "Restart LM Studio to use it." },
    App { id: "cursor", name: "Cursor", by: By::File, next: "Restart Cursor to use it." },
    App { id: "vscode", name: "VS Code", by: By::Link, next: "Start a new chat in VS Code to use it." },
    App { id: "devin", name: "Devin Desktop", by: By::File, next: "Start a new Devin session to use it." },
    App { id: "gemini", name: "Gemini CLI", by: By::File, next: "Restart Gemini CLI to use it." },
];

pub fn app(id: &str) -> Option<&'static App> {
    APPS.iter().find(|a| a.id == id)
}

// ------------------------------------------------------------------ this PC

/// Where things are on this PC. Tests make up their own, so they never come near anyone's real settings.
pub struct Places {
    pub home: PathBuf,
    pub roaming: PathBuf,
    pub local: PathBuf,
    /// The folders programs are looked for in.
    pub path: Vec<PathBuf>,
    /// For users who keep the settings of an app somewhere else.
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub opencode: Option<PathBuf>,
    /// This Glassbox.exe. None if its path can't be written as text.
    pub exe: Option<String>,
    /// Opens a link in the app it belongs to; false if there is none.
    pub open: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// How long the command of an app may take.
    pub patience: Duration,
}

impl Places {
    /// This PC as the environment describes it. None if that says nothing about the user's folder.
    ///
    /// GLASSBOX_MCP_HOME=<folder>: that folder instead, laid out like a user's, with programs in `bin` (testing).
    pub fn here() -> Option<Places> {
        Places::described_by(&|name| std::env::var_os(name))
    }

    fn described_by(env: &dyn Fn(&str) -> Option<OsString>) -> Option<Places> {
        // Whatever it says, real settings are out of reach then: even for a real Claude Code in there.
        if let Some(home) = env("GLASSBOX_MCP_HOME") {
            let home = std::path::absolute(home).ok()?;
            return Some(Places { claude: Some(home.clone()), ..Places::inside(&home) });
        }
        let dir = |name: &str| env(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let path = env("PATH").unwrap_or_default();
        // What is in WindowsApps are only stand-ins for Store apps. One called claude.exe is the wrong Claude.
        let usable = |d: &PathBuf| d.is_absolute() && !d.file_name().is_some_and(|n| n.eq_ignore_ascii_case("WindowsApps"));
        let places = Places::inside(&dir("USERPROFILE")?);
        Some(Places {
            roaming: dir("APPDATA").unwrap_or_else(|| places.roaming.clone()),
            local: dir("LOCALAPPDATA").unwrap_or_else(|| places.local.clone()),
            path: std::env::split_paths(&path).filter(usable).chain(places.path.last().cloned()).collect(),
            claude: dir("CLAUDE_CONFIG_DIR"),
            codex: dir("CODEX_HOME"),
            opencode: dir("OPENCODE_CONFIG_DIR").or_else(|| Some(dir("XDG_CONFIG_HOME")?.join("opencode"))),
            open: Box::new(open_link),
            ..places
        })
    }

    /// A user's folder that stands for itself: nothing outside is looked at, and links open nothing.
    pub fn inside(home: &Path) -> Places {
        Places {
            home: home.to_owned(),
            roaming: home.join(r"AppData\Roaming"),
            local: home.join(r"AppData\Local"),
            // The second is where Claude Code installs itself, whether PATH knows that or not.
            path: vec![home.join("bin"), home.join(r".local\bin")],
            claude: None,
            codex: None,
            opencode: None,
            exe: this_exe(),
            open: Box::new(|_| true),
            patience: Duration::from_secs(20),
        }
    }

    /// Looks for a program like the command prompt does. `name` may have its extension.
    pub fn program(&self, name: &str) -> Option<PathBuf> {
        let all = self.path.iter().flat_map(|d| ["", ".exe", ".cmd"].map(|ext| d.join(format!("{name}{ext}"))));
        all.into_iter().find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("cmd")) && p.is_file())
    }

    /// The file Claude Code keeps its servers in, among much else.
    fn claude_file(&self) -> PathBuf {
        // The place of old versions, which newer ones go on using if it is there.
        let old = self.claude.clone().unwrap_or_else(|| self.home.join(".claude")).join(".config.json");
        if old.is_file() { old } else { self.claude.as_ref().unwrap_or(&self.home).join(".claude.json") }
    }

    /// Claude keeps its settings in one of several places, depending on its version and where it came from. The
    /// newest file is the one in use.
    fn claude_desktop_file(&self) -> Option<PathBuf> {
        const FILE: &str = "claude_desktop_config.json";
        let named = |d: &PathBuf, start: &str| d.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with(start));
        let data = self.local.join("Claude-Data");
        let mut homes = vec![self.roaming.join("Claude")];
        // From the Microsoft Store.
        homes.extend(folders(&self.local.join("Packages")).filter(|d| named(d, "claude_")).map(|d| d.join(r"LocalCache\Roaming\Claude")));
        homes.extend(folders(&data).filter(|d| named(d, "claude_")));
        homes.retain(|d| d.is_dir());
        let files = folders(&data).chain(homes.iter().cloned()).chain([data.clone()]).map(|d| d.join(FILE)).filter(|f| f.is_file());
        newest(files).or_else(|| Some(newest(homes.into_iter()).or_else(|| Some(data).filter(|d| d.is_dir()))?.join(FILE)))
    }
}

fn folders(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path())
}

fn newest(of: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    of.max_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// The path of this Glassbox.exe.
pub fn this_exe() -> Option<String> {
    std::env::current_exe().ok()?.to_str().map(usual)
}

/// A path without the `\\?\` that some programs start others with.
fn usual(path: &str) -> String {
    match path.strip_prefix(r"\\?\") {
        Some(p) if p.as_bytes().get(1) == Some(&b':') => p.to_owned(),
        Some(p) if p.starts_with(r"UNC\") => format!(r"\{}", &p[3..]),
        _ => path.to_owned(),
    }
}

fn open_link(url: &str) -> bool {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_ANY};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let scheme = wide(url.split(':').next().unwrap_or_default());
    // For links nobody handles, Windows would offer to look for an app in the Store.
    // SAFETY: two zero-terminated strings; the other pointers may be null.
    let known = unsafe { RegGetValueW(HKEY_CLASSES_ROOT, scheme.as_ptr(), wide("URL Protocol").as_ptr(), RRF_RT_ANY, null_mut(), null_mut(), null_mut()) } == 0;
    known && crate::storage::actions::shell_execute("open", url, None).is_ok()
}

// ------------------------------------------------------------------ settings files

type List = &'static [&'static str];

/// A settings file, and where in it servers are listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    pub file: PathBuf,
    /// More than one if that changed between versions. The first one that is there is the one to add to.
    lists: &'static [List],
}

const USUAL: &[List] = &[&["mcpServers"]];
/// Version 2 has the first; version 1 only knows the second, which version 2 reads as well.
const OPENCODE: &[List] = &[&["mcp", "servers"], &["mcp"]];
const VSCODE: &[List] = &[&["servers"]];
const CODEX: &[List] = &[&["mcp_servers"]];

/// The settings files of `app` our entry can be in; a new one goes in the first. None if the app isn't on this PC.
/// `program` looks for a program.
pub fn spots(app: &App, p: &Places, program: &mut dyn FnMut(&'static str) -> Option<PathBuf>) -> Option<Vec<Spot>> {
    let usual = |file: PathBuf| Spot { file, lists: USUAL };
    let one = |dir: PathBuf, file: &str| dir.is_dir().then(|| vec![usual(dir.join(file))]);
    let kept = |elsewhere: &Option<PathBuf>, dir: &str| elsewhere.clone().filter(|d| d.is_dir()).unwrap_or_else(|| p.home.join(dir));
    match app.id {
        "claude-code" => program("claude").map(|_| vec![usual(p.claude_file())]),
        "claude-desktop" => p.claude_desktop_file().map(|f| vec![usual(f)]),
        "codex" => {
            let dir = kept(&p.codex, ".codex");
            dir.is_dir().then(|| vec![Spot { file: dir.join("config.toml"), lists: CODEX }])
        }
        "opencode" => {
            let dir = kept(&p.opencode, r".config\opencode");
            if !dir.is_dir() {
                program("opencode")?;
            }
            // It reads both, and the first of these has the last word.
            let files = ["opencode.jsonc", "opencode.json"].map(|f| dir.join(f));
            let mut there: Vec<PathBuf> = files.iter().filter(|f| f.is_file()).cloned().collect();
            if there.is_empty() {
                there.push(dir.join("opencode.json"));
            }
            Some(there.into_iter().map(|file| Spot { file, lists: OPENCODE }).collect())
        }
        "lm-studio" => {
            // It keeps a note of where its folder is: with old versions, and for some users, that is elsewhere.
            let note = fs::read_to_string(p.home.join(".lmstudio-home-pointer")).ok().map(|t| PathBuf::from(t.trim()));
            one(kept(&note.filter(|d| d.is_absolute()), ".lmstudio"), "mcp.json")
        }
        "cursor" => one(p.home.join(".cursor"), "mcp.json"),
        "vscode" => {
            let user = p.roaming.join(r"Code\User");
            if !user.is_dir() {
                return None;
            }
            let old = |dir: PathBuf| Spot { file: dir.join("mcp.json"), lists: VSCODE };
            let mut spots = vec![usual(p.home.join(r".copilot\mcp-config.json"))];
            let profiles: Vec<PathBuf> = folders(&user.join("profiles")).collect();
            spots.push(old(user));
            spots.extend(profiles.into_iter().map(old));
            Some(spots)
        }
        "devin" => one(p.roaming.join("devin"), "mcp_config.json"),
        "gemini" => one(p.home.join(".gemini"), "settings.json"),
        _ => None,
    }
}

impl Spot {
    fn toml(&self) -> bool {
        self.lists == CODEX
    }

    /// Our entry in `text`, and the list it is in.
    fn find(&self, text: &str) -> Result<Option<(List, Json)>, Fail> {
        for &list in self.lists {
            if let Some(e) = self.get(text, list)? {
                return Ok(Some((list, e)));
            }
        }
        Ok(None)
    }

    fn get(&self, text: &str, list: List) -> Result<Option<Json>, Fail> {
        if self.toml() { toml::get(text) } else { jsonc::get(text, &[list, &[NAME]].concat()) }
    }

    /// Is there an entry under our name in `text`, whatever it does?
    pub fn has(&self, text: &str) -> Result<bool, Fail> {
        Ok(self.find(text)?.is_some())
    }

    /// What `text` says about us.
    pub fn seen(&self, text: &str) -> Result<Seen, Fail> {
        Ok(self.find(text)?.map_or(Seen::Nothing, |(_, e)| Seen::of(&e)))
    }

    /// `text` with an entry that starts `exe`. None if it has one.
    pub fn with(&self, text: &str, app: &App, exe: &str) -> Result<Option<String>, Fail> {
        let new = &self.entry(app, exe);
        let Some((list, old)) = self.find(text)? else {
            return if self.toml() { toml::add(text, new) } else { jsonc::put(text, &[self.list(text)?, &[NAME]].concat(), new) }.map(Some);
        };
        if Seen::of(&old) == Seen::Other {
            return Err(Fail::Taken);
        }
        let Some(changes) = mend(&old, new) else {
            return if self.toml() { toml::add(&toml::cut(text)?, new) } else { jsonc::put(text, &[list, &[NAME]].concat(), new) }.map(Some);
        };
        let mut out: Option<String> = None;
        for (key, value) in changes {
            let text = out.as_deref().unwrap_or(text);
            out = Some(if self.toml() { toml::set(text, key, &value)? } else { jsonc::put(text, &[list, &[NAME, key]].concat(), &value)? });
        }
        Ok(out)
    }

    /// `text` without our entry. None if there is none.
    pub fn without(&self, text: &str) -> Result<Option<String>, Fail> {
        let mut out: Option<String> = None;
        for &list in self.lists {
            let text = out.as_deref().unwrap_or(text);
            if self.get(text, list)?.is_some_and(|e| Seen::of(&e) != Seen::Other) {
                out = Some(if self.toml() { toml::cut(text)? } else { jsonc::cut(text, &[list, &[NAME]].concat())? });
            }
        }
        Ok(out)
    }

    /// The list a new entry goes in: the first that is there, else the last.
    fn list(&self, text: &str) -> Result<List, Fail> {
        for &list in self.lists {
            // Somebody may have a server called "servers". This is how OpenCode tells.
            let server = |v: &Json| matches!(v.get("type").and_then(Json::as_str), Some("local" | "remote"));
            if jsonc::get(text, list)?.is_some_and(|v| v.as_obj().is_some() && !server(&v)) {
                return Ok(list);
            }
        }
        self.lists.last().copied().ok_or(Fail::Shape)
    }

    /// Our entry the way `app` wants it.
    fn entry(&self, app: &App, exe: &str) -> Json {
        match app.id {
            "opencode" => json!({"type": "local", "command": [exe, FLAG]}),
            "cursor" => json!({"type": "stdio", "command": exe, "args": [FLAG]}),
            "vscode" if self.lists == USUAL => json!({"type": "stdio", "command": exe, "args": [FLAG], "tools": ["*"]}),
            "vscode" => json!({"type": "stdio", "command": exe, "args": [FLAG]}),
            _ => usual_entry(exe),
        }
    }
}

/// Our entry as most apps want it.
pub fn usual_entry(exe: &str) -> Json {
    json!({"command": exe, "args": [FLAG]})
}

/// The link that opens VS Code's own page for adding our server.
pub fn install_link(exe: &str) -> String {
    let config = json!({"name": NAME, "type": "stdio", "command": exe, "args": [FLAG]}).text();
    let mut url = String::from("vscode:mcp/install?");
    for b in config.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            url.push(b as char);
        } else {
            url += &format!("%{b:02X}");
        }
    }
    url
}

/// The arguments that make Claude Code add us, and forget us again.
pub fn claude_add(exe: &str) -> [&str; 10] {
    ["mcp", "add", "--scope", "user", "--transport", "stdio", NAME, "--", exe, FLAG]
}
pub const CLAUDE_REMOVE: [&str; 5] = ["mcp", "remove", NAME, "--scope", "user"];

// ------------------------------------------------------------------ what an entry does

/// What the entry under our name does.
#[derive(Clone, PartialEq, Debug)]
pub enum Seen {
    Nothing,
    /// Starts this program.
    Program(String),
    /// Connects by address, on this port.
    Port(u16),
    /// Something that has nothing to do with this app: it is somebody else's, and not to be touched.
    Other,
}

const ADDRESS: [&str; 3] = ["url", "httpUrl", "serverUrl"];

impl Seen {
    pub fn of(entry: &Json) -> Seen {
        // The program and its arguments; OpenCode has them in one list.
        let words: Vec<&str> = match entry.get("command") {
            Some(Json::Str(s)) => std::iter::once(s.as_str()).chain(strings(entry.get("args"))).collect(),
            list => strings(list).collect(),
        };
        if let Some(first) = words.first() {
            // Some start it by way of another program (`cmd /c …`), and some give the file another name.
            let named = words.iter().find(|w| is_glassbox(w));
            return match named {
                Some(w) => Seen::Program(w.to_string()),
                None if words.contains(&FLAG) => Seen::Program(first.to_string()),
                None => Seen::Other,
            };
        }
        match ADDRESS.iter().find_map(|k| entry.get(k)?.as_str()) {
            Some(url) => local_port(url).map_or(Seen::Other, Seen::Port),
            None => Seen::Nothing,
        }
    }
}

fn strings(list: Option<&Json>) -> impl Iterator<Item = &str> {
    list.and_then(Json::as_arr).unwrap_or_default().iter().filter_map(Json::as_str)
}

/// Looks like the path of a Glassbox.exe: that, "glassbox (2).exe", or only "glassbox".
fn is_glassbox(word: &str) -> bool {
    let name = word.rsplit(['\\', '/']).next().unwrap_or_default().to_ascii_lowercase();
    name == NAME || (name.starts_with(NAME) && name.contains(".exe"))
}

/// The port of an address on this PC.
fn local_port(url: &str) -> Option<u16> {
    let rest = url.trim().strip_prefix("http://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    let (name, port) = host.rsplit_once(':').unwrap_or((host, "80"));
    matches!(name, "127.0.0.1" | "localhost" | "[::1]").then(|| port.parse().ok()).flatten()
}

/// What to change in our entry so that it starts the right program. Only that: what the user has added to it, a
/// longer time limit say, stays. None if it is of another kind and has to be replaced.
fn mend(old: &Json, new: &Json) -> Option<Vec<(&'static str, Json)>> {
    let kind = old.get("type").map_or(Some("stdio"), Json::as_str)?;
    if !matches!(kind, "stdio" | "local") || ADDRESS.iter().any(|k| old.get(k).is_some()) {
        return None;
    }
    let mut changes = Vec::new();
    match (old.get("command")?, new.get("command")?) {
        (Json::Str(a), Json::Str(b)) => {
            let args: Vec<&str> = strings(old.get("args")).collect();
            // Started by way of another program.
            if args.iter().any(|w| is_glassbox(w)) {
                return None;
            }
            if a != b {
                changes.push(("command", Json::from(b)));
            }
            if !args.contains(&FLAG) {
                changes.push(("args", new.get("args")?.clone()));
            }
        }
        (Json::Arr(a), Json::Arr(b)) => {
            let rest = a.get(1..)?;
            if rest.iter().filter_map(Json::as_str).any(is_glassbox) {
                return None;
            }
            let has_flag = rest.iter().any(|w| w.as_str() == Some(FLAG));
            let want = if has_flag { [&b[..1], rest].concat() } else { b.clone() };
            if *a != want {
                changes.push(("command", Json::Arr(want)));
            }
        }
        _ => return None,
    }
    Some(changes)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{scratch, write};
    use super::*;

    #[test]
    fn what_entries_do() {
        let of = |t: &str| Seen::of(&jsonc::tree(t).unwrap());
        let program = |p: &str| Seen::Program(p.into());
        assert_eq!(of(r#"{"command": "C:\\Apps\\Glassbox.exe", "args": ["--mcp"]}"#), program(r"C:\Apps\Glassbox.exe"));
        assert_eq!(of(r#"{"type": "local", "command": ["C:/Apps/glassbox (1).exe", "--mcp"], "enabled": false}"#), program("C:/Apps/glassbox (1).exe"));
        // Renamed, started by another program, all in one string, without its argument.
        assert_eq!(of(r#"{"command": "D:\\tools\\tm.exe", "args": ["--mcp"]}"#), program(r"D:\tools\tm.exe"));
        assert_eq!(of(r#"{"command": "cmd", "args": ["/c", "C:\\Glassbox.exe", "--mcp"]}"#), program(r"C:\Glassbox.exe"));
        assert_eq!(of(r#"{"command": "C:\\Glassbox.exe --mcp"}"#), program(r"C:\Glassbox.exe --mcp"));
        assert_eq!(of(r#"{"command": "glassbox"}"#), program("glassbox"));
        // By address.
        for (url, port) in [("http://127.0.0.1:4527/mcp", 4527), ("http://localhost:4527", 4527), ("http://[::1]:80/mcp?x", 80), ("http://127.0.0.1/mcp", 80)] {
            assert_eq!(of(&format!(r#"{{"type": "http", "url": "{url}"}}"#)), Seen::Port(port));
        }
        assert_eq!(of(r#"{"httpUrl": "http://127.0.0.1:4528/mcp"}"#), Seen::Port(4528));
        // Somebody else's.
        for t in [r#"{"command": "npx", "args": ["-y", "some-glassbox-server"]}"#, r#"{"url": "https://glassbox.example.com/mcp"}"#, r#"{"url": "http://127.0.0.1.example.com:4527/"}"#, r#"{"command": ["docker", "run", "x"]}"#] {
            assert_eq!(of(t), Seen::Other, "{t}");
        }
        for t in ["{}", "null", "1", "[]", r#"{"enabled": false}"#, r#"{"command": 1}"#, r#"{"command": []}"#] {
            assert_eq!(of(t), Seen::Nothing, "{t}");
        }
    }

    #[test]
    fn mending_keeps_what_the_user_added() {
        let new = usual_entry(r"C:\New\Glassbox.exe");
        let m = |t: &str| mend(&jsonc::tree(t).unwrap(), &new).map(|v| v.into_iter().map(|(k, v)| format!("{k}={}", v.text())).collect::<Vec<_>>());
        let exe = r#"command="C:\\New\\Glassbox.exe""#;
        assert_eq!(m(r#"{"command": "C:\\New\\Glassbox.exe", "args": ["--mcp"], "timeout": 5}"#), Some(vec![]));
        assert_eq!(m(r#"{"command": "C:\\Old\\Glassbox.exe", "args": ["--mcp", "-v"], "timeout": 5}"#), Some(vec![exe.into()]));
        assert_eq!(m(r#"{"type": "stdio", "command": "C:\\Old\\Glassbox.exe --mcp"}"#), Some(vec![exe.into(), r#"args=["--mcp"]"#.into()]));
        for t in [r#"{"url": "http://127.0.0.1:1/mcp"}"#, r#"{"type": "http", "command": "x"}"#, r#"{"command": "cmd", "args": ["/c", "Glassbox.exe", "--mcp"]}"#, r#"{"command": ["Glassbox.exe", "--mcp"]}"#, "{}", "null", r#"{"type": 1, "command": "x"}"#] {
            assert_eq!(m(t), None, "{t}");
        }
        let list = json!({"command": [r"C:\New\Glassbox.exe", "--mcp"]});
        let m = |old: Json| mend(&old, &list);
        assert_eq!(m(json!({"command": ["old", "--mcp", "-v"]})), Some(vec![("command", json!([r"C:\New\Glassbox.exe", "--mcp", "-v"]))]));
        assert_eq!(m(json!({"command": ["old"]})), Some(vec![("command", json!([r"C:\New\Glassbox.exe", "--mcp"]))]));
        assert_eq!(m(json!({"command": [r"C:\New\Glassbox.exe", "--mcp"]})), Some(vec![]));
        assert_eq!(m(json!({"command": []})), None);
        assert_eq!(m(json!({"command": "old"})), None);
    }

    /// Paths as people have them, in every language a path has to be written in.
    #[test]
    fn odd_paths_survive() {
        for path in super::super::tests::ODD_PATHS {
            for app in &APPS {
                let (file, lists) = match app.id {
                    "codex" => ("config.toml", CODEX),
                    "opencode" => ("opencode.json", OPENCODE),
                    _ => ("mcp.json", USUAL),
                };
                let spot = Spot { file: file.into(), lists };
                let text = spot.with("", app, path).unwrap().unwrap();
                assert_eq!(spot.seen(&text).unwrap(), Seen::Program(path.to_string()), "{text}");
                assert_eq!(spot.with(&text, app, path).unwrap(), None, "the second time there is nothing to do");
                // From one odd path to the next, in place.
                let moved = spot.with(&text, app, r"C:\Glassbox.exe").unwrap().unwrap();
                assert_eq!(spot.with(&moved, app, path).unwrap().map(|t| spot.seen(&t).unwrap()), Some(Seen::Program(path.to_string())));
            }
            let link = install_link(path);
            assert!(link.is_ascii() && !link.contains([' ', '"', '\\', '&']), "{link}");
        }
        assert_eq!(
            install_link(r"C:\path\to\Glassbox.exe"),
            "vscode:mcp/install?%7B%22name%22%3A%22glassbox%22%2C%22type%22%3A%22stdio%22%2C%22command%22%3A%22C%3A%5C%5Cpath%5C%5Cto%5C%5CGlassbox.exe%22%2C%22args%22%3A%5B%22--mcp%22%5D%7D"
        );
        assert_eq!(usual(r"\\?\C:\Apps\Glassbox.exe"), r"C:\Apps\Glassbox.exe");
        assert_eq!(usual(r"\\?\UNC\nas\apps\Glassbox.exe"), r"\\nas\apps\Glassbox.exe");
        assert_eq!(usual(r"\\?\Volume{1}\Glassbox.exe"), r"\\?\Volume{1}\Glassbox.exe");
        assert_eq!(usual(r"C:\é.exe"), r"C:\é.exe");
    }

    #[test]
    fn opencode_has_two_forms() {
        let spot = Spot { file: "opencode.jsonc".into(), lists: OPENCODE };
        let app = app("opencode").unwrap();
        let exe = r"C:\Apps\Glassbox.exe";
        let entry = json!({"type": "local", "command": [exe, "--mcp"]});
        let list = |text: &str| {
            let new = spot.with(text, app, exe).unwrap().unwrap();
            assert_eq!(spot.seen(&new).unwrap(), Seen::Program(exe.into()));
            assert!(!spot.without(&new).unwrap().unwrap().contains("glassbox"), "{new}");
            ["mcp.servers", "mcp"].into_iter().find(|l| {
                let path: Vec<&str> = l.split('.').chain(["glassbox"]).collect();
                jsonc::get(&new, &path).unwrap() == Some(entry.clone())
            })
        };
        assert_eq!(list(r#"{"mcp": {"servers": {}}}"#), Some("mcp.servers"));
        assert_eq!(list(r#"{"mcp": {"timeout": 5, "servers": {"a": {"type": "local", "command": ["a"]}}}}"#), Some("mcp.servers"));
        assert_eq!(list(r#"{"$schema": "https://opencode.ai/config.json"}"#), Some("mcp"));
        assert_eq!(list(r#"{"mcp": {}}"#), Some("mcp"));
        assert_eq!(list(r#"{"mcp": null}"#), Some("mcp"));
        assert_eq!(list(r#"{"mcp": {"a": {"type": "local", "command": ["a"]}}}"#), Some("mcp"));
        // A version 1 server that is called "servers".
        assert_eq!(list(r#"{"mcp": {"servers": {"type": "local", "command": ["a"]}}}"#), Some("mcp"));
        // It moved while in the old form: mended where it is. Taken out of both.
        let both = r#"{"mcp": {"glassbox": {"type": "local", "command": ["C:\\Old\\Glassbox.exe", "--mcp"]}, "servers": {}}}"#;
        assert_eq!(spot.with(both, app, exe).unwrap().unwrap(), both.replace("Old", "Apps"));
        let both = r#"{"mcp": {"glassbox": {"command": ["glassbox"]}, "servers": {"glassbox": {"command": ["glassbox"]}, "b": 1}}}"#;
        assert_eq!(spot.without(both).unwrap().unwrap(), r#"{"mcp": {"servers": {"b": 1}}}"#);
        assert_eq!(spot.with(r#"{"mcp": []}"#, app, exe), Err(Fail::Shape));
    }

    #[test]
    fn leaves_other_peoples_entries_alone() {
        for (file, lists, text) in [
            ("mcp.json", USUAL, r#"{"mcpServers": {"glassbox": {"command": "npx", "args": ["glassbox-photos"]}}}"#),
            ("config.toml", CODEX, "[mcp_servers.glassbox]\ncommand = \"npx\"\n"),
        ] {
            let spot = Spot { file: file.into(), lists };
            assert_eq!(spot.with(text, app("codex").unwrap(), r"C:\Glassbox.exe"), Err(Fail::Taken));
            assert_eq!(spot.without(text).unwrap(), None);
        }
    }

    #[test]
    fn replaces_entries_of_another_kind() {
        let app = app("codex").unwrap();
        let spot = Spot { file: "config.toml".into(), lists: CODEX };
        // Codex doesn't start with an address and a program in one entry, so nothing of the old one may stay.
        let text = "a = 1\n\n[mcp_servers.glassbox]\nurl = \"http://127.0.0.1:1/mcp\"\n\n[mcp_servers.glassbox.http_headers]\nAuthorization = \"Bearer x\"\n";
        assert_eq!(spot.with(text, app, r"C:\Glassbox.exe").unwrap().unwrap(), "a = 1\n\n[mcp_servers.glassbox]\ncommand = 'C:\\Glassbox.exe'\nargs = [\"--mcp\"]\n");
        // Moved: only the path changes.
        let text = "[mcp_servers.glassbox] # x\ncommand = 'C:\\Old\\Glassbox.exe'\nargs = [\"--mcp\"]\ntool_timeout_sec = 90\n[mcp_servers.glassbox.tools.end_process]\napproval_mode = \"approve\"\n";
        assert_eq!(spot.with(text, app, r"C:\Glassbox.exe").unwrap().unwrap(), text.replace(r"C:\Old\", r"C:\"));
    }

    #[test]
    fn finds_the_apps_that_are_here() {
        let home = scratch("connect-here");
        let p = Places::inside(&home);
        let here = |p: &Places| -> Vec<(&str, Vec<String>)> {
            let name = |s: Spot| s.file.strip_prefix(&home).unwrap().to_str().unwrap().replace('\\', "/");
            APPS.iter().filter_map(|a| Some((a.id, spots(a, p, &mut |n| p.program(n))?.into_iter().map(name).collect()))).collect()
        };
        let mk = |d: &str| fs::create_dir_all(home.join(d)).unwrap();
        assert!(here(&p).is_empty());
        // One after the other, in the order they are listed.
        write(&home.join("bin/claude.cmd"), "");
        for d in ["AppData/Roaming/Claude", ".codex", ".config/opencode", ".lmstudio", ".cursor", "AppData/Roaming/Code/User", "AppData/Roaming/devin", ".gemini"] {
            mk(d);
        }
        let all = here(&p);
        assert_eq!(all.iter().map(|a| a.0).collect::<Vec<_>>(), APPS.iter().map(|a| a.id).collect::<Vec<_>>());
        let files: Vec<String> = all.into_iter().flat_map(|a| a.1).collect();
        assert_eq!(
            files,
            [
                ".claude.json", "AppData/Roaming/Claude/claude_desktop_config.json", ".codex/config.toml", ".config/opencode/opencode.json", ".lmstudio/mcp.json", ".cursor/mcp.json",
                ".copilot/mcp-config.json", "AppData/Roaming/Code/User/mcp.json", "AppData/Roaming/devin/mcp_config.json", ".gemini/settings.json",
            ]
        );
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn finds_the_file_in_use() {
        let home = scratch("connect-files");
        let mut p = Places::inside(&home);
        let files = |p: &Places, id: &str| -> Vec<String> {
            let name = |s: Spot| s.file.strip_prefix(&home).unwrap().to_str().unwrap().replace('\\', "/");
            spots(app(id).unwrap(), p, &mut |n| p.program(n)).unwrap_or_default().into_iter().map(name).collect()
        };
        let mk = |d: &str| fs::create_dir_all(home.join(d)).unwrap();
        let old = |f: &str, hours: u64| {
            let at = std::time::SystemTime::now() - Duration::from_secs(hours * 3600);
            fs::File::options().write(true).open(home.join(f)).unwrap().set_modified(at).unwrap();
        };

        // Claude: an empty new folder doesn't win over the one of the Store version.
        mk("AppData/Local/Claude-Data");
        assert_eq!(files(&p, "claude-desktop"), ["AppData/Local/Claude-Data/claude_desktop_config.json"]);
        mk("AppData/Local/Packages/Claude_abc/LocalCache/Roaming/Claude");
        mk("AppData/Local/Packages/ClaudeOther");
        assert_eq!(files(&p, "claude-desktop"), ["AppData/Local/Packages/Claude_abc/LocalCache/Roaming/Claude/claude_desktop_config.json"]);
        // A file wins over folders, and the newest file over the others.
        let (roaming, store, data) = ("AppData/Roaming/Claude/claude_desktop_config.json", "AppData/Local/Packages/Claude_abc/LocalCache/Roaming/Claude/claude_desktop_config.json", "AppData/Local/Claude-Data/claude_x/claude_desktop_config.json");
        write(&home.join(roaming), "{}");
        old(roaming, 3);
        assert_eq!(files(&p, "claude-desktop"), [roaming]);
        write(&home.join(store), "{}");
        old(store, 2);
        assert_eq!(files(&p, "claude-desktop"), [store]);
        mk("AppData/Local/Claude-Data/logs");
        write(&home.join(data), "{}");
        assert_eq!(files(&p, "claude-desktop"), [data]);
        old(data, 9);
        assert_eq!(files(&p, "claude-desktop"), [store]);

        // OpenCode: here if its program is. Of two files, the one with comments goes first.
        assert_eq!(files(&p, "opencode"), [""; 0]);
        write(&home.join("bin/opencode.exe"), "");
        assert_eq!(files(&p, "opencode"), [".config/opencode/opencode.json"]);
        write(&home.join(".config/opencode/opencode.jsonc"), "{}");
        assert_eq!(files(&p, "opencode"), [".config/opencode/opencode.jsonc"]);
        write(&home.join(".config/opencode/opencode.json"), "{}");
        assert_eq!(files(&p, "opencode"), [".config/opencode/opencode.jsonc", ".config/opencode/opencode.json"]);
        mk("elsewhere/opencode");
        p.opencode = Some(home.join("elsewhere/opencode"));
        assert_eq!(files(&p, "opencode"), ["elsewhere/opencode/opencode.json"]);

        // LM Studio: where its note says, if that makes sense.
        mk(".lmstudio");
        mk(".cache/lm-studio");
        for (note, dir) in [(home.join(".cache/lm-studio").to_str().unwrap(), ".cache/lm-studio"), (r"C:\no\such\folder", ".lmstudio"), ("lm-studio", ".lmstudio"), ("", ".lmstudio")] {
            write(&home.join(".lmstudio-home-pointer"), &format!("{note}\n"));
            assert_eq!(files(&p, "lm-studio"), [format!("{dir}/mcp.json")]);
        }

        // Codex and Claude Code: where the user keeps their settings.
        mk(".codex");
        p.codex = Some(home.join("gone"));
        assert_eq!(files(&p, "codex"), [".codex/config.toml"]);
        mk("codex home");
        p.codex = Some(home.join("codex home"));
        assert_eq!(files(&p, "codex"), ["codex home/config.toml"]);
        assert_eq!(files(&p, "claude-code"), [""; 0]);
        write(&home.join("bin/claude.exe"), "");
        write(&home.join(".claude/.config.json"), "{}");
        assert_eq!(files(&p, "claude-code"), [".claude/.config.json"]);
        p.claude = Some(home.join("cc"));
        assert_eq!(files(&p, "claude-code"), ["cc/.claude.json"]);

        // VS Code: every profile has servers of its own.
        mk("AppData/Roaming/Code/User/profiles/1a2b");
        assert_eq!(files(&p, "vscode"), [".copilot/mcp-config.json", "AppData/Roaming/Code/User/mcp.json", "AppData/Roaming/Code/User/profiles/1a2b/mcp.json"]);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn reads_the_environment() {
        let places = |vars: &[(&str, &str)]| Places::described_by(&|name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.into()));
        let p = places(&[("USERPROFILE", r"C:\Users\alex"), ("PATH", r"C:\Windows;C:\Users\alex\AppData\Local\Microsoft\WindowsApps;tools;.;;D:\npm;C:\Users\alex\AppData\Local\Microsoft\WinGet\Links")]).unwrap();
        assert_eq!((p.home, p.roaming, p.local), (r"C:\Users\alex".into(), r"C:\Users\alex\AppData\Roaming".into(), r"C:\Users\alex\AppData\Local".into()));
        // No folders that depend on where Glassbox was started, and no stand-ins for Store apps.
        assert_eq!(p.path, [r"C:\Windows", r"D:\npm", r"C:\Users\alex\AppData\Local\Microsoft\WinGet\Links", r"C:\Users\alex\.local\bin"].map(PathBuf::from));
        assert_eq!((p.claude, p.codex, p.opencode), (None, None, None));
        let p = places(&[("USERPROFILE", r"C:\Users\alex"), ("APPDATA", r"D:\r"), ("LOCALAPPDATA", r"D:\l"), ("CLAUDE_CONFIG_DIR", r"D:\cc"), ("CODEX_HOME", "here"), ("XDG_CONFIG_HOME", r"D:\x")]).unwrap();
        assert_eq!((p.roaming, p.local, p.claude, p.codex, p.opencode), (r"D:\r".into(), r"D:\l".into(), Some(r"D:\cc".into()), None, Some(r"D:\x\opencode".into())));
        assert!(places(&[]).is_none() && places(&[("USERPROFILE", "alex")]).is_none());
        // The made-up folder, written in any way, and never the real one.
        for (home, want) in [(r"E:\t\home", Some(r"E:\t\home".into())), (r"t\home", Some(std::env::current_dir().unwrap().join(r"t\home"))), ("", None)] {
            let p = places(&[("GLASSBOX_MCP_HOME", home), ("USERPROFILE", r"C:\Users\alex"), ("PATH", r"C:\Windows"), ("CODEX_HOME", r"C:\codex")]);
            assert_eq!(p.as_ref().map(|p| p.home.clone()), want);
            assert!(p.is_none_or(|p| p.claude == Some(p.home) && p.codex.is_none() && !p.path.contains(&r"C:\Windows".into())));
        }
    }

    #[test]
    fn finds_programs() {
        let home = scratch("connect-path");
        let mut p = Places::inside(&home);
        p.path = vec![home.join("nowhere"), home.join("a"), home.join("b")];
        assert_eq!(p.program("claude"), None);
        write(&home.join("b/claude.exe"), "");
        write(&home.join("a/claude"), "for another shell");
        write(&home.join("a/claude.ps1"), "");
        assert_eq!(p.program("claude"), Some(home.join("b/claude.exe")));
        write(&home.join("a/claude.cmd"), "");
        assert_eq!(p.program("claude"), Some(home.join("a/claude.cmd")));
        assert_eq!(p.program("claude.exe"), Some(home.join("b/claude.exe")));
        let _ = fs::remove_dir_all(&home);
    }
}
