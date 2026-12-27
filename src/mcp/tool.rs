//! What a tool is: its name, what it tells the AI, its arguments and what it may touch. One definition gives
//! the schema the AI sees and the checks its calls go through, so the two can't drift apart.

use super::json::{json, Json};
use super::Ctx;

/// What a tool touches. Decides whether the user is asked first (see `super::Access`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Risk {
    /// Only reads.
    Look,
    /// Changes what Glassbox itself shows: the page, the refresh speed, the look of the window.
    App,
    /// Changes the PC, its files or another device, or opens something on the user's screen.
    Change,
}

pub enum Kind {
    Text,
    Flag,
    Int(i64, i64),
    /// One of these words.
    OneOf(&'static [&'static str]),
    /// Up to this many texts.
    Texts(usize),
}

pub struct Arg {
    pub name: &'static str,
    pub about: &'static str,
    pub kind: Kind,
    pub required: bool,
}

pub fn text(name: &'static str, about: &'static str) -> Arg {
    Arg { name, about, kind: Kind::Text, required: false }
}
pub fn flag(name: &'static str, about: &'static str) -> Arg {
    Arg { name, about, kind: Kind::Flag, required: false }
}
pub fn int(name: &'static str, min: i64, max: i64, about: &'static str) -> Arg {
    Arg { name, about, kind: Kind::Int(min, max), required: false }
}
pub fn one_of(name: &'static str, words: &'static [&'static str], about: &'static str) -> Arg {
    Arg { name, about, kind: Kind::OneOf(words), required: false }
}
pub fn texts(name: &'static str, max: usize, about: &'static str) -> Arg {
    Arg { name, about, kind: Kind::Texts(max), required: false }
}
/// Every tool that changes something takes one: Glassbox shows it to the user when it asks them.
pub fn reason() -> Arg {
    text("reason", "One short sentence for the user: why you want this. Glassbox shows it when it asks them.")
}

impl Arg {
    pub fn required(mut self) -> Arg {
        self.required = true;
        self
    }

    fn schema(&self) -> Json {
        let s = match self.kind {
            Kind::Text => json!({"type": "string"}),
            Kind::Flag => json!({"type": "boolean"}),
            Kind::Int(min, max) => json!({"type": "integer", "minimum": min, "maximum": max}),
            Kind::OneOf(words) => json!({"type": "string", "enum": (words.to_vec())}),
            Kind::Texts(max) => json!({"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": max}),
        };
        s.with("description", self.about)
    }

    /// `v` in this argument's own type. Forgiving about what models get wrong ("5" for 5, "CPU" for "cpu", one
    /// text for a list of one), strict about the rest.
    fn check(&self, v: &Json) -> Result<Json, String> {
        let n = self.name;
        match self.kind {
            Kind::Text => match v {
                Json::Str(s) if s.len() > MAX_TEXT => Err(format!("\"{n}\" is too long.")),
                Json::Str(s) => Ok(Json::Str(s.trim().to_owned())),
                Json::Int(_) | Json::Num(_) => Ok(Json::Str(v.text())),
                _ => Err(format!("\"{n}\" must be text.")),
            },
            Kind::Flag => match v {
                Json::Bool(_) => Ok(v.clone()),
                Json::Str(s) if s.eq_ignore_ascii_case("true") => Ok(Json::Bool(true)),
                Json::Str(s) if s.eq_ignore_ascii_case("false") => Ok(Json::Bool(false)),
                _ => Err(format!("\"{n}\" must be true or false.")),
            },
            Kind::Int(min, max) => {
                let i = v.as_i64().or_else(|| v.as_str()?.trim().parse().ok());
                match i {
                    Some(i) if (min..=max).contains(&i) => Ok(Json::Int(i)),
                    Some(_) => Err(format!("\"{n}\" must be between {min} and {max}.")),
                    None => Err(format!("\"{n}\" must be a whole number.")),
                }
            }
            Kind::OneOf(words) => {
                let hit = v.as_str().and_then(|s| words.iter().find(|w| w.eq_ignore_ascii_case(s.trim())));
                hit.map(|w| Json::from(*w)).ok_or_else(|| format!("\"{n}\" must be one of: {}.", words.join(", ")))
            }
            Kind::Texts(max) => {
                let list = match v {
                    Json::Arr(v) => v.clone(),
                    Json::Str(_) => vec![v.clone()],
                    _ => return Err(format!("\"{n}\" must be a list of texts.")),
                };
                if list.len() > max {
                    return Err(format!("\"{n}\" takes at most {max} at a time."));
                }
                let mut out = Vec::new();
                for x in &list {
                    match x.as_str().map(str::trim) {
                        Some(s) if s.len() > MAX_TEXT => return Err(format!("An item of \"{n}\" is too long.")),
                        Some("") => {}
                        Some(s) => out.push(Json::from(s)),
                        None => return Err(format!("\"{n}\" must be a list of texts.")),
                    }
                }
                Ok(Json::Arr(out))
            }
        }
    }
}

/// Longer than any Windows path.
const MAX_TEXT: usize = 33_000;

/// A call's checked arguments.
#[derive(Clone, Debug)]
pub struct Args(Json);

impl Args {
    /// None when it wasn't given, or given empty.
    pub fn text(&self, name: &str) -> Option<&str> {
        self.0.get(name).and_then(Json::as_str).filter(|s| !s.is_empty())
    }
    pub fn int(&self, name: &str) -> Option<i64> {
        self.0.get(name).and_then(Json::as_i64)
    }
    pub fn flag(&self, name: &str) -> bool {
        self.0.get(name).and_then(Json::as_bool).unwrap_or(false)
    }
    pub fn texts(&self, name: &str) -> Vec<&str> {
        self.0.get(name).and_then(Json::as_arr).unwrap_or_default().iter().filter_map(Json::as_str).collect()
    }
    pub fn has(&self, name: &str) -> bool {
        self.0.get(name).is_some()
    }

    /// The call without its reason, always in the same order: calls with the same one ask for the same thing.
    pub fn same(&self) -> String {
        let mut v: Vec<(String, Json)> = self.0.as_obj().unwrap_or_default().iter().filter(|(k, _)| k != "reason").cloned().collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        Json::Obj(v).text()
    }
}

/// What a tool gives back.
pub struct Output {
    pub data: Json,
    /// A PNG to go with it.
    pub image: Option<Vec<u8>>,
}

impl From<Json> for Output {
    fn from(data: Json) -> Output {
        Output { data, image: None }
    }
}

/// Err is text for the AI: what went wrong and what to do about it.
pub type Reply = Result<Output, String>;

pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    /// What the AI reads to decide when and how to use it.
    pub about: &'static str,
    pub risk: Risk,
    /// Can lose something that can't be brought back.
    pub destroys: bool,
    /// Talks to other devices or services.
    pub outside: bool,
    pub args: Vec<Arg>,
    /// What the user reads in the activity list: "Looked at processes".
    pub doing: fn(&Args) -> String,
    pub run: fn(&Ctx, &Args) -> Reply,
}

