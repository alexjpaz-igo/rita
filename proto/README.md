# rita wire protocol v1

The protocol is the product; every SDK is a thin wrapper over it. A plugin in a language with no
SDK reads lines from stdin and writes lines to stdout.

- Schemas: [`schema/`](schema/) (JSON Schema 2020-12).
- Conformance: [`conformance/`](conformance/), recorded exchanges every SDK must pass.
- Version: `1`. Fields may be added within a version; a reader ignores what it does not know
  only where the schema says `additionalProperties: true` (`input`, `decision/v1`).

## Transport

JSON, one object per line (UTF-8, `\n` terminated), on the plugin's stdin and stdout. stderr is
free-form log output. The core starts the plugin with a clean environment (`PATH`, `HOME`, `LANG`,
`TMPDIR`, `PYTHONPATH` for the SDK, `RITA_PLUGIN`, `RITA_PROTOCOL`) in the plugin's directory.

| Tier | Process lifetime |
| --- | --- |
| `builtin` | None: a Rust value in the binary, called through the same contract as a function. |
| `warm` | Started by the daemon and kept; many requests over one pair of pipes. |
| `on_demand` | Started for one request; stdin is closed after the reply. |

The same bodies over loopback HTTP are reserved for a later minor version and not implemented.

## Messages

| Direction | Message | Schema |
| --- | --- | --- |
| core to plugin | event request | `request.schema.json` |
| core to plugin | invoke request | `invoke.schema.json` |
| plugin to core | reply | `reply.schema.json` |
| plugin to core, mid-request | api call | `api.schema.json#/$defs/call` |
| core to plugin, mid-request | api reply | `api.schema.json#/$defs/reply` |
| core to adapter | outcome | `outcome.schema.json` |

### Event request

```json
{"v": 1, "id": "e42", "event": "pre_tool", "session": "s1",
 "input": {"tool_name": "Bash", "tool_input": {"command": "ls"}, "cwd": "/work"},
 "decision": {"v": 1, "route": "fast", "kind": "build"}}
```

`decision` is the `decision/v1` record a router produced for the session's latest prompt. It is absent when
no router answered that prompt: a route is a hint and never outlives the prompt it was made for.

On a `prompt` event routers are asked one after another, in the order of the profile's
`[plugins] enable`. The first sees no `decision`; each later one sees the decision of the last
enforced router before it and may return it adjusted (by convention with an `upstream` object
naming the route it replaces). A router in shadow is handed the decision too, but its answer is
only recorded. The reply and the session carry the last enforced answer; the audit row's detail
lists every enforced answer in order under `routers`.

| Event | When | `input` fields | Can be denied |
| --- | --- | --- | --- |
| `session_start` | A session begins | `cwd`, `agent`, `source`, `env_names` (names only) | no |
| `prompt` | The operator submits a prompt | `prompt`, `cwd` | yes |
| `pre_tool` | Before a tool call | `tool_name`, `tool_input`, `cwd` | yes |
| `post_tool` | After a tool call | `tool_name`, `tool_input`, `tool_response`, `cwd` | no |
| `session_end` | A session ends | `reason`: `closed`, `idle`, `process_gone` or `daemon_restart` (the agent's own reason, if any, is `agent_reason`); `summary` (below) | no |

`session_start` also carries `agent_pid`, the agent process the hook client runs under. A session
ends exactly once, for the first of: the adapter's `session_end` (`closed`); no event within the
profile's `[dials] session_idle_minutes`, default 30 (`idle`); the agent process has exited
(`process_gone`); a daemon starting finds it open (`daemon_restart`). The core then audits a
`session_ended` row and sends `session_end` with `summary`, built from the audit record and the
meter, counts and ids only, never prompt or tool-input text:
`{"v", "reason", "started_ms", "ended_ms", "seconds", "events", "prompts", "tool_calls", "tools",
"denies", "asks", "grants", "shadow_denies", "routes", "model_calls", "models", "usd", "errors"}`
(the maps are id to count).

Adapters map their agent's tools onto the shared names where one exists (`Bash` with
`tool_input.command`, `Write`/`Edit` with `tool_input.file_path`); other tools keep their own names.

### Reply

One line that echoes `id`. Everything else absent means no opinion.

