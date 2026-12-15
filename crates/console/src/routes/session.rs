//! The operator's session: `GET /login`, `POST /login` (token for a cookie), `GET /login/<code>`
//! and `POST /login/<code>` (a one-time link from `rita console link` for a cookie), `POST /logout`,
//! and `GET /api/v1/whoami`.
//!
//! Opening a link shows a page with one button; the button's post uses the code up. A GET never
//! changes anything, so a browser or a preview that fetches the link ahead does not spend it.

use crate::guard::{self, Caller};
use crate::http::Response;
use crate::router::{param, Ctx, Reply};
use serde_json::json;

/// Only a path on this site: `/grants`, never `//other.example` or a full URL.
fn safe_next(next: Option<&str>) -> &str {
    match next {
        Some(n) if n.starts_with('/') && !n.starts_with("//") && !n.contains('\\') && !n.contains(['\r', '\n']) => n,
        _ => "/activity",
    }
}

fn cookie(c: &Ctx, value: &str, max_age: i64) -> String {
    let secure = if guard::over_https(c.req) { "; Secure" } else { "" };
    format!("{}={value}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}", guard::COOKIE)
}

fn sign_in(c: &Ctx) -> Reply {
    let p = c.params()?;
    let next = safe_next(param(&p, "next")).to_string();
    Ok(match guard::sign_in(c.st, c.caller, c.req, param(&p, "token").unwrap_or("")) {
        Ok(sid) => Response::redirect(&next).with_header("Set-Cookie", &cookie(c, &sid, c.st.cfg.session_ms / 1000)),
        Err(why) => {
            let mut chrome = c.chrome();
            chrome.active = "";
            Response::html(403, crate::pages::login(&chrome, &next, Some(&why)))
        }
    })
}

pub fn route(c: &Ctx) -> Option<Reply> {
    match (c.api, c.seg) {
        (false, ["login"]) if c.get() => {
            let mut chrome = c.chrome();
            chrome.active = "";
            Some(Ok(Response::html(200, crate::pages::login(&chrome, safe_next(c.req.query("next")), None))))
        }
        (false, ["login"]) if c.post() => Some(sign_in(c)),
        (false, ["login", code]) if c.get() => {
            let mut chrome = c.chrome();
            chrome.active = "";
            Some(Ok(match guard::link_ok(c.st, code) {
                Ok(()) => Response::html(200, crate::pages::login_link(&chrome, code, None)),
                Err(why) => Response::html(403, crate::pages::login_link(&chrome, "", Some(&why))),
            }))
        }
        (false, ["login", code]) if c.post() => Some(Ok(match guard::sign_in_link(c.st, c.caller, c.req, code) {
            Ok(sid) => Response::redirect("/activity").with_header("Set-Cookie", &cookie(c, &sid, c.st.cfg.session_ms / 1000)),
            Err(why) => {
                let mut chrome = c.chrome();
                chrome.active = "";
                Response::html(403, crate::pages::login_link(&chrome, "", Some(&why)))
            }
        })),
        (false, ["logout"]) if c.post() => {
            guard::sign_out(c.st, c.req);
            Some(Ok(Response::redirect("/activity").with_header("Set-Cookie", &cookie(c, "", 0))))
        }
        (true, ["whoami"]) if c.get() => {
            let (login, node) = match c.caller {
                Caller::Tailnet(id) => (id.login.as_str(), id.node.as_str()),
                Caller::Local => ("", ""),
            };
            let operator = guard::signed_in(c.st, c.req) || (c.req.sent(guard::TOKEN_HEADER) && guard::operator(c.st, c.req).is_ok());
            Some(Ok(Response::json(200, json!({"class": c.caller.class(), "login": login, "node": node, "operator": operator}))))
        }
        _ => None,
    }
}
