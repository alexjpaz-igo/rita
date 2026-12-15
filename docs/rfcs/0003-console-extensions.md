# RFC 0003: the console, always on, extended by modules

- Status: decided 2026-12-15 at the operator's request; open to review; built in the phases below
- Scope: the console crate, `rita up`, config.toml `[console]`, the protocol (a view schema), the SDKs
- Not in scope: a public console; hosting another module's web app inside the console

## Summary

The operator wants one web console that is always there, reachable where they choose (this machine,
or only their tailnet), with sane sign-in, where they approve policy changes and grants, change
configuration, and restart or respawn Claude sessions, and that grows as modules add to it.

The console already exists in core (`crates/console`): bind rules, tailnet allowlist, operator token,
grants, policy changes, dials. This RFC decides three things: how it is configured and kept running,
how the operator signs in from a phone, and **how modules add to it**.

## Decision: modules add pages as data, the core renders them

A module adds to the console with an `app` plugin. Its pages are **declarative views**: an action
returns JSON in a small, versioned schema (headings, text, key-value lists, tables, forms, buttons,
links, notices), and the console renders it with its own templates, escaping and styles.

- **No module HTML, CSS or script on the console's origin.** That origin holds the operator session.
  Script there could approve its own grant, loosen the policy or read the audit record. Declarative
  views keep the console's `default-src 'none'` CSP and its no-script pages, and every module page
  looks and folds on a phone like the core's.
- **Writes are plugin actions marked `operator = true`.** A form or button posts to the console; the
  console checks the operator session (as for any write), then invokes the action with
  `{"operator": {"login": ...}}` alongside the args. The invoke is audited like any other. An action
  not marked `operator` cannot be posted from a page. A plugin action never approves a grant or a
  policy change: those stay core routes.
- **A module with a rich UI runs its own app** (an issue tracker, say) and appears in the console as a
  link (`[console] links`). Never in an iframe, never proxied.
- **One server, one sign-in.** No module opens its own port for the operator, so the bind, peer,
  Host, Origin, tailnet allowlist and operator checks are written once.

Alternatives considered: compiling module routes into core (grows the binary and the core's
responsibility; rejected, the core stays small); proxying each module's own HTTP server (every module
re-implements auth, and its script runs next to the operator session; rejected); static pages plus a
JSON API per module (script again; rejected).

### Manifest

```toml
[plugin]
kinds = ["app"]

[console]
nav = [{ path = "sessions", label = "Sessions", order = 60 }]   # served at /x/<plugin>/sessions
links = [{ url = "https://tracker.example", label = "Tracker" }]

[actions.page]                 # returns a view for {"path": "sessions", "query": {...}}
deadline_ms = 3000
[actions.restart]
operator = true                # may be posted from a page; needs the operator session
confirm = "Restart this session?"
deadline_ms = 10000
```

### View schema v1 (`proto/schema/view.schema.json`)

```json
{"v": 1, "title": "Sessions", "refresh_s": 15,
 "blocks": [
   {"type": "notice", "level": "info", "text": "3 sessions on this machine"},
   {"type": "table", "columns": ["Name", "State", "Repo"],
    "rows": [{"cells": ["scratch", "running", "rita"],
              "actions": [{"label": "Restart", "action": "restart", "args": {"id": "1a2b"}}]}]},
   {"type": "form", "action": "spawn", "submit": "Start",
    "fields": [{"name": "name", "label": "Name", "kind": "text", "required": true}]}
 ]}
```

Block types: `heading`, `text` (plain text; links only through `link`), `kv`, `table` (cells are text,
`status` badges or links; row actions), `list`, `form` (fields `text`, `textarea`, `number`, `select`,
`toggle`, `hidden`), `button`, `link` (http(s) or a console path), `notice` (`info`/`warn`/`error`),
`code` (preformatted). Unknown block types are shown as "unsupported block" and logged, never
rendered raw. `refresh_s` becomes a `<meta http-equiv="refresh">`, so pages update without script.
An action's reply may be a view (shown in place) or `{"redirect": "<console path>", "notice": "..."}`.

## Configuration: `[console]` in config.toml

```toml
[console]
enabled = true                  # the daemon serves the console while it runs
bind = "tailnet"                # "loopback" (default), "tailnet" (this node's tailnet address), or "IP:PORT"
port = 7482
allow_users = ["you@example.com"]   # tailnet logins allowed from other nodes (required for tailnet)
allow_tags = []
hosts = ["this-node.tailnet-name.ts.net"]   # extra Host names, e.g. MagicDNS
session_hours = 12              # operator sign-in lifetime, at most 24
```

- config.toml is the operator's file. The bind rule is unchanged: loopback or this node's own
  tailnet address, confirmed by `tailscale ip`; anything else stops the console, the daemon keeps
  running and `rita status` says why. No setting can make the console public.
- The console never edits `[console]`. Widening it (tailnet bind, a new allowed login) is an edit the
  operator makes in their own terminal; the `no-console-write` rule family covers agents' shells.

## Always on

- **The daemon hosts the console** when `[console] enabled`: `rita up` starts it, `rita down` stops it,
  `rita status` shows its URL. `rita console` stays for a foreground run with flags.
- **`rita service install`** writes a user LaunchAgent (macOS) or systemd user unit (Linux) that runs
  `rita up --foreground` with restart on exit, so the daemon and the console survive logout and
  crashes. `rita service uninstall|status`.

## Sign-in

Layers stay as they are: bind, peer, Host, Origin, tailnet `whois` allowlist; reads open to local and
allowlisted callers; every write needs the operator session.

New: **one-time sign-in links.** `rita console link` (run by the operator, it reads the operator
token) prints `http(s)://<console>/login/<code>`: 32 random bytes, single use, valid 5 minutes. Opening
it sets an `HttpOnly; Secure (when not loopback); SameSite=Strict` session cookie for `session_hours`.
On a tailnet bind the session is bound to the `whois` login that opened the link, and a request from
another login does not carry it. Pasting the token at `/login` still works. `rita console link` is
added to the agent-denied commands with the existing write routes.

## Pages the core adds

- **Config**: the active profile's `[config.<plugin>]` values and dials, editable. An edit goes through
  the policy path like a dial move: tightening applies, loosening waits as the pending policy change,
  approved on the Policy page. Profiles that ship with rita stay read-only.
- **Policy** and **Grants** as today; the pending policy change is linked from every page's header.

## Sessions: a module

Restarting and respawning Claude sessions is Claude Code's business, not the core's: an `app` plugin
`claude-sessions` (in an organisation module, outside core) lists `claude agents --json` and offers Restart (respawn,
keeping the name and Remote Control), Stop and Start. Its actions are `operator = true`. Because the
console is not inside a Claude session, it can restart any session, including one the operator is
talking to.

## Phases

1. Core: `[console]` config, daemon-hosted console, `rita service`, one-time links.
2. Core: `app` pages: manifest `[console]`, view schema and renderer, `/x/<plugin>/...`, operator
   actions, audit, nav and links; SDK helpers for views.
3. Core: the Config page.
4. Module: `claude-sessions`, outside core.

Each phase is its own PR and stays inside the binary-size ratchet.
