//! The HTML pages: plain functions that return a `String`. Every value that did not come from
//! this file goes through `esc`. There is no script; the layout is one inline style sheet that
//! follows the device's light or dark setting and folds tables into cards on a narrow screen.

use crate::data::{ActivityRecord, Dial, Grant, PluginRow, RuleRow, Usage};
use crate::http::percent_encode;
use std::collections::BTreeMap;

pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// `2026-01-31 17:04:05Z`.
pub fn fmt_ts(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `45s`, `12m`, `3h 5m`, `2d 4h`.
pub fn fmt_span(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 if s % 3600 / 60 == 0 => format!("{}h", s / 3600),
        3600..=86_399 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d {}h", s / 86_400, s % 86_400 / 3600),
    }
}

const STYLE: &str = r#"
:root{color-scheme:light dark;--bg:#f6f7f9;--card:#fff;--fg:#15181d;--dim:#5b6470;--line:#d9dde3;--accent:#0b5fc4;
--ok:#18794e;--okbg:#e2f5ea;--bad:#b42318;--badbg:#fde7e4;--warn:#8a5a00;--warnbg:#fdf0cf;--info:#2a4f9c;--infobg:#e4ecfb}
@media (prefers-color-scheme:dark){:root{--bg:#0f1216;--card:#181c22;--fg:#e7eaee;--dim:#98a2af;--line:#2b323c;
--accent:#74adff;--ok:#6fd6a0;--okbg:#12301f;--bad:#ff9d91;--badbg:#3d1714;--warn:#f2c661;--warnbg:#3a2c07;
--info:#a9c4ff;--infobg:#172544}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font:16px/1.45 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif}
a{color:var(--accent)}
header{background:var(--card);border-bottom:1px solid var(--line);padding:.5rem 1rem;display:flex;flex-wrap:wrap;
gap:.25rem 1rem;align-items:center}
header strong{font-size:1.1rem}
nav{display:flex;flex-wrap:wrap;gap:.25rem}
nav a{padding:.45rem .7rem;border-radius:.5rem;text-decoration:none;color:var(--fg)}
nav a[aria-current]{background:var(--infobg);color:var(--info);font-weight:600}
.who{margin-left:auto;color:var(--dim);font-size:.875rem;display:flex;gap:.5rem;align-items:center;flex-wrap:wrap}
main{max-width:72rem;margin:0 auto;padding:1rem}
h1{font-size:1.4rem;margin:.25rem 0 1rem}
h2{font-size:1.1rem;margin:1.5rem 0 .5rem}
.card{background:var(--card);border:1px solid var(--line);border-radius:.6rem;padding:.9rem;margin:0 0 .75rem}
.flash,.need{border-radius:.6rem;padding:.7rem .9rem;margin:0 0 1rem;background:var(--infobg);color:var(--info)}
.need{background:var(--warnbg);color:var(--warn)}
.err{background:var(--badbg);color:var(--bad)}
.dim{color:var(--dim)}
.pre{white-space:pre-wrap;overflow-wrap:anywhere}
.field{display:flex;flex-direction:column;gap:.25rem;margin:0 0 .6rem}
nav .group{padding:.45rem .2rem .45rem .7rem;color:var(--dim);font-size:.8rem;text-transform:uppercase}
.mono{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:.875em;overflow-wrap:anywhere}
.scroll{overflow-x:auto;background:var(--card);border:1px solid var(--line);border-radius:.6rem;margin:0 0 .75rem}
table{border-collapse:collapse;width:100%}
th,td{text-align:left;padding:.5rem .7rem;border-bottom:1px solid var(--line);vertical-align:top}
th{font-size:.8rem;text-transform:uppercase;letter-spacing:.04em;color:var(--dim);white-space:nowrap}
tr:last-child td{border-bottom:0}
.chip{display:inline-block;padding:.05rem .5rem;border-radius:1rem;font-size:.8rem;font-weight:600;white-space:nowrap;
background:var(--infobg);color:var(--info)}
.chip.ok{background:var(--okbg);color:var(--ok)}
.chip.bad{background:var(--badbg);color:var(--bad)}
.chip.warn{background:var(--warnbg);color:var(--warn)}
fieldset.row{border:0;padding:0;margin:0}
form.row,fieldset.row{display:flex;flex-wrap:wrap;gap:.5rem;align-items:center;margin:.5rem 0 0}
button,select,input,textarea{font:inherit;min-height:2.75rem;padding:.4rem .8rem;border-radius:.5rem;border:1px solid var(--line);
background:var(--card);color:var(--fg)}
button{cursor:pointer;font-weight:600}
button.go{background:var(--ok);color:var(--card);border-color:var(--ok)}
button.stop{background:var(--card);color:var(--bad);border-color:var(--bad)}
button.link{border:0;background:none;color:var(--accent);min-height:0;padding:0;font-weight:400;text-decoration:underline}
label.opt{display:inline-flex;gap:.35rem;align-items:center;padding:.4rem .7rem;border:1px solid var(--line);
border-radius:.5rem;min-height:2.75rem}
dl{display:grid;grid-template-columns:max-content 1fr;gap:.2rem .8rem;margin:.4rem 0}
dt{color:var(--dim)}
dd{margin:0;overflow-wrap:anywhere}
.stats{display:grid;grid-template-columns:repeat(auto-fit,minmax(9rem,1fr));gap:.75rem;margin:0 0 1rem}
.stats .card{margin:0}
.stats b{display:block;font-size:1.4rem}
@media (max-width:40rem){
main{padding:.6rem}
.who{margin-left:0;width:100%}
table,tbody,tr,td{display:block;width:100%}
thead{position:absolute;left:-999rem}
tr{border-bottom:1px solid var(--line);padding:.4rem 0}
tr:last-child{border-bottom:0}
td{border:0;padding:.15rem .7rem;display:flex;gap:.6rem}
td::before{content:attr(data-l);flex:0 0 6.5rem;color:var(--dim);font-size:.8rem;text-transform:uppercase}
td:empty{display:none}
form.row button,form.row select{flex:1 1 auto}
}
"#;

/// The navigation, built from the `//! nav:` line of each file in `src/routes/` (see `build.rs`).
pub use crate::routes::NAV;

/// What the frame around every page needs to know.
#[derive(Debug, Clone, Default)]
pub struct Chrome {
    /// The nav entry to mark, as a path.
    pub active: &'static str,
    /// `local`, or the tailnet login.
    pub who: String,
    /// Does the request carry an operator session?
    pub signed_in: bool,
    pub flash: Option<String>,
    /// Reload the page every this many seconds.
    pub refresh: Option<u32>,
    /// The id of the policy change that waits for the operator, linked from the header.
    pub policy_change: Option<String>,
    /// The pages and links `app` plugins add, in menu order (`crate::apps::nav`).
    pub apps: Vec<NavLink>,
    /// The app page being shown, to mark it in the navigation.
    pub app_active: String,
}

/// One entry an `app` plugin adds to the navigation: a console page, or a link out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NavLink {
    pub href: String,
    pub label: String,
    pub external: bool,
}

pub fn layout(c: &Chrome, title: &str, body: &str) -> String {
    let nav: String = NAV
        .iter()
        .map(|(href, label)| {
            let cur = if *href == c.active { " aria-current=\"page\"" } else { "" };
            format!("<a href=\"{href}\"{cur}>{label}</a>")
        })
        .collect::<String>()
        + &app_nav(c);
    let refresh = c.refresh.map(|s| format!("<meta http-equiv=\"refresh\" content=\"{s}\">")).unwrap_or_default();
    let session = if c.signed_in {
        "<span class=\"chip ok\">operator</span><form method=\"post\" action=\"/logout\"><button class=\"link\">Sign out</button></form>"
            .to_string()
    } else {
        format!("<span class=\"chip\">read-only</span><a href=\"/login?next={}\">Sign in</a>", percent_encode(c.active))
    };
    let waits = c
        .policy_change
        .as_deref()
        .map(|id| format!("<a class=\"chip warn\" href=\"/policy\">policy change {} waits</a>", esc(id)))
        .unwrap_or_default();
    let flash =
        c.flash.as_deref().map(|m| format!("<p class=\"flash\" role=\"status\">{}</p>", esc(m))).unwrap_or_default();
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light dark\">{refresh}<title>{title} · rita</title><style>{STYLE}</style></head>\
         <body><header><strong>rita</strong><nav aria-label=\"Pages\">{nav}</nav>\
         <div class=\"who\">{waits}<span>{who}</span>{session}</div></header><main><h1>{title}</h1>{flash}{body}</main></body></html>",
        title = esc(title),
        who = esc(&c.who),
    )
}

/// The "Apps" group of the navigation: pages first, then links out (never framed, no referrer).
fn app_nav(c: &Chrome) -> String {
    if c.apps.is_empty() {
        return String::new();
    }
    let links: String = c
        .apps
        .iter()
        .map(|l| {
            let cur = if !l.external && l.href == c.app_active { " aria-current=\"page\"" } else { "" };
            let rel = if l.external { " rel=\"noopener noreferrer\"" } else { "" };
            format!("<a href=\"{}\"{cur}{rel}>{}</a>", esc(&l.href), esc(&l.label))
        })
        .collect();
    format!("<span class=\"group\">Apps</span>{links}")
}

/// A table whose cells are already HTML. Each cell carries its column name so the narrow layout can label it.
pub(crate) fn table(heads: &[&str], rows: &[Vec<String>], empty: &str) -> String {
    if rows.is_empty() {
        return format!("<p class=\"card dim\">{}</p>", esc(empty));
    }
    let head: String = heads.iter().map(|h| format!("<th scope=\"col\">{}</th>", esc(h))).collect();
    let body: String = rows
        .iter()
        .map(|r| {
            let cells: String =
                r.iter().zip(heads).map(|(cell, h)| format!("<td data-l=\"{}\">{cell}</td>", esc(h))).collect();
            format!("<tr>{cells}</tr>")
        })
        .collect();
    format!("<div class=\"scroll\"><table><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table></div>")
}

pub(crate) fn chip_as(word: &str, class: &str) -> String {
    format!("<span class=\"chip {class}\">{}</span>", esc(word))
}

pub(crate) fn chip(word: &str) -> String {
    if word.is_empty() {
        return String::new();
    }
    let class = match word {
        "allow" | "granted" | "approved" | "active" | "ok" | "enabled" => "ok",
        "deny" | "denied" | "revoked" | "failing" | "missing" | "over" | "error" => "bad",
        "ask" | "pending" | "expired" | "differs" | "extra" | "degraded" | "unavailable" | "disabled" => "warn",
        _ => "",
    };
    chip_as(word, class)
}

pub(crate) fn mono(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        format!("<span class=\"mono\">{}</span>", esc(s))
    }
}

