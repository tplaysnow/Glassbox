//! The hub: what the user allows, requests and their answers, the activity list.

use std::sync::atomic::AtomicU32;
use std::thread::{self, JoinHandle};

use super::*;
use tool::{reason, text};

/// A hub that serves and saves nothing. Its workers sleep: nobody looks at what they measure.
pub fn hub() -> McpHub {
    let ctx = egui::Context::default();
    let ctl = Control { interval_ms: 1000.into(), refresh_now: false.into(), live: Default::default() };
    let (net, stor, gpu) = (NetHub::new(&ctx), StorHub::new(&ctx), GpuHub::new(&ctx));
    McpHub::with(&ctx, Backend { ctl: Arc::new(ctl), net, stor, gpu, hwnd: None, admin: false }, true)
}

/// Made-up tools; one that changes something counts how often it did.
static CHANGES: AtomicU32 = AtomicU32::new(0);

fn tool(name: &'static str, risk: Risk) -> &'static Tool {
    Box::leak(Box::new(Tool {
        name,
        title: "Try it",
        about: "",
        risk,
        destroys: false,
        outside: false,
        args: vec![text("what", "What."), reason()],
        doing: |a| format!("Tried {}", a.text("what").unwrap_or("it")),
        run: match risk {
            Risk::Change => |cx, a| {
                let what = a.text("what").unwrap_or("it").to_owned();
                let ask = Ask { title: format!("Change {what}"), detail: "all\nof it".into(), items: vec![], cost: Cost::Free, always: true };
                cx.ask(ask, move || {
                    CHANGES.fetch_add(1, Ordering::Relaxed);
                    if what == "slow" {
                        thread::sleep(ASK_WAIT * 2);
                    }
                    if what == "trouble" { Err("It broke.".into()) } else { Ok(json!({"done": (format!("Changed {what}"))}).into()) }
                })
            },
            _ => |_, _| Ok(json!({"seen": true}).into()),
        },
    }))
}

fn call_as(hub: &McpHub, app: &str, t: &'static Tool, args: &str, gone: &dyn Fn() -> bool) -> Reply {
    let from = Caller { name: app.into(), program: Some("app.exe".into()), gone, progress: &|_, _, _| {} };
    hub.call(&from, t, &t.check(Some(&Json::parse(args).unwrap())).unwrap())
}

fn call(hub: &McpHub, t: &'static Tool, args: &str) -> Reply {
    call_as(hub, "App", t, args, &|| false)
}

fn said(r: Reply) -> String {
    match r {
        Ok(o) => o.data.text(),
        Err(e) => e,
    }
}

/// The request on screen, once there is one.
fn asked(hub: &McpHub) -> Request {
    for _ in 0..400 {
        if let Some(r) = hub.view().requests.first() {
            return r.clone();
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("nothing was asked");
}

/// A user who answers the next request.
fn user(hub: &McpHub, a: Answer) -> JoinHandle<Request> {
    let hub = hub.clone();
    thread::spawn(move || {
        let r = asked(&hub);
        hub.answer(r.id, a);
        r
    })
}

fn last(hub: &McpHub) -> Entry {
    hub.view().log.front().unwrap().clone()
}

#[test]
fn looking_is_free_and_changing_is_asked() {
    let (hub, look, change) = (hub(), tool("look", Risk::Look), tool("change", Risk::Change));
    assert_eq!(said(call(&hub, look, "{}")), r#"{"seen":true}"#);
    assert_eq!((last(&hub).text.as_str(), last(&hub).outcome), ("Tried it", Outcome::Done));

    let u = user(&hub, Answer::Allow);
    assert_eq!(said(call(&hub, change, r#"{"what":"a","reason":"Because\u202e it's\n needed"}"#)), r#"{"done":"Changed a"}"#);
    let r = u.join().unwrap();
    // What the user read was one line each, without tricks.
    assert_eq!((r.title.as_str(), r.detail.as_str(), r.reason.as_deref()), ("Change a", "all of it", Some("Because it's needed")));
    assert_eq!((r.client.as_str(), r.program.as_deref()), ("App", Some("app.exe")));
    assert_eq!(last(&hub).outcome, Outcome::Done);
    assert!(hub.view().requests.is_empty() && hub.view().running == 0 && hub.view().grants.is_empty());

    // Allowed, but it didn't work: the AI and the list both say why.
    let u = user(&hub, Answer::Allow);
    assert_eq!(said(call(&hub, change, r#"{"what":"trouble"}"#)), "It broke.");
    u.join().unwrap();
    assert_eq!(last(&hub).outcome, Outcome::Failed("It broke.".into()));
}

#[test]
fn look_only_blocks_everything_else() {
    let hub = hub();
    hub.set_access(Access::Look);
    assert!(call(&hub, tool("look", Risk::Look), "{}").is_ok());
    for (name, risk) in [("app", Risk::App), ("change", Risk::Change)] {
        let e = call(&hub, tool(name, risk), "{}").err().unwrap();
        assert!(e.contains("Look only") && e.contains(name), "{e}");
        assert_eq!(last(&hub).outcome, Outcome::Blocked);
    }
    assert!(hub.view().requests.is_empty() && hub.view().running == 0);
}

#[test]
fn no_means_no() {
    let (hub, change) = (hub(), tool("no", Risk::Change));
    let u = user(&hub, Answer::Deny);
    assert_eq!(said(call(&hub, change, r#"{"what":"b"}"#)), DECLINED);
    u.join().unwrap();
    assert_eq!(last(&hub).outcome, Outcome::Declined);
    // The same again isn't even asked...
    let start = Instant::now();
    assert_eq!(said(call(&hub, change, r#"{"what":"b","reason":"Please!"}"#)), DECLINED);
    assert!(start.elapsed() < ASK_WAIT && hub.view().requests.is_empty());
    assert!(matches!(last(&hub).outcome, Outcome::Failed(_) | Outcome::Declined));
    // ...but something else is.
    let u = user(&hub, Answer::Allow);
    assert!(call(&hub, change, r#"{"what":"c"}"#).is_ok());
    u.join().unwrap();
}

#[test]
fn always_is_for_one_app_and_one_kind_of_thing() {
    let (hub, a, b) = (hub(), tool("end_process", Risk::Change), tool("rename", Risk::Change));
    let u = user(&hub, Answer::Always);
    assert!(call(&hub, a, r#"{"what":"1"}"#).is_ok());
    u.join().unwrap();
    let g = hub.view().grants.clone();
    assert_eq!((g.len(), g[0].client.as_str(), g[0].what), (1, "App", "End a process"));
    // From now on it just happens, and the user is told.
    hub.take_notices();
    assert!(call(&hub, a, r#"{"what":"2"}"#).is_ok());
    assert_eq!(hub.take_notices(), vec![("App: Changed 2".into(), false)]);
    // Another app, or another tool, still has to ask.
    for (app, t) in [("Other", a), ("App", b)] {
        let u = user(&hub, Answer::Deny);
        assert_eq!(said(call_as(&hub, app, t, r#"{"what":"3"}"#, &|| false)), DECLINED);
        u.join().unwrap();
    }
    // Taken back, it is asked again.
    hub.revoke(&g[0]);
    let u = user(&hub, Answer::Allow);
    assert!(call(&hub, a, r#"{"what":"4"}"#).is_ok());
    u.join().unwrap();
    // "Look only" ends what was allowed for good.
    let u = user(&hub, Answer::Always);
    assert!(call(&hub, a, r#"{"what":"5"}"#).is_ok());
    u.join().unwrap();
    hub.set_access(Access::Look);
    hub.set_access(Access::Ask);
    assert!(hub.view().grants.is_empty());
}

#[test]
fn full_access_does_not_ask_unless_run_as_administrator() {
    let (hub, change) = (hub(), tool("full", Risk::Change));
    hub.set_access(Access::Full);
    assert!(call(&hub, change, r#"{"what":"x"}"#).is_ok());
    assert_eq!(last(&hub).outcome, Outcome::Done);
    hub.edit(false, |s| Arc::make_mut(&mut s.view).admin = true);
    let u = user(&hub, Answer::Deny);
    assert_eq!(said(call(&hub, change, r#"{"what":"y"}"#)), DECLINED);
    u.join().unwrap();
}

#[test]
fn a_late_answer_can_be_collected_once() {
    let (hub, change, look) = (hub(), tool("late", Risk::Change), tool("look", Risk::Look));
    let out = Json::parse(&said(call(&hub, change, r#"{"what":"late"}"#))).unwrap();
    assert_eq!(out.get("status").and_then(Json::as_str), Some("waiting_for_user"));
    let id = out.get("request").and_then(Json::as_i64).unwrap() as u64;
    assert_eq!(last(&hub).outcome, Outcome::Running, "it still waits");
    let collect = |id| {
        let from = Caller { name: "App".into(), program: None, gone: &|| false, progress: &|_, _, _| {} };
        let cx = Ctx { hub: &hub, back: &hub.inner.back, from: &from, tool: look, what: String::new(), entry: 0, reason: None };
        said(cx.collect(id))
    };
    assert!(collect(id).contains("waiting_for_user"));
    hub.answer(id, Answer::Allow);
    assert_eq!(collect(id), r#"{"done":"Changed late"}"#);
    assert_eq!(collect(id), UNKNOWN_REQUEST);
    assert_eq!(collect(999), UNKNOWN_REQUEST);
    // A second click on a request that is gone does nothing.
    let n = CHANGES.load(Ordering::Relaxed);
    hub.answer(id, Answer::Allow);
    assert!(CHANGES.load(Ordering::Relaxed) >= n && hub.view().requests.is_empty());
}

#[test]
fn another_app_cannot_collect_it() {
    let (hub, change) = (hub(), tool("mine", Risk::Change));
    let out = Json::parse(&said(call(&hub, change, r#"{"what":"mine"}"#))).unwrap();
    let id = out.get("request").and_then(Json::as_i64).unwrap() as u64;
    let from = Caller { name: "Other".into(), program: None, gone: &|| false, progress: &|_, _, _| {} };
    let cx = Ctx { hub: &hub, back: &hub.inner.back, from: &from, tool: change, what: String::new(), entry: 0, reason: None };
    assert_eq!(said(cx.collect(id)), UNKNOWN_REQUEST);
}

#[test]
fn hanging_up_withdraws_the_request() {
    let (hub, change) = (hub(), tool("bye", Risk::Change));
    let off = AtomicBool::new(false);
    thread::scope(|s| {
        s.spawn(|| {
            asked(&hub);
            off.store(true, Ordering::Relaxed);
        });
        assert!(call_as(&hub, "App", change, r#"{"what":"bye"}"#, &|| off.load(Ordering::Relaxed)).is_err());
    });
    assert!(hub.view().requests.is_empty());
    assert!(matches!(last(&hub).outcome, Outcome::Failed(_)));
}

#[test]
fn the_user_is_not_swamped() {
    let (hub, change) = (hub(), tool("many", Risk::Change));
    thread::scope(|s| {
        for i in 0..MAX_WAITING {
            let hub = &hub;
            s.spawn(move || call(hub, change, &format!(r#"{{"what":"{i}"}}"#)));
        }
    });
    assert_eq!(hub.view().requests.len(), MAX_WAITING);
    let start = Instant::now();
    assert!(said(call(&hub, change, r#"{"what":"one more"}"#)).contains("already waiting"));
    assert!(said(call(&hub, change, r#"{"what":"0"}"#)).contains("already looking at this very request"));
    assert!(start.elapsed() < ASK_WAIT);
    // Switching to "Look only" answers them all.
    hub.set_access(Access::Look);
    assert!(hub.view().requests.is_empty());
    assert!(hub.view().log.iter().all(|e| e.outcome != Outcome::Running));
}

#[test]
fn a_look_again_is_the_same_line_and_haste_is_slowed() {
    let (hub, look) = (hub(), tool("look", Risk::Look));
    for _ in 0..3 {
        call(&hub, look, "{}").unwrap_or_else(|e| panic!("{e}"));
    }
    call(&hub, look, r#"{"what":"more"}"#).unwrap_or_else(|e| panic!("{e}"));
    let v = hub.view();
    assert_eq!(v.log.iter().map(|e| (e.text.as_str(), e.times)).collect::<Vec<_>>(), vec![("Tried more", 1), ("Tried it", 3)]);
    assert_eq!((v.clients.len(), v.clients[0].calls), (1, 4));
    let refused = (0..200).filter(|_| call(&hub, look, "{}").is_err()).count();
    assert!(refused > 100, "{refused} of 200 at once were refused");
    hub.clear_log();
    assert!(hub.view().log.is_empty());
}

#[test]
fn choices_survive_a_restart() {
    let p = Prefs { on: false, access: Access::Full, key: random_hex(24), port: 4600 };
    assert_eq!(Prefs::parse(&p.text()), Some(p.clone()));
    assert_eq!(Prefs::parse(&p.text().replace('\n', "\r\n")), Some(p.clone()));
    // Odd values fall back to the careful ones; without a usable key there are no choices.
    let odd = Prefs::parse(&format!("access=everything\nport=80\nkey={}\nnoise", p.key)).unwrap();
    assert_eq!((odd.on, odd.access, odd.port), (true, Access::Ask, PORT));
    for bad in ["", "key=", "key=short", "on=1\nkey=has spaces has spaces has spaces has spaces"] {
        assert_eq!(Prefs::parse(bad), None, "{bad:?}");
    }
    assert!(random_hex(24).len() == 48 && random_hex(24) != random_hex(24));
}

#[test]
fn shown_text_is_plain() {
    assert_eq!(plain("  a\tb\r\n c\u{7}\u{202e}d\u{200b}\u{feff} ", 40), "a b cd");
    assert_eq!(plain("abcdefgh", 5), "abcd\u{2026}");
    assert_eq!(plain("abcde", 5), "abcde");
    assert_eq!(plain("äöü xyz", 5), "äöü\u{2026}");
}

#[test]
fn always_is_not_for_whoever_takes_the_name() {
    let (hub, t) = (hub(), tool("end_process", Risk::Change));
    let u = user(&hub, Answer::Always);
    assert!(call(&hub, t, r#"{"what":"1"}"#).is_ok());
    assert!(u.join().unwrap().always);
    // Another program that calls itself the same still has to ask.
    let from = Caller { name: "App".into(), program: Some("other.exe".into()), gone: &|| false, progress: &|_, _, _| {} };
    let u = user(&hub, Answer::Deny);
    assert_eq!(said(hub.call(&from, t, &t.check(None).unwrap())), DECLINED);
    u.join().unwrap();
    // As administrator nothing counts that was allowed ahead, and the card doesn't offer it.
    hub.edit(false, |s| Arc::make_mut(&mut s.view).admin = true);
    for i in [2, 3] {
        let u = user(&hub, Answer::Always);
        assert!(call(&hub, t, &format!(r#"{{"what":"{i}"}}"#)).is_ok());
        assert!(!u.join().unwrap().always);
    }
}

/// What takes longer than an app waits for a call goes on, and can be asked about: also when nobody had to say yes.
#[test]
fn long_work_is_handed_over() {
    let (hub, t) = (hub(), tool("slow", Risk::Change));
    hub.set_access(Access::Full);
    let start = Instant::now();
    let out = Json::parse(&said(call(&hub, t, r#"{"what":"slow"}"#))).unwrap();
    assert_eq!(out.get("status").and_then(Json::as_str), Some("running"));
    assert!(start.elapsed() < ASK_WAIT * 2 && last(&hub).outcome == Outcome::Running && hub.take_notices().iter().all(|n| !n.0.contains("Changed")));
    let id = out.get("request").and_then(Json::as_i64).unwrap() as u64;
    let from = Caller { name: "App".into(), program: None, gone: &|| false, progress: &|_, _, _| {} };
    let cx = Ctx { hub: &hub, back: &hub.inner.back, from: &from, tool: t, what: String::new(), entry: 0, reason: None };
    let mut end = said(cx.collect(id));
    if end.contains("running") {
        end = said(cx.collect(id));
    }
    assert_eq!(end, r#"{"done":"Changed slow"}"#);
    assert_eq!(last(&hub).outcome, Outcome::Done);
    assert!(hub.take_notices().contains(&("App: Changed slow".into(), false)));
}
