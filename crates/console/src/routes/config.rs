//! Config: the active profile's `[config.<plugin>]` values. `GET /config`, `GET /api/v1/config`,
//! `POST [/api/v1]/config/{plugin}/{key}` (operator token).
//! nav: 55 /config Config
//!
//! An edit takes the path of a dial move: the backend audits it, saves one line of the active
//! profile's own file, and the engine judges it. A new key counts as tightening and applies at
//! once; a replaced value waits on `/policy` for the operator's approval. Only scalars (a string,
//! a number, true or false) set in the active profile itself are changed here, each keeping its
//! type. A secret-like key (`data::secret_like`) is never shown or changed.

use crate::data::{secret_like, ConfigEntry, ConfigView};
use crate::http::{percent_decode, percent_encode};
use crate::pages::{chip, chip_as, esc, layout, mono, table, Chrome};
use crate::router::{param, unavailable, Ctx, Refused, Reply};
use serde_json::json;

fn bare(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// May the console set `plugin.key` to `to`? `Err` carries the HTTP status and the reason.
/// Passing here applies nothing: the backend still has the engine judge the edit.
pub fn check(view: &ConfigView, plugin: &str, key: &str, to: &str) -> Result<(), Refused> {
    if !bare(plugin) || !bare(key) {
        return Err((400, format!("{plugin}.{key} is not a plain name. Fix: use letters, digits, `_` and `-` only.")));
    }
    if secret_like(key) {
        return Err((
            403,
            format!(
                "{plugin}.{key} looks like a secret, so the console neither shows nor changes it. Fix: keep secrets as \
                 handles in the secret store, and edit this key in the profile in the operator's own terminal."
            ),
        ));
    }
    if to.len() > 200 || to.chars().any(char::is_control) {
        return Err((
            400,
            format!("{to:?} is not a value for {plugin}.{key}. Fix: send one line of at most 200 characters."),
        ));
    }
    if let Some(why) = &view.read_only {
        return Err((403, why.clone()));
    }
    let Some(e) = view.entries.iter().find(|e| e.plugin == plugin && e.key == key) else {
        if !view.plugins.iter().any(|p| p == plugin) && !view.entries.iter().any(|e| e.plugin == plugin) {
            return Err((
                404,
                format!(
                    "no plugin {plugin} is enabled or configured in {}. Fix: enable it in the profile first.",
                    view.profile
                ),
            ));
        }
        return Ok(());
    };
    if !e.editable {
        let why = if e.why.is_empty() { "it is not set in the active profile's own file" } else { &e.why };
        return Err((403, format!("{plugin}.{key} is not changed from the console: {why}. Fix: edit the profile file.")));
    }
    let num = to.trim().parse::<f64>().is_ok_and(f64::is_finite);
    match e.kind.as_str() {
        "number" if !num => {
            Err((400, format!("{plugin}.{key} is a number ({}) and {to:?} is not. Fix: send a number.", e.value)))
        }
        "bool" if !matches!(to.trim(), "true" | "false") => {
            Err((400, format!("{plugin}.{key} is true or false and {to:?} is neither. Fix: send true or false.")))
        }
        "list" | "table" => Err((403, format!("{plugin}.{key} is a {}: edit it in the profile file.", e.kind))),
        _ => Ok(()),
    }
}

/// The entry as the policy in force reads it, what was asked, and the change that waits, if any.
fn set(c: &Ctx, plugin: &str, key: &str) -> Result<(ConfigEntry, String, Option<String>), Refused> {
    c.operator()?;
    let p = c.params()?;
    let view = c.st.data.config().map_err(unavailable)?;
    let value =
        param(&p, "value").ok_or((400, "the request names no value. Fix: send value=<new value>.".to_string()))?;
    let existing = view.entries.iter().find(|e| e.plugin == plugin && e.key == key);
    // A string keeps its spaces; a number or a bool is read without them.
    let value = match existing.map(|e| e.kind.as_str()) {
        Some("string") => value.to_string(),
        _ => value.trim().to_string(),
    };
    check(&view, plugin, key, &value)?;
    let (now, applied) = c
        .st
        .data
        .config_set(plugin, key, &value, &c.caller.decided_by())
        .map_err(|e| (503, format!("the config was not changed: {e}")))?;
    let waits = match applied {
        true => None,
        false => Some(c.st.data.policy().map_err(unavailable)?.change.map(|ch| ch.id).unwrap_or_default()),
    };
    Ok((now, value, waits))
}

fn message(e: &ConfigEntry, asked: &str, waits: &Option<String>) -> String {
    let name = format!("{}.{}", e.plugin, e.key);
    match waits {
        None => format!("{name} is now {asked}. Applied at once: the engine counts it as tightening."),
        Some(id) if !id.is_empty() => format!(
            "{name} = {asked} replaces a value, which loosens the policy in force, so it is not applied: {name} stays \
             {}. It waits as policy change {id}. Fix: approve it on the Policy page or with `rita policy approve {id}` \
             in the operator's terminal.",
            e.shown()
        ),
        Some(_) => format!(
            "{name} = {asked} was not applied: {name} stays {}. Fix: see the Policy page for why the last reload was held.",
            e.shown()
        ),
    }
}

fn control(c: &Chrome, v: &ConfigView, e: &ConfigEntry) -> String {
    if secret_like(&e.key) {
        return "<span class=\"dim\">secret-like: not shown or changed here</span>".into();
    }
    if matches!(e.kind.as_str(), "list" | "table") {
        return "<span class=\"dim\">a list or a table: edit in the file</span>".into();
    }
    if !e.editable || v.read_only.is_some() {
        let why = if e.why.is_empty() { "not set in the active profile's own file" } else { &e.why };
        return format!("<span class=\"dim\">{}</span>", esc(why));
    }
    if !c.signed_in {
        return "<span class=\"dim\"><a href=\"/login?next=%2Fconfig\">Sign in</a> to change it</span>".into();
    }
    let input = match e.kind.as_str() {
        "bool" => format!(
            "<select name=\"value\"><option{}>true</option><option{}>false</option></select>",
            if e.value == "true" { " selected" } else { "" },
            if e.value == "false" { " selected" } else { "" },
        ),
        "number" => format!(
            "<input name=\"value\" value=\"{}\" inputmode=\"decimal\" maxlength=\"200\" required>",
            esc(&e.value)
        ),
        _ => format!("<input name=\"value\" value=\"{}\" maxlength=\"200\" required>", esc(&e.value)),
    };
    format!(
        "<form method=\"post\" action=\"/config/{}/{}\" class=\"row\"><label>Set to {input}</label>\
         <button class=\"go\">Save</button></form>",
        percent_encode(&e.plugin),
        percent_encode(&e.key)
    )
}

fn page(c: &Chrome, v: &ConfigView) -> String {
    let mut body = String::from(
        "<p class=\"dim\">The plugin settings of the active profile, as the policy in force reads them. A change goes \
         through the policy path: a new key applies at once; replacing a value loosens and waits on the \
         <a href=\"/policy\">Policy</a> page for the operator's approval. Only a single value (text, a number, true or \
         false) set in the active profile itself is changed here, and it keeps its type. A key that looks like a secret \
         is never shown.</p>",
    );
    if let Some(m) = &v.missing {
        body += &format!("<p class=\"card dim\">{}</p>", esc(m));
    }
    if !v.profile.is_empty() {
        let chain = match v.chain.len() > 1 {
            true => format!(" <span class=\"dim\">(chain {})</span>", esc(&v.chain.join(" → "))),
            false => String::new(),
        };
        body += &format!("<p>Profile {}{chain}</p>", mono(&v.profile));
    }
    if let Some(why) = &v.read_only {
        body += &format!("<p class=\"card dim\">{}</p>", esc(why));
    }
    let mut plugins: Vec<&str> = v.entries.iter().map(|e| e.plugin.as_str()).collect();
    plugins.extend(v.plugins.iter().map(String::as_str));
    plugins.sort_unstable();
    plugins.dedup();
    if plugins.is_empty() && v.missing.is_none() {
        body += "<p class=\"card dim\">No plugin config is set.</p>";
    }
    for plugin in plugins {
        let rows: Vec<Vec<String>> = v
            .entries
            .iter()
            .filter(|e| e.plugin == plugin)
            .map(|e| {
                let value = if secret_like(&e.key) { chip_as("set", "") } else { mono(e.shown()) };
                vec![mono(&e.key), value, chip(&e.kind), esc(&e.source), control(c, v, e)]
            })
            .collect();
        let add = match v.read_only.is_none() && !v.profile.is_empty() && c.signed_in {
            true => format!(
                "<form method=\"post\" action=\"/config/{p}\" class=\"row\"><label>New key <input name=\"key\" \
                 maxlength=\"64\" required></label><label>Value <input name=\"value\" maxlength=\"200\" required></label>\
                 <button class=\"go\">Add</button></form><p class=\"dim\">A new key applies at once. Its type is read from \
                 the value: true or false, a number, else text.</p>",
                p = percent_encode(plugin)
            ),
            false => String::new(),
        };
        body += &format!(
            "<section aria-label=\"{p} config\"><h2>{p}</h2>{t}{add}</section>",
            p = esc(plugin),
            t = table(&["Key", "Value", "Type", "From", "Change"], &rows, "No key is set for this plugin.")
        );
    }
    layout(c, "Config", &body)
}

pub fn route(c: &Ctx) -> Option<Reply> {
    let answer = |plugin: &str, key: &str| {
        set(c, plugin, key).and_then(|(e, asked, waits)| {
            let mut data = e.to_json();
            data["requested"] = json!(asked);
            data["applied"] = json!(waits.is_none());
            data["policy_change"] = json!(waits.as_deref().filter(|id| !id.is_empty()));
            c.done("/config", &message(&e, &asked, &waits), data)
        })
    };
    match c.seg {
        ["config"] if c.get() => Some(
            c.st.data.config().map_err(unavailable).and_then(|v| c.reply(|| page(&c.chrome(), &v), || v.to_json())),
        ),
        ["config", plugin, key] if c.post() => Some(answer(&percent_decode(plugin), &percent_decode(key))),
        // The page's "add a key" form names the key in its body.
        ["config", plugin] if c.post() => Some(c.operator().and_then(|()| c.params()).and_then(|p| {
            let key = param(&p, "key").map(str::trim).map(str::to_string);
            answer(&percent_decode(plugin), &key.ok_or((400, "the request names no key. Fix: send key=<name>.".to_string()))?)
        })),
        _ => None,
    }
}
