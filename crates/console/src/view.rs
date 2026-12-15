//! Views: the pages `app` plugins add, as data (`proto/schema/view.schema.json`), rendered here
//! with the console's own markup and styles.
//!
//! A plugin never puts HTML, CSS or script on the console's origin. Every string it sends goes
//! through `esc`; links are http(s) or a console path, anything else is shown as inert text;
//! forms and buttons always post to `/x/<plugin>/a/<action>` for an action the plugin declared
//! with `operator = true`. A block the renderer does not know is shown as "unsupported block" and
//! reported back so the route can log it. Nothing here runs the plugin.

use crate::data::App;
use crate::http::percent_encode;
use crate::pages::{chip, chip_as, esc, table};
use serde_json::{Map, Value};

pub const VERSION: u64 = 1;
const MAX_BLOCKS: usize = 200;
const MAX_ROWS: usize = 500;
const MAX_COLUMNS: usize = 20;
const MAX_FIELDS: usize = 40;

/// What a page needs to know to render a view.
pub struct Page<'a> {
    pub app: &'a App,
    /// Does the request carry the operator session? Without it, forms and buttons are sign-in links.
    pub signed_in: bool,
    /// The console path the view is shown at, for "back" and for sign-in.
    pub back: &'a str,
}

#[derive(Debug, Default)]
pub struct Rendered {
    pub title: String,
    pub body: String,
    pub refresh: Option<u32>,
    /// One line per block or part the renderer refused, for the log.
    pub unsupported: Vec<String>,
}

/// What an action answers: a view to show in place, or a console path to go to with a notice.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    View(Value),
    Redirect { to: String, notice: Option<String> },
}

/// A path on this console: `/x/...`, `/grants`. Never `//host`, a backslash, or a line break.
pub fn console_path_ok(p: &str) -> bool {
    p.starts_with('/')
        && !p.starts_with("//")
        && p.len() <= 512
        && !p.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '"' | '<' | '>' | '`'))
}

/// An http(s) URL with a host and nothing that breaks out of an attribute.
pub fn external_url_ok(u: &str) -> bool {
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"));
    rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/'))
        && u.len() <= 2048
        && !u.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '"' | '<' | '>' | '`'))
}

/// `<a>` for a link a plugin gave, or the label as plain text when the target is refused.
pub fn anchor(url: &str, text: &str) -> Option<String> {
    let text = if text.is_empty() { url } else { text };
    if external_url_ok(url) {
        Some(format!("<a href=\"{}\" rel=\"noopener noreferrer\">{}</a>", esc(url), esc(text)))
    } else if console_path_ok(url) {
        Some(format!("<a href=\"{}\">{}</a>", esc(url), esc(text)))
    } else {
        None
    }
}

/// An action name or an argument name: `[A-Za-z0-9_-]`, at most 64, not `_...` (the console's own
/// form fields) and not `operator` (set by the core alone).
pub fn name_ok(n: &str) -> bool {
    (1..=64).contains(&n.len())
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !n.starts_with('_')
        && n != "operator"
}

/// Parse an action's answer.
pub fn reply_of(v: &Value) -> Result<Reply, String> {
    if let Some(to) = v.get("redirect") {
        let to = to.as_str().filter(|t| console_path_ok(t)).ok_or(
            "the plugin answered with a redirect that is not a path on this console (it must start with one /)",
        )?;
        let notice = v.get("notice").and_then(Value::as_str).map(|n| n.chars().take(500).collect());
        return Ok(Reply::Redirect { to: to.to_string(), notice });
    }
    check_version(v)?;
    Ok(Reply::View(v.clone()))
}

/// A view must be an object with `"v": 1` and a `blocks` array.
pub fn check_version(v: &Value) -> Result<(), String> {
    match v.get("v").and_then(Value::as_u64) {
        Some(VERSION) if v.get("blocks").is_some_and(Value::is_array) => Ok(()),
        Some(VERSION) => Err("the plugin's view has no blocks array".into()),
        Some(n) => Err(format!("the plugin answered with view version {n}; this console renders version {VERSION}")),
        None => Err("the plugin did not answer with a view (an object with \"v\": 1) or a redirect".into()),
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some(String::new()),
        _ => None,
    }
}

