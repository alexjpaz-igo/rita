# rita-console

The rita console: one small web server for Activity, Grants, Rules, Policy changes, Usage, Dials, Config, Evals and Plugins.
A library (`rita_console`) plus a standalone binary (`rita-console`). Depends on `serde_json` and `sha2` only;
the HTTP server is `std::net`, one thread per connection.

## Rules it enforces

| Rule | Where | Behaviour |
| --- | --- | --- |
| Bind | `src/bind.rs` `classify_bind` | `127.0.0.1`/`::1`, or an address in `100.64.0.0/10` / `fd7a:115c:a1e0::/48` that `tailscale ip` lists as this node's. Anything else (`0.0.0.0`, LAN, public, an unconfirmed tailnet-range address, a host name) is a startup error, exit 2, before a socket exists. No flag, environment variable or config key overrides it. |
| Peer | `bind::allowed_peer` | A connection from outside loopback and the tailnet range is dropped at accept. |
| Host | `src/guard.rs` | Every request, `/healthz` included: `Host` must be this server (or a configured `--host` name), else 421. |
| Origin | `src/guard.rs` | Every non-GET: an `Origin` that is not this server, or `Sec-Fetch-Site: cross-site`, is 403. |
| Caller | `src/guard.rs`, `src/tailnet.rs` | Loopback or this node's own address is `local`. Another tailnet peer is resolved with `tailscale whois --json` (3 s limit, cached 60 s) and must be in `--allow-user` or `--allow-tag`; any failure is 403. A tailnet bind with an empty allowlist does not start. |
| Operator token | `src/token.rs`, `src/guard.rs` | Every write (approve, deny, revoke a grant; move a dial; change plugin config) needs the operator token: `X-Rita-Operator-Token` / `Authorization: Bearer`, or the `rita_op` session cookie from `/login` or a one-time link, together with an `Origin`. A session belongs to the caller that opened it (a tailnet login, a `tailscale serve` user, or this machine) and lasts `Config::session_ms` (12 hours by default, 24 at most; more does not start). Reads are open to local and allowlisted callers. Loopback alone never authorises a write, because an agent on the machine can reach loopback too. An agent's shell call to a write route is also denied before it runs by `no-console-write`, a rule of the `minimal` profile (on in every shipped profile; not a core rule, so absent with no profile). |
| Sign-in links | `src/link.rs`, `src/routes/session.rs` | `rita console link` (operator terminal and token) writes a record to `Config::links_dir`: a file named by the SHA-256 of a 32-byte code, mode 0600, holding the expiry and an HMAC of code and expiry keyed by the operator token, never the code. `GET /login/<code>` shows one button and changes nothing; `POST /login/<code>` claims the record (one rename: one caller wins), checks the HMAC and the five-minute expiry, and opens a session. A record written without the token, a used, expired or malformed code is 403. The cookie is `HttpOnly; SameSite=Strict`, plus `Secure` when `X-Forwarded-Proto: https` or an https `Origin` says the request came over https. |
| Grants | `src/grants.rs` | Approve for the asking session or for a duration; both end within 8 hours. A longer duration is 400, not shortened. Only pending asks are approved or denied; only active grants are revoked. |
| Policy changes | `src/routes/policy.rs` | A saved change to the profile or policy files that loosens the policy in force is not applied; it waits on `/policy` with a diff of the effective policy. Approve or reject needs the operator token. The id in the request must be the change that waits (else 409), so the operator approves the diff they were shown. |
| Dials | `src/dials.rs`, `src/routes/dials.rs` | Guardrail and masking dials cannot be moved from the console; a budget can go down, never up; a free dial keeps its kind (a number stays a number). A move that passes is handed to the backend as a policy edit: tightening applies at once, loosening waits on `/policy` for the operator. The answer says which (`applied`, `policy_change`). |
| Config | `src/routes/config.rs` (`check`), `data::secret_like` | Only one scalar (a string, a number, true or false) set in the active profile's own file is changed; a value a parent profile sets, a list or a table is shown read-only ("edit in the file"). It keeps its type (a number stays a number, a bool a bool; one line, at most 200 characters). A key whose name contains `token`, `secret`, `password` or `key` is never shown (it reads `set`) and never changed or added. A new key may be added for a plugin that is enabled or already configured. The edit takes the dial path: a new key applies at once (the core counts it as tightening); a replaced value waits on `/policy`. The answer says which (`applied`, `policy_change`). A profile that ships with rita is read-only. |
| Header | `pages::layout`, `router::chrome` | Every page's header links the pending policy change (`policy change <id> waits`) when one waits. |

The token is 64 hex characters in `RITA_OPERATOR_DIR/operator.token` (default
`~/.config/rita-operator/operator.token`), mode 0600, created on first start. This is the same file
and format as `rita_core::operator`, so the console and `rita grant` share one token. It is refused
when others can read it, or when it sits inside a `--workspace` directory or any git checkout.

