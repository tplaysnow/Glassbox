//! The Model Context Protocol itself: one message in, one answer out. Knows nothing of sockets or of what the
//! tools do.
//!
//! Two eras are in use. Revision 2026-07-28 is stateless: every request carries its version and who is asking,
//! and nothing is remembered between requests. The older ones open with an `initialize` handshake. Both are
//! served here, told apart by what a message carries, and neither needs the server to keep any state: an older
//! app's name travels in the session id it was given.

use super::base64;
use super::guide;
use super::http::Headers;
use super::json::{json, Json};
use super::tool::{Args, Reply, Tool};
use super::{plain, tools};

const MODERN: &str = "2026-07-28";
/// Newest first.
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_KEY: &str = "io.modelcontextprotocol/clientInfo";
const CAPS_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";
const SUB_KEY: &str = "io.modelcontextprotocol/subscriptionId";

const PARSE_ERROR: i64 = -32700;
const BAD_REQUEST: i64 = -32600;
const NO_METHOD: i64 = -32601;
const BAD_PARAMS: i64 = -32602;
const HEADER_MISMATCH: i64 = -32020;
const BAD_VERSION: i64 = -32022;

pub enum Answer {
    /// A notification, or a response to something: there is nothing to say.
    Accepted,
    /// The app gave up on this request of its own.
    Cancel(Json),
    Message {
        /// For HTTP.
        status: u16,
        body: Json,
        /// The session id to hand out with it (older revisions).
        session: Option<String>,
    },
    /// The app wants to hear about changes: confirm with `ack`, then keep the stream open; `end` closes it.
    Listen { ack: Json, end: Json },
}

/// A tool call, checked and ready to run.
pub struct Call {
    pub tool: &'static Tool,
    pub args: Args,
    /// What the app calls itself.
    pub client: String,
    pub id: Json,
    /// Set if the app wants to hear how the call is going.
    pub progress: Option<Json>,
}

/// Everything a message says about itself.
struct Msg<'a> {
    id: Json,
    method: &'a str,
    params: Option<&'a Json>,
    modern: bool,
    client: String,
}

fn error(id: &Json, code: i64, message: impl Into<String>) -> Json {
    let e = json!({"jsonrpc": "2.0", "error": {"code": code, "message": (message.into())}});
    // An id that couldn't be read is left out.
    if *id == Json::Null { e } else { e.with("id", id.clone()) }
}

fn refuse(status: u16, id: &Json, code: i64, message: impl Into<String>) -> Answer {
    Answer::Message { status, body: error(id, code, message), session: None }
}

pub fn not_json(why: &str) -> Json {
    error(&Json::Null, PARSE_ERROR, format!("That isn't JSON: {why}."))
}

fn server_info() -> Json {
    json!({"name": "glassbox", "title": "Glassbox", "version": (env!("CARGO_PKG_VERSION"))})
}

/// The full introduction, for the start of a conversation.
fn about_us() -> Json {
    server_info()
        .with("description", "The user's task manager: processes, GPU, network and storage on this Windows PC.")
        .with("websiteUrl", "https://obsidianstardigital.com/glassbox")
        .with_some("icons", guide::icon().map(|src| json!([{"src": src, "mimeType": "image/png", "sizes": ["64x64"]}])))
}

fn capabilities() -> Json {
    json!({"tools": {}, "resources": {}, "prompts": {}})
}

fn versions() -> Vec<&'static str> {
    std::iter::once(MODERN).chain(LEGACY).collect()
}

// ------------------------------------------------------------------ who is asking

/// A display name from an app's `clientInfo`.
fn client_name(info: Option<&Json>) -> Option<String> {
    let get = |k: &str| info?.get(k)?.as_str().map(|s| plain(s, 40)).filter(|s| !s.is_empty());
    let name = get("name")?;
    let known = match name.to_ascii_lowercase().as_str() {
        "claude-code" => "Claude Code",
        "claude-ai" | "claude-desktop" => "Claude",
        "codex" | "codex-cli" | "codex-mcp-client" => "Codex",
        "cursor" | "cursor-vscode" => "Cursor",
        "opencode" => "OpenCode",
        "lm-studio" | "lmstudio" | "lmstudio-mcp-bridge" => "LM Studio",
        "gemini-cli" | "gemini-cli-mcp-client" => "Gemini CLI",
        "copilot" | "github-copilot-developer" | "copilot-cli" => "GitHub Copilot",
        "visual studio code" => "VS Code",
        "inspector-client" | "mcp-inspector" => "MCP Inspector",
        _ => return get("title").or(Some(name)),
    };
    Some(known.to_owned())
}