pub fn error(c: &Chrome, status: u16, message: &str) -> String {
    let sign_in = if status == 403 && !c.signed_in {
        format!(" <a href=\"/login?next={}\">Sign in</a>", percent_encode(c.active))
    } else {
        String::new()
    };
    layout(
        c,
        crate::http::reason(status),
        &format!("<p class=\"flash err\" role=\"alert\">{}{sign_in}</p>", esc(message)),
    )
}

pub fn login(c: &Chrome, next: &str, problem: Option<&str>) -> String {
    let problem = problem.map(|p| format!("<p class=\"flash err\" role=\"alert\">{}</p>", esc(p))).unwrap_or_default();
    layout(
        c,
        "Sign in",
        &format!(
            "{problem}<div class=\"card\"><p>Approving, denying or revoking a grant and moving a dial need the operator \
             token. It is kept in the operator's own directory (by default <span class=\"mono\">~/.config/rita-operator/operator.token</span>), \
             never in a workspace.</p>\
             <form method=\"post\" action=\"/login\" class=\"row\"><input type=\"hidden\" name=\"next\" value=\"{next}\">\
             <label for=\"token\">Operator token</label>\
             <input id=\"token\" name=\"token\" type=\"password\" autocomplete=\"off\" required size=\"30\">\
             <button class=\"go\">Sign in</button></form></div>",
            next = esc(next)
        ),
    )
}

