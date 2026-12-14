//! The Claude Code adapter: the only place that knows Claude Code's hook JSON.
//!
//! In: the hook payload Claude Code writes to a hook's stdin (`session_id`, `cwd`, `tool_name`,
//! `tool_input`, `prompt`, ...). Out: the hook output Claude Code reads from stdout.
//!
//! | rita answer | Claude Code output |
//! | --- | --- |
//! | deny on `pre_tool` | `permissionDecision: "deny"` with the reason |
//! | ask on `pre_tool` that chat may answer | `permissionDecision: "ask"`: Claude Code's own prompt |
//! | ask answered by a reply (`mode: "reply"`: no prompt in this permission mode) | `permissionDecision: "deny"`; the code goes to `systemMessage` |
//! | a notice for the person | `systemMessage` (shown to the user, not to the model) |
//! | any other ask on `pre_tool` | `permissionDecision: "deny"` with how to approve, then retry |
//! | deny on `prompt` | `decision: "block"` with the reason |
//! | context | `additionalContext` |
//! | allow, nothing to say | no output: Claude Code's own permission flow is untouched |
//!
//! `Stop` (the end of a turn) is not a protocol event: [`Adapter::turn_end`] names its session and
//! the binary records it. Its output is always empty, so it never blocks Claude from stopping.

use rita_sdk::{Adapter, EventKind, HookOutput, Outcome, Request};
use serde_json::{json, Value};

pub struct ClaudeCode;

pub fn adapter() -> ClaudeCode {
    ClaudeCode
}

/// Accepts rita's event names and Claude Code's own hook names.
fn event(hook: &str) -> Option<EventKind> {
    EventKind::parse(hook).or(match hook {
        "SessionStart" => Some(EventKind::SessionStart),
        "UserPromptSubmit" => Some(EventKind::Prompt),
        "PreToolUse" => Some(EventKind::PreTool),
        // A tool that ran and failed still ran: both mean the permission prompt was allowed.
        "PostToolUse" | "PostToolUseFailure" => Some(EventKind::PostTool),
        "SessionEnd" => Some(EventKind::SessionEnd),
        _ => None,
    })
}

fn hook_name(e: EventKind) -> &'static str {
    match e {
        EventKind::SessionStart => "SessionStart",
        EventKind::Prompt => "UserPromptSubmit",
        EventKind::PreTool => "PreToolUse",
        EventKind::PostTool => "PostToolUse",
        EventKind::SessionEnd => "SessionEnd",
    }
}

impl Adapter for ClaudeCode {
    fn name(&self) -> &str {
        "claude-code"
    }

    fn to_request(&self, hook: &str, raw: &Value) -> Option<Request> {
        let e = event(hook)?;
        let mut input = json!({"agent": "claude-code"});
        let mut copy = |keys: &[&str]| {
            for k in keys {
                if let Some(v) = raw.get(*k).filter(|v| !v.is_null()) {
                    input[*k] = v.clone();
                }
            }
        };
        copy(&["cwd"]);
        match e {
            EventKind::SessionStart => copy(&["source", "env_names"]),
            EventKind::Prompt => copy(&["prompt"]),
            EventKind::PreTool => copy(&["tool_name", "tool_input", "permission_mode"]),
            EventKind::PostTool => copy(&["tool_name", "tool_input", "tool_response"]),
            EventKind::SessionEnd => copy(&["reason"]),
        }
        let session = raw.get("session_id").and_then(Value::as_str).unwrap_or("");
        Some(Request::new(e, session, input))
    }

    fn from_outcome(&self, hook: &str, outcome: &Outcome) -> HookOutput {
        let Some(e) = event(hook) else { return HookOutput::default() };
        let name = hook_name(e);
        let context = outcome.context.join("\n\n");
        let mut specific = json!({"hookEventName": name});
        let mut top = json!({});
        match (e, outcome.decision.as_str()) {
            (EventKind::PreTool, d @ ("deny" | "ask")) => {
                // Claude Code's prompt is answered by whoever is at the keyboard, so it is offered
                // only when the approval mode `chat` may answer this ask. Any other ask is a deny
                // that says how to approve; the agent retries once it is approved.
                let chat = outcome.approval.as_ref().is_some_and(|a| {
                    a["modes"].as_array().is_some_and(|m| m.iter().any(|x| x == "chat"))
                });
                // No permission prompt in this mode: the person approves by replying with a code.
                let reply = outcome.approval.as_ref().is_some_and(|a| a["mode"] == "reply");
                specific["permissionDecision"] = json!(if d == "ask" && (!chat || reply) { "deny" } else { d });
                specific["permissionDecisionReason"] = json!(outcome.reason);
            }
            (EventKind::Prompt, "deny") => {
                top["decision"] = json!("block");
                top["reason"] = json!(outcome.reason);
            }
            _ => {}
        }
        // Claude Code takes extra context on these events only. On `pre_tool` it carries the warnings
        // of a profile in warn-only mode (`enforcement = "shadow"`).
        let takes_context =
            matches!(e, EventKind::SessionStart | EventKind::Prompt | EventKind::PreTool | EventKind::PostTool);
        if takes_context && !context.is_empty() {
            specific["additionalContext"] = json!(context);
        }
        if specific.as_object().is_some_and(|o| o.len() > 1) {
            top["hookSpecificOutput"] = specific;
        }
        if !outcome.notice.is_empty() {
            top["systemMessage"] = json!(outcome.notice.join("\n"));
        }
        let stdout = if top.as_object().is_some_and(|o| o.is_empty()) { String::new() } else { top.to_string() };
        HookOutput { stdout, stderr: String::new(), exit_code: 0 }
    }

