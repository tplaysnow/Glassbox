//! The work itself, on a thread of its own: looking how the apps are set up, setting them up, and undoing it.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use super::apps::{self, claude_add, App, By, Places, Seen, Spot, APPS, CLAUDE_REMOVE};
use super::file::{self, patiently};
use super::text::blank;
use super::{jsonc, Fail, Link};
use crate::mcp::{Prefs, PORT};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// A program that wasn't found is looked for again after this: PATH can be long.
const SEARCH_AGAIN: Duration = Duration::from_secs(20);
/// A file that makes no sense and is older than this isn't being written right now: it is broken.
const SETTLED: Duration = Duration::from_secs(10);

/// How long a file is and when it was written; None if it isn't there.
type Stamp = Option<(u64, SystemTime)>;

/// What connecting an app has come to.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Done {
    Ready,
    /// The app asks the user first.
    Asks,
}

pub struct Worker {
    pub places: Places,
    /// What each settings file says about us, and its stamp when it was read.
    files: HashMap<PathBuf, (Stamp, Seen)>,
    /// Where programs are, and when they were looked for.
    programs: HashMap<&'static str, (Option<PathBuf>, Instant)>,
    /// Files read so far.
    #[cfg(test)]
    pub reads: u32,
}

impl Worker {
    pub fn new(places: Places) -> Worker {
        Worker {
            places,
            files: HashMap::new(),
            programs: HashMap::new(),
            #[cfg(test)]
            reads: 0,
        }
    }

    /// The apps on this PC and what their settings say. Only reads what has changed since the last time.
    pub fn look(&mut self) -> Vec<(&'static App, Link)> {
        let mut out = Vec::new();
        for app in &APPS {
            if let Some(spots) = self.spots(app) {
                let ours = spots.iter().map(|s| self.seen(s)).find(|s| matches!(s, Seen::Program(_) | Seen::Port(_)));
                out.push((app, ours.map_or(Link::Off, |s| self.link(&s))));
            }
        }
        out
    }

    fn link(&self, seen: &Seen) -> Link {
        let works = match seen {
            Seen::Program(p) => is_there(&self.places, p),
            Seen::Port(p) => *p == PORT || Prefs::load().is_some_and(|x| x.port == *p),
            Seen::Nothing | Seen::Other => return Link::Off,
        };
        if works { Link::On } else { Link::Moved }
    }

    fn seen(&mut self, spot: &Spot) -> Seen {
        let stamp = fs::metadata(&spot.file).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
        let last = self.files.get(&spot.file);
        if let Some((s, seen)) = last
            && *s == stamp
        {
            return seen.clone();
        }
        let last = last.map(|(_, seen)| seen.clone());
        if last.is_none() {
            file::sweep(&spot.file);
        }
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let seen = match file::read(&spot.file).and_then(|t| spot.seen(&t.unwrap_or_default())) {
            Ok(seen) => seen,
            // Its app may be writing it just now: until it makes sense again, it says what it said before.
            Err(e) => {
                let old = stamp.is_some_and(|(_, at)| at.elapsed().is_ok_and(|t| t > SETTLED));
                if !old || !matches!(e, Fail::Broken | Fail::Shape | Fail::Unreadable) {
                    return last.unwrap_or(Seen::Nothing);
                }
                Seen::Nothing
            }
        };
        self.files.insert(spot.file.clone(), (stamp, seen.clone()));
        seen
    }

    fn spots(&mut self, app: &App) -> Option<Vec<Spot>> {
        let Worker { places, programs, .. } = self;
        apps::spots(app, places, &mut |name| find(places, programs, name))
    }

    /// Makes `app` use this Glassbox.
    pub fn connect(&mut self, app: &App) -> Result<Done, Fail> {
        let spots = self.spots(app).ok_or(Fail::Gone)?;
        let exe = self.places.exe.clone().ok_or(Fail::Path)?;
        if !Path::new(&exe).is_file() {
            return Err(Fail::Moved);
        }
        if app.by == By::Command {
            return self.claude_code(app, spots.first().ok_or(Fail::Gone)?, Some(&exe));
        }
        // Where there is an entry already, that one is put right.
        let mut found = false;
        for s in &spots {
            let seen = s.seen(&patiently(|| file::read(&s.file))?.unwrap_or_default())?;
            if seen == Seen::Other {
                return Err(Fail::Taken);
            }
            if seen != Seen::Nothing {
                file::change(&s.file, |text| s.with(text, app, &exe))?;
                found = true;
            }
        }
        match spots.first() {
            _ if found => Ok(Done::Ready),
            _ if app.by == By::Link => {
                let url = apps::install_link(&exe);
                // Windows cuts longer ones off.
                if url.len() > 2000 {
                    return Err(Fail::Path);
                }
                if (self.places.open)(&url) { Ok(Done::Asks) } else { Err(Fail::NoLink) }
            }
            Some(s) => file::change(&s.file, |text| s.with(text, app, &exe)).map(|()| Done::Ready),
            None => Err(Fail::Gone),
        }
    }