/// A one-time sign-in link: one button that uses the code up, or why the link is no good.
pub fn login_link(c: &Chrome, code: &str, problem: Option<&str>) -> String {
    let body = match problem {
        Some(p) => format!(
            "<p class=\"flash err\" role=\"alert\">{}</p><div class=\"card\"><p><a href=\"/login\">Sign in with the operator \
             token</a> instead.</p></div>",
            esc(p)
        ),
        None => format!(
            "<div class=\"card\"><p>This link from <span class=\"mono\">rita console link</span> signs this browser in as the \
             operator. It works once.</p><form method=\"post\" action=\"/login/{code}\" class=\"row\">\
             <button class=\"go\">Sign in</button></form></div>",
            code = esc(code)
        ),
    };
    layout(c, "Sign in", &body)
}

/// One row per session seen in `records`.
fn sessions(records: &[ActivityRecord], now_ms: i64) -> String {
    #[derive(Default)]
    struct S<'a> {
        device: &'a str,
        repo: &'a str,
        calls: u32,
        denies: u32,
        asks: u32,
        last: i64,
    }
    let mut by: BTreeMap<&str, S> = BTreeMap::new();
    for r in records.iter().filter(|r| !r.session.is_empty()) {
        let s = by.entry(&r.session).or_default();
        if !r.device.is_empty() {
            s.device = &r.device;
        }
        if !r.repo.is_empty() {
            s.repo = &r.repo;
        }
        s.calls += u32::from(r.event == "pre_tool");
        s.denies += u32::from(r.decision == "deny");
        s.asks += u32::from(r.decision == "ask");
        s.last = s.last.max(r.ts_ms);
    }
    let mut list: Vec<(&str, S)> = by.into_iter().collect();
    list.sort_by_key(|(_, s)| -s.last);
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|(id, s)| {
            let live = if now_ms - s.last < 5 * 60_000 { chip_as("live", "ok") } else { String::new() };
            vec![
                format!("<a class=\"mono\" href=\"/activity?session={}\">{}</a> {live}", percent_encode(id), esc(id)),
                esc(s.device),
                esc(s.repo),
                s.calls.to_string(),
                s.denies.to_string(),
                s.asks.to_string(),
                format!("{} ago", fmt_span(now_ms - s.last)),
            ]
        })
        .collect();
    table(&["Session", "Device", "Repo", "Tool calls", "Denies", "Asks", "Last seen"], &rows, "No sessions yet.")
}