    /// Claude Code's `Stop` fires when Claude finishes a turn (not the session: that is
    /// `SessionEnd`). rita records the turn's end and settles what it left open; it never blocks
    /// the stop, so `stop_hook_active` cannot loop.
    fn turn_end(&self, hook: &str, raw: &Value) -> Option<String> {
        matches!(hook, "Stop" | "turn_end" | "turn-end")
            .then(|| raw.get("session_id").and_then(Value::as_str).unwrap_or_default().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(hook: &str, o: &Outcome) -> Value {
        let h = adapter().from_outcome(hook, o);
        assert_eq!(h.exit_code, 0);
        if h.stdout.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&h.stdout).unwrap()
        }
    }

    #[test]
    fn translates_each_hook_into_a_core_event() {
        let raw = json!({"session_id": "abc", "cwd": "/work", "hook_event_name": "PreToolUse", "transcript_path": "/t.jsonl",
                         "tool_name": "Bash", "tool_input": {"command": "ls"}});
        let r = adapter().to_request("PreToolUse", &raw).unwrap();
        assert_eq!((r.event, r.session.as_str(), r.command(), r.cwd()), (EventKind::PreTool, "abc", "ls", "/work"));
        assert!(r.input.get("transcript_path").is_none(), "only the fields the core needs are passed on");
        let p = adapter().to_request("prompt", &json!({"session_id": "abc", "prompt": "hi"})).unwrap();
        assert_eq!((p.event, p.prompt()), (EventKind::Prompt, "hi"));
        let r = adapter().to_request("PreToolUse", &json!({"tool_name": "Bash", "permission_mode": "default"})).unwrap();
        assert_eq!(r.input["permission_mode"], "default");
        for (hook, e) in [("session_start", EventKind::SessionStart), ("PostToolUse", EventKind::PostTool),
                          ("PostToolUseFailure", EventKind::PostTool), ("session-end", EventKind::SessionEnd)] {
            assert_eq!(adapter().to_request(hook, &json!({})).unwrap().event, e);
        }
        assert!(adapter().to_request("Stop", &json!({})).is_none());
    }

    #[test]
    fn stop_is_the_end_of_a_turn_and_nothing_else_is() {
        let raw = json!({"session_id": "abc", "hook_event_name": "Stop", "stop_hook_active": false});
        assert_eq!(adapter().turn_end("Stop", &raw).as_deref(), Some("abc"));
        assert_eq!(adapter().turn_end("turn_end", &raw).as_deref(), Some("abc"));
        // Seeded red: the session's own end and a subagent's stop are not the end of the turn.
        for hook in ["SessionEnd", "session_end", "SubagentStop", "PostToolUse"] {
            assert_eq!(adapter().turn_end(hook, &raw), None, "{hook}");
        }
    }

    #[test]
    fn deny_and_ask_become_permission_decisions() {
        let deny = Outcome { decision: "deny".into(), reason: "[rita core/x] no. Fix: y".into(), ..Outcome::default() };
        let v = out("pre_tool", &deny);
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(v["hookSpecificOutput"]["permissionDecisionReason"], "[rita core/x] no. Fix: y");
        // Seeded red: an ask that only the operator token (or a channel) may answer must not reach
        // Claude Code's own prompt, which anyone at the keyboard could allow.
        let ask = Outcome { decision: "ask".into(), reason: "needs a grant".into(), ..Outcome::default() };
        assert_eq!(out("PreToolUse", &ask)["hookSpecificOutput"]["permissionDecision"], "deny");
        let token = Outcome { approval: Some(json!({"modes": ["token", "channel"]})), ..ask.clone() };
        assert_eq!(out("PreToolUse", &token)["hookSpecificOutput"]["permissionDecision"], "deny");
        let chat = Outcome { approval: Some(json!({"modes": ["chat", "token"]})), ..ask.clone() };
        let reply = Outcome {
            approval: Some(json!({"modes": ["chat", "token"], "mode": "reply"})),
            notice: vec!["reply: approve ABC234".into()],
            ..ask.clone()
        };
        let r = out("PreToolUse", &reply);
        assert_eq!(r["hookSpecificOutput"]["permissionDecision"], "deny", "no prompt to answer: a deny that waits");
        assert_eq!(r["systemMessage"], "reply: approve ABC234");
        assert!(!r["hookSpecificOutput"]["permissionDecisionReason"].to_string().contains("ABC234"), "the code is not in the model's reason");
        let v = out("PreToolUse", &chat);
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "ask");
        assert_eq!(v["hookSpecificOutput"]["permissionDecisionReason"], "needs a grant");
        let block = out("prompt", &deny);
        assert_eq!((block["decision"].as_str(), block["reason"].as_str()), (Some("block"), Some("[rita core/x] no. Fix: y")));
    }

    #[test]
    fn allow_says_nothing_and_context_is_passed_where_claude_code_takes_it() {
        assert_eq!(out("pre_tool", &Outcome::allow()), Value::Null);
        assert_eq!(out("session_end", &Outcome::allow()), Value::Null);
        let with = Outcome { decision: "allow".into(), context: vec!["a".into(), "b".into()], ..Outcome::default() };
        assert_eq!(out("session_start", &with)["hookSpecificOutput"]["additionalContext"], "a\n\nb");
        assert_eq!(out("prompt", &with)["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
        // A warn-only profile's warnings reach the agent before the tool runs, and the call goes ahead.
        let warned = out("pre_tool", &with);
        assert_eq!(warned["hookSpecificOutput"]["additionalContext"], "a\n\nb");
        assert_eq!(warned["hookSpecificOutput"]["permissionDecision"], Value::Null);
    }
}
