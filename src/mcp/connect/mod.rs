//! Setting up the AI apps on this PC to use Glassbox, and undoing it, with one click.
//!
//! Their settings files are full of the user's own work and secrets. So the rule is: change our own entry and
//! not one byte more, or change nothing and say why.
//!
//! - `apps` knows the apps: whether they are here, where their settings are, what our entry looks like in them.
//! - `jsonc` and `toml` change that one entry in the text, and prove that nothing else changed.
//! - `file` replaces a settings file whole or not at all.
//! - `work` puts these together. It runs on a thread that is only there while there is something to do.
//! - [`Connector`] is what the window talks to.

mod apps;
mod file;
mod jsonc;
mod text;
mod toml;
mod work;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::json::{json, Json};
use apps::{App, Places};
use work::{Done, Worker};

/// How often the settings of the apps are looked at while the list is on screen.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// "Restart Codex to use it." gives way to "Connected" after this.
const NEXT_FOR: Duration = Duration::from_secs(600);
/// The user has this long to say yes in an app that asks them.
const ASKS_FOR: Duration = Duration::from_secs(300);

/// An AI app that is on this PC.
#[derive(Clone, Debug, PartialEq)]
pub struct AiApp {
    /// Stable, for `connect` and `disconnect`.
    pub id: &'static str,
    pub name: &'static str,
    pub link: Link,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    /// Not set up yet.
    Off,
    /// Set up to use this Glassbox.
    On,
    /// Set up for a Glassbox.exe that is somewhere else (it was moved): connecting again fixes it.
    Moved,
    Working,
    /// Set up just now. What the user does next: "Start a new Claude Code session to use it."
    Done(String),
    /// What went wrong, and what the user can do.
    Failed(String),
}

/// Why an app couldn't be set up, or be made to forget us.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fail {
    /// The app isn't on this PC any more.
    Gone,
    /// There is no folder for its settings yet.
    NoFolder,
    Unreadable,
    /// The settings file has a mistake in it.
    Broken,
    /// It is written or kept in a way that can't be changed without risk.
    Shape,
    /// The entry called "glassbox" is somebody else's.
    Taken,
    /// Another program has it open and doesn't let go.
    InUse,
    /// Another program keeps changing it.
    Restless,
    ReadOnly,
    /// Windows doesn't allow it.
    Denied,
    /// No space left.
    Full,
    /// This Glassbox.exe isn't where it was started from.
    Moved,
    /// The path of this Glassbox.exe can't be passed on.
    Path,
    /// The app's own command didn't do it.
    Refused,
    /// It didn't finish in time.
    Slow,
    /// Its link leads nowhere.
    NoLink,
    /// An automated run of Glassbox: nothing is changed.
    HandsOff,
}

impl Fail {
    /// For the user: what is wrong, and what to do about it. `on`: they were connecting, not disconnecting.
    fn text(self, app: &App, on: bool) -> String {
        let name = app.name;
        let instead = if on { "Use \u{201c}Copy setup\u{201d} instead.".to_owned() } else { format!("Remove \u{201c}glassbox\u{201d} in {name} instead.") };
        match self {
            Fail::Gone => format!("{name} isn\u{2019}t on this PC any more."),
            Fail::NoFolder => format!("{name} has no settings folder yet. Open it once, then try again."),
            Fail::Unreadable => format!("Its settings file couldn\u{2019}t be read. {instead}"),
            Fail::Broken => "There\u{2019}s a mistake in its settings file, so nothing was changed. Correct it, then try again.".into(),
            Fail::Shape => format!("Its settings file is one that Glassbox can\u{2019}t change safely. {instead}"),
            Fail::Taken => "It already has another \u{201c}glassbox\u{201d} in its settings. Rename that one, then try again.".into(),
            Fail::InUse => format!("Its settings file is in use. Close {name}, then try again."),
            Fail::Restless => format!("Its settings file keeps changing. Close {name}, then try again."),
            Fail::ReadOnly => "Its settings file is read-only, so nothing was changed. Allow changes to it, then try again.".into(),
            Fail::Denied => format!("Windows didn\u{2019}t let Glassbox change its settings file. {instead}"),
            Fail::Full => "There\u{2019}s no space left for its settings file. Free some up, then try again.".into(),
            Fail::Moved => "Glassbox.exe was moved while it was open. Close Glassbox, open it again, then try again.".into(),
            Fail::Path => format!("{name} can\u{2019}t read the path of Glassbox.exe. Move it to a folder with a simpler name, then try again."),
            Fail::Refused => format!("{name} didn\u{2019}t accept it. {instead}"),
            Fail::Slow => format!("{name} is taking long to answer. Try again in a minute."),
            Fail::NoLink => format!("{name} couldn\u{2019}t be opened. {instead}"),
            Fail::HandsOff => "This is an automated run of Glassbox, so nothing is changed.".into(),
        }
    }
}

/// What came of a click on an app. Shown in place of what its settings say, for as long as the two agree.
enum Note {
    Working,
    /// It is set up; the user still has something to do.
    Next(Instant),
    /// The app asks the user whether they want this.
    Asks(Instant),
    /// `on`: while connecting, not disconnecting. `was`: what the settings said then.
    Failed { why: String, on: bool, was: Link },
}