pub fn activity(
    c: &Chrome,
    records: &[ActivityRecord],
    pending: usize,
    session: Option<&str>,
    decision: Option<&str>,
    now_ms: i64,
) -> String {
    let mut body = String::new();
    if pending > 0 {
        body += &format!(
            "<p class=\"need\" role=\"status\"><strong>Needs you:</strong> <a href=\"/grants\">{pending} pending grant{}</a></p>",
            if pending == 1 { "" } else { "s" }
        );
    }
    body += "<h2>Sessions</h2>";
    body += &sessions(records, now_ms);
    let link = |label: &str, d: Option<&str>| {
        let mut q: Vec<String> = Vec::new();
        if let Some(s) = session {
            q.push(format!("session={}", percent_encode(s)));
        }
        if let Some(d) = d {
            q.push(format!("decision={}", percent_encode(d)));
        }
        let cur = if d == decision { " aria-current=\"true\"" } else { "" };
        format!("<a href=\"/activity{}{}\"{cur}>{label}</a>", if q.is_empty() { "" } else { "?" }, q.join("&"))
    };
    body += &format!(
        "<h2>Decisions</h2><nav aria-label=\"Filter\">{}{}{}{}{}</nav>",
        link("All", None),
        link("Denies", Some("deny")),
        link("Asks", Some("ask")),
        link("Granted", Some("granted")),
        link("Allowed", Some("allow"))
    );
    if let Some(s) = session {
        body += &format!("<p class=\"dim\">Session {} only. <a href=\"/activity\">Show all</a></p>", mono(s));
    }
    let rows: Vec<Vec<String>> = records
        .iter()
        .rev()
        .map(|r| {
            vec![
                format!("<span title=\"seq {}\">{}</span>", r.seq, fmt_ts(r.ts_ms)),
                mono(&r.session),
                esc(&[r.device.as_str(), r.repo.as_str()]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(" · ")),
                esc(&r.event),
                esc(&r.tool),
                chip(&r.decision),
                mono(&r.rule),
                esc(&[r.layer.as_str(), r.plugin.as_str()]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(" · ")),
                mono(&r.grant),
                esc(&r.reason),
            ]
        })
        .collect();
    body += &table(
        &["Time", "Session", "Device · repo", "Event", "Tool", "Decision", "Rule", "Layer · plugin", "Grant", "Reason"],
        &rows,
        "Nothing recorded yet.",
    );
    layout(c, "Activity", &body)
}

fn requested(g: &Grant) -> String {
    match (g.requested_scope.as_str(), g.requested_duration_ms) {
        (_, Some(ms)) => fmt_span(ms),
        ("duration", None) => "a duration".into(),
        _ => "this session".into(),
    }
}

fn scope_of(g: &Grant) -> String {
    match &g.session {
        Some(s) if !s.is_empty() => format!("session {}", mono(s)),
        _ => "every session".into(),
    }
}