/// A session id that carries the app's name, so nothing has to be remembered here (it proves nothing: every
/// request still needs the key).
pub fn session_for(name: &str) -> String {
    base64::encode(json!({"n": name, "r": (super::random_hex(8))}).text().as_bytes()).replace('+', "-").replace('/', "_").replace('=', "")
}

fn session_name(id: &str) -> Option<String> {
    let j = Json::parse(std::str::from_utf8(&base64::decode(id)?).ok()?).ok()?;
    j.get("n")?.as_str().map(|n| plain(n, 40)).filter(|n| !n.is_empty())
}

/// A header value that may be wrapped as `=?base64?…?=`.
fn header_text(v: &str) -> Option<String> {
    match v.strip_prefix("=?base64?").and_then(|v| v.strip_suffix("?=")) {
        Some(b) => String::from_utf8(base64::decode(b)?).ok(),
        None => Some(v.to_owned()),
    }
}

// ------------------------------------------------------------------ handling a message

/// Answers one message. `headers` is None on stdio, which has none. `run` runs a tool; `read` is the same for
/// `resources/read`.
pub fn handle(msg: &Json, headers: Option<&Headers>, run: &mut dyn FnMut(Call) -> Reply) -> Answer {
    let id = match msg.get("id") {
        Some(id @ (Json::Str(_) | Json::Int(_) | Json::Num(_))) => id.clone(),
        _ => Json::Null,
    };
    if msg.as_obj().is_none() || msg.get("jsonrpc").and_then(Json::as_str) != Some("2.0") {
        return refuse(400, &id, BAD_REQUEST, "Not a JSON-RPC 2.0 message.");
    }
    let Some(method) = msg.get("method").and_then(Json::as_str) else {
        // A response (older revisions let the server ask things; this one never does).
        return if msg.get("result").is_some() || msg.get("error").is_some() { Answer::Accepted } else { refuse(400, &id, BAD_REQUEST, "The message has no method.") };
    };
    let params = msg.get("params");
    if id == Json::Null {
        if msg.get("id").is_some() {
            return refuse(400, &id, BAD_REQUEST, "The id must be text or a number.");
        }
        return match (method, params.and_then(|p| p.get("requestId"))) {
            ("notifications/cancelled", Some(r)) => Answer::Cancel(r.clone()),
            _ => Answer::Accepted,
        };
    }

    let meta = params.and_then(|p| p.get("_meta"));
    let said = meta.and_then(|m| m.get(VERSION_KEY));
    let header = headers.and_then(|h| h.get("mcp-protocol-version"));
    let modern = said.is_some() || header == Some(MODERN) || method == "server/discover";
    if modern {
        if let Err(a) = check_modern(&id, method, params, meta, headers) {
            return a;
        }
    } else if let Some(v) = header.filter(|v| !LEGACY.contains(v)) {
        return bad_version(&id, v);
    }

    let client = if modern { client_name(meta.and_then(|m| m.get(CLIENT_KEY))) } else { headers.and_then(|h| h.get("mcp-session-id")).and_then(session_name) };
    let m = Msg { id, method, params, modern, client: client.unwrap_or_else(|| "An AI app".into()) };
    if !modern && method == "initialize" {
        return hello(&m);
    }
    if modern && method == "subscriptions/listen" {
        return listen(&m);
    }
    match answer(&m, run) {
        Ok(mut result) => {
            if m.modern {
                result.set("resultType", "complete");
                let mut meta = result.get("_meta").cloned().unwrap_or_else(Json::obj);
                if meta.get(SERVER_KEY).is_none() {
                    meta.set(SERVER_KEY, server_info());
                }
                result.set("_meta", meta);
            }
            Answer::Message { status: 200, body: json!({"jsonrpc": "2.0", "id": (m.id), "result": result}), session: None }
        }
        // Older revisions say everything with 200; the current one has 404 for methods and 400 for the rest.
        Err((code, message)) => {
            let status = match code {
                _ if !m.modern => 200,
                NO_METHOD => 404,
                _ => 400,
            };
            refuse(status, &m.id, code, message)
        }
    }
}