/// Render a view. `Err` when it is not a v1 view at all; a bad block only becomes "unsupported".
pub fn render(v: &Value, page: &Page) -> Result<Rendered, String> {
    check_version(v)?;
    let mut r = Rendered {
        title: Some(s(v, "title"))
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(&page.app.plugin)
            .chars()
            .take(120)
            .collect(),
        refresh: v.get("refresh_s").and_then(Value::as_f64).map(|n| n.clamp(5.0, 3600.0) as u32),
        ..Rendered::default()
    };
    r.body = format!("<p class=\"dim\">From the app plugin <span class=\"mono\">{}</span>.</p>", esc(&page.app.plugin));
    let blocks = v["blocks"].as_array().map(Vec::as_slice).unwrap_or_default();
    if blocks.len() > MAX_BLOCKS {
        r.unsupported.push(format!("{} blocks; the first {MAX_BLOCKS} are shown", blocks.len()));
    }
    for (i, b) in blocks.iter().take(MAX_BLOCKS).enumerate() {
        let kind = s(b, "type");
        match block(b, i, page, &mut r.unsupported) {
            Some(html) => r.body += &html,
            None => {
                let shown = if kind.is_empty() { "(no type)".to_string() } else { kind.chars().take(40).collect() };
                r.unsupported.push(format!("block {i}: {shown}"));
                r.body += &format!(
                    "<p class=\"card dim\">unsupported block: <span class=\"mono\">{}</span></p>",
                    esc(&shown)
                );
            }
        }
    }
    Ok(r)
}

fn block(b: &Value, i: usize, page: &Page, bad: &mut Vec<String>) -> Option<String> {
    let text = || b.get("text").and_then(Value::as_str);
    Some(match s(b, "type") {
        "heading" => match b.get("level").and_then(Value::as_u64).unwrap_or(2) {
            2 => format!("<h2>{}</h2>", esc(text()?)),
            3 => format!("<h3>{}</h3>", esc(text()?)),
            _ => return None,
        },
        "text" => format!("<p class=\"pre\">{}</p>", esc(text()?)),
        "code" => format!("<pre class=\"card mono\">{}</pre>", esc(text()?)),
        "notice" => {
            let class = match b.get("level").and_then(Value::as_str).unwrap_or("info") {
                "info" => "flash",
                "warn" => "need",
                "error" => "flash err",
                _ => return None,
            };
            format!("<p class=\"{class}\" role=\"status\">{}</p>", esc(text()?))
        }
        "link" => {
            let label = text().unwrap_or("");
            match anchor(s(b, "url"), label) {
                Some(a) => format!("<p>{a}</p>"),
                None => {
                    bad.push(format!("block {i}: link to a refused target"));
                    format!(
                        "<p>{} <span class=\"dim\">(link refused: not http(s) or a console path)</span></p>",
                        esc(label)
                    )
                }
            }
        }
        "kv" => {
            let items = b.get("items")?.as_array()?;
            let rows: String = items
                .iter()
                .map(|it| {
                    Some(format!("<dt>{}</dt><dd>{}</dd>", esc(it.get("key")?.as_str()?), cell(it.get("value")?, bad)))
                })
                .collect::<Option<_>>()?;
            format!("<div class=\"card\"><dl>{rows}</dl></div>")
        }
        "list" => {
            let items = b.get("items")?.as_array()?;
            let li: String = items.iter().map(|it| format!("<li>{}</li>", cell(it, bad))).collect();
            format!("<ul class=\"card\">{li}</ul>")
        }
        "table" => table_block(b, i, page, bad)?,
        "button" => action_form(b, page, bad)?,
        "form" => form_block(b, i, page, bad)?,
        _ => return None,
    })
}

/// A table cell, a list item or a value: text, `{"status": ...}`, or `{"link": ..., "text": ...}`.
fn cell(v: &Value, bad: &mut Vec<String>) -> String {
    if let Some(t) = scalar(v) {
        return esc(&t);
    }
    if let Some(st) = v.get("status").and_then(Value::as_str) {
        return match v.get("tone").and_then(Value::as_str) {
            Some(tone @ ("ok" | "warn" | "bad" | "info")) => chip_as(st, if tone == "info" { "" } else { tone }),
            _ => chip(st),
        };
    }
    if let Some(url) = v.get("link").and_then(Value::as_str) {
        let label = s(v, "text");
        return anchor(url, label).unwrap_or_else(|| {
            bad.push("a link cell to a refused target".into());
            esc(if label.is_empty() { url } else { label })
        });
    }
    bad.push("a cell that is not text, a status or a link".into());
    "<span class=\"dim\">unsupported</span>".into()
}