fn approve_form(g: &Grant) -> String {
    let want = match (g.requested_scope.as_str(), g.requested_duration_ms) {
        ("duration", Some(ms)) | (_, Some(ms)) => ["30m", "1h", "2h", "8h"]
            .into_iter()
            .find(|c| crate::grants::parse_duration(c).is_some_and(|d| d >= ms))
            .unwrap_or("8h"),
        _ if g.session.as_deref().is_some_and(|s| !s.is_empty()) => "session",
        _ => "30m",
    };
    let opt = |value: &str, label: &str| {
        format!("<option value=\"{value}\"{}>{label}</option>", if value == want { " selected" } else { "" })
    };
    let session = if g.session.as_deref().is_some_and(|s| !s.is_empty()) {
        opt("session", "This session")
    } else {
        String::new()
    };
    let id = percent_encode(&g.id);
    format!(
        "<form method=\"post\" action=\"/grants/{id}/approve\" class=\"row\">\
         <label for=\"for-{eid}\">Approve for</label><select id=\"for-{eid}\" name=\"choice\">{session}{}{}{}{}</select>\
         <button class=\"go\">Approve</button></form>\
         <form method=\"post\" action=\"/grants/{id}/deny\" class=\"row\"><button class=\"stop\">Deny</button></form>",
        opt("30m", "30 minutes"),
        opt("1h", "1 hour"),
        opt("2h", "2 hours"),
        opt("8h", "8 hours (the most)"),
        eid = esc(&g.id),
    )
}

pub fn grants(c: &Chrome, all: &[Grant], now_ms: i64) -> String {
    let state = |g: &Grant| crate::grants::state(g, now_ms).to_string();
    let sign_in =
        "<p class=\"dim\"><a href=\"/login?next=%2Fgrants\">Sign in with the operator token</a> to decide.</p>";
    let mut body = String::from("<h2>Pending</h2>");
    let mut pending: Vec<&Grant> = all.iter().filter(|g| g.status == "pending").collect();
    pending.sort_by_key(|g| g.requested_ms);
    if pending.is_empty() {
        body += "<p class=\"card dim\">Nothing is waiting for you.</p>";
    }
    for g in pending {
        body += &format!(
            "<section class=\"card\" aria-label=\"Pending grant {name}\"><strong class=\"mono\">{name}</strong> {chip}\
             <dl><dt>Rule</dt><dd>{rule}</dd><dt>Reason</dt><dd>{reason}</dd><dt>Scope</dt><dd>{scope}</dd>\
             <dt>Requested</dt><dd>{req}, {age} ago</dd><dt>Id</dt><dd>{id}</dd></dl>{form}</section>",
            name = esc(&g.name),
            chip = chip("pending"),
            rule = mono(&g.rule),
            reason = esc(&g.reason),
            scope = scope_of(g),
            req = esc(&requested(g)),
            age = fmt_span(now_ms - g.requested_ms),
            id = mono(&g.id),
            form = if c.signed_in { approve_form(g) } else { sign_in.to_string() },
        );
    }
    body += "<h2>Active</h2>";
    let mut active: Vec<&Grant> = all.iter().filter(|g| state(g) == "active").collect();
    active.sort_by_key(|g| g.expires_ms);
    let rows: Vec<Vec<String>> = active
        .iter()
        .map(|g| {
            let revoke = if c.signed_in {
                format!(
                    "<form method=\"post\" action=\"/grants/{}/revoke\"><button class=\"stop\">Revoke</button></form>",
                    percent_encode(&g.id)
                )
            } else {
                "<a href=\"/login?next=%2Fgrants\">Sign in to revoke</a>".to_string()
            };
            vec![
                mono(&g.name),
                scope_of(g),
                mono(&g.rule),
                format!("in {}", fmt_span(g.expires_ms.unwrap_or(now_ms) - now_ms)),
                esc(&g.decided_by),
                revoke,
            ]
        })
        .collect();
    body += &table(&["Grant", "Scope", "Rule", "Expires", "Approved by", "Action"], &rows, "No grant is active.");
    body += "<h2>Decided</h2>";
    let mut done: Vec<&Grant> = all.iter().filter(|g| !matches!(state(g).as_str(), "pending" | "active")).collect();
    done.sort_by_key(|g| -g.decided_ms.unwrap_or(g.requested_ms));
    let rows: Vec<Vec<String>> = done
        .iter()
        .take(50)
        .map(|g| {
            vec![
                mono(&g.name),
                chip(&state(g)),
                scope_of(g),
                mono(&g.rule),
                g.decided_ms.map(fmt_ts).unwrap_or_default(),
                esc(&g.decided_by),
            ]
        })
        .collect();
    body += &table(&["Grant", "Outcome", "Scope", "Rule", "Decided", "By"], &rows, "No decisions yet.");
    layout(c, "Grants", &body)
}