```json
{"id": "e42"}
{"id": "e42", "decision": "deny", "reason": "...", "rule": "no-prod-db", "fix": "use the replica"}
{"id": "e42", "decision": "deny", "reason": "...", "rule": "no-deploy", "grant": "deploy"}
{"id": "e42", "context": "text added to the agent's context"}
{"id": "e42", "route": {"v": 1, "route": "fast", "kind": "build", "reason": "rule: short", "confidence": 0.75, "layer": "rule"}}
{"id": "e42", "error": {"code": "handler_error", "message": "..."}}
```

- `decision` can only be `"deny"`. A plugin can add a denial, never lift one.
- `grant` names a grant the operator may issue: the core asks instead of denying, and lets the
  call through while that grant is active.
- What a plugin may return depends on its kind: only `guard` and `gate` plugins can deny, only
  `router` plugins can route, any plugin can add context. Anything else is ignored and flagged.
- A deny on an event that cannot be denied is ignored and flagged.

### Invoke

The core, the CLI (`rita plugin invoke`) and later the console call a named action of a plugin:
an infra verb (`list`, `status`, `logs`, `plan`, `apply`, `exec`, `scale`, `restart`, `destroy`,
`cost`, `verify`), a review `run`, a gate `evaluate`, a loop `step`, a channel `send`, a learn
`propose`. Actions are declared per plugin under `[actions]`; an undeclared action is refused
before the plugin is started.

```json
{"v": 1, "id": "i7", "invoke": "status", "args": {"target": "dev"}, "session": "s1"}
{"id": "i7", "result": {"target": "dev", "state": "ok"}}
{"id": "i7", "error": {"code": "unknown_target", "message": "..."}}
```

Every invoke is audited (event `invoke`, tool `<plugin>.<action>`, arguments hashed) before its
result is returned. An action with `grant = "<name>"` runs only while that grant is active;
otherwise the core opens a grant request and answers `{"ok": false, "decision": "ask", ...}`.
External plugins get a fresh process per invoke, bounded by the action's `deadline_ms`.

An action marked `operator = true` (kind `app` only) runs only when the operator posts it from the
console: the console checks the operator session, the daemon checks the operator token, and the core
adds `"operator": {"login": "<who signed in>"}` to the args and records `posted_by: operator` on the
audit row. Any other caller is refused (`capability_denied`), and so is a plain invoke of an `app` plugin whose
args carry an `operator` key: an app plugin can trust `args.operator`.

### Views (console pages)