    /// Makes `app` forget Glassbox.
    pub fn disconnect(&mut self, app: &App) -> Result<Done, Fail> {
        let spots = self.spots(app).ok_or(Fail::Gone)?;
        for s in &spots {
            if app.by == By::Command {
                self.claude_code(app, s, None)?;
            } else {
                file::change(&s.file, |text| s.without(text))?;
            }
        }
        Ok(Done::Ready)
    }

    /// Claude Code changes its file itself. It keeps much more in there than settings, and writes to it all the
    /// time. Whether that worked is read from the file.
    fn claude_code(&mut self, app: &App, spot: &Spot, exe: Option<&str>) -> Result<Done, Fail> {
        let Worker { places, programs, .. } = self;
        let claude = find(places, programs, "claude").ok_or(Fail::Gone)?;
        let run = |args: &[&str]| run(&claude, args, places);
        let read = || patiently(|| file::read(&spot.file)).map(Option::unwrap_or_default);

        let text = read()?;
        // Given a file it can't read, Claude Code starts with a new one. So better not to start it.
        if !blank(&text) {
            jsonc::check(&text)?;
        }
        let there = spot.has(&text)?;
        let taken = there && spot.seen(&text)? == Seen::Other;
        let Some(exe) = exe else {
            if there && !taken {
                run(&CLAUDE_REMOVE)?;
                if spot.has(&read()?)? {
                    return Err(Fail::Refused);
                }
            }
            return Ok(Done::Ready);
        };
        if taken {
            return Err(Fail::Taken);
        }
        if spot.with(&text, app, exe)?.is_none() {
            return Ok(Done::Ready);
        }
        // It doesn't replace an entry.
        if there {
            run(&CLAUDE_REMOVE)?;
            if spot.has(&read()?)? {
                return Err(Fail::Refused);
            }
        }
        run(&claude_add(exe))?;
        match spot.seen(&read()?)? {
            Seen::Program(p) if is_there(places, &p) => Ok(Done::Ready),
            Seen::Nothing => Err(Fail::Refused),
            // Whatever it has made of the path, it leads nowhere.
            _ => {
                run(&CLAUDE_REMOVE)?;
                Err(Fail::Path)
            }
        }
    }
}

/// Is the program an entry names still where it says? Any Glassbox.exe will do: it only passes messages on.
fn is_there(places: &Places, program: &str) -> bool {
    if Path::new(program).is_absolute() {
        return Path::new(program).is_file();
    }
    // The app has to look for it too. What it makes of a variable in the path, nobody knows but the app.
    program.contains(['%', '$', '~']) || places.program(program).is_some()
}

fn find(places: &Places, programs: &mut HashMap<&'static str, (Option<PathBuf>, Instant)>, name: &'static str) -> Option<PathBuf> {
    if let Some((path, at)) = programs.get(name)
        && path.as_ref().map_or(at.elapsed() < SEARCH_AGAIN, |p| p.is_file())
    {
        return path.clone();
    }
    let path = places.program(name);
    programs.insert(name, (path.clone(), Instant::now()));
    path
}

/// Runs a command of Claude Code and waits until it is done.
fn run(claude: &Path, args: &[&str], p: &Places) -> Result<(), Fail> {
    // Of the arguments std takes care, but in the path of a script cmd.exe would take %this% for a variable.
    let script = claude.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd"));
    if script && claude.to_string_lossy().contains('%') {
        return Err(Fail::Refused);
    }
    let mut c = Command::new(claude);
    c.args(args).current_dir(&p.home).creation_flags(CREATE_NO_WINDOW);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(dir) = &p.claude {
        c.env("CLAUDE_CONFIG_DIR", dir);
    }
    let mut child = c.spawn().map_err(|e| if e.kind() == ErrorKind::InvalidInput { Fail::Path } else { Fail::Refused })?;
    let end = Instant::now() + p.patience;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(40)),
            // It isn't stopped: it could be writing its file just now.
            _ => return Err(Fail::Slow),
        }
    }
}