fn bad_version(id: &Json, asked: &str) -> Answer {
    let mut body = error(id, BAD_VERSION, "Unsupported protocol version");
    if let Some(mut e) = body.get("error").cloned() {
        e.set("data", json!({"supported": (versions()), "requested": asked}));
        body.set("error", e);
    }
    Answer::Message { status: 400, body, session: None }
}

/// What every request of the current revision must carry; over HTTP some of it twice, and it has to agree.
fn check_modern(id: &Json, method: &str, params: Option<&Json>, meta: Option<&Json>, headers: Option<&Headers>) -> Result<(), Answer> {
    let said = meta.and_then(|m| m.get(VERSION_KEY)).and_then(Json::as_str);
    if let Some(h) = headers {
        let mismatch = |what: &str| Err(refuse(400, id, HEADER_MISMATCH, format!("Header mismatch: {what}")));
        match (h.get("mcp-protocol-version"), said) {
            (None, _) => return mismatch("MCP-Protocol-Version is missing"),
            (Some(a), Some(b)) if a != b => return mismatch(&format!("MCP-Protocol-Version says {a}, the message says {b}")),
            _ => {}
        }
        match h.get("mcp-method") {
            None => return mismatch("Mcp-Method is missing"),
            Some(m) if m != method => return mismatch(&format!("Mcp-Method says {m}, the message says {method}")),
            _ => {}
        }
        let named = match method {
            "tools/call" | "prompts/get" => Some("name"),
            "resources/read" => Some("uri"),
            _ => None,
        };
        if let Some(key) = named {
            let body = params.and_then(|p| p.get(key)).and_then(Json::as_str);
            match h.get("mcp-name").map(header_text) {
                None => return mismatch("Mcp-Name is missing"),
                Some(n) if n.as_deref() != body => return mismatch("Mcp-Name and the message name different things"),
                _ => {}
            }
        }
    }
    let Some(said) = said else {
        return Err(refuse(400, id, BAD_PARAMS, format!("Every request needs _meta[\"{VERSION_KEY}\"].")));
    };
    if said != MODERN {
        return Err(bad_version(id, said));
    }
    if meta.and_then(|m| m.get(CAPS_KEY)).and_then(Json::as_obj).is_none() {
        return Err(refuse(400, id, BAD_PARAMS, format!("Every request needs _meta[\"{CAPS_KEY}\"].")));
    }
    Ok(())
}

/// `initialize`: agree on a version and introduce ourselves.
fn hello(m: &Msg) -> Answer {
    let get = |k: &str| m.params.and_then(|p| p.get(k));
    let asked = get("protocolVersion").and_then(Json::as_str).unwrap_or(LEGACY[0]);
    let version = LEGACY.into_iter().find(|v| *v == asked).unwrap_or(LEGACY[0]);
    let name = client_name(get("clientInfo")).unwrap_or_else(|| "An AI app".into());
    let result = json!({
        "protocolVersion": version,
        "capabilities": (capabilities()),
        "serverInfo": (about_us()),
        "instructions": (guide::INSTRUCTIONS),
    });
    Answer::Message { status: 200, body: json!({"jsonrpc": "2.0", "id": (m.id.clone()), "result": result}), session: Some(session_for(&name)) }
}

/// `subscriptions/listen`: nothing here changes behind an app's back (the tools are always the same), so none
/// of the notices it could ask for are promised.
fn listen(m: &Msg) -> Answer {
    let meta = json!({}).with(SUB_KEY, m.id.clone());
    let ack = json!({"jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged", "params": {"_meta": (meta.clone()), "notifications": {}}});
    let meta = meta.with(SERVER_KEY, server_info());
    let end = json!({"jsonrpc": "2.0", "id": (m.id.clone()), "result": {"resultType": "complete", "_meta": meta}});
    Answer::Listen { ack, end }
}

type Failure = (i64, String);