An `app` plugin's `page` action is invoked with `{"path": "<page path>", "query": {...}, "caller":
{"class": "local"|"tailnet", "login": "..."}}` and returns a **view**; an operator action returns a
view or a redirect. Schema: `schema/view.schema.json`; cases: `conformance/views/` (`ok-*.json` must
pass, `bad-*.json` must fail; checked by `run.py --schemas` and rendered by the console's tests).

```json
{"v": 1, "title": "Sessions", "refresh_s": 15,
 "blocks": [
   {"type": "notice", "level": "info", "text": "3 sessions on this machine"},
   {"type": "table", "columns": ["Name", "State", "Repo"],
    "rows": [{"cells": ["scratch", {"status": "running"}, "rita"],
              "actions": [{"label": "Restart", "action": "restart", "args": {"id": "1a2b"}}]}]},
   {"type": "form", "action": "spawn", "submit": "Start",
    "fields": [{"name": "name", "label": "Name", "kind": "text", "required": true}]}
 ]}
{"redirect": "/x/sessions/sessions", "notice": "Restarted scratch"}
```

| Block | Fields |
| --- | --- |
| `heading` | `text`, `level` (2 or 3) |
| `text` | `text`: plain text, line breaks kept |
| `code` | `text`, preformatted |
| `notice` | `text`, `level`: `info`, `warn`, `error` |
| `link` | `url`: http(s) with a host, or a console path starting with one `/`; `text` |
| `kv` | `items`: `[{"key", "value": <cell>}]` |
| `list` | `items`: `[<cell>]` |
| `table` | `columns`: `[string]`; `rows`: `[[<cell>]]` or `[{"cells": [...], "actions": [<action>]}]`; `empty` |
| `button` | `label`, `action`, `args` (scalars), `style` (`go`, `stop`) |
| `form` | `action`, `submit`, `fields`: `[{"name", "kind", "label", "required", "value", "options", "placeholder"}]`; kinds `text`, `textarea`, `number`, `select` (options: values or `{"value", "label"}`), `toggle`, `hidden` |

A cell is a scalar (shown as text), `{"status": "<word>", "tone": "ok"|"warn"|"bad"|"info"}` (a badge)
or `{"link": "<url>", "text": "..."}`. A row action is `{"label", "action", "args", "style"}`. Forms and
buttons post only to the plugin's own `operator = true` actions; names (actions, fields, args) are
`[A-Za-z0-9_-]`, never `_...` or `operator`. Posted values arrive as strings (`"true"`/`"false"` for
a toggle). Every string is text: the console escapes it, and a link to anything but http(s) or a
console path is shown as inert text. Unknown block types are shown as "unsupported block" and
logged, never rendered raw. `refresh_s` (5 to 3600; clamped) reloads the page without script.

### api callbacks

While it answers a request, a plugin may call back into the core on the same pipes. Plugins never
read config or secrets themselves.

```json
{"api": "config.get", "id": "a1", "args": {"key": "greeting"}}
{"api_reply": "a1", "ok": true, "value": "hello"}
{"api_reply": "a1", "ok": false, "error": {"code": "capability_denied", "message": "...", "fix": "..."}}
```

Call ids are chosen by the plugin; the SDKs count `a1`, `a2`, ... within each request.

| Verb | Args | Value | Needs in `plugin.toml` |
| --- | --- | --- | --- |
| `config.get` | `key` (optional) | The key from this plugin's `[config.<name>]` profile section, or the whole section | nothing |
| `paths.get` | `name`: `state`, `plugin`, `cwd` | A path | nothing |
| `secrets.handle` | `name` | `{"handle": "secret://name", "available": bool}` | the name in `secrets` |
| `secrets.reveal` | `handle` | The value. Audited by name on every call. Refused (`capability_denied`, audited as `secret_denied`) for a key the profile marks sign-only | the name in `secrets` |
| `secrets.sign` | `handle`, `data_hex` (the bytes to sign, hex) | `{"key_id": "ed25519:<16 hex>", "public_key_hex", "signature_hex"}`: plain ed25519 (RFC 8032) made in the core. Audited by name (`secret_signed`) | the name in `secrets` |
| `secrets.public_key` | `handle` | `{"key_id", "public_key_hex"}`, for verifiers | the name in `secrets` |
| `mask.tokens` | `values` (`[{"kind": "EMAIL", "value": "..."}]`; `kind` is `A-Z`, `0-9`, `_`), `scope` (optional: a name or a list, applied in order) | `{"tokens": ["<EMAIL:hhhhhhhh>", ...], "key": "mask-key" or "salt"}`: one token per value under the scheme in "Masking", keyed in the core by the `mask-key` secret, else this plugin's own `salt` setting (default `rita`). The key never leaves the core. Audited by name (`secret_masked`) when the secret keyed it. Works for a sign-only `mask-key` | `mask-key` in `secrets` |
| `meter.record` | `model`, `input_tokens`, `output_tokens`, `purpose`, `list_price` | `{"usd": n, "known_model": bool}`; `usd` is `null` when the model has no price row (never zero) | `meter = true` |
| `meter.rows` | `since_ms` | Every meter row at or after that time, oldest first: `id`, `ts_ms`, `session`, `plugin`, `model`, `purpose`, `input_tokens`, `output_tokens`, `usd` (or `null`), `list_price` | `meter = true` |
| `store.get` / `store.put` / `store.list` / `store.delete` | `key`, `value`, `prefix` | The plugin's own namespaced documents | `store = true` |
| `grants.check` | `name`, `reason` (optional) | `{"active": true, "id": ...}`, or `{"active": false, "request": id}` after opening a request for the operator. Audited (`granted` or `ask`) | nothing |

A signing key is a secret holding an ed25519 seed: an unencrypted PKCS#8 PEM (`openssl genpkey
-algorithm ed25519`) or 64 hex characters. `key_id` is `ed25519:` and the first 16 hex characters
of sha256 of the raw 32-byte public key. The operator marks keys that must never leave the core in
the profile, `[dials] sign_only_secrets = ["review-signing-key"]` (a list a child profile can only
extend); a plugin can sign with such a key but `secrets.reveal` of it is refused.

`error.code` is one of `capability_denied`, `bad_request`, `not_found`, `unknown_verb`, `store`,
`audit`, `io`. `fix` says what to change.

## Errors and timeouts

| What happens | For an optional plugin | For a `required` plugin |
| --- | --- | --- |
| No reply within `deadline_ms` | No opinion; the process is replaced | Deny on `prompt` and `pre_tool` |
| The process exits or cannot start | No opinion; restarted on the next event | Deny |
| The line is not JSON, not a reply, or carries `error` | No opinion | Deny |
| The plugin is enabled but not found | Alert in `rita inspect` | Deny, and preflight fails |

Subscribers to one event are called at once, each against its own deadline, so a slow plugin
never delays another. Error codes a plugin sends: `bad_request` (unreadable line; no `id`),
`unsupported_version` (`v` is not 1), `handler_error` (the handler threw), `unknown_action`, or
the action's own code. A reply whose `id` belongs to an earlier, timed-out request is skipped.

In shadow mode (`[switches] name = "shadow"`) a plugin is called and its answer is recorded
(`shadow_deny`, `shadow_route`) but not applied.

## `decision/v1`

```json
{"v": 1, "route": "fast", "kind": "build", "owner": "sre", "reason": "rule: deploy",
 "confidence": 0.75, "layer": "rule", "alternatives": ["deep"], "policy": ["no-prod-writes"], "ms": 4}