## Pages and API

HTML (server-rendered, no script, CSP `default-src 'none'`; follows the device's dark mode; tables
fold into cards on a narrow screen): `/activity`, `/grants`, `/rules`, `/usage`, `/dials`, `/config`, `/evals`,
`/plugins`, `/policy`, `/login`, `/login/<code>`. The navigation is built from each route file's `//! nav:` line, followed by an "Apps" group: the pages and links of loaded `app` plugins (below). Form posts: `/login`, `/login/<code>`, `/logout`, `/grants/{id}/approve|deny|revoke`,
`/policy/{id}/approve|reject`, `/dials/{name}`, `/config/{plugin}/{key}` (`value`), `/config/{plugin}` (`key`, `value`: add a key), `/x/{plugin}/a/{action}`.

JSON under `/api/v1`:

| Route | Auth | Body or answer |
| --- | --- | --- |
| `GET activity?after_seq=&session=&decision=&limit=` | read | `{"records":[...],"next_seq":N}` |
| `GET grants?status=pending\|active\|expired\|denied\|revoked`, `GET grants/{id}` | read | grants; `state` is `status` with expiry applied |
| `POST grants/{id}/approve` | operator | `{"scope":"session"}` or `{"scope":"duration","duration_ms":N}` (or `"duration":"30m"`) |
| `POST grants/{id}/deny`, `POST grants/{id}/revoke` | operator | the grant |
| `GET policy` | read | `{"held": why the last reload was not applied or null, "change": {"id","status","opened_ms","diff":[...]} or null}` |
| `POST policy/{id}/approve`, `POST policy/{id}/reject` | operator | the state after the decision |
| `GET rules`, `GET usage`, `GET plugins`, `GET dials`, `GET evals` | read | |
| `POST dials/{name}` | operator | `{"value":"<setting>"}`; the dial as in force, plus `requested`, `applied`, `policy_change` |
| `GET config` | read | `{"profile","chain":[parent first],"read_only":why or null,"plugins":[...],"config":[{"plugin","key","value","kind","source","console_may_change","why"}],"missing"}`; a secret-like key's `value` is `set` |
| `POST config/{plugin}/{key}` | operator | `{"value":"<new value>"}`; the entry as in force, plus `requested`, `applied`, `policy_change` |
| `GET whoami` | read | `{"class":"local"\|"tailnet","login":..,"node":..,"operator":bool}` |
| `GET /healthz` | none (Host still checked) | `{"ok":true}` |
| `GET apps` | read | `{"apps":[{"plugin","pages":[{"path","label","order","href"}],"links":[{"url","label"}],"actions":[{"name","operator","confirm"}]}]}` |
| `GET apps/{plugin}/view?path=` | read | `{"plugin","path","view","audit_seq"}`: the `page` action's view as the plugin sent it |
| `POST apps/{plugin}/actions/{action}` | operator | a JSON object of arguments (typed); `"_confirmed": true` for an action with `confirm` (else 409 with `confirm`); `{"ok":true,"reply":<view or redirect>,"audit_seq"}` |

## App pages (RFC 0003)

An `app` plugin adds pages as data. `GET /x/{plugin}/{path}` invokes its `page` action with
`{"path", "query", "caller": {"class", "login"}}` and renders the view it returns
(`proto/schema/view.schema.json`, `src/view.rs`): every string is escaped, links are http(s) (with
`rel="noopener noreferrer"`) or a console path, anything else is inert text, and a block the console
does not know is "unsupported block" and logged on stderr. No plugin HTML, CSS or script is ever
served, and the CSP stays `default-src 'none'`. `refresh_s` is a meta refresh clamped to 5..3600 s.

Forms and buttons post to `POST /x/{plugin}/a/{action}` (`src/routes/app_actions.rs`): the operator
session as for any write (else 403), an action the plugin declared `operator = true` (else 403), no
`operator` field (400). An action with `confirm` first answers with a confirmation page whose button
posts again with `_confirmed=1`. The backend (`ConsoleData::invoke_app`) runs the action as an
operator post: `rita console` sends it to the daemon with the operator token, the daemon checks it
and the engine adds `{"operator": {"login": ...}}` and records `posted_by: operator` on the audit
row. The reply is a view, shown in place, or `{"redirect": "<console path>", "notice"}`, a 303 with
the notice shown once; a redirect off the console is 502.

## Data

Everything shown or changed goes through `data::ConsoleData`, so this crate does not depend on the
core. Two implementations exist:

- `rita console` (`crates/cli/src/commands/console.rs`) backs it with this instance's store and
  the engine's `inspect` report. A decision is one compare-and-set on the grant's status
  (`Store::grant_decide`), a signed receipt for approvals, and an audit row (`grant_approved`,
  `grant_denied`, `grant_revoked`); if the audit row cannot be written the decision is undone.
- `data::MemoryData` is in memory, for this crate's tests and `rita-console --demo` (which includes a
  demo `app` plugin, `demo-sessions`, with a Sessions page whose actions run nothing).

What `rita console` shows from real data, and what it cannot yet:

| Page | Real | Not there yet |
| --- | --- | --- |
| Activity | Every audit row: session, event, tool, decision, rule, layer, plugin, grant, reason; device and repository per session, from the session tracker (`crates/cli/src/sessions.rs`) | Rows with no session (policy, a grant decided without one) have no device or repository |
| Grants | The grant store; approve, deny, revoke | "Requested" always reads "this session": the core opens an ask with no requested scope, and nothing upstream (rule, approval mode, hook input) names a duration. Filling it needs core lines |
| Rules | Every rule in force with layer, hash, grant and source, from `inspect` | Drift between devices and conflicts: there is one device |
| Usage | Meter rows by day, plugin, model, purpose; plugin calls, wall time, timeouts, errors | CPU and memory read "not measured" |
| Plugins | Loaded and switched-off plugins, kinds, tier, switch, capabilities, health from measured errors | Context tokens: declared only; measured reads "not measured" |
| Dials | The profile's `[dials]` values. A move is audited (`dial_requested`), saved to the active profile's own `profile.toml` (one line changed, checked by parsing it back), and judged by the engine (the daemon's, or this process's): lowering `budget_*` applies at once; any other change waits as the pending policy change. A profile that no longer loads is put back | Lists and tables are not moved here; a profile that ships with rita is not edited (copy it to the config directory first) |
| Config | Each `[config.<plugin>]` value in force, from the engine's `inspect` report (`profile.config`), with the profile of the chain whose own file sets it (read from each file of the chain). An edit is audited (`config_requested`, its own decision so the record tells a config edit from a dial move), one line of the active profile's `profile.toml` is changed (checked by parsing it back), and the engine judges it as it judges a dial move: a new key applies at once; a replaced value waits as the pending policy change. A profile that no longer loads is put back | Lists and tables, and removing a key, are done in the file. A new key's type is read from its text (true/false, a number, else text). The core counts any new key as tightening, so a plugin whose new key widens what it allows is not held (as for an edit in the file). A daemon older than the binary reports no config: the page says so |
| Evals | Scenario scores a plugin ships (`<plugin>/evalrig/baseline.json`), the learn gate's decisions (`state/plugins/*/decisions.jsonl`), and `review.run`, `gate.evaluate`, `scout.eval` runs from the audit record | Live rig scores, review verdicts and variant comparison: nothing stores them |

## Add a route

Add `src/routes/<name>.rs` exporting `pub fn route(c: &Ctx) -> Option<Reply>`; `build.rs` registers
it. A route that changes anything calls `c.operator()?` first.

## Run

With `[console] enabled = true` in config.toml the daemon serves the console from `rita up` to
`rita down` (`crates/cli/src/console_host.rs` reads the table; see `docs/guide/deploying.md`), and
`rita status` shows its URL or why it is not running.

```sh
rita console                                   # in the foreground: [console] settings, flags override them
rita console link                              # a one-time sign-in link (operator terminal only)
cargo run -p rita-console -- --demo            # the same pages over synthetic data, without the core
```

## Test

```sh
cargo test -j2 -p rita-console                 # tests against the library and rita-console
tests/e2e/run.py console control-plane         # the phase-2 gate through the real rita binary
tests/e2e/run.py console-config                 # a config edit: a new key applies, a replaced value waits
```

Covered: bind matrix, Host and Origin, token required for writes, whois allowlist against the stub
`tests/e2e/fixtures/tailscale-stub/tailscale`, grant approve/deny/revoke/expiry/cap, dial limits, config limits (type kept, secret-like keys masked, parent's
values and shipped profiles read-only), every page rendering, and one-time links (once, expiry, forged record, tailnet binding: `tests/link.rs`). One test uses `unshare -n` and `python3` for a real socket on a tailnet-range
address and prints `tailnet-bind: SKIPPED` when they are missing.

## Not done

- App pages: posted fields reach the plugin as strings (the console keeps no form state); no file
  upload field; `no-console-write` does not name the `/x/.../a/...` routes (the token and the session
  cookie, which every write needs, are named already).
- No device-token routes for a fleet (`POST /api/v1/events`, opening a pending grant remotely):
  there is no remote store to serve.
- Evals shows no live scores and no variant comparison: nothing on an instance stores them. No channel or
  notifier announcement of a decision; the audit row is the record.
- Not run against a real Tailscale.
