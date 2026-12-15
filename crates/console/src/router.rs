//! The router: every request goes through `handle`, which applies the guard and then offers the
//! request to each route in `src/routes/`. GET handlers never change anything.

use crate::guard::{self, Caller};
use crate::http::{parse_pairs, percent_encode, Request, Response};
use crate::pages::{self, Chrome};
use crate::State;
use serde_json::{json, Value};

pub type Params = Vec<(String, String)>;
/// A refused request: the HTTP status and what to tell the caller.
pub type Refused = (u16, String);
pub type Reply = Result<Response, Refused>;
pub type Route = fn(&Ctx) -> Option<Reply>;

/// One request that passed the Host, Origin and caller checks.
pub struct Ctx<'a> {
    pub st: &'a State,
    pub req: &'a Request,
    pub caller: &'a Caller,
    /// True for `/api/v1/...`: answer in JSON.
    pub api: bool,
    /// The path segments, without the `/api/v1` prefix.
    pub seg: &'a [&'a str],
}

impl Ctx<'_> {
    pub fn get(&self) -> bool {
        self.req.method == "GET"
    }

    pub fn post(&self) -> bool {
        self.req.method == "POST"
    }

    pub fn now(&self) -> i64 {
        (self.st.clock)()
    }

    pub fn chrome(&self) -> Chrome {
        chrome(self.st, self.req, Some(self.caller))
    }

    /// Every route that changes something calls this first: the operator token, or nothing happens.
    pub fn operator(&self) -> Result<(), Refused> {
        guard::operator(self.st, self.req).map_err(|e| (403, e))
    }

    /// A page for people, or the same data as JSON for `/api/v1`.
    pub fn reply(&self, page: impl FnOnce() -> String, data: impl FnOnce() -> Value) -> Reply {
        Ok(if self.api { Response::json(200, data()) } else { Response::html(200, page()) })
    }

    /// After a write: the JSON result, or a redirect back to the page with a message.
    pub fn done(&self, page: &str, message: &str, data: Value) -> Reply {
        Ok(if self.api {
            Response::json(200, data)
        } else {
            Response::redirect(&format!("{page}?msg={}", percent_encode(message)))
        })
    }

    /// Form fields, or the top-level scalars of a JSON object.
    pub fn params(&self) -> Result<Params, Refused> {
        let body = std::str::from_utf8(&self.req.body).map_err(|_| (400, "the body is not UTF-8".to_string()))?;
        let json_body =
            self.req.header("content-type").is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"))
                || body.trim_start().starts_with('{');
        if !json_body {
            return Ok(parse_pairs(body));
        }
        let v: Value = serde_json::from_str(body).map_err(|e| (400, format!("the body is not valid JSON: {e}")))?;
        let obj = v.as_object().ok_or((400, "the body must be a JSON object".to_string()))?;
        Ok(obj
            .iter()
            .filter_map(|(k, v)| match v {
                Value::String(s) => Some((k.clone(), s.clone())),
                Value::Number(n) => Some((k.clone(), n.to_string())),
                Value::Bool(b) => Some((k.clone(), b.to_string())),
                _ => None,
            })
            .collect())
    }
}

pub fn param<'a>(p: &'a Params, name: &str) -> Option<&'a str> {
    p.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
}

pub fn unavailable(e: String) -> Refused {
    (503, format!("the store did not answer: {e}. Nothing was changed."))
}

fn active_page(req: &Request) -> &'static str {
    if req.path.starts_with("/x/") {
        return "";
    }
    pages::NAV.iter().map(|(href, _)| *href).find(|href| req.path.starts_with(href)).unwrap_or("/activity")
}

fn chrome(st: &State, req: &Request, caller: Option<&Caller>) -> Chrome {
    Chrome {
        active: active_page(req),
        who: match caller {
            Some(Caller::Tailnet(id)) if !id.login.is_empty() => id.login.clone(),
            Some(Caller::Tailnet(id)) => id.node.clone(),
            Some(Caller::Local) => "this machine".into(),
            None => String::new(),
        },
        signed_in: guard::signed_in(st, req),
        flash: req.query("msg").map(str::to_string),
        refresh: None,
        // Every page links the policy change that waits. A store that does not answer shows none.
        policy_change: st.data.policy().ok().and_then(|p| p.change).filter(|c| c.status == "pending").map(|c| c.id),
        // Only for a caller who passed the checks: a refused one learns nothing about the apps.
        apps: if caller.is_some() { crate::apps::nav(st) } else { Vec::new() },
        app_active: if req.path.starts_with("/x/") { req.path.clone() } else { String::new() },
    }
}

fn fail(st: &State, req: &Request, caller: Option<&Caller>, status: u16, message: &str) -> Response {
    if req.path.starts_with("/api/") {
        Response::json(status, json!({"error": message}))
    } else {
        Response::html(status, pages::error(&chrome(st, req, caller), status, message))
    }
}

/// Answer one request. Pure apart from the data backend, so it is tested without a socket.
pub fn handle(st: &State, req: &Request) -> Response {
    // 1. Host: a name this server does not answer to is a misdirected request (DNS rebinding).
    if !guard::host_ok(st, req) {
        return Response::text(421, "misdirected request: this Host is not the console\n");
    }
    let seg: Vec<&str> = req.path.split('/').filter(|s| !s.is_empty()).collect();
    if req.method == "GET" && seg == ["healthz"] {
        return Response::json(200, json!({"ok": true, "service": "rita-console"}));
    }
    if req.method != "GET" && req.method != "POST" {
        return fail(st, req, None, 405, "only GET and POST are served");
    }
    // 2. Origin, for anything that could change state.
    if req.method != "GET" {
        if let Err(why) = guard::origin_ok(st, req) {
            return fail(st, req, None, 403, &format!("refused: {why}"));
        }
    }
    // 3. Who is calling, from the peer address.
    let caller = match guard::caller(st, req) {
        Ok(c) => c,
        Err(why) => return fail(st, req, None, 403, &format!("refused: {why}")),
    };
    if req.method == "GET" && seg.is_empty() {
        return Response::redirect("/activity");
    }
    let (api, rest) = match seg.as_slice() {
        ["api", "v1", rest @ ..] => (true, rest),
        ["api", ..] => (true, &[][..]),
        rest => (false, rest),
    };
    let ctx = Ctx { st, req, caller: &caller, api, seg: rest };
    let reply = crate::routes::all().into_iter().find_map(|route| route(&ctx));
    let missing = if api { "not found" } else { "there is no such page" };
    reply
        .unwrap_or_else(|| Err((404, missing.into())))
        .unwrap_or_else(|(status, why)| fail(st, req, Some(&caller), status, &why))
}