pub fn rules(c: &Chrome, rules: &[RuleRow]) -> String {
    let drift = rules.iter().filter(|r| r.devices.iter().any(|(_, s)| s != "ok")).count();
    let mut body = String::new();
    if drift > 0 {
        body += &format!(
            "<p class=\"need\" role=\"status\"><strong>Drift:</strong> {drift} rule{} not the same on every device.</p>",
            if drift == 1 { " is" } else { "s are" }
        );
    }
    let rows: Vec<Vec<String>> = rules
        .iter()
        .map(|r| {
            let devices: String = r
                .devices
                .iter()
                .map(|(d, s)| format!("{} {} ", esc(d), chip(s)))
                .collect::<String>()
                .trim_end()
                .to_string();
            let conflict = if r.conflicts_with.is_empty() {
                String::new()
            } else {
                format!("overrides or conflicts with {}", mono(&r.conflicts_with))
            };
            vec![
                mono(&r.id),
                esc(&r.layer),
                chip(&r.decision),
                mono(&r.grant),
                mono(&r.hash),
                esc(&[r.plugin.as_str(), r.source.as_str()]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(" · ")),
                devices,
                conflict,
            ]
        })
        .collect();
    body += &table(
        &["Rule", "Layer", "Decision", "Grant", "Hash", "Plugin · source", "Devices", "Conflicts"],
        &rows,
        "No rule is in force.",
    );
    layout(c, "Rules", &body)
}

// `is_multiple_of` is newer than the workspace's minimum Rust.
#[allow(clippy::manual_is_multiple_of)]
fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn usage(c: &Chrome, u: &Usage) -> String {
    let usd: f64 = u.spend.iter().map(|s| s.usd).sum();
    let list_only = !u.spend.is_empty() && u.spend.iter().all(|s| s.list_price);
    let (tin, tout) = u.spend.iter().fold((0u64, 0u64), |(a, b), s| (a + s.input_tokens, b + s.output_tokens));
    let not = || "not measured".to_string();
    let cpu = u
        .resources
        .iter()
        .filter_map(|r| r.cpu_ms)
        .reduce(|a, b| a + b)
        .map_or_else(not, |ms| format!("{:.1} s", ms as f64 / 1000.0));
    let peak = u
        .resources
        .iter()
        .filter_map(|r| r.peak_rss_kb)
        .max()
        .map_or_else(not, |kb| format!("{:.1} MB", kb as f64 / 1024.0));
    let mut body = format!(
        "<div class=\"stats\"><div class=\"card\"><b>${usd:.2}</b><span class=\"dim\">{}</span></div>\
         <div class=\"card\"><b>{}</b><span class=\"dim\">tokens in</span></div>\
         <div class=\"card\"><b>{}</b><span class=\"dim\">tokens out</span></div>\
         <div class=\"card\"><b>{cpu}</b><span class=\"dim\">plugin CPU</span></div>\
         <div class=\"card\"><b>{peak}</b><span class=\"dim\">largest plugin memory</span></div></div>",
        if list_only { "model spend at list price" } else { "model spend" },
        count(tin),
        count(tout),
    );
    let mut by_plugin: BTreeMap<&str, (f64, u64, u64)> = BTreeMap::new();
    for s in &u.spend {
        let e = by_plugin.entry(&s.plugin).or_default();
        *e = (e.0 + s.usd, e.1 + s.input_tokens, e.2 + s.output_tokens);
    }
    let rows: Vec<Vec<String>> =
        by_plugin.iter().map(|(p, (usd, i, o))| vec![mono(p), format!("${usd:.2}"), count(*i), count(*o)]).collect();
    body += "<h2>Spend by plugin</h2>";
    body += &table(&["Plugin", "Dollars", "Tokens in", "Tokens out"], &rows, "No model call has been metered.");
    let rows: Vec<Vec<String>> = u
        .spend
        .iter()
        .map(|s| {
            vec![
                esc(&s.day),
                mono(&s.plugin),
                esc(&s.model),
                esc(&s.purpose),
                count(s.input_tokens),
                count(s.output_tokens),
                format!(
                    "${:.2}{}{}",
                    s.usd,
                    if s.list_price { " <span class=\"dim\">list price</span>" } else { "" },
                    match s.unpriced_calls {
                        0 => String::new(),
                        n => format!(" <span class=\"dim\">+ {n} unpriced</span>"),
                    }
                ),
            ]
        })
        .collect();
    body += "<h2>Spend by plugin, model, purpose and day</h2>";
    body += &table(
        &["Day", "Plugin", "Model", "Purpose", "Tokens in", "Tokens out", "Dollars"],
        &rows,
        "No model call has been metered.",
    );
    let rows: Vec<Vec<String>> = u
        .resources
        .iter()
        .map(|r| {
            vec![
                esc(&r.day),
                mono(&r.plugin),
                count(r.calls),
                r.cpu_ms.map_or_else(not, |ms| format!("{} ms", count(ms))),
                r.peak_rss_kb.map_or_else(not, |kb| format!("{:.1} MB", kb as f64 / 1024.0)),
                format!("{:.1} ms", r.wall_us_total as f64 / 1000.0),
                format!("{:.1} ms", r.wall_us_max as f64 / 1000.0),
                if r.timeouts > 0 { chip_as(&format!("{} timeouts", r.timeouts), "warn") } else { "0".into() },
                if r.errors > 0 { chip_as(&format!("{} errors", r.errors), "bad") } else { "0".into() },
            ]
        })
        .collect();
    body += "<h2>CPU and memory by plugin</h2>";
    body += &table(
        &["Day", "Plugin", "Calls", "CPU", "Peak memory", "Wall time", "Slowest call", "Timeouts", "Errors"],
        &rows,
        "No plugin has run.",
    );
    layout(c, "Usage", &body)
}