enum Job {
    Look,
    Set { id: &'static str, on: bool },
}

struct State {
    view: Arc<Vec<AiApp>>,
    /// What the settings of the apps say.
    real: Vec<(&'static App, Link)>,
    notes: Vec<(&'static str, Note)>,
    jobs: VecDeque<Job>,
    /// The worker's thread is running.
    busy: bool,
    /// A look is among the jobs.
    queued: bool,
    /// When the last look was done.
    looked: Option<Instant>,
}

struct Inner {
    ctx: egui::Context,
    st: Mutex<State>,
    /// None in the demo.
    worker: Option<Mutex<Worker>>,
    hands_off: bool,
}

#[derive(Clone)]
pub struct Connector {
    inner: Arc<Inner>,
}

impl Connector {
    /// GLASSBOX_MCP_DEMO shows made-up apps instead. Automated runs, which set GLASSBOX_OFFSCREEN or
    /// GLASSBOX_SNAPSHOT, look but change nothing, unless GLASSBOX_MCP_HOME names a folder to do it in (see
    /// [`Places::here`]).
    pub fn new(ctx: &egui::Context) -> Connector {
        // Tests of the page never see this PC's apps, let alone click on them.
        if cfg!(test) {
            return Self::with(ctx, None, Vec::new(), true);
        }
        let set = |k: &str| std::env::var_os(k).is_some();
        if set("GLASSBOX_MCP_DEMO") {
            return Self::with(ctx, None, demo(), true);
        }
        let hands_off = (set("GLASSBOX_OFFSCREEN") || set("GLASSBOX_SNAPSHOT")) && !set("GLASSBOX_MCP_HOME");
        Self::with(ctx, Places::here(), Vec::new(), hands_off)
    }

    fn with(ctx: &egui::Context, places: Option<Places>, real: Vec<(&'static App, Link)>, hands_off: bool) -> Connector {
        // Without places there is nothing to look for.
        let looked = places.is_none().then(Instant::now);
        let mut st = State { view: Arc::default(), real, notes: Vec::new(), jobs: VecDeque::new(), busy: false, queued: false, looked };
        settle(&mut st);
        Connector { inner: Arc::new(Inner { ctx: ctx.clone(), st: Mutex::new(st), worker: places.map(|p| Mutex::new(Worker::new(p))), hands_off }) }
    }

    /// The AI apps on this PC. Empty while they are being looked for, and when there are none.
    pub fn view(&self) -> Arc<Vec<AiApp>> {
        lock(&self.inner.st).view.clone()
    }

    /// The first look at what is installed isn't finished yet.
    pub fn looking(&self) -> bool {
        lock(&self.inner.st).looked.is_none()
    }

    /// Looks again which apps are here and how they are set up; call every frame while the list is shown.
    pub fn look(&self) {
        let mut s = lock(&self.inner.st);
        if self.inner.worker.is_some() && !s.queued && s.looked.is_none_or(|t| t.elapsed() >= LOOK_EVERY) {
            s.queued = true;
            self.start(s, Job::Look);
        }
    }

    pub fn connect(&self, id: &'static str) {
        self.set(id, true);
    }

    pub fn disconnect(&self, id: &'static str) {
        self.set(id, false);
    }

    fn set(&self, id: &'static str, on: bool) {
        let mut s = lock(&self.inner.st);
        if !s.view.iter().any(|a| a.id == id && a.link != Link::Working) {
            return;
        }
        // "Try again" is about what failed: after "Disconnect" that means disconnecting.
        let on = on && !s.notes.iter().any(|(i, n)| *i == id && matches!(n, Note::Failed { on: false, .. }));
        s.note(id, Some(Note::Working));
        settle(&mut s);
        self.start(s, Job::Set { id, on });
        self.inner.ctx.request_repaint();
    }

    /// Changes the state, and draws the list if that shows.
    fn edit(&self, f: impl FnOnce(&mut State)) {
        let mut s = lock(&self.inner.st);
        f(&mut s);
        let news = settle(&mut s);
        drop(s);
        if news {
            self.inner.ctx.request_repaint();
        }
    }

    /// Adds a job, and starts the worker if it isn't at work already.
    fn start(&self, mut s: MutexGuard<'_, State>, job: Job) {
        s.jobs.push_back(job);
        if std::mem::replace(&mut s.busy, true) {
            return;
        }
        drop(s);
        let me = self.clone();
        let work = move || {
            while let Some(job) = me.next() {
                me.run(job);
            }
        };
        if std::thread::Builder::new().name("glassbox-connect".into()).spawn(work).is_err() {
            self.edit(|s| {
                (s.busy, s.queued, s.looked) = (false, false, Some(Instant::now()));
                for job in std::mem::take(&mut s.jobs) {
                    if let Job::Set { id, on } = job {
                        s.failed(id, on, "Windows is too busy to start this. Try again in a minute.".into());
                    }
                }
            });
        }
    }

    fn next(&self) -> Option<Job> {
        let mut s = lock(&self.inner.st);
        let job = s.jobs.pop_front();
        s.busy = job.is_some();
        job
    }

    fn run(&self, job: Job) {
        let Some(worker) = &self.inner.worker else {
            return self.pretend(job);
        };
        let mut w = lock(worker);
        let mut done = None;
        if let Job::Set { id, on } = job
            && let Some(app) = apps::app(id)
        {
            let r = match on {
                _ if self.inner.hands_off => Err(Fail::HandsOff),
                true => w.connect(app),
                false => w.disconnect(app),
            };
            done = Some((app, on, r));
        }
        let real = w.look();
        drop(w);
        self.edit(|s| {
            s.real = real;
            s.looked = Some(Instant::now());
            match done {
                None => s.queued = false,
                Some((app, on, Err(e))) => s.failed(app.id, on, e.text(app, on)),
                Some((app, true, Ok(Done::Ready))) => s.note(app.id, Some(Note::Next(Instant::now()))),
                Some((app, true, Ok(Done::Asks))) => s.note(app.id, Some(Note::Asks(Instant::now()))),
                Some((app, false, Ok(_))) => s.note(app.id, None),
            }
        });
    }

    /// The demo: it takes a moment, and that is all.
    fn pretend(&self, job: Job) {
        if let Job::Set { id, on } = job {
            std::thread::sleep(Duration::from_secs(1));
            self.edit(|s| {
                if let Some((app, link)) = s.real.iter_mut().find(|(a, _)| a.id == id) {
                    *link = if on { Link::Done(app.next.into()) } else { Link::Off };
                }
                s.note(id, None);
            });
        }
    }
}

impl State {
    fn note(&mut self, id: &'static str, note: Option<Note>) {
        self.notes.retain(|(i, _)| *i != id);
        self.notes.extend(note.map(|n| (id, n)));
    }

    fn failed(&mut self, id: &'static str, on: bool, why: String) {
        let was = self.real.iter().find(|(a, _)| a.id == id).map_or(Link::Off, |(_, l)| l.clone());
        self.note(id, Some(Note::Failed { why, on, was }));
    }
}

/// Works out what the list shows. True if that is something new.
fn settle(s: &mut State) -> bool {
    let State { real, notes, view, .. } = s;
    notes.retain(|(id, n)| matches!(n, Note::Working) || real.iter().any(|(a, _)| a.id == *id));
    let mut new = Vec::with_capacity(real.len());
    for (app, link) in real.iter() {
        let at = notes.iter().position(|(id, _)| *id == app.id);
        let on = *link == Link::On;
        let shown = match at.map(|i| &notes[i].1) {
            Some(Note::Working) => Some(Link::Working),
            Some(Note::Next(at)) if on && at.elapsed() < NEXT_FOR => Some(Link::Done(app.next.into())),
            Some(Note::Asks(at)) if !on && at.elapsed() < ASKS_FOR => Some(Link::Done(format!("Confirm it in {}.", app.name))),
            // They said yes.
            Some(Note::Asks(_)) if on => Some(Link::Done(app.next.into())),
            Some(Note::Failed { why, was, .. }) if was == link => Some(Link::Failed(why.clone())),
            _ => None,
        };
        match (at, &shown) {
            (Some(i), None) => {
                notes.remove(i);
            }
            (Some(i), Some(Link::Done(_))) if on && matches!(notes[i].1, Note::Asks(_)) => notes[i].1 = Note::Next(Instant::now()),
            _ => {}
        }
        new.push(AiApp { id: app.id, name: app.name, link: shown.unwrap_or_else(|| link.clone()) });
    }
    let news = **view != new;
    if news {
        *view = Arc::new(new);
    }
    news
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Made-up apps in every state, for working on the AI page and for screenshots (GLASSBOX_MCP_DEMO).
fn demo() -> Vec<(&'static App, Link)> {
    let links = [
        ("claude-code", Link::On),
        ("claude-desktop", Link::Off),
        ("codex", Link::Done("Restart Codex to use it.".into())),
        ("opencode", Link::Working),
        ("lm-studio", Link::Moved),
        ("vscode", Link::Failed("Its settings file couldn\u{2019}t be read. Use \u{201c}Copy setup\u{201d} instead.".into())),
    ];
    links.into_iter().filter_map(|(id, link)| Some((apps::app(id)?, link))).collect()
}

/// The setup for an app that isn't on the list, to paste into its settings.
pub fn setup_text() -> String {
    let exe = apps::this_exe().or_else(|| Some(std::env::current_exe().ok()?.to_string_lossy().into_owned()));
    setup(apps::usual_entry(&exe.unwrap_or_else(|| "Glassbox.exe".into())))
}

/// The same for apps that connect by address.
pub fn setup_by_address(address: &str, key: &str) -> String {
    setup(json!({"type": "http", "url": address, "headers": {"Authorization": (format!("Bearer {key}"))}}))
}

fn setup(entry: Json) -> String {
    jsonc::pretty(&json!({"mcpServers": {"glassbox": entry}}))
}

#[cfg(test)]
mod tests;
