//! From a click to the changed file and back, in made-up user folders.

use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::apps::APPS;
use super::*;
use crate::mcp::json::quote;

/// A new empty folder for one test: under GLASSBOX_TEST_SCRATCH if set, else the temp folder.
pub fn scratch(case: &str) -> PathBuf {
    let base = crate::storage::actions::test_folder();
    let p = base.join(format!("glassbox-{case}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).expect("scratch folder");
    p
}

/// Writes a file, and makes the folders it is in.
pub fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Paths of a Glassbox.exe that are easy to get wrong.
pub const ODD_PATHS: &[&str] = &[
    r"C:\Users\alex\Desktop\Glassbox.exe",
    r"C:\Program Files (x86)\Glass & Box\Glassbox.exe",
    r"D:\it's 100% [new] {x}\Glassbox.exe",
    r"C:\Users\Zoë\Überblick\日本語 😀\Glassbox.exe",
    r"C:\a%PATH%b\%1\bang!x!\caret^\Glassbox.exe",
    r"C:\new\table\xray\u0041\Glassbox.exe",
    r"C:\semi;colon, comma=equals+plus~tick`$at@hash#\Glassbox.exe",
    r"\\nas\apps\Glassbox (2).exe",
    r"C:\'''\''\Glassbox.exe",
];

/// A made-up user with a Glassbox.exe.
struct Home {
    dir: PathBuf,
    exe: PathBuf,
}

impl Home {
    fn new(case: &str) -> Home {
        let dir = scratch(case);
        let exe = dir.join(r"Apps & Tools\Glassbox.exe");
        write(&exe, "");
        Home { dir, exe }
    }

    fn places(&self) -> Places {
        Places { exe: Some(self.exe.to_str().unwrap().into()), ..Places::inside(&self.dir) }
    }

    fn start(&self) -> Connector {
        self.start_with(self.places())
    }

    fn start_with(&self, places: Places) -> Connector {
        let c = Connector::with(&egui::Context::default(), Some(places), Vec::new(), false);
        assert!(c.looking() && c.view().is_empty());
        look_now(&c);
        assert!(!c.looking());
        c
    }

    fn write(&self, file: &str, text: &str) {
        write(&self.dir.join(file), text);
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.dir.join(file)).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// A look that doesn't wait for its turn.
fn look_now(c: &Connector) {
    lock(&c.inner.st).looked = None;
    c.look();
    until(|| !c.looking());
}

#[track_caller]
fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..3000 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("it never happened");
}

fn link(c: &Connector, id: &str) -> Link {
    c.view().iter().find(|a| a.id == id).unwrap_or_else(|| panic!("no {id}")).link.clone()
}

/// The link once the work is done.
fn settled(c: &Connector, id: &str) -> Link {
    until(|| link(c, id) != Link::Working);
    link(c, id)
}

fn connect(c: &Connector, id: &'static str) -> Link {
    c.connect(id);
    settled(c, id)
}

fn disconnect(c: &Connector, id: &'static str) -> Link {
    c.disconnect(id);
    settled(c, id)
}

fn failed(l: Link) -> String {
    let Link::Failed(why) = l else { panic!("{l:?}") };
    why
}

/// Forgets what the user has to do next, as if Glassbox had been closed and opened again.
fn reopen(c: &Connector) {
    c.edit(|s| s.notes.clear());
}

const JSONC: &str = "// alex's settings\r\n{\r\n\t\"apiKey\": \"sk-made-up-0123\", // keep this\r\n\t\"mcpServers\": {\r\n\t\t\"files\": { \"command\": \"npx\", \"env\": { \"TOKEN\": \"made-up\" } },\r\n\t},\r\n\t\"n\": 1.50,\r\n}\r\n";
const JSON: &str = "{\n  \"apiKey\": \"sk-made-up-0123\",\n  \"mcpServers\": {\n    \"files\": {\n      \"command\": \"npx\",\n      \"env\": {\n        \"TOKEN\": \"made-up\"\n      }\n    }\n  }\n}";
const OPENCODE: &str = "{\n  // alex's\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"mcp\": {\n    \"servers\": {}\n  }\n}\n";
const CODEX: &str = "model = \"gpt\"\n\n# work\n[projects.'C:\\work']\ntrust_level = \"trusted\"\n\n[mcp_servers.files]\ncommand = \"npx\"\nenv = { TOKEN = \"made-up\" }\n";

#[test]
fn every_app_there_and_back() {
    let home = Home::new("connect-all");
    let files = [
        ("claude-desktop", "AppData/Roaming/Claude/claude_desktop_config.json", JSON),
        ("codex", ".codex/config.toml", CODEX),
        ("opencode", ".config/opencode/opencode.jsonc", OPENCODE),
        ("lm-studio", ".lmstudio/mcp.json", "{\n  \"mcpServers\": {}\n}"),
        ("cursor", ".cursor/mcp.json", JSON),
        ("devin", "AppData/Roaming/devin/mcp_config.json", JSONC),
        ("gemini", ".gemini/settings.json", JSONC),
    ];
    for (_, file, text) in files {
        home.write(file, text);
    }
    let c = home.start();
    assert_eq!(c.view().iter().map(|a| a.id).collect::<Vec<_>>(), files.map(|f| f.0));
    for (id, file, text) in files {
        assert_eq!(link(&c, id), Link::Off);
        let next = apps::app(id).unwrap().next;
        assert_eq!(connect(&c, id), Link::Done(next.into()), "{id}");
        let new = home.read(file);
        assert!(new.contains("Glassbox.exe") && new.contains("--mcp") && !new.contains("127.0.0.1"), "{new}");
        // A second click changes nothing.
        assert_eq!(connect(&c, id), Link::Done(next.into()));
        assert_eq!(home.read(file), new);
        reopen(&c);
        assert_eq!(link(&c, id), Link::On);
        assert_eq!(disconnect(&c, id), Link::Off);
        assert_eq!(home.read(file), text, "{id}");
        assert_eq!(disconnect(&c, id), Link::Off);
        assert_eq!(home.read(file), text);
        // Nothing is left lying around.
        assert_eq!(fs::read_dir(home.dir.join(file).parent().unwrap()).unwrap().count(), 1);
    }
}

#[test]
fn makes_the_file_but_not_the_folder() {
    let home = Home::new("connect-new");
    fs::create_dir_all(home.dir.join(".cursor")).unwrap();
    fs::create_dir_all(home.dir.join(".codex")).unwrap();
    home.write("bin/opencode.cmd", "");
    let c = home.start();
    assert_eq!(connect(&c, "cursor"), Link::Done("Restart Cursor to use it.".into()));
    let exe = quote(home.exe.to_str().unwrap());
    assert_eq!(home.read(".cursor/mcp.json"), format!("{{\n  \"mcpServers\": {{\n    \"glassbox\": {{\n      \"type\": \"stdio\",\n      \"command\": {exe},\n      \"args\": [\"--mcp\"]\n    }}\n  }}\n}}\n"));
    assert_eq!(connect(&c, "codex"), Link::Done("Restart Codex to use it.".into()));
    assert_eq!(home.read(".codex/config.toml"), format!("[mcp_servers.glassbox]\ncommand = '{}'\nargs = [\"--mcp\"]\n", home.exe.display()));
    // OpenCode is installed, but was never opened.
    assert_eq!(failed(connect(&c, "opencode")), "OpenCode has no settings folder yet. Open it once, then try again.");
    assert!(!home.dir.join(".config").exists());
}

#[test]
fn a_glassbox_that_was_moved() {
    let home = Home::new("connect-moved");
    let old = quote(home.dir.join(r"Old\Glassbox.exe").to_str().unwrap());
    let text = format!("{{\n  \"mcpServers\": {{\n    \"glassbox\": {{\n      \"command\": {old}, // mine\n      \"args\": [\"--mcp\"],\n      \"timeout\": 90000\n    }}\n  }}\n}}\n");
    home.write(".lmstudio/mcp.json", &text);
    home.write(".gemini/settings.json", r#"{"mcpServers": {"glassbox": {"httpUrl": "http://127.0.0.1:1/mcp", "headers": {"Authorization": "Bearer old"}}}}"#);
    home.write(".cursor/mcp.json", &format!(r#"{{"mcpServers": {{"glassbox": {{"url": "http://127.0.0.1:{}/mcp"}}}}}}"#, crate::mcp::PORT));
    let c = home.start();
    assert_eq!(link(&c, "lm-studio"), Link::Moved);
    assert_eq!(link(&c, "gemini"), Link::Moved);
    assert_eq!(link(&c, "cursor"), Link::On);
    assert_eq!(connect(&c, "lm-studio"), Link::Done("Restart LM Studio to use it.".into()));
    assert_eq!(home.read(".lmstudio/mcp.json"), text.replace(&old, &quote(home.exe.to_str().unwrap())));
    assert!(matches!(connect(&c, "gemini"), Link::Done(_)));
    assert!(!home.read(".gemini/settings.json").contains("Bearer"));
    // It is moved again while Glassbox is open.
    reopen(&c);
    assert_eq!(link(&c, "lm-studio"), Link::On);
    fs::rename(&home.exe, home.dir.join("Glassbox.exe")).unwrap();
    look_now(&c);
    assert_eq!(link(&c, "lm-studio"), Link::Moved);
    assert_eq!(failed(connect(&c, "lm-studio")), "Glassbox.exe was moved while it was open. Close Glassbox, open it again, then try again.");
    // Any Glassbox.exe will do.
    let other = home.dir.join("glassbox (2).exe");
    fs::write(&other, "").unwrap();
    home.write(".lmstudio/mcp.json", &format!(r#"{{"mcpServers": {{"glassbox": {{"command": {}}}}}}}"#, quote(other.to_str().unwrap())));
    look_now(&c);
    assert_eq!(link(&c, "lm-studio"), Link::On);
}

#[test]
fn says_what_went_wrong_and_changes_nothing() {
    let home = Home::new("connect-fail");
    let f = home.dir.join(".gemini").join("settings.json");
    home.write(".gemini/settings.json", "");
    let c = home.start();
    let check = |text: &[u8], why: &str| {
        fs::write(&f, text).unwrap();
        let got = failed(connect(&c, "gemini"));
        assert!(got.starts_with(why), "{got}");
        assert_eq!(fs::read(&f).unwrap(), text);
        assert_eq!(fs::read_dir(f.parent().unwrap()).unwrap().count(), 1);
    };
    check(b"{\"a\": 1, \"b\"", "There\u{2019}s a mistake in its settings file");
    check(b"[]", "Its settings file is one that Glassbox can\u{2019}t change safely.");
    check(b"{\"mcpServers\": [\"a\"]}", "Its settings file is one that Glassbox can\u{2019}t change safely.");
    check(b"{\"a\": \"\xFF\"}", "Its settings file couldn\u{2019}t be read. Use \u{201c}Copy setup\u{201d} instead.");
    check(br#"{"mcpServers": {"glassbox": {"command": "npx", "args": ["other"]}}}"#, "It already has another \u{201c}glassbox\u{201d}");
    // Correct it, and it works.
    fs::write(&f, JSONC).unwrap();
    assert!(matches!(connect(&c, "gemini"), Link::Done(_)));
    let connected = home.read(".gemini/settings.json");

    // Another program holds on to it. "Try again" then does what failed: it disconnects.
    let other = OpenOptions::new().read(true).share_mode(1).open(&f).unwrap();
    assert_eq!(failed(disconnect(&c, "gemini")), "Its settings file is in use. Close Gemini CLI, then try again.");
    assert_eq!(failed(connect(&c, "gemini")), "Its settings file is in use. Close Gemini CLI, then try again.");
    assert_eq!(home.read(".gemini/settings.json"), connected);
    drop(other);
    assert_eq!(connect(&c, "gemini"), Link::Off);
    assert_eq!(home.read(".gemini/settings.json"), JSONC);
    // After that, "Connect" is that again.
    assert!(matches!(connect(&c, "gemini"), Link::Done(_)));

    // The message goes away when the user settles it by hand.
    let other = OpenOptions::new().read(true).share_mode(1).open(&f).unwrap();
    failed(disconnect(&c, "gemini"));
    drop(other);
    look_now(&c);
    assert!(matches!(link(&c, "gemini"), Link::Failed(_)));
    fs::write(&f, JSONC).unwrap();
    look_now(&c);
    assert_eq!(link(&c, "gemini"), Link::Off);
    // The app is gone.
    fs::remove_dir_all(f.parent().unwrap()).unwrap();
    c.connect("gemini");
    until(|| c.view().is_empty());
}

/// Every reason reads like a sentence for people.
#[test]
fn reasons_are_plain() {
    use Fail::*;
    for f in [Gone, NoFolder, Unreadable, Broken, Shape, Taken, InUse, Restless, ReadOnly, Denied, Full, Moved, Path, Refused, Slow, NoLink, HandsOff] {
        for (app, on) in APPS.iter().flat_map(|a| [(a, true), (a, false)]) {
            let t = f.text(app, on);
            // The list has room for three short lines.
            assert!(t.ends_with('.') && t.chars().count() <= 115 && !t.contains(['\'', '"', '{', '}', '_']) && !t.contains("..."), "{t}");
        }
    }
    for a in &APPS {
        assert!(a.next.ends_with('.') && a.next.contains(a.name.split(' ').next().unwrap()), "{}", a.next);
    }
}

// ------------------------------------------------------------------ Claude Code

/// Stands in for Claude Code. The claude.cmd below starts this test program with the arguments it got, and the
/// name of the file to change; otherwise there is nothing to do here.
#[test]
fn claude() {
    let Some(file) = std::env::var_os("GLASSBOX_FAKE_CLAUDE").map(PathBuf::from) else {
        return;
    };
    let args: Vec<String> = std::env::args().skip_while(|a| a != "--").skip(1).collect();
    let mut log = fs::read_to_string(file.with_extension("log")).unwrap_or_default();
    log += &format!("{}\n", args.join("|"));
    fs::write(file.with_extension("log"), log).unwrap();
    let text = fs::read_to_string(&file).unwrap_or_default();
    let path = ["mcpServers", "glassbox"];
    let there = jsonc::get(&text, &path).unwrap().is_some();
    let new = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["mcp", "add", "--scope", "user", "--transport", "stdio", "glassbox", "--", exe, "--mcp"] if !there => {
            // Something is wrong with the way this one starts programs.
            let exe = if exe.contains("mangled") { r"C:\nowhere\Glassbox.exe" } else { exe };
            jsonc::put(&text, &path, &json!({"type": "stdio", "command": exe, "args": ["--mcp"], "env": {}}))
        }
        ["mcp", "remove", "glassbox", "--scope", "user"] if there => jsonc::cut(&text, &path),
        _ => std::process::exit(1),
    };
    fs::write(&file, new.unwrap()).unwrap();
}

/// A claude.cmd like the ones npm makes.
fn fake_claude(home: &Home, folder: &str, extra: &str) {
    let shim = format!(
        "@ECHO off\r\nSET \"GLASSBOX_FAKE_CLAUDE={}\"\r\n{extra}GOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog={}\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\" --exact mcp::connect::tests::claude -- %*\r\n",
        home.dir.join(".claude.json").display(),
        std::env::current_exe().unwrap().display(),
    );
    write(&home.dir.join(folder).join("claude.cmd"), &shim);
}

/// What Claude Code keeps in its file, a project with a "glassbox" of its own included.
const CLAUDE: &str = "{\n  \"numStartups\": 7,\n  \"oauthAccount\": {\n    \"emailAddress\": \"alex@example.com\"\n  },\n  \"projects\": {\n    \"C:/work\": {\n      \"mcpServers\": {\n        \"glassbox\": {\n          \"command\": \"other\"\n        }\n      }\n    }\n  },\n  \"mcpServers\": {}\n}";

#[test]
fn claude_code_does_it_itself() {
    let mut home = Home::new("connect-claude");
    fake_claude(&home, "bin", "");
    home.write(".claude.json", CLAUDE);
    let c = home.start();
    assert_eq!(c.view().iter().map(|a| (a.name, a.link.clone())).collect::<Vec<_>>(), [("Claude Code", Link::Off)]);
    assert_eq!(connect(&c, "claude-code"), Link::Done("Start a new Claude Code session to use it.".into()));
    let exe = home.exe.to_str().unwrap().to_owned();
    let add = |exe: &str| format!("mcp|add|--scope|user|--transport|stdio|glassbox|--|{exe}|--mcp\n");
    const REMOVE: &str = "mcp|remove|glassbox|--scope|user\n";
    assert_eq!(home.read(".claude.log"), add(&exe));
    // There is nothing to do the second time, so it isn't even started.
    assert!(matches!(connect(&c, "claude-code"), Link::Done(_)));
    assert_eq!(home.read(".claude.log"), add(&exe));
    reopen(&c);
    assert_eq!(link(&c, "claude-code"), Link::On);
    assert_eq!(disconnect(&c, "claude-code"), Link::Off);
    assert_eq!(home.read(".claude.log"), add(&exe) + REMOVE);
    assert_eq!(home.read(".claude.json"), CLAUDE);
    assert_eq!(disconnect(&c, "claude-code"), Link::Off);
    assert_eq!(home.read(".claude.log"), add(&exe) + REMOVE);

    // Moved, from one odd folder to the next: the path arrives as it is, through cmd.exe and the script.
    for folder in ["Glass & Box (x86)", "it's 100% [new] {x}", "Zoë 日本語 😀", "a%PATH%b %1 %~dp0 bang!x! caret^", "semi;colon, comma=equals+plus~tick`$at@hash#", "plain"] {
        let next = home.dir.join(folder).join("Glassbox.exe");
        write(&next, "");
        fs::remove_file(&home.exe).unwrap();
        fs::remove_file(home.dir.join(".claude.log")).unwrap();
        let before = home.read(".claude.json") != CLAUDE;
        home.exe = next;
        let c = home.start();
        assert_eq!(link(&c, "claude-code"), if before { Link::Moved } else { Link::Off });
        assert!(matches!(connect(&c, "claude-code"), Link::Done(_)), "{folder}: {:?}", link(&c, "claude-code"));
        let exe = home.exe.to_str().unwrap();
        assert_eq!(home.read(".claude.log"), if before { REMOVE.to_owned() } else { String::new() } + &add(exe));
        assert!(home.read(".claude.json").contains(&quote(exe)));
    }
}

#[test]
fn claude_code_in_odd_places() {
    let home = Home::new("connect-claude-odd");
    // Its own folder has a name cmd.exe would misread: it isn't started.
    fake_claude(&home, "a%PATH%b", "");
    home.write(".claude.json", CLAUDE);
    let at = |folder: &str| home.start_with(Places { path: vec![home.dir.join(folder)], ..home.places() });
    // In the other one npm's own script stumbles over the & and what follows, whoever starts it.
    fake_claude(&home, "npm & (x86) co", "");
    for folder in ["a%PATH%b", "npm & (x86) co"] {
        let c = at(folder);
        assert_eq!(failed(connect(&c, "claude-code")), "Claude Code didn\u{2019}t accept it. Use \u{201c}Copy setup\u{201d} instead.");
        assert_eq!(home.read(".claude.json"), CLAUDE);
        assert!(!home.dir.join(".claude.log").exists());
    }
    // Other odd names are fine.
    fake_claude(&home, "npm (x86) !y! é's", "");
    let c = at("npm (x86) !y! é's");
    assert!(matches!(connect(&c, "claude-code"), Link::Done(_)), "{:?}", link(&c, "claude-code"));
    assert_eq!(disconnect(&c, "claude-code"), Link::Off);
    assert_eq!(home.read(".claude.json"), CLAUDE);
    // Its settings are somewhere else.
    fs::remove_file(home.dir.join(".claude.json")).unwrap();
    fs::remove_file(home.dir.join(".claude.log")).unwrap();
    fs::create_dir(home.dir.join("cc")).unwrap();
    fake_claude(&home, "bin", "SET \"GLASSBOX_FAKE_CLAUDE=%CLAUDE_CONFIG_DIR%\\.claude.json\"\r\n");
    let c = home.start_with(Places { claude: Some(home.dir.join("cc")), ..home.places() });
    assert!(matches!(connect(&c, "claude-code"), Link::Done(_)), "{:?}", link(&c, "claude-code"));
    assert!(home.read("cc/.claude.json").contains("Glassbox.exe") && !home.dir.join(".claude.json").exists());
}

#[test]
fn claude_code_does_not_do_it() {
    let home = Home::new("connect-claude-no");
    fake_claude(&home, "bin", "");
    let c = home.start();
    let log = home.dir.join(".claude.log");
    // With a file it can't read it would start all over: it isn't started. Nor for somebody else's entry.
    for (text, why) in [("{\"a\": 1", "There\u{2019}s a mistake"), (r#"{"mcpServers": {"glassbox": {"command": "npx"}}}"#, "It already has another")] {
        home.write(".claude.json", text);
        let got = failed(connect(&c, "claude-code"));
        assert!(got.starts_with(why), "{got}");
        assert_eq!(home.read(".claude.json"), text);
        assert_eq!(disconnect(&c, "claude-code") == Link::Off, text.ends_with('}'));
        assert_eq!(home.read(".claude.json"), text);
        assert!(!log.exists());
        reopen(&c);
    }
    // It says yes and does nothing, whether there is an old entry or not.
    let moved = CLAUDE.replace("\"mcpServers\": {}", "\"mcpServers\": {\"glassbox\": {\"command\": \"C:\\\\Old\\\\Glassbox.exe\", \"args\": [\"--mcp\"]}}");
    home.write("bin/claude.cmd", "@exit /b 0\r\n");
    for text in [CLAUDE, &moved] {
        home.write(".claude.json", text);
        assert_eq!(failed(connect(&c, "claude-code")), "Claude Code didn\u{2019}t accept it. Use \u{201c}Copy setup\u{201d} instead.");
        assert_eq!(home.read(".claude.json"), text);
    }
    assert_eq!(failed(disconnect(&c, "claude-code")), "Claude Code didn\u{2019}t accept it. Remove \u{201c}glassbox\u{201d} in Claude Code instead.");
    home.write(".claude.json", CLAUDE);
    // It gets the path wrong: that entry is taken out again.
    fake_claude(&home, "bin", "");
    let bad = home.dir.join("mangled").join("Glassbox.exe");
    write(&bad, "");
    let c = home.start_with(Places { exe: Some(bad.to_str().unwrap().into()), ..home.places() });
    assert!(failed(connect(&c, "claude-code")).starts_with("Claude Code can\u{2019}t read the path of Glassbox.exe."));
    assert_eq!(home.read(".claude.json"), CLAUDE);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
    // It takes too long. It isn't stopped, and what it does in the end shows.
    fake_claude(&home, "bin", "ping -n 4 127.0.0.1 >NUL\r\n");
    let c = home.start_with(Places { patience: Duration::from_millis(500), ..home.places() });
    assert_eq!(failed(connect(&c, "claude-code")), "Claude Code is taking long to answer. Try again in a minute.");
    until(|| home.read(".claude.json") != CLAUDE);
    std::thread::sleep(Duration::from_millis(300));
    look_now(&c);
    assert_eq!(link(&c, "claude-code"), Link::On);
}

// ------------------------------------------------------------------ VS Code

#[test]
fn vscode_asks_the_user() {
    let home = Home::new("connect-vscode");
    fs::create_dir_all(home.dir.join("AppData/Roaming/Code/User")).unwrap();
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let there = Arc::new(AtomicBool::new(true));
    let (o, t) = (opened.clone(), there.clone());
    let open = move |url: &str| {
        o.lock().unwrap().push(url.to_owned());
        t.load(Ordering::Relaxed)
    };
    let c = home.start_with(Places { open: Box::new(open), ..home.places() });
    assert_eq!(connect(&c, "vscode"), Link::Done("Confirm it in VS Code.".into()));
    assert_eq!(*opened.lock().unwrap(), [apps::install_link(home.exe.to_str().unwrap())]);
    look_now(&c);
    assert_eq!(link(&c, "vscode"), Link::Done("Confirm it in VS Code.".into()));
    // They changed their mind.
    assert_eq!(disconnect(&c, "vscode"), Link::Off);
    // They say yes: VS Code writes its file.
    assert_eq!(connect(&c, "vscode"), Link::Done("Confirm it in VS Code.".into()));
    let exe = quote(home.exe.to_str().unwrap());
    let text = format!("{{\n\t\"servers\": {{\n\t\t\"glassbox\": {{\n\t\t\t\"type\": \"stdio\",\n\t\t\t\"command\": {exe},\n\t\t\t\"args\": [\"--mcp\"]\n\t\t}}\n\t}},\n\t\"inputs\": []\n}}");
    home.write("AppData/Roaming/Code/User/mcp.json", &text);
    look_now(&c);
    assert_eq!(link(&c, "vscode"), Link::Done("Start a new chat in VS Code to use it.".into()));
    reopen(&c);
    assert_eq!(link(&c, "vscode"), Link::On);
    // An entry that is there is put right without asking again, in every file that has one.
    let old = text.replace("Apps & Tools", "Old");
    home.write("AppData/Roaming/Code/User/mcp.json", &old);
    home.write(".copilot/mcp-config.json", &old.replace("servers", "mcpServers"));
    look_now(&c);
    assert_eq!(link(&c, "vscode"), Link::Moved);
    assert_eq!(connect(&c, "vscode"), Link::Done("Start a new chat in VS Code to use it.".into()));
    assert_eq!(opened.lock().unwrap().len(), 2);
    assert_eq!(home.read("AppData/Roaming/Code/User/mcp.json"), text);
    assert_eq!(home.read(".copilot/mcp-config.json"), text.replace("servers", "mcpServers"));
    // Taken out of both.
    assert_eq!(disconnect(&c, "vscode"), Link::Off);
    assert_eq!(home.read("AppData/Roaming/Code/User/mcp.json"), "{\n\t\"servers\": {},\n\t\"inputs\": []\n}");
    assert_eq!(home.read(".copilot/mcp-config.json"), "{\n\t\"mcpServers\": {},\n\t\"inputs\": []\n}");
    // The link leads nowhere.
    there.store(false, Ordering::Relaxed);
    assert_eq!(failed(connect(&c, "vscode")), "VS Code couldn\u{2019}t be opened. Use \u{201c}Copy setup\u{201d} instead.");
}

// ------------------------------------------------------------------ looking and waiting

#[test]
fn looks_only_when_needed_and_draws_only_news() {
    let home = Home::new("connect-look");
    home.write(".gemini/settings.json", JSONC);
    home.write(".codex/config.toml", CODEX);
    let ctx = egui::Context::default();
    let drawn = Arc::new(AtomicU32::new(0));
    let d = drawn.clone();
    ctx.set_request_repaint_callback(move |_| {
        d.fetch_add(1, Ordering::Relaxed);
    });
    // How often a frame was asked for since the last time. (Until one is drawn, asking again doesn't count.)
    let asked = || {
        let n = drawn.load(Ordering::Relaxed);
        for _ in 0..4 {
            let _ = ctx.run(Default::default(), |_| {});
        }
        drawn.store(0, Ordering::Relaxed);
        n
    };
    asked();
    let c = Connector::with(&ctx, Some(home.places()), Vec::new(), false);
    let reads = || lock(c.inner.worker.as_ref().unwrap()).reads;
    let frames = |ms: u64| {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            c.look();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // A slow PC may need longer than that to read a file.
    let frames_until_read = |ms: u64, count: u32| {
        frames(ms);
        let end = Instant::now() + Duration::from_secs(60);
        while (reads() < count || lock(&c.inner.st).busy) && Instant::now() < end {
            frames(50);
        }
    };
    frames_until_read(500, 2);
    assert_eq!((c.view().len(), reads(), asked()), (2, 2, 1));
    // Nothing changes: no file is read, nothing is drawn, and there is no thread between the looks.
    frames(2500);
    assert_eq!((reads(), asked()), (2, 0));
    assert!(!lock(&c.inner.st).busy);
    // One file changes, but not in what it says about us: it is read, and nothing is drawn.
    home.write(".codex/config.toml", &format!("{CODEX}\n"));
    frames_until_read(2500, 3);
    assert_eq!((reads(), asked()), (3, 0));
    // Now it does.
    home.write(".codex/config.toml", "[mcp_servers.glassbox]\nurl = \"http://127.0.0.1:4527/mcp\"\n");
    frames_until_read(2500, 4);
    assert_eq!((reads(), asked(), link(&c, "codex")), (4, 1, Link::On));
}

#[test]
fn a_file_that_is_being_written() {
    let home = Home::new("connect-half");
    let entry = format!(r#"{{"mcpServers": {{"glassbox": {{"command": {}, "args": ["--mcp"]}}}}, "x": "#, quote(home.exe.to_str().unwrap()));
    home.write(".gemini/settings.json", &format!("{entry}1}}"));
    let c = home.start();
    assert_eq!(link(&c, "gemini"), Link::On);
    // Half of it, or nobody else gets in: it says what it said before.
    home.write(".gemini/settings.json", &entry);
    look_now(&c);
    assert_eq!(link(&c, "gemini"), Link::On);
    let f = home.dir.join(".gemini/settings.json");
    home.write(".gemini/settings.json", "{}");
    let other = OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
    look_now(&c);
    assert_eq!(link(&c, "gemini"), Link::On);
    drop(other);
    look_now(&c);
    assert_eq!(link(&c, "gemini"), Link::Off);
    // Broken for a while: it is, and isn't read again and again.
    home.write(".gemini/settings.json", &entry);
    fs::File::options().write(true).open(&f).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(60)).unwrap();
    look_now(&c);
    let reads = || lock(c.inner.worker.as_ref().unwrap()).reads;
    let before = reads();
    look_now(&c);
    assert_eq!((link(&c, "gemini"), reads()), (Link::Off, before));
}

#[test]
fn clicks_while_it_works() {
    let home = Home::new("connect-clicks");
    home.write(".gemini/settings.json", JSONC);
    home.write(".cursor/mcp.json", JSON);
    let c = home.start();
    // Nobody can click on what isn't there.
    c.connect("codex");
    c.connect("nonsense");
    // The file is held on to, so this takes a while.
    let other = OpenOptions::new().read(true).share_mode(0).open(home.dir.join(".gemini/settings.json")).unwrap();
    c.connect("gemini");
    assert_eq!(link(&c, "gemini"), Link::Working);
    // More clicks on it don't count, others wait for their turn.
    c.connect("gemini");
    c.disconnect("gemini");
    c.connect("cursor");
    assert_eq!(link(&c, "cursor"), Link::Working);
    assert!(lock(&c.inner.st).jobs.iter().filter(|j| matches!(j, Job::Set { .. })).count() <= 2);
    std::thread::sleep(Duration::from_millis(200));
    drop(other);
    assert!(matches!(settled(&c, "gemini"), Link::Done(_)));
    assert!(matches!(settled(&c, "cursor"), Link::Done(_)));
    until(|| !lock(&c.inner.st).busy);
    assert!(home.read(".gemini/settings.json").contains("Glassbox.exe"));
}

/// Two Glassbox windows and the app itself, all at the same file: whatever happens to our entry, nothing the app
/// has written is ever lost, and the file is whole at all times.
#[test]
fn everybody_at_once() {
    let home = Home::new("connect-crowd");
    let f = home.dir.join(".gemini/settings.json");
    home.write(".gemini/settings.json", "{\n  \"n\": 0,\n  \"mcpServers\": {}\n}");
    let stop = Arc::new(AtomicBool::new(false));
    let clicks = Arc::new(AtomicU32::new(0));
    let windows: Vec<_> = (0..2)
        .map(|_| {
            let (c, stop, clicks) = (home.start(), stop.clone(), clicks.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    connect(&c, "gemini");
                    disconnect(&c, "gemini");
                    clicks.fetch_add(2, Ordering::Relaxed);
                }
            })
        })
        .collect();
    let start = Instant::now();
    let mut n = 0;
    // For four seconds, or longer if a slow PC needs that to get anywhere.
    let enough = |n: i32| n > 20 && clicks.load(Ordering::Relaxed) > 10;
    while start.elapsed().as_secs() < 4 || (!enough(n) && start.elapsed().as_secs() < 90) {
        // The app writes in place, so for a moment the file is empty or half there.
        let text = file::patiently(|| file::read(&f)).unwrap().unwrap();
        assert_eq!(jsonc::get(&text, &["n"]).unwrap(), Some(json!(n)), "a change of the app is gone");
        let new = jsonc::put(&text, &["n"], &json!(n + 1)).unwrap();
        if fs::write(&f, new).is_ok() {
            n += 1;
        }
        std::thread::sleep(Duration::from_millis(n as u64 % 50));
    }
    stop.store(true, Ordering::Relaxed);
    windows.into_iter().for_each(|w| w.join().unwrap());
    println!("{n} changes by the app, {} clicks", clicks.load(Ordering::Relaxed));
    assert!(enough(n));
    assert_eq!(jsonc::get(&home.read(".gemini/settings.json"), &["n"]).unwrap(), Some(json!(n)));
    assert_eq!(fs::read_dir(f.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn automated_runs_change_nothing() {
    let home = Home::new("connect-auto");
    home.write(".gemini/settings.json", JSONC);
    let c = Connector::with(&egui::Context::default(), Some(home.places()), Vec::new(), true);
    look_now(&c);
    assert_eq!(failed(connect(&c, "gemini")), "This is an automated run of Glassbox, so nothing is changed.");
    assert_eq!(home.read(".gemini/settings.json"), JSONC);
}

#[test]
fn the_demo_only_pretends() {
    let c = Connector::with(&egui::Context::default(), None, demo(), true);
    assert!(!c.looking());
    let links = || c.view().iter().map(|a| a.link.clone()).collect::<Vec<_>>();
    let start = links();
    assert!(matches!(start[..], [Link::On, Link::Off, Link::Done(_), Link::Working, Link::Moved, Link::Failed(_)]));
    c.look();
    assert_eq!(links(), start);
    c.connect("claude-desktop");
    c.disconnect("claude-code");
    c.connect("opencode");
    assert_eq!(links()[..4], [Link::Working, Link::Working, start[2].clone(), Link::Working]);
    assert_eq!(settled(&c, "claude-desktop"), Link::Done("Quit Claude completely and open it again.".into()));
    assert_eq!(settled(&c, "claude-code"), Link::Off);
    assert_eq!(links()[2..], start[2..]);
}

/// Adds and cuts our entry in the settings of this PC, in memory only. Prints yes or no, never what is in them.
#[test]
#[ignore]
fn this_pc_in_memory_only() {
    let mut w = Worker::new(Places::here().unwrap());
    let start = Instant::now();
    let here = w.look();
    let first = start.elapsed();
    let start = Instant::now();
    (0..100).for_each(|_| drop(w.look()));
    println!("first look {first:.1?}, then {:.2?} each", start.elapsed() / 100);
    for (app, link) in here {
        for s in apps::spots(app, &w.places, &mut |n| w.places.program(n)).unwrap() {
            let Ok(Some(text)) = file::read(&s.file) else {
                println!("{}: {link:?}, no file", app.name);
                continue;
            };
            let clean = s.without(&text).ok().flatten().unwrap_or_else(|| text.clone());
            let new = s.with(&clean, app, r"C:\Apps & Tools\Glassbox.exe").ok().flatten();
            let back = new.as_ref().and_then(|t| s.without(t).ok().flatten());
            println!("{}: {link:?}, can be changed: {}, the same after undoing it: {}", app.name, new.is_some(), back.is_some_and(|t| t == clean));
        }
    }
}

#[test]
fn setup_to_paste() {
    let exe = std::env::current_exe().unwrap();
    let t = setup_text();
    assert_eq!(t, format!("{{\n  \"mcpServers\": {{\n    \"glassbox\": {{\n      \"command\": {},\n      \"args\": [\"--mcp\"]\n    }}\n  }}\n}}", quote(exe.to_str().unwrap())));
    assert!(Json::parse(&t).is_ok());
    assert_eq!(
        setup_by_address("http://127.0.0.1:4527/mcp", "0123abcd"),
        "{\n  \"mcpServers\": {\n    \"glassbox\": {\n      \"type\": \"http\",\n      \"url\": \"http://127.0.0.1:4527/mcp\",\n      \"headers\": {\n        \"Authorization\": \"Bearer 0123abcd\"\n      }\n    }\n  }\n}"
    );
}