pub fn dials(c: &Chrome, dials: &[Dial]) -> String {
    let mut body = String::from(
        "<p class=\"dim\">A dial is a named preset over ordinary config keys. A move goes through the policy path: one \
         that only tightens applies at once and is audited; one that loosens waits on the <a href=\"/policy\">Policy</a> \
         page for the operator's approval. Guardrail and masking settings cannot be changed here, and a budget can be \
         lowered here but never raised.</p>",
    );
    if dials.is_empty() {
        body += "<p class=\"card dim\">No dial is defined.</p>";
    }
    for d in dials {
        let locked = crate::dials::locked(d);
        let options: String = d
            .levels
            .iter()
            .map(|l| {
                let refused = crate::dials::check(d, l).is_err();
                format!(
                    "<label class=\"opt\"><input type=\"radio\" name=\"value\" value=\"{v}\"{checked}{disabled} required> {v}</label>",
                    v = esc(l),
                    checked = if *l == d.value { " checked" } else { "" },
                    disabled = if refused { " disabled" } else { "" },
                )
            })
            .collect();
        let keys: String = d
            .keys
            .iter()
            .map(|(k, v)| format!("<dt class=\"mono\">{}</dt><dd class=\"mono\">{}</dd>", esc(k), esc(v)))
            .collect();
        let control = match (locked, c.signed_in) {
            (Some(why), _) => format!("<p class=\"dim\">{}</p>", esc(why)),
            (None, _) if d.levels.is_empty() && !d.free => {
                "<p class=\"dim\">Shown as the profile sets it. It is a list or a table, so it is changed in the profile, not here.</p>".into()
            }
            (None, false) => "<p class=\"dim\"><a href=\"/login?next=%2Fdials\">Sign in with the operator token</a> to change it.</p>".into(),
            (None, true) if d.free => format!(
                "<form method=\"post\" action=\"/dials/{}\" class=\"row\"><label>Set to <input name=\"value\" value=\"{}\" \
                 maxlength=\"200\" required></label><button class=\"go\">Apply</button></form>",
                percent_encode(&d.name),
                esc(&d.value)
            ),
            (None, true) => format!(
                "<form method=\"post\" action=\"/dials/{}\" class=\"row\"><fieldset class=\"row\">\
                 <legend class=\"dim\">Set to</legend>{options}</fieldset><button class=\"go\">Apply</button></form>",
                percent_encode(&d.name)
            ),
        };
        let scale = match d.levels.is_empty() {
            true => String::new(),
            false => format!(
                "<dl><dt>Low end</dt><dd>{}</dd><dt>High end</dt><dd>{}</dd><dt>Settings</dt><dd>{}</dd></dl>",
                esc(&d.low),
                esc(&d.high),
                esc(&d.levels.join(" → "))
            ),
        };
        body += &format!(
            "<section class=\"card\" aria-label=\"{name} dial\"><strong>{name}</strong> {value}\
             <p>{changes}</p>{scale}<dl>{keys}</dl>{control}</section>",
            name = esc(&d.name),
            value = chip_as(&d.value, "ok"),
            changes = esc(&d.changes),
        );
    }
    layout(c, "Dials", &body)
}