```

`v` is the integer `1`; `route` is required; `confidence` is a number from 0 to 1; `ms` is a
number (it may be fractional); `alternatives` and `policy` are arrays of strings. `route` is an
alias the profile binds to a model, never a vendor model name. The record is a hint: it fails
open, and policy may read it to tighten a rule, never to loosen one.

## Masking

One deterministic scheme, used by the built-in `mask` guard and by the SDK's Python library
`rita_mask` (`sdk/python/rita_mask`). Tokens from either are the same, so they can feed one index.

- **Token**: `<KIND:hhhhhhhh>`, the first 8 hex characters of HMAC-SHA256(key, `KIND` + `:` +
  lower(trim(value))). `KIND` is upper case (`AWS_KEY`, `SECRET`, `EMAIL`, `PERSON`, ...). Under one
  key the same value always gets the same token.
- **Key and scope**: the key is the `mask-key` secret, or the guard's `salt` setting when the secret
  is not set (default `rita`). A scope derives its own key, HMAC-SHA256(key, `scope:` + name), so a
  value is stable inside the scope and different outside it; `scope = "session"` in
  `[config.mask]` uses `session:<id>`.
- **Patterns**: one table, `sdk/python/rita_mask/table.json`, compiled into the guard and read by the
  library. Patterns use only the syntax both regex engines share (no lookaround, no backreferences);
  where a pattern needs more, the row names a check (`luhn`, `standalone`, `public-ip`, ...) that both
  engines implement. In table order, each pattern's matches are taken leftmost first; a match whose
  check fails, or that overlaps a span already taken, is retried one character further on. Then
  names: a capitalised name after a cue word, and the profile's known people. A token already in the
  text is never masked again.
- **Allowed addresses**: an e-mail match that `allow_emails` lists (an exact address, compared
  lower(trim()), or `@domain` for every address at exactly that domain) is taken but not masked: no
  token, no finding, and no later pattern reads inside it. The leak audit ignores the setting.
- **Leak audit**: `leaks(text)` names the kinds still readable, never the values. The default level
  is every secret, e-mail, phone, SSN and card the masker masks, so a fully switched-on masker's
  output audits clean. `strict` adds what must not leave a device although masking keeps it (any IP
  address, host names, home paths, long key-like runs); `learn` and `share` use it.
- **Vectors**: `mask/vectors.json`. The guard's unit tests and `sdk/python/tests/test_mask.py` both
  run it; a change to the table that moves a token turns both red.

How to reach it: a Python plugin imports `rita_mask` (the host puts `sdk/python` on its path); the
CLI and the console invoke the guard's actions, `mask.text` (`{"text", "scope"?}` to `{"masked",
"findings"}`) and `mask.leaks` (`{"text", "strict"?}` to `{"kinds"}`), which mask with this
instance's key inside the daemon. A plugin that needs tokens under the instance key declares
`mask-key` in `[capabilities] secrets`, finds the values itself (the guard's engine, or `rita_mask`)
and asks the core for their tokens with the `mask.tokens` api verb: the core keys them, as
`secrets.sign` signs, so the key never reaches the plugin and the operator can mark `mask-key`
sign-only. The built-in guard does this. The leak audit needs no key, so it has no verb; a plugin
that only audits, or masks under its own key, needs nothing.

The agent's model output is not rewritten. Hooks see a prompt before the model and a tool call
before and after it runs; a reply can deny, add context or route, and carries no replacement text,
and the agent runtime does not let a hook replace its model's answer or a built-in tool's output.
So the guard denies a tool input that would write a secret, and names the sensitive values it sees
in a prompt or a tool's output by token, asking the model to use the tokens. Model calls a plugin
makes itself go through `rita_mask` both ways (the scout rig masks what it sends and what comes
back).

## Manifest (`plugin.toml`)

Schema: `manifest.schema.json`. Unknown keys are errors that name the key.

```toml
[plugin]
name = "k3s"                     # lowercase letters, digits, dashes; equals the directory name
version = "0.1.0"
description = "One line"
kinds = ["infra", "skill"]       # adapter guard router loop review gate delegate infra channel skill learn app
protocol = 1
required = false                 # a crash or timeout denies; a profile can also require a plugin

