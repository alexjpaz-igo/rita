//! App pages (RFC 0003): an `app` plugin's `page` action returns a view, the console renders it.
//! `GET /x/{plugin}/{path...}`, `GET /api/v1/apps`, `GET /api/v1/apps/{plugin}/view?path=`.
//!
//! The plugin is asked with `{"path", "query", "caller": {"class", "login"}}`; never the token or
//! the session cookie. The invoke is audited by the backend like any other.

use crate::apps;
use crate::guard::Caller;
use crate::http::{percent_decode, Response};
use crate::router::{Ctx, Refused, Reply};
use crate::view::{self, Page};
use serde_json::{json, Map, Value};

fn caller(c: &Ctx) -> Value {
    let login = match c.caller {
        Caller::Tailnet(id) => id.login.clone(),
        Caller::Local => String::new(),
    };
    json!({"class": c.caller.class(), "login": login})
}

/// The query string as an object, without the console's own `msg` (and `path` for the API).
fn query(c: &Ctx, skip: &[&str]) -> Value {
    let mut q = Map::new();
    for (k, v) in c.req.query.iter().filter(|(k, _)| !skip.contains(&k.as_str())) {
        q.insert(k.clone(), json!(v));
    }
    Value::Object(q)
}

fn ask(c: &Ctx, plugin: &str, path: &str, skip: &[&str]) -> Result<(crate::data::App, Value, Option<u64>), Refused> {
    let app = apps::find(c.st, plugin)?;
    if !apps::path_ok(path) && !path.is_empty() {
        return Err((404, format!("{path:?} is not a page path: segments of letters, digits, . _ ~ -")));
    }
    let args = json!({"path": path, "query": query(c, skip), "caller": caller(c)});
    let (view, seq) = apps::run(c.st, plugin, "page", args, None)?;
    view::check_version(&view).map_err(|e| (502, format!("{plugin}.page: {e}")))?;
    Ok((app, view, seq))
}

fn page(c: &Ctx, plugin: &str, rest: &[&str]) -> Reply {
    if rest.first() == Some(&"a") {
        return Err((405, "this is an action: it is posted from a page's form or button, not opened".into()));
    }
    let decoded: Vec<String> = rest.iter().map(|s| percent_decode(s)).collect();
    let mut path = decoded.join("/");
    if path.is_empty() {
        path = apps::find(c.st, plugin)?.pages.first().map(|p| p.path.clone()).unwrap_or_default();
    }
    let (app, v, _) = ask(c, plugin, &path, &["msg"])?;
    let mut chrome = c.chrome();
    let back = c.req.path.clone();
    let r = view::render(&v, &Page { app: &app, signed_in: chrome.signed_in, back: &back })
        .map_err(|e| (502, format!("{plugin}.page: {e}")))?;
    apps::log_unsupported(plugin, &r.unsupported);
    chrome.refresh = r.refresh;
    Ok(Response::html(200, crate::pages::layout(&chrome, &r.title, &r.body)))
}

pub fn route(c: &Ctx) -> Option<Reply> {
    if !c.get() {
        return None;
    }
    match (c.api, c.seg) {
        (false, ["x", plugin, rest @ ..]) => Some(page(c, &percent_decode(plugin), rest)),
        (true, ["apps"]) => Some(
            c.st.data
                .apps()
                .map_err(crate::router::unavailable)
                .map(|a| Response::json(200, json!({"apps": a.iter().map(|a| a.to_json()).collect::<Vec<_>>()}))),
        ),
        (true, ["apps", plugin, "view"]) => {
            let plugin = percent_decode(plugin);
            let path = c.req.query("path").unwrap_or("").to_string();
            Some(ask(c, &plugin, &path, &["path"]).map(|(_, view, seq)| {
                Response::json(200, json!({"plugin": plugin, "path": path, "view": view, "audit_seq": seq}))
            }))
        }
        _ => None,
    }
}