impl Tool {
    /// The entry in `tools/list`.
    pub fn describe(&self) -> Json {
        let mut props = Json::obj();
        for a in &self.args {
            props.set(a.name, a.schema());
        }
        let mut schema = json!({"type": "object", "properties": props, "additionalProperties": false});
        let required: Vec<&str> = self.args.iter().filter(|a| a.required).map(|a| a.name).collect();
        if !required.is_empty() {
            schema.set("required", required);
        }
        json!({
            "name": (self.name),
            "title": (self.title),
            "description": (self.about),
            "inputSchema": schema,
            "annotations": {
                "title": (self.title),
                "readOnlyHint": (self.risk == Risk::Look),
                "destructiveHint": (self.destroys),
                "idempotentHint": (self.risk != Risk::Change),
                "openWorldHint": (self.outside),
            },
        })
    }

    /// Checks a call's arguments against the definition. The error tells the AI how to fix them.
    pub fn check(&self, given: Option<&Json>) -> Result<Args, String> {
        let empty = [];
        let given = match given {
            None | Some(Json::Null) => &empty[..],
            Some(Json::Obj(v)) => v,
            Some(_) => return Err("The arguments must be an object.".into()),
        };
        let mut out = Json::obj();
        for (k, v) in given {
            let Some(a) = self.args.iter().find(|a| a.name == k) else {
                let known: Vec<&str> = self.args.iter().map(|a| a.name).collect();
                return Err(match known.is_empty() {
                    true => format!("{} takes no arguments, but \"{k}\" was given.", self.name),
                    false => format!("{} has no argument \"{k}\". It takes: {}.", self.name, known.join(", ")),
                });
            };
            // null means "not given".
            if *v != Json::Null {
                out.set(a.name, a.check(v)?);
            }
        }
        let args = Args(out);
        for a in self.args.iter().filter(|a| a.required && a.name != "reason") {
            let empty = match a.kind {
                Kind::Text => args.text(a.name).is_none(),
                Kind::Texts(_) => args.texts(a.name).is_empty(),
                _ => !args.has(a.name),
            };
            if empty {
                return Err(format!("{} needs \"{}\": {}", self.name, a.name, a.about));
            }
        }
        Ok(args)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn tool() -> Tool {
        Tool {
            name: "try_it",
            title: "Try it",
            about: "A tool for tests.",
            risk: Risk::Change,
            destroys: false,
            outside: false,
            args: vec![
                int("pid", 1, 100, "The process.").required(),
                text("name", "Its name."),
                flag("tree", "Everything it started too."),
                one_of("sort", &["cpu", "memory"], "Order."),
                texts("paths", 2, "Files."),
                reason().required(),
            ],
            doing: |_| "Tried it".into(),
            run: |_, _| Ok(Json::Null.into()),
        }
    }

    pub fn args(t: &Tool, text: &str) -> Result<Args, String> {
        t.check(Some(&Json::parse(text).unwrap()))
    }

    #[test]
    fn schema_and_checks_come_from_one_definition() {
        let d = tool().describe();
        assert_eq!(d.at(&["inputSchema", "required"]).unwrap().text(), r#"["pid","reason"]"#);
        assert_eq!(d.at(&["inputSchema", "properties", "sort", "enum"]).unwrap().text(), r#"["cpu","memory"]"#);
        assert_eq!(d.at(&["annotations", "readOnlyHint"]), Some(&Json::Bool(false)));
    }

    #[test]
    fn forgiving_where_it_is_harmless() {
        let a = args(&tool(), r#"{"pid":" 7 ","name":"  x  ","tree":"True","sort":"CPU","paths":"C:\\a","reason":null}"#).unwrap();
        assert_eq!((a.int("pid"), a.text("name"), a.flag("tree"), a.text("sort")), (Some(7), Some("x"), true, Some("cpu")));
        assert_eq!(a.texts("paths"), vec![r"C:\a"]);
        assert!(!a.has("reason"), "null is not given; a missing reason never fails a call");
        assert_eq!(args(&tool(), r#"{"pid":7.0,"name":42}"#).unwrap().text("name"), Some("42"));
    }

    #[test]
    fn the_same_call_is_known_again() {
        let same = |t: &str| args(&tool(), t).unwrap().same();
        assert_eq!(same(r#"{"pid":7,"sort":"CPU","reason":"a"}"#), same(r#"{"reason":"b","sort":"cpu","pid":"7"}"#));
        assert_ne!(same(r#"{"pid":7}"#), same(r#"{"pid":8}"#));
        assert_ne!(same(r#"{"pid":7}"#), same(r#"{"pid":7,"tree":true}"#));
    }

    #[test]
    fn errors_say_how_to_fix_it() {
        let e = |t: &str| args(&tool(), t).unwrap_err();
        assert_eq!(e("{}"), "try_it needs \"pid\": The process.");
        assert_eq!(e(r#"{"pid":null}"#), "try_it needs \"pid\": The process.");
        assert_eq!(e(r#"{"pid":0}"#), "\"pid\" must be between 1 and 100.");
        assert_eq!(e(r#"{"pid":1.5}"#), "\"pid\" must be a whole number.");
        assert_eq!(e(r#"{"pid":1,"sort":"size"}"#), "\"sort\" must be one of: cpu, memory.");
        assert_eq!(e(r#"{"pid":1,"tree":1}"#), "\"tree\" must be true or false.");
        assert_eq!(e(r#"{"pid":1,"paths":["a","b","c"]}"#), "\"paths\" takes at most 2 at a time.");
        assert_eq!(e(r#"{"pid":1,"force":true}"#), "try_it has no argument \"force\". It takes: pid, name, tree, sort, paths, reason.");
        assert!(tool().check(Some(&Json::Int(1))).is_err());
        assert!(tool().check(None).is_err());
    }
}