[run]
tier = "on_demand"               # builtin | warm | on_demand (default)
command = ["bin/k3s-plugin"]     # a first element with a slash is relative to the plugin directory
transport = "stdio"
deadline_ms = 2000               # per event; default 250 (builtin, warm) or 2000 (on_demand)

[capabilities]
events = ["pre_tool", "session_start"]   # the plugin receives only these
secrets = ["kubeconfig:lab"]         # names it may get handles for
network = ["tailnet"]                    # declared and reported; not yet sandbox-enforced
writes = ["cluster:lab"]             # declared and reported
store = false
meter = false

[cost]
context_tokens = 1800            # rule and skill text it adds to a session
model_calls = "none"

[policy]
files = ["policy/k3s.json"]      # deny-only rules added to the plugin layer

[actions.status]
description = "Read state"

[actions.apply]
description = "Create or change resources"
grant = "infra:lab"          # asks until the operator approves
writes = true
deadline_ms = 120000             # default 30000
```

A kind is a label over this one contract. It fixes what a plugin may subscribe to and return: a
plugin that is only a `router` may not subscribe to tool events; only `guard` and `gate` deny;
only `router` routes.

## The conformance plugin

Each SDK ships one plugin with this exact behaviour, and `conformance/run.py` replays
`conformance/cases/*.json` against it.

| Input | Answer |
| --- | --- |
| `session_start` | context `conformance plugin loaded` |
| `prompt` | route `{"v":1,"route":"fast","kind":"build","reason":"rule: conformance","confidence":0.75,"layer":"rule"}` |
| `pre_tool`, command contains `conformance-deny` | deny, reason `denied by conformance`, rule `conf-deny`, fix `do something else` |
| ... `conformance-grant` | deny, reason `needs a grant`, rule `conf-grant`, grant `conf` |
| ... `conformance-config` | `config.get {"key":"greeting"}`, then context `greeting=<value>` |
| ... `conformance-secret` | `secrets.handle {"name":"api-token"}`, then context `handle=<handle>` or `error=<code>` |
| ... `conformance-sign` | `secrets.sign {"handle":"secret://signing-key","data_hex":"636f6e666f726d616e6365"}` (the bytes `conformance`), then context `signed=<key_id>` or `error=<code>` |
| ... `conformance-mask` | `mask.tokens {"values":[{"kind":"EMAIL","value":"User@Example.com"}],"scope":[]}`, then context `masked=<tokens, comma-joined>` or `error=<code>` |
| ... `conformance-store` | `store.put {"key":"k","value":{"n":1}}`, `store.get {"key":"k"}`, then context `stored=<n>` |
| ... `conformance-meter` | `meter.record {"model":"fast","input_tokens":1000,"output_tokens":10,"purpose":"conformance"}`, then context `metered` |
| ... `conformance-crash` | the handler throws: error `handler_error` |
| ... `conformance-decision`, with `decision` on the request | context `route=<decision.route>` |
| any other event | no opinion |
| invoke `status` | result `{"target": <target or "dev">, "state": "ok"}`; target `nowhere` is error `unknown_target` |

```sh
make conformance      # both SDKs, the schema check, and the seeded-red run that must fail
```
