//! Operator actions of `app` plugins (RFC 0003). `POST /x/{plugin}/a/{action}` from a page's form or
//! button, `POST /api/v1/apps/{plugin}/actions/{action}` as JSON. Both need the operator session or
//! token, as every write does, and an action the plugin declared with `operator = true`; anything
//! else is 403 and nothing runs. An action with `confirm` first shows a confirmation page (no
//! script) whose button posts again with `_confirmed=1`.
//!
//! The plugin gets the posted fields plus `{"operator": {"login": ...}}`, set by the backend, which
//! audits the invoke and records that the operator posted it. The token is never passed on.

use crate::apps;
use crate::http::{percent_decode, percent_encode, Response};
use crate::pages::esc;
use crate::router::{Ctx, Refused, Reply};
use crate::view::{self, Page};
use serde_json::{json, Map, Value};

/// What was posted: the action's arguments, whether the confirmation was given, and the page to go
/// back to. Fields starting with `_` belong to the console; `operator` belongs to the core.
struct Posted {
    args: Map<String, Value>,
    confirmed: bool,
    back: Option<String>,
}

fn posted(c: &Ctx) -> Result<Posted, Refused> {
    let mut args = Map::new();
    let (mut confirmed, mut back) = (false, None);
    if c.api {
        let body = std::str::from_utf8(&c.req.body).map_err(|_| (400, "the body is not UTF-8".to_string()))?;
        if !body.trim().is_empty() {
            let v: Value = serde_json::from_str(body).map_err(|e| (400, format!("the body is not valid JSON: {e}")))?;
            let obj = v.as_object().ok_or((400, "the body must be a JSON object of the action's arguments".to_string()))?;
            for (k, v) in obj {
                match k.as_str() {
                    "_confirmed" => confirmed = v == &json!(true),
                    k if k.starts_with('_') => {}
                    _ => drop(args.insert(k.clone(), v.clone())),
                }
            }
        }
    } else {
        // Form fields: the last value wins, so a checked box overrides the hidden "false" before it.
        for (k, v) in c.params()? {
            match k.as_str() {
                "_confirmed" => confirmed = v == "1",
                "_back" => back = Some(v).filter(|b| view::console_path_ok(b)),
                k if k.starts_with('_') => {}
                _ => drop(args.insert(k, json!(v))),
            }
        }
    }
    if args.contains_key("operator") {
        return Err((400, "the argument name operator is reserved: the core sets it to who posted the action".into()));
    }
    Ok(Posted { args, confirmed, back })
}

fn confirm_page(c: &Ctx, plugin: &str, action: &str, question: &str, args: &Map<String, Value>, back: &str) -> Response {
    let fields: String = args
        .iter()
        .map(|(k, v)| {
            let v = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
            format!("<input type=\"hidden\" name=\"{}\" value=\"{}\">", esc(k), esc(&v))
        })
        .collect();
    let body = format!(
        "<p class=\"need\" role=\"alert\">{}</p><div class=\"card\"><p class=\"dim\">The app plugin <span class=\"mono\">{}</span> \
         asks before it runs <span class=\"mono\">{}</span>.</p>\
         <form method=\"post\" action=\"/x/{}/a/{}\" class=\"row\"><input type=\"hidden\" name=\"_confirmed\" value=\"1\">\
         <input type=\"hidden\" name=\"_back\" value=\"{}\">{fields}<button class=\"go\">Confirm</button>\
         <a href=\"{}\">Cancel</a></form></div>",
        esc(question),
        esc(plugin),
        esc(action),
        percent_encode(plugin),
        percent_encode(action),
        esc(back),
        esc(back),
    );
    Response::html(200, crate::pages::layout(&c.chrome(), "Confirm", &body))
}

fn post(c: &Ctx, plugin: &str, action: &str) -> Reply {
    c.operator()?;
    let app = apps::find(c.st, plugin)?;
    let declared = app.action(action).filter(|a| a.operator).ok_or((
        403,
        format!(
            "{plugin}.{action} is not an operator action, so it cannot be posted from the console. Fix: the plugin \
             declares it with operator = true under [actions.{action}]."
        ),
    ))?;
    let Posted { args, confirmed, back } = posted(c)?;
    let back = back.unwrap_or_else(|| format!("/x/{plugin}"));
    if let Some(q) = declared.confirm.as_deref().filter(|_| !confirmed) {
        if c.api {
            return Ok(Response::json(
                409,
                json!({"error": format!("{plugin}.{action} asks first: {q} Send \"_confirmed\": true to run it."), "confirm": q}),
            ));
        }
        return Ok(confirm_page(c, plugin, action, q, &args, &back));
    }
    let (result, seq) = apps::run(c.st, plugin, action, Value::Object(args), Some(&c.caller.decided_by()))?;
    let reply = view::reply_of(&result).map_err(|e| (502, format!("{plugin}.{action}: {e}")))?;
    if c.api {
        return Ok(Response::json(200, json!({"ok": true, "reply": result, "audit_seq": seq})));
    }
    match reply {
        view::Reply::Redirect { to, notice } => Ok(Response::redirect(&match notice {
            Some(n) => format!("{to}{}msg={}", if to.contains('?') { '&' } else { '?' }, percent_encode(&n)),
            None => to,
        })),
        view::Reply::View(v) => {
            let mut chrome = c.chrome();
            let r = view::render(&v, &Page { app: &app, signed_in: chrome.signed_in, back: &back })
                .map_err(|e| (502, format!("{plugin}.{action}: {e}")))?;
            apps::log_unsupported(plugin, &r.unsupported);
            chrome.refresh = None;
            Ok(Response::html(200, crate::pages::layout(&chrome, &r.title, &r.body)))
        }
    }
}

pub fn route(c: &Ctx) -> Option<Reply> {
    if !c.post() {
        return None;
    }
    match (c.api, c.seg) {
        (false, ["x", plugin, "a", action]) | (true, ["apps", plugin, "actions", action]) => {
            Some(post(c, &percent_decode(plugin), &percent_decode(action)))
        }
        _ => None,
    }
}
