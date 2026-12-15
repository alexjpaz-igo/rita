//! Console pages for an `app` plugin: view v1 (`proto/schema/view.schema.json`) as JSON values.
//!
//! ```
//! use rita_sdk::view::*;
//! let page = page("Sessions", vec![
//!     notice("info", "2 sessions"),
//!     table(&["Name", "State"], vec![row(vec!["scratch".into(), status("running")], vec![action("Restart", "restart", &[("id", "1a2b")])])]),
//! ]);
//! assert_eq!(page["v"], 1);
//! ```
//! The console renders every string as text; an action's posted fields arrive as strings, plus
//! `args["operator"]["login"]`, which only the core sets.

use serde_json::{json, Map, Value};

pub fn page(title: &str, blocks: Vec<Value>) -> Value {
    json!({"v": 1, "title": title, "blocks": blocks})
}

/// An action's reply: go to a console path (starting with one `/`), showing `notice` once.
pub fn redirect(path: &str, notice: Option<&str>) -> Value {
    let mut v = json!({"redirect": path});
    if let Some(n) = notice {
        v["notice"] = json!(n);
    }
    v
}

pub fn heading(text: &str) -> Value {
    json!({"type": "heading", "text": text})
}

pub fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

pub fn code(text: &str) -> Value {
    json!({"type": "code", "text": text})
}

/// `level` is `info`, `warn` or `error`.
pub fn notice(level: &str, text: &str) -> Value {
    json!({"type": "notice", "level": level, "text": text})
}

/// A link block: http(s), or a console path starting with `/`.
pub fn link(text: &str, url: &str) -> Value {
    json!({"type": "link", "text": text, "url": url})
}

pub fn kv(items: &[(&str, Value)]) -> Value {
    json!({"type": "kv", "items": items.iter().map(|(k, v)| json!({"key": k, "value": v})).collect::<Vec<_>>()})
}

pub fn list(items: Vec<Value>) -> Value {
    json!({"type": "list", "items": items})
}

/// A badge cell; the console picks the colour from the word.
pub fn status(word: &str) -> Value {
    json!({"status": word})
}

pub fn cell_link(text: &str, url: &str) -> Value {
    json!({"link": url, "text": text})
}

fn args(pairs: &[(&str, &str)]) -> Value {
    Value::Object(pairs.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<Map<_, _>>())
}

/// A row action: posts `action` (declared `operator = true`) with `args` as form fields.
pub fn action(label: &str, action: &str, args_: &[(&str, &str)]) -> Value {
    json!({"label": label, "action": action, "args": args(args_)})
}

pub fn row(cells: Vec<Value>, actions: Vec<Value>) -> Value {
    json!({"cells": cells, "actions": actions})
}

pub fn table(columns: &[&str], rows: Vec<Value>) -> Value {
    json!({"type": "table", "columns": columns, "rows": rows})
}

pub fn button(label: &str, action_: &str, args_: &[(&str, &str)]) -> Value {
    let mut b = action(label, action_, args_);
    b["type"] = json!("button");
    b
}

/// `kind` is `text`, `textarea`, `number`, `select`, `toggle` or `hidden`.
pub fn field(name: &str, kind: &str, label: &str, required: bool) -> Value {
    json!({"name": name, "kind": kind, "label": label, "required": required})
}

pub fn form(action: &str, submit: &str, fields: Vec<Value>) -> Value {
    json!({"type": "form", "action": action, "submit": submit, "fields": fields})
}