fn table_block(b: &Value, i: usize, page: &Page, bad: &mut Vec<String>) -> Option<String> {
    let columns: Vec<String> = b.get("columns")?.as_array()?.iter().map(scalar).collect::<Option<_>>()?;
    if columns.is_empty() || columns.len() > MAX_COLUMNS {
        return None;
    }
    let rows = b.get("rows")?.as_array()?;
    if rows.len() > MAX_ROWS {
        bad.push(format!("block {i}: {} rows; the first {MAX_ROWS} are shown", rows.len()));
    }
    let with_actions =
        rows.iter().any(|r| r.get("actions").is_some_and(|a| a.as_array().is_some_and(|a| !a.is_empty())));
    let mut heads: Vec<&str> = columns.iter().map(String::as_str).collect();
    if with_actions {
        heads.push("Actions");
    }
    let mut out = Vec::new();
    for row in rows.iter().take(MAX_ROWS) {
        // A row is {"cells": [...], "actions": [...]}, or just the cells.
        let cells = row.get("cells").unwrap_or(row).as_array()?;
        let mut html: Vec<String> = cells.iter().take(columns.len()).map(|c| cell(c, bad)).collect();
        html.resize(columns.len(), String::new());
        if with_actions {
            let actions = row.get("actions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            html.push(actions.iter().filter_map(|a| action_form(a, page, bad)).collect());
        }
        out.push(html);
    }
    let empty = b.get("empty").and_then(Value::as_str).unwrap_or("Nothing to show.");
    Some(table(&heads, &out, empty))
}

/// The start of a form that posts `action` for this plugin, or why it cannot.
fn post_target(page: &Page, action: &str, bad: &mut Vec<String>) -> Option<String> {
    if !name_ok(action) || !page.app.action(action).is_some_and(|a| a.operator) {
        bad.push(format!(
            "an action {:?} that is not declared with operator = true",
            action.chars().take(64).collect::<String>()
        ));
        return None;
    }
    Some(format!("/x/{}/a/{}", percent_encode(&page.app.plugin), percent_encode(action)))
}

fn sign_in_link(page: &Page, label: &str) -> String {
    format!("<a href=\"/login?next={}\">Sign in to {}</a>", percent_encode(page.back), esc(&label.to_lowercase()))
}

fn hidden(name: &str, value: &str) -> String {
    format!("<input type=\"hidden\" name=\"{}\" value=\"{}\">", esc(name), esc(value))
}

/// The arguments of a button or row action as hidden fields. Values must be scalars.
fn hidden_args(args: Option<&Value>, bad: &mut Vec<String>) -> Option<String> {
    let Some(args) = args else { return Some(String::new()) };
    let obj = args.as_object()?;
    let mut out = String::new();
    for (k, v) in obj {
        match (name_ok(k), scalar(v)) {
            (true, Some(v)) => out += &hidden(k, &v),
            _ => {
                bad.push(format!(
                    "an argument {:?} that is not a plain name with a scalar value",
                    k.chars().take(64).collect::<String>()
                ));
                return None;
            }
        }
    }
    Some(out)
}

/// A button (a block, or a row action): `{"label", "action", "args"?, "style"?: "go"|"stop"}`.
fn action_form(b: &Value, page: &Page, bad: &mut Vec<String>) -> Option<String> {
    let label = b.get("label")?.as_str()?;
    let target = post_target(page, s(b, "action"), bad)?;
    let args = hidden_args(b.get("args"), bad)?;
    if !page.signed_in {
        return Some(format!("<span class=\"row\">{}</span> ", sign_in_link(page, label)));
    }
    let class = match s(b, "style") {
        "stop" => " class=\"stop\"",
        "go" => " class=\"go\"",
        _ => "",
    };
    Some(format!(
        "<form method=\"post\" action=\"{target}\" class=\"row\">{}{args}<button{class}>{}</button></form>",
        hidden("_back", page.back),
        esc(label)
    ))
}

fn form_block(b: &Value, i: usize, page: &Page, bad: &mut Vec<String>) -> Option<String> {
    let target = post_target(page, s(b, "action"), bad)?;
    let fields = b.get("fields")?.as_array()?;
    if fields.len() > MAX_FIELDS {
        return None;
    }
    let submit = b.get("submit").and_then(Value::as_str).unwrap_or("Submit");
    if !page.signed_in {
        return Some(format!("<p class=\"card\">{}</p>", sign_in_link(page, submit)));
    }
    let mut html = String::new();
    for f in fields {
        html += &field(f, i, bad)?;
    }
    Some(format!(
        "<form method=\"post\" action=\"{target}\" class=\"card\">{}{html}<button class=\"go\">{}</button></form>",
        hidden("_back", page.back),
        esc(submit)
    ))
}

/// One form field: `{"name", "label"?, "kind", "required"?, "value"?, "options"?, "placeholder"?}`.
fn field(f: &Value, i: usize, bad: &mut Vec<String>) -> Option<String> {
    let name = f.get("name")?.as_str()?;
    if !name_ok(name) {
        bad.push(format!("a field name {:?} that is not [A-Za-z0-9_-]", name.chars().take(64).collect::<String>()));
        return None;
    }
    let id = format!("f{i}-{name}");
    let label = esc(f.get("label").and_then(Value::as_str).unwrap_or(name));
    let value = f.get("value").and_then(scalar).unwrap_or_default();
    let required = if f.get("required").and_then(Value::as_bool).unwrap_or(false) { " required" } else { "" };
    let placeholder = f
        .get("placeholder")
        .and_then(Value::as_str)
        .map(|p| format!(" placeholder=\"{}\"", esc(p)))
        .unwrap_or_default();
    let (id, name_attr, value_attr) = (esc(&id), esc(name), esc(&value));
    let labelled = |control: String| format!("<div class=\"field\"><label for=\"{id}\">{label}</label>{control}</div>");
    Some(match f.get("kind").and_then(Value::as_str).unwrap_or("text") {
        "text" => labelled(format!(
            "<input id=\"{id}\" name=\"{name_attr}\" type=\"text\" value=\"{value_attr}\"{placeholder}{required}>"
        )),
        "number" => labelled(format!(
            "<input id=\"{id}\" name=\"{name_attr}\" type=\"number\" step=\"any\" value=\"{value_attr}\"{placeholder}{required}>"
        )),
        "textarea" => labelled(format!(
            "<textarea id=\"{id}\" name=\"{name_attr}\" rows=\"4\"{placeholder}{required}>{value_attr}</textarea>"
        )),
        "select" => {
            let options: String = f
                .get("options")?
                .as_array()?
                .iter()
                .map(|o| {
                    let (v, l) = match o {
                        Value::Object(m) => option_pair(m)?,
                        other => {
                            let v = scalar(other)?;
                            (v.clone(), v)
                        }
                    };
                    let sel = if v == value { " selected" } else { "" };
                    Some(format!("<option value=\"{}\"{sel}>{}</option>", esc(&v), esc(&l)))
                })
                .collect::<Option<_>>()?;
            labelled(format!("<select id=\"{id}\" name=\"{name_attr}\"{required}>{options}</select>"))
        }
        // Unchecked boxes send nothing, so a hidden "false" comes first and a checked box overrides it.
        "toggle" => {
            let on = f.get("value").and_then(Value::as_bool).unwrap_or(value == "true");
            format!(
                "<div class=\"field\">{}<label class=\"opt\"><input id=\"{id}\" name=\"{name_attr}\" type=\"checkbox\" value=\"true\"{}> {label}</label></div>",
                hidden(name, "false"),
                if on { " checked" } else { "" }
            )
        }
        "hidden" => hidden(name, &value),
        _ => {
            bad.push(format!("a field kind {:?}", s(f, "kind").chars().take(40).collect::<String>()));
            return None;
        }
    })
}

fn option_pair(m: &Map<String, Value>) -> Option<(String, String)> {
    let v = scalar(m.get("value")?)?;
    let l = m.get("label").and_then(scalar).unwrap_or_else(|| v.clone());
    Some((v, l))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::AppAction;
    use serde_json::json;

    fn app() -> App {
        App {
            plugin: "demo".into(),
            actions: vec![
                AppAction { name: "page".into(), ..Default::default() },
                AppAction { name: "restart".into(), operator: true, confirm: Some("Sure?".into()) },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn urls_are_http_or_console_paths_only() {
        for good in ["https://tracker.example", "http://tracker.example/a?b=c", "/x/demo/sessions", "/grants"] {
            assert!(anchor(good, "t").is_some(), "{good}");
        }
        for bad in [
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "data:text/html,x",
            "//evil.example",
            "vbscript:x",
            "/x\\y",
            "https://",
            "https:///x",
            "https://a.example/\"onclick=",
            "relative",
            " /grants",
            "/a\nb",
        ] {
            assert!(anchor(bad, "t").is_none(), "{bad}");
        }
        assert!(anchor("https://a.example", "t").unwrap().contains("rel=\"noopener noreferrer\""));
    }

    #[test]
    fn replies_are_views_or_console_redirects() {
        assert_eq!(
            reply_of(&json!({"redirect": "/x/demo/sessions", "notice": "done"})).unwrap(),
            Reply::Redirect { to: "/x/demo/sessions".into(), notice: Some("done".into()) }
        );
        for bad in [
            json!({"redirect": "https://evil.example"}),
            json!({"redirect": "//evil.example"}),
            json!({"v": 2, "blocks": []}),
            json!({"title": "no version"}),
            json!("text"),
            json!({"v": 1}),
        ] {
            assert!(reply_of(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn signed_out_forms_become_sign_in_links() {
        let a = app();
        let v = json!({"v": 1, "blocks": [{"type": "button", "label": "Restart", "action": "restart"}]});
        let out = render(&v, &Page { app: &a, signed_in: false, back: "/x/demo/s" }).unwrap();
        assert!(out.body.contains("/login?next=%2Fx%2Fdemo%2Fs") && !out.body.contains("<form"), "{}", out.body);
        let out = render(&v, &Page { app: &a, signed_in: true, back: "/x/demo/s" }).unwrap();
        assert!(out.body.contains("<form method=\"post\" action=\"/x/demo/a/restart\""), "{}", out.body);
    }
}