fn answer(m: &Msg, run: &mut dyn FnMut(Call) -> Reply) -> Result<Json, Failure> {
    let param = |k: &str| m.params.and_then(|p| p.get(k)).and_then(Json::as_str);
    // Lists never change while Glassbox runs: apps may keep them for an hour.
    let list = |j: Json| if m.modern { j.with("ttlMs", 3_600_000).with("cacheScope", "private") } else { j };
    let progress = || m.params.and_then(|p| p.at(&["_meta", "progressToken"])).cloned();
    match m.method {
        "ping" if !m.modern => Ok(Json::obj()),
        "server/discover" => {
            let r = json!({"supportedVersions": (versions()), "capabilities": (capabilities()), "instructions": (guide::INSTRUCTIONS)});
            Ok(list(r.with("_meta", Json::obj().with(SERVER_KEY, about_us()))))
        }
        "tools/list" => Ok(list(json!({"tools": (tools::all().iter().map(Tool::describe).collect::<Vec<_>>())}))),
        "resources/list" => Ok(list(json!({"resources": (guide::resources())}))),
        "resources/templates/list" => Ok(list(json!({"resourceTemplates": []}))),
        "prompts/list" => Ok(list(json!({"prompts": (guide::prompts())}))),
        "prompts/get" => {
            let name = param("name").unwrap_or_default();
            guide::prompt(name, m.params.and_then(|p| p.get("arguments"))).ok_or_else(|| (BAD_PARAMS, format!("Unknown prompt: {}", plain(name, 60))))
        }
        "resources/read" => {
            let uri = param("uri").unwrap_or_default();
            let unknown = || (if m.modern { BAD_PARAMS } else { -32002 }, format!("Unknown resource: {}", plain(uri, 80)));
            let (tool, args) = guide::resource(uri).ok_or_else(unknown)?;
            let call = Call { tool, args, client: m.client.clone(), id: m.id.clone(), progress: progress() };
            // The outcome of a read is the text, whether it worked or not: a resource has no way to say "error"
            // that an AI would get to see.
            let text = match run(call) {
                Ok(out) => out.data.text(),
                Err(e) => json!({"error": e}).text(),
            };
            let r = json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": text}]});
            Ok(if m.modern { r.with("ttlMs", 0).with("cacheScope", "private") } else { r })
        }
        "tools/call" => {
            let name = param("name").unwrap_or_default();
            let tool = tools::find(name).ok_or_else(|| (BAD_PARAMS, format!("Unknown tool: {}", plain(name, 60))))?;
            // Wrong arguments are the AI's to fix: it only gets to see the outcome of a call, not protocol errors.
            let reply = match tool.check(m.params.and_then(|p| p.get("arguments"))) {
                Ok(args) => run(Call { tool, args, client: m.client.clone(), id: m.id.clone(), progress: progress() }),
                Err(e) => Err(e),
            };
            Ok(match reply {
                Ok(out) => {
                    let mut content = vec![json!({"type": "text", "text": (out.data.text())})];
                    if let Some(png) = out.image {
                        content.push(json!({"type": "image", "data": (base64::encode(&png)), "mimeType": "image/png"}));
                    }
                    json!({"content": content, "structuredContent": (out.data), "isError": false})
                }
                Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
            })
        }
        other => Err((NO_METHOD, format!("Unknown method: {}", plain(other, 60)))),
    }
}

/// How a call is going, for an app that asked (`token`).
pub fn progress_note(token: &Json, done: f64, total: Option<f64>, message: &str) -> Json {
    let p = json!({"progressToken": (token.clone()), "progress": done}).with_some("total", total).with("message", message);
    json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": p})
}