pub fn plugins(c: &Chrome, plugins: &[PluginRow]) -> String {
    let rows: Vec<Vec<String>> = plugins
        .iter()
        .map(|p| {
            let health = if p.health.is_empty() { "unknown" } else { &p.health };
            let tokens = format!(
                "{} / {} declared {}",
                p.measured_context_tokens
                    .map_or_else(|| "not measured".to_string(), |m| format!("{} measured", count(m))),
                count(p.declared_context_tokens),
                if p.over_declared() { chip("over") } else { String::new() }
            );
            vec![
                format!("{} <span class=\"dim\">{}</span>", mono(&p.name), esc(&p.version)),
                chip(if p.enabled { "enabled" } else { "disabled" }),
                esc(&p.kinds.join(", ")),
                esc(&p.capabilities.join("; ")),
                format!("{} {}", chip(health), esc(&p.health_detail)),
                tokens,
            ]
        })
        .collect();
    let body = table(
        &["Plugin", "State", "Kinds", "Declared capabilities", "Health", "Context tokens"],
        &rows,
        "No plugin is installed.",
    );
    layout(c, "Plugins", &body)
}

pub fn policy(c: &Chrome, p: &crate::data::PolicyState, now_ms: i64) -> String {
    let mut body = String::from(
        "<p class=\"dim\">A change to the profile or policy files that only tightens applies when the file is saved. A change \
         that loosens anything waits here, and the policy that was in force stays in force until you approve it.</p>",
    );
    if let Some(held) = p.held.as_ref().filter(|_| p.change.is_none()) {
        body += &format!(
            "<section class=\"card\" aria-label=\"Reload not applied\"><strong>The last reload was not applied</strong> {}\
             <p>{}</p><p class=\"dim\">The last good policy is still enforced.</p></section>",
            chip("error"),
            esc(held)
        );
    }
    match &p.change {
        None => body += "<p class=\"card dim\">No policy change is waiting for you.</p>",
        Some(ch) => {
            let lines: String = ch.diff.iter().map(|l| format!("<li class=\"mono\">{}</li>", esc(l))).collect();
            let id = percent_encode(&ch.id);
            let form = match (ch.status == "pending", c.signed_in) {
                (false, _) => "<p class=\"dim\">Rejected. The files still carry this change: revert the edit.</p>".to_string(),
                (true, false) => {
                    "<p class=\"dim\"><a href=\"/login?next=%2Fpolicy\">Sign in with the operator token</a> to decide.</p>".to_string()
                }
                (true, true) => format!(
                    "<form class=\"row\" method=\"post\" action=\"/policy/{id}/approve\"><button>Approve and apply</button>\
                     <button class=\"stop\" formaction=\"/policy/{id}/reject\">Reject</button></form>"
                ),
            };
            body += &format!(
                "<section class=\"card\" aria-label=\"Pending policy change\"><strong>Policy change <span class=\"mono\">{}</span>\
                 </strong> {}<p class=\"dim\">Opened {}, {} ago. Not applied.</p><ul>{lines}</ul>{form}</section>",
                esc(&ch.id),
                chip(&ch.status),
                fmt_ts(ch.opened_ms),
                fmt_span(now_ms - ch.opened_ms),
            );
        }
    }
    layout(c, "Policy", &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_covers_the_five_characters() {
        assert_eq!(esc("<a href=\"x\" on='y'>&"), "&lt;a href=&quot;x&quot; on=&#39;y&#39;&gt;&amp;");
    }

    #[test]
    fn timestamps_and_spans() {
        assert_eq!(fmt_ts(0), "1970-01-01 00:00:00Z");
        assert_eq!(fmt_ts(951_782_400_000), "2000-02-29 00:00:00Z");
        assert_eq!(fmt_ts(1_797_095_045_000), "2026-12-12 17:04:05Z");
        assert_eq!(fmt_span(45_000), "45s");
        assert_eq!(fmt_span(1_800_000), "30m");
        assert_eq!(fmt_span(8 * 3_600_000), "8h");
        assert_eq!(fmt_span(3 * 3_600_000 + 5 * 60_000), "3h 5m");
        assert_eq!(fmt_span(-5), "0s");
    }

    #[test]
    fn numbers_get_thousands_separators() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1000), "1,000");
        assert_eq!(count(1_234_567), "1,234,567");
    }
}
