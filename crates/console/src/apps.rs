//! `app` plugins in the console (RFC 0003): their entries in the navigation, and the one way
//! their actions are run. Pages are served by `routes/app_pages.rs`, posted actions by
//! `routes/app_actions.rs`; the views themselves are rendered by `crate::view`.

use crate::data::App;
use crate::pages::NavLink;
use crate::router::Refused;
use crate::view;
use crate::State;
use serde_json::Value;

/// The navigation entries of every loaded app: pages by order then label, then the links out.
/// A backend that cannot list apps adds nothing; an entry the console would not serve is left out.
pub fn nav(st: &State) -> Vec<NavLink> {
    let Ok(apps) = st.data.apps() else { return Vec::new() };
    let mut pages: Vec<(u32, String, String)> = Vec::new();
    let mut links = Vec::new();
    for app in &apps {
        for p in app.pages.iter().filter(|p| path_ok(&p.path) && view::name_ok(&app.plugin)) {
            pages.push((p.order, p.label.clone(), format!("/x/{}/{}", app.plugin, p.path)));
        }
        for l in app.links.iter().filter(|l| view::external_url_ok(&l.url)) {
            links.push(NavLink { href: l.url.clone(), label: l.label.clone(), external: true });
        }
    }
    pages.sort();
    pages.into_iter().map(|(_, label, href)| NavLink { href, label, external: false }).chain(links).collect()
}

/// A page path a plugin may be asked for: segments of `[A-Za-z0-9._~-]`, never `.` or `..`.
pub fn path_ok(p: &str) -> bool {
    p.len() <= 256
        && p.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-'))
        })
}

/// The loaded app plugin `name`, or 404.
pub fn find(st: &State, name: &str) -> Result<App, Refused> {
    let apps = st.data.apps().map_err(crate::router::unavailable)?;
    apps.into_iter().find(|a| a.plugin == name).ok_or((
        404,
        format!("there is no app plugin {name:?} in the active profile. Fix: enable it under [plugins] and give it kind \"app\"."),
    ))
}

/// Run `plugin.action` through the backend (audited there) and return its result and audit row.
pub fn run(
    st: &State,
    plugin: &str,
    action: &str,
    args: Value,
    operator: Option<&str>,
) -> Result<(Value, Option<u64>), Refused> {
    let answer = st
        .data
        .invoke_app(plugin, action, args, operator)
        .map_err(|e| (503, format!("{plugin}.{action} did not run: {e}")))?;
    let seq = answer["audit_seq"].as_u64();
    if answer["ok"] == true {
        return Ok((answer["result"].clone(), seq));
    }
    if let Some(decision @ ("ask" | "deny")) = answer["decision"].as_str() {
        let why = answer["reason"].as_str().unwrap_or("a grant is needed");
        return Err((403, format!("{plugin}.{action} was not run ({decision}): {why}")));
    }
    let message = answer["error"]["message"].as_str().unwrap_or("the plugin gave no reason");
    let status = match answer["error"]["code"].as_str().unwrap_or("") {
        "not_enabled" => 404,
        "capability_denied" => 403,
        "bad_args" => 400,
        "audit_unavailable" => 503,
        _ => 502,
    };
    Err((status, format!("{plugin}.{action}: {message}")))
}

/// Log what a view had that the console would not render. Never fatal.
pub fn log_unsupported(plugin: &str, unsupported: &[String]) {
    for u in unsupported {
        eprintln!("rita console: app {plugin}: unsupported in its view: {u}");
    }
}