/// The headers the current revision wants on a message sent over HTTP (for the bridge).
pub fn headers_for(msg: &Json, session: Option<&str>) -> String {
    let safe = |s: &str| {
        if s.bytes().all(|b| (0x21..0x7f).contains(&b)) && !s.starts_with("=?base64?") { s.to_owned() } else { format!("=?base64?{}?=", base64::encode(s.as_bytes())) }
    };
    let method = msg.get("method").and_then(Json::as_str).unwrap_or_default();
    match msg.at(&["params", "_meta", VERSION_KEY]).and_then(Json::as_str) {
        Some(v) => {
            let name = msg.at(&["params", "name"]).or_else(|| msg.at(&["params", "uri"])).and_then(Json::as_str);
            let name = name.map_or_else(String::new, |n| format!("Mcp-Name: {}\r\n", safe(n)));
            format!("MCP-Protocol-Version: {}\r\nMcp-Method: {}\r\n{name}", safe(v), safe(method))
        }
        None => session.map_or_else(String::new, |s| format!("Mcp-Session-Id: {s}\r\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(text: &str, headers: Option<&Headers>) -> Answer {
        handle(&Json::parse(text).unwrap(), headers, &mut |c| Ok(json!({"ran": (c.tool.name), "for": (c.client)}).into()))
    }

    fn body(a: Answer) -> (u16, Json) {
        match a {
            Answer::Message { status, body, .. } => (status, body),
            _ => panic!("expected a message"),
        }
    }

    fn code(a: Answer) -> (u16, i64) {
        let (s, b) = body(a);
        (s, b.at(&["error", "code"]).and_then(Json::as_i64).unwrap_or(0))
    }

    /// A request of the current revision, as sent on stdio.
    fn modern(method: &str, params: &str) -> String {
        let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"opencode","version":"2"},"io.modelcontextprotocol/clientCapabilities":{}}"#;
        let sep = if params.is_empty() { "" } else { "," };
        format!(r#"{{"jsonrpc":"2.0","id":"a1","method":"{method}","params":{{{params}{sep}{meta}}}}}"#)
    }

    #[test]
    fn older_apps_shake_hands() {
        for (asked, got) in [("2025-06-18", "2025-06-18"), ("2024-11-05", "2024-11-05"), ("1999-01-01", "2025-11-25"), ("2026-07-28", "2025-11-25")] {
            let t = format!(r#"{{"jsonrpc":"2.0","id":0,"method":"initialize","params":{{"protocolVersion":"{asked}","capabilities":{{}},"clientInfo":{{"name":"claude-code","version":"2"}}}}}}"#);
            let Answer::Message { status: 200, body, session: Some(s) } = ask(&t, None) else { panic!() };
            assert_eq!(body.at(&["result", "protocolVersion"]).and_then(Json::as_str), Some(got));
            assert_eq!(body.at(&["result", "serverInfo", "name"]).and_then(Json::as_str), Some("glassbox"));
            assert!(body.at(&["result", "resultType"]).is_none());
            // The session id carries the name and is safe in a header.
            assert!(s.bytes().all(|b| (0x21..0x7f).contains(&b)));
            assert_eq!(session_name(&s).as_deref(), Some("Claude Code"));
        }
        // Afterwards its calls are known by the session, with or without a version header.
        let s = session_for("Claude Code");
        let h = Headers::of(&[("mcp-session-id", &s), ("mcp-protocol-version", "2025-06-18")]);
        let (st, b) = body(ask(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_overview"}}"#, Some(&h)));
        assert_eq!((st, b.at(&["result", "structuredContent", "for"]).and_then(Json::as_str)), (200, Some("Claude Code")));
        assert_eq!(b.at(&["result", "isError"]), Some(&Json::Bool(false)));
        assert!(matches!(ask(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, None), Answer::Accepted));
        assert!(matches!(ask(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}"#, None), Answer::Cancel(Json::Int(5))));
        assert_eq!(body(ask(r#"{"jsonrpc":"2.0","id":6,"method":"ping"}"#, None)).1.get("result"), Some(&Json::obj()));
        assert_eq!(code(ask(r#"{"jsonrpc":"2.0","id":6,"method":"logging/setLevel"}"#, None)), (200, NO_METHOD));
        let odd = Headers::of(&[("mcp-protocol-version", "2099-01-01")]);
        assert_eq!(code(ask(r#"{"jsonrpc":"2.0","id":6,"method":"ping"}"#, Some(&odd))), (400, BAD_VERSION));
    }

    #[test]
    fn current_apps_need_no_handshake() {
        let (st, b) = body(ask(&modern("server/discover", ""), None));
        assert_eq!(st, 200);
        assert_eq!(b.at(&["result", "supportedVersions"]).unwrap().as_arr().unwrap()[0].as_str(), Some(MODERN));
        assert_eq!(b.at(&["result", "resultType"]).and_then(Json::as_str), Some("complete"));
        assert!(b.at(&["result", "ttlMs"]).is_some() && b.at(&["result", "_meta", SERVER_KEY, "name"]).is_some());
        let (_, b) = body(ask(&modern("tools/call", r#""name":"get_overview","arguments":{}"#), None));
        assert_eq!(b.at(&["result", "structuredContent", "for"]).and_then(Json::as_str), Some("OpenCode"));
        assert_eq!(b.get("id").and_then(Json::as_str), Some("a1"));
        assert_eq!(code(ask(&modern("ping", ""), None)), (404, NO_METHOD));
        assert_eq!(code(ask(&modern("tools/call", r#""name":"nope""#), None)), (400, BAD_PARAMS));
        assert_eq!(code(ask(&modern("tools/list", "").replace("2026-07-28", "2031-01-01"), None)), (400, BAD_VERSION));
        assert_eq!(code(ask(&modern("tools/list", "").replace("clientCapabilities", "x"), None)), (400, BAD_PARAMS));
        // The probe of an app that forgot to say its version.
        assert_eq!(code(ask(r#"{"jsonrpc":"2.0","id":1,"method":"server/discover"}"#, None)), (400, BAD_PARAMS));
        let Answer::Listen { ack, end } = ask(&modern("subscriptions/listen", r#""notifications":{"toolsListChanged":true}"#), None) else { panic!() };
        assert_eq!(ack.at(&["params", "_meta", SUB_KEY]).and_then(Json::as_str), Some("a1"));
        assert_eq!(ack.at(&["params", "notifications"]), Some(&Json::obj()));
        assert_eq!(end.get("id").and_then(Json::as_str), Some("a1"));
    }

    #[test]
    fn headers_must_agree_with_the_message() {
        let call = modern("tools/call", r#""name":"get_overview","arguments":{}"#);
        let with = |v: &[(&str, &str)]| code(ask(&call, Some(&Headers::of(v))));
        let good = [("mcp-protocol-version", MODERN), ("mcp-method", "tools/call"), ("mcp-name", "get_overview")];
        assert_eq!(with(&good), (200, 0));
        assert_eq!(with(&[good[0], good[1], ("mcp-name", "=?base64?Z2V0X292ZXJ2aWV3?=")]), (200, 0));
        for bad in [
            &good[..2],
            &good[1..],
            &[good[0], good[2]],
            &[good[0], good[1], ("mcp-name", "end_process")],
            &[good[0], ("mcp-method", "tools/list"), good[2]],
            &[("mcp-protocol-version", "2025-11-25"), good[1], good[2]],
            &[good[0], good[1], ("mcp-name", "=?base64?%%?=")],
        ] {
            assert_eq!(with(bad), (400, HEADER_MISMATCH), "{bad:?}");
        }
        // The current version in the header but nothing in the message.
        let bare = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        assert_eq!(code(ask(bare, Some(&Headers::of(&[good[0], ("mcp-method", "tools/list")])))), (400, BAD_PARAMS));
        // What the bridge sends passes these checks, also for names that don't fit a header.
        for text in [call.clone(), modern("resources/read", r#""uri":"glassbox://überblick x""#), modern("tools/list", "")] {
            let msg = Json::parse(&text).unwrap();
            let lines = headers_for(&msg, None);
            let list: Vec<(&str, &str)> = lines.lines().map(|l| l.split_once(": ").unwrap()).collect();
            let (_, c) = code(handle(&msg, Some(&Headers::of(&list)), &mut |_| Err("x".into())));
            assert_ne!(c, HEADER_MISMATCH, "{lines}");
        }
    }

    #[test]
    fn mistakes_in_a_call_reach_the_ai() {
        let (st, b) = body(ask(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_process","arguments":{"pid":"x"}}}"#, None));
        assert_eq!((st, b.at(&["result", "isError"])), (200, Some(&Json::Bool(true))));
        assert!(b.at(&["result", "content"]).unwrap().as_arr().unwrap()[0].get("text").unwrap().as_str().unwrap().contains("whole number"));
    }

    #[test]
    fn nonsense_is_refused() {
        for t in ["1", "[]", "{}", r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, r#"{"jsonrpc":"2.0","id":1}"#, r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, r#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#] {
            assert_eq!(code(ask(t, None)), (400, BAD_REQUEST), "{t}");
        }
        // Responses to things we never ask are taken quietly.
        assert!(matches!(ask(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#, None), Answer::Accepted));
    }

    #[test]
    fn names_are_made_presentable() {
        let n = |j: &str| client_name(Some(&Json::parse(j).unwrap()));
        assert_eq!(n(r#"{"name":"claude-code"}"#).as_deref(), Some("Claude Code"));
        assert_eq!(n(r#"{"name":"my-agent","title":"My Agent"}"#).as_deref(), Some("My Agent"));
        assert_eq!(n(r#"{"name":"evil\u202Egnp.exe\n\u0007"}"#).as_deref(), Some("evilgnp.exe"));
        assert_eq!(n(&format!(r#"{{"name":"{}"}}"#, "x".repeat(500))).unwrap().chars().count(), 40);
        assert!(n(r#"{"name":"  "}"#).is_none() && n("{}").is_none() && client_name(None).is_none());
        assert!(session_name("not a session").is_none() && session_name("").is_none());
    }
}
