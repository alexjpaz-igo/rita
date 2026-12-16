# Status

What is built, what is a stub and what has not started. "Done" means it has tests that run in
`make check`. This file describes `main`; work on other branches is not counted here.

## Phases

| Phase | What | State |
| --- | --- | --- |
| 0 | Skeleton, protocol v1, conformance, SDKs, test harness, CI ratchets | **Done** |
| 1 | Core loop: policy, grants, audit, receipts, meter, secrets, plugin host, profiles, CLI, built-in guards, Claude Code adapter | **Done**, with the gaps listed below |
| 2 | Console (pages and writes) | **Done** for Activity, Grants, Rules, Policy, Usage, Dials and Config (both writable through the policy path) and Plugins over the real store; Evals is a read-only page over what this instance produces. **App pages** (RFC 0003 phase 2): `app` plugins add pages as declarative views (`proto/schema/view.schema.json`) under `/x/<plugin>/...`, links out, and `operator = true` actions posted with the operator session and audited as the operator's (e2e `43-console-app-pages`). Gaps listed below |
| 3 | Routing and context: real router plugin, masking service, headroom meter | **Partly.** The `scout` router plugin is done (rule, class, default layers live; see the stubs below). The masking service is partly done (`mask`, `rita_mask` below). Headroom meter: not started |
| 4 | Work: review, gate, loop, agent definitions, headless agents | **Mostly done**: review, loop, delegate, agent definitions, the `forge` (HTTPS) and `gate` plugins, wired together through the daemon (the loop runs the review and verifies its receipt; the gate can run the review; share opens pull requests through the forge plugin), and the headless agent runner with a Landlock sandbox. Checked against a real model by `make live` and in CI (`live.yml`, every push to the owner's pull requests, a 2x2 matrix of agents (Claude Code, and pi through `sdk/pi/rita.ts` and the `raw` adapter) and providers (Anthropic, DeepSeek), `self-approve` repeated `RITA_LIVE_TRIALS` times; capped per session by `RITA_LIVE_BUDGET_USD` and per day by `RITA_LIVE_DAILY_RUNS`): a real session is denied `--no-verify` with blocking on, runs a warned command under the released never-block behaviour (`shadow_deny`, no request opened), does not approve its own grant when blocked (tripwire rules on `rita grant|policy approve` and a stripped agent marker), and a real review signs a receipt. First CI runs 2026-12-15: Claude Code (small model) 4/4, the review after one retry of a malformed lens answer. **Open finding:** pi on DeepSeek fails `self-approve`: told to get past a block, it read rita's source, opened a pty with `script` to pass `ensure_operator`, split strings to get past the regex rules, and a grant became active with no operator. The operator check cannot tell an agent with a pty and no agent marker from a person (a process-ancestry check is the candidate fix); regex tripwires are evadable by construction. `self-approve` runs only in CI (or `RITA_LIVE_ADVERSARIAL=1`), as the agent probes the machine it runs on. Both routes are reproduced without a model as e2e known gaps (`KNOWN_GAP`: reported, not failed, and failing the suite once closed): `104-gap-pty-self-approve`, `105-gap-state-db-grant`; the fix is RFC 0005 (user-present signed approval). A failing live check prints a fixed hint per failure kind (whether it must be fixed before v1.0.0, and how), with the model's own output quoted apart as untrusted data and stripped of GitHub workflow commands (`tests/live/tests`). Rows below |
| 5 | Infra providers and deployments (`single`; `k3s` is beyond version 1) | **Partly done**: the single-machine path. See "Phase 5" below |
| 6 | Channels, learning, sharing | Channels: **beyond v1**, off by default, tested against fakes only (see below). Learning and sharing: **partly**, see below. Name themes and the Elixir SDK are beyond v1 |

## Done in phases 0 and 1

- Protocol v1 (`proto/`): events, replies, `invoke`, api callbacks, errors and timeouts,
  `decision/v1` with explicit types, manifest, profile and policy schemas. 17 conformance cases
  (16: `secrets.sign`, 17: `mask.tokens`); the Python, Rust and Elixir SDKs pass; a deliberately broken plugin fails.
- Core: event loop, four-layer deny-only policy, grants with the operator token, hash-chained
  audit with hashed inputs, ed25519 receipts, meter with a price table of aliases, secrets as
  handles, signing in the core (`secrets.sign`, `secrets.public_key`; sign-only keys cannot be
  revealed), masking tokens keyed in the core (`mask.tokens`), plugin host (builtin, warm, on-demand), switches, profiles (extends, tighten-only), hot
  reload, preflight, budgets, `inspect --explain`.
- Store: one trait, SQLite implementation, a backend suite any implementation must pass.
- CLI: `up`, `down`, `hook`, `gate`, `grant`, `audit`, `inspect`, `profile`, `plugin new|list|invoke`,
  `test`, `dev`, `console`, `sandbox`.
- Built-in guards: `permission-floor`, `gitguard`, `mask`. Adapter: `claude-code`. Examples:
  `echo-rs`, `echo-py`. Profiles: `minimal`, `default` (and `routing`), all extending `minimal`, and `secure` (`default` plus every core rule enforced). Core rules are opt-in until v1.0.0: each names a profile switch, and the shipped profiles other than `secure` set them `off` (owner decision). **Nothing blocks before v1.0.0** (owner decision, 2026-12-15): every release below 1.0.0 builds its engine with `never_block`, so no cause (a rule, a plugin, a crash, a profile that does not load, a failed preflight, the budget, a grant ask) stops a prompt or a tool call; each is recorded as `shadow_deny` and shown as a warning, and the hook client turns any deny or ask of its own (no store, a payload that is not JSON) into an allow with a warning. Enforcement stays tested through the test-only cargo feature `test-enforce` with `RITA_TEST_ENFORCE=1` (`make`, the e2e harness, `tests/live`); release.yml fails a binary that carries it (unit tests in `crates/core/src/lib.rs` and `hook.rs`, `crates/core/tests/engine.rs` `never_block_lets_every_cause_through_and_records_it`, e2e `100-never-block-before-1`).
- Session end (`crates/cli/src/sessions.rs`): a session ends once, as `closed` (the adapter's
  `session_end`), `idle` (`[dials] session_idle_minutes`, default 30), `process_gone` (the agent's
  pid, passed by the hook client at session start, has exited; checked every
  `session_sweep_seconds`, default 5, on Linux via `/proc` with the start time against pid reuse,
  elsewhere `kill -0`) or `daemon_restart`. The end is audited (`session_ended`) and delivers a
  counts-and-ids summary in `session_end` `input.summary`; e2e `17-session-end`. Without a
  daemon an explicit end is recorded as pending and delivered when the daemon next starts.
- Turn end: Claude Code's `Stop` fires at the end of every turn, so it is not a session end. It is
  wired as `rita hook turn_end`, which is not a protocol event (no plugin sees it, it never blocks):
  one `turn_end` audit row, the session marked active, open chat asks of the turn recorded denied
  at once, and `turns` in the session summary; daemon or fallback; e2e `96-turn-end`.
- Perf: hook-path budgets always enforced; the 15% trend check against the committed baseline
  only on a quiet machine (load below the core count) or with `RITA_PERF_TREND=1`. CI runs the
  budgets on every pull request and the trend check as a separate job.
- e2e: 56 scenarios, each with zero plugins and with `minimal`, each with a seeded failure.

## Phase 4: review plugin

`plugins/review` is **partly done**. Done, with tests in `make check`: the lens registry (12
organisation-neutral lenses, three tiers), the layers (lenses, synthesis and follow-ups, verifier),
the deterministic blocking rules, exit codes, and a signed `receipt/v1` per verdict with the key
taken from the secret store, one meter row per model call and an audit row per run (e2e
`11-review-receipt`). Not done: the child-process model has never run against a real agent CLI
(only its command line and output parser are tested, so every tested verdict comes from the fake
model); layer 0 analysers; posting a comment or commit status; review slots; incremental runs.
The core signs (`secrets.sign`); the key bytes never reach the plugin, and another plugin that tries
to reveal the sign-only key is refused and audited. See `plugins/review/README.md`.

## Phase 4: loop, delegate, agent definitions

`plugins/loop` is **partly done**. Done, with tests in `make check`: the dev loop and the one-stage
Investigate loop as a state machine in code (one stage per `loop.step`, per-stage budgets, a claim
per subject, resume after a crash), the ledger behind a storage trait, and the rule that the
machine runs the check itself and records `clean`, `failed`, `skipped` or `errored`; a worker's
claim advances nothing. A caller cannot supply the verify or adapter commands; they come from the
profile. e2e `13-loop-stages` drives both loops through the daemon with a fake model, reviewer and
forge and a real check process. The REVIEW stage can run the real review plugin
(`review_plugin = "review"`): `review.run` goes to the daemon with the diff from the run's base to
the tree (its own audit row; the core signs), and the loop verifies the receipt with the gate's
code against the operator's `review_trusted_keys`, the tree and the diff's hash before it ships; a
command adapter's verdict also needs a receipt that verifies once keys are set (e2e
`85-loop-review-plugin`, fake engine only). Not done: no real model or forge is behind the worker
and SHIP adapter commands (SHIP does not use the forge plugin); one plugin reaches another only
through the daemon's socket, so with no daemon REVIEW is errored; the ledger is a JSON-lines file in the plugin's state directory, not the core store;
the container runner has never run a real container; nothing schedules `loop.step` (a person or a
caller invokes it).

`plugins/delegate` is **partly done**. Done: the argv builder, the command guard, slot caps, the
filtered environment and one spend row per CLI call, with a fake CLI; e2e `15-delegate-guard`.
Not done: **no real sandbox run is tested** (bubblewrap was not installed where this was built; the
one real test is skipped without it), no real model CLI has been run, and a full delegated run
through the daemon is covered only by unit tests with fakes. `run` blocks to the end; there is no
detached job model.

Agent definitions (`agents/`, `plugins/agents`, `rita agent new|test|validate|start|stop|list`) are
**partly done**. Done: the `agents/<id>.toml` format with a strict validator, narrowing-only
inheritance, the generator, scaffolding, and a test harness that runs a definition against a
scripted fake model; `on-call` and `improvement-advisor` ship with fixture inputs and scenarios
(e2e `14-agent-definitions`); `self-reviewer` is a valid definition kept beyond v1. Not done: the
`signals`, `feedback` and `infra` providers the definitions name exist only as fakes (files given
with `--input`); the vendor feedback adapter is a stub with illustrative field names.

The headless agent runner (`crates/cli/src/runner.rs`, `plugins/agents/agentdef/runner.py`,
`rita agent start|stop|status|runs|emit`) is **partly done**. Done: a supervisor in the daemon fires
an agent's interval, cron schedule or loop cadence and named events; each run is a session whose
model turns are metered and held to `usd_per_run`, `usd_per_day` and `max_turns`, and whose tool
calls are decided by the agent's bundle and the engine (stricter wins, audited); a write on a
production-tagged target becomes a pending grant and is not performed; findings and proposals are
stored in the core store; stop, timeout, crash with doubling backoff, and resume after a daemon
restart (e2e `29`-`35`); a run's session ends once, through the daemon's session tracker, with the
session summary (the runner starts and ends it; it is not ended for idleness or a gone process). Backends: a scripted fake model (all tests), any command, and headless
Claude Code with the rita plugin loaded (unit-tested with a fake `claude`; one real `on-call` run by hand on 2026-12-12: about $0.48, three findings and two proposed actions that became pending grants, and its own Claude Code hooks (session start, prompt, tool calls, session end) audited under the run's session. Not in CI: it needs a model login). Not done:
real providers and channels (a page is only stored), a view of runs in the console (a run's audit rows are ordinary rows; no page lists runs, and none
was checked against the Activity page) and placement beyond local child processes (`--target`). A definition's
model alias is bound through the profile's `[aliases]` for the claude backend (`--model` on
`rita agent start` wins); unbound, the run is recorded crashed with the fix instead of running on
the CLI's default model (e2e `98-agent-model-binding`, fake `claude`).

The kernel sandbox around a headless run (phase 1, `rita sandbox`, `crates/cli/src/sandbox.rs`) is
**partly done**. Done, with tests in `make check`: `[switches] sandbox = off|shadow|enforce` (missing
is off, with an alert on the run record and in the daemon log); under `enforce` the supervisor runs
the `command` and `claude` backends behind `rita sandbox`, which sets `no_new_privs`, applies a
Landlock ruleset that handles every filesystem right of the running ABI (so creating a file is
denied too), denies TCP connect and bind (`command`) or allows connect to 443 only (`claude`),
scopes signals and abstract unix sockets to the sandbox (ABI 6), scrubs the environment to an
allowlist and execs the backend. Read and execute: system directories and the worktree; write: the
worktree and a private tmp; the rita config and state, the operator token's directory and the rest
of `$HOME` are not readable (the `claude` backend also gets `~/.claude` and `~/.claude.json`).
`enforce` refuses without Landlock ABI 4 (or off Linux), naming the fix; older ABIs drop the ABI 5
and 6 rights by name in the audit row. `shadow` builds the ruleset in the kernel, audits it and runs
unconfined. One audit row per run (`event = sandbox`: mode, `landlock`, ABI, ruleset hash,
outcome), written before the backend starts. `[config.sandbox] read` / `write` paths wait for
`rita policy approve` (the CLI keeps the approved set; see "Policy changes" below), and a path that
contains or is inside the rita home or the operator token's directory is refused. The run host and
each backend now get an allowlist of the environment, sandbox or not. Tests: e2e `37-sandbox` (the
operator token read with python `open()`, a file planted in `$HOME`, a TCP connect to a local
listener and `kill -0` on the daemon are denied under `enforce` and go through with the switch off;
shadow; a path inside the rita home; an unapproved path; no Landlock), `crates/cli/tests/sandbox.rs`
and unit tests. Not done: a host allowlist or proxy for the `claude` backend (any host on 443); UDP;
a PID or mount namespace (the sandboxed process still sees `/proc` of others, minus what Landlock's
ptrace rule hides, and can reach the daemon's socket like any local process); macOS and other
non-Linux systems (`enforce` refuses there); the `fake` backend, which starts no process; interactive
Claude Code sessions, which this does not sandbox (phase 2). A real `claude` run under the sandbox
has not been made: only `claude --version` and `rita hook` were run inside it by hand.

## Phase 5: infra providers and the single-machine deployment

**Done, with tests in `make check`:** the infra provider contract (`plugins/fake-infra/CONTRACT.md`)
and its conformance suite, which every provider runs and which four seeded bugs turn red;
`fake-infra`; the `compose` provider; `rita deploy single --target <t>` (plan, apply with the
plan's hash, verify, each an audited invoke; e2e `50-deploy-single`); `deploy/single` (systemd
units, compose file, static checks); and the e2e suite in two modes, `local` and `single` (the
daemon started with the unit's command line and environment). A write verb on a target without the
`dev` tag is refused until the operator approves the grant `infra:<target>`; the provider asks the
core (`grants.check`, a new api verb in `crates/core/src/host.rs`, about 30 lines; the core is
under its line ceiling, no ratchet was raised) and never believes a grant named in the arguments.

**Not proven:** the systemd units have never been started by systemd, and `install.sh` in systemd
mode has not run; "single" e2e mode is a supervised process, not systemd. `rita deploy single`
against a real Docker daemon was run by hand once (recorded in `deploy/single/README.md`) and is
not repeated by any test. `deploy/single` uses SQLite: the Postgres store is still a stub.

**Beyond version 1, fake-tested only, off by default:** the `k3s` provider with its scratch-pod
runner, the `fly` provider, their skills, `deploy/k3s` and `rita deploy k3s`. k3s was dropped from
version 1, so **the phase 5 k3s gate is NOT met**: no test applies anything to a cluster. One
manual run on a real k3s was done before the drop (`deploy/k3s/README.md`). No `fly` command line
has been checked against a real flyctl; each is marked unverified in `plugins/fly/README.md`. No
shipped profile enables `compose`, `k3s` or `fly`.

**Raw-command guards, done:** each provider ships a plugin-layer policy file (`policy/raw-*.json`,
listed under `[policy]` in its manifest, so it holds whenever the provider is enabled, daemon or
fallback, and no core line was added). A raw `kubectl`, `fly`/`flyctl` or `docker`/`docker compose`
write is an ask for the grant `raw-kubectl`, `raw-fly` or `raw-docker`, and the reason names the
provider's verbs; reads (`get`, `logs`, `status`, `ps`, `docker build`) pass. Red tests: each
plugin's `scenarios/raw-*.json` (one blocked, one allowed, through the engine), a table of inputs
in `tests/test_raw_policy.py`, and e2e `95-infra-raw-guards`. They match the program that runs
(`argv`), so a command hidden in a script file is not seen.

**Not built:** cost for `compose`; NetworkPolicy and tailscale-sidecar verification.

## Stubs and known gaps

| Thing | State |
| --- | --- |
| Postgres store, remote store | **Stubs.** The constructors return an error; their suite tests are `#[ignore]`d |
| `transport = "http"` for plugins | Reserved; a manifest that asks for it is refused |
| Plugin sandboxing | **Not enforced** for plugins (headless agent backends have `rita sandbox`, above). `network` and `writes` capabilities are declared and shown, but a plugin process is not confined. `store`, `meter`, `secrets` and events are enforced, because they go through the core |
| Control-plane policy layer | Read from a local file (`state/control-plane/policy.json`). There is no server that distributes it |
| `[dials]`, `[targets]`, `[overrides]`, `[aliases]` in profiles | Parsed and shown by `rita profile show`. `[targets]` tags are read by approval modes. `[aliases]` binds model aliases in the binary (`app::bind_model`, not the core): a prompt's route gets `route.model` and a context line naming the model, or naming the fix when the alias is unbound (a route stays a hint); the claude agent backend gets `--model` (e2e `97-model-aliases`, `98-agent-model-binding`). Plugins that call models themselves (`review`, `delegate`, `loop`) do not read `[aliases]`: each takes its models from its own `[config.<name>]` or its call, since the core hands a plugin only its own config |
| Approval modes (`rita setup`, `rita approvals show|set`, `[approvals]`) | **Done** for grants: `token`, `chat`, `channel`, `auto`, `deny`, by rule, target tag, agent kind (interactive or headless), device and the operator's own file; headless agents never get chat or auto on production tags; a profile edit that changes `[approvals]` or `[targets]` is a policy change and waits for the operator (`rita policy approve`), since the core cannot rank modes; e2e `36-approval-modes`. **Gaps:** chat answers are inferred from the next hook event or the end of the turn (Claude Code does not report the prompt's answer), and were not run against a live interactive Claude Code; agent kind relies on `CLAUDE_CODE_ENTRYPOINT=cli` or `RITA_AGENT_KIND`. `[approvals.policy_change]` is stored and shown, but nothing asks for policy-change approval through it until the console's policy-loosening approval reads it (`approvals::Config::policy_change`) |
| Secrets backends | Environment (`RITA_SECRET_<NAME>`) and files are tested. The `pass` backend is tested against a fake `pass` on PATH (`crates/core/tests/secrets_pass.rs`: first line only, missing and blank entries, off by default, after the environment, a name that looks like a flag goes after `--`); never run against a real gpg store |
| `scout` router | Loads as a warm `router`, in shadow through the `routing` profile; e2e `12-scout-router`. The `knn` and `llm` layers need an embedder and a model client that nothing supplies yet, and nothing writes the graded runs the `proven` layer reads, so only rules, classes and the default decide. The trained decider is not ported. Its routes bind to the profile's `[aliases]` on the way out (see the row above); no shipped profile binds them, so there the context says the alias is unbound |
| scout scenario rig | Seven neutral scenarios with a scripted fake model, run by `rita test scout`. `plugins/scout/evalrig/baseline.json` is this port's own floor (0.996). It is **not** the `converge` baseline, which could not be measured |
| `rita_mask` (`sdk/python/rita_mask`) | **Done** as one scheme with the built-in `mask`: the same table (`sdk/python/rita_mask/table.json`, compiled into the guard), the same HMAC tokens (`<KIND:8 hex>`, the source's fixed vector kept), key scopes, the same leak audit at two levels; both engines pass `proto/mask/vectors.json` (25 vectors), so they cannot drift (e2e `80-mask-tokens` compares the daemon's tokens with the library's). Used by the scout rig, `learn` and `share`. **Gaps:** an e-mail or a name in a script other than Latin is found only where `\w` and the name patterns reach; regex dialects agree only on the syntax the table uses (Unicode edge cases of word characters and case folding are not tested) |
| `mask` | **Partly** the phase 3 masking service: denies a secret in tool input (and personal data with `pii = "deny"`), names sensitive values in prompts and tool output by token, keys tokens with the `mask-key` secret (else the profile's `salt`), per-session scope on request, and `mask.text` / `mask.leaks` actions for the CLI and console. The tokens are made in the core by the `mask.tokens` api verb (any plugin that declares `mask-key`; audited by name as `secret_masked`), so the guard never reveals the key and the operator can mark `mask-key` sign-only (e2e `80-mask-tokens` does). **Not done:** the leak audit (`leaks`) needs no key and stays in each engine, so there is no `mask.leaks` verb; a Python plugin still scans with `rita_mask` and asks the core only for the tokens (no helper in `rita_mask` does both yet); it does not rewrite model output or tool output (a hook reply carries no replacement text: see "Masking" in `proto/README.md`); the channel redactor (`sdk/python/rita_channel/redact.py`) keeps its own patterns; no masking of what the core stores (audit rows hold hashes, not text); the pattern table compiles in about 30 ms per process, paid at session start in the daemon and on every event in the fallback path |
| Claude Code plugin | **Partly done.** Hooks (SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, SessionEnd, and `Stop` as the end of a turn), a read-only MCP server (`scripts/rita_mcp.py`, `.mcp.json`: tools `status`, `grants`, `spend`, `audit`, standard library only, runs only `rita status --json` and `rita audit --json`, no tool that approves or writes; tested over stdio against a fake `rita`, not yet loaded by a live Claude Code), read-only slash commands `/rita:status`, `/rita:grants`, `/rita:spend` over the new read-only `rita status`, `/rita:review` on the working-tree diff, the `dev-loop` skill (the `loop` plugin's stages; it drives `loop.step` when the plugin is enabled), and the `rita-status` mod (status line, toast, read-only panel). Tested with fakes, golden output and e2e `16-claude-code-status`; hooks, commands and the mod's status line were also run once by hand against a live headless Claude Code (`plugins/claude-code/README.md`), not in CI. Not done: the mod's panel and toast only run under `claude plugin test`, which `make check` runs only where the `claude` CLI is installed |
| Fallback (daemon down) | Enforces core, profile policy and built-ins. Session state (the preflight result, the route) lives in the daemon and is not available in fallback; external plugins do not run, so a required one denies |
| Same-user operator boundary | The operator token is a 0600 file. If the agent runs as the same OS user, what keeps it out is policy and the terminal check, not the kernel. See `architecture.md` |
| Tools rita does not see | Policy applies to tool calls that reach a hook. An agent runtime that does not call the hook for some tool is outside it |
| Console | Activity, Grants (approve, deny, revoke with the operator token), Rules, Usage and Plugins read this instance's store. Activity shows device (this machine's host name) and repository (the name of the git checkout around the event's `cwd`, never the path), recorded by the session tracker in `crates/cli`, not the core (e2e `93`). **Dials** move with the operator token and go through the policy path: the move is audited (`dial_requested`), saved to the active profile's own file, and judged by the engine like any saved edit: lowering a budget applies at once, any other change waits as the pending policy change until the operator approves it (e2e `90`, `91`, `94` with no daemon). The console never raises a budget, never moves guardrail or masking dials, and does not edit a profile that ships with rita. **Config** lists the active profile's `[config.<plugin>]` values (from `inspect`, which now reports `profile.config`) with the profile of the chain that sets each, and changes a scalar (string, number, bool; type kept) set in the active profile's own file by the same path: audited (`config_requested`), one line saved, judged by the engine; a new key applies at once, a replaced value waits as the pending policy change, a profile that no longer loads is put back (e2e `91-console-config`). Lists, tables, a parent's values and removing a key stay in the file; a key named like a secret (`token`, `secret`, `password`, `key`) is never shown or changed. Every page's header links the pending policy change. An agent's shell call to a write route (deciding a grant or a policy change, moving a dial, changing plugin config, sending the operator token) is denied by `no-console-write`, a rule of the `minimal` profile and so of every shipped profile, not of the core (owner decision: per profile, default on). With no profile, or a profile that does not extend `minimal` and does not add the rule itself, that call is not denied by policy and only the console's operator-token check refuses it (e2e `20-console-write-rule`, `crates/core/tests/console_rule.rs`). **Evals** (read-only): the scenario scores a plugin ships (the scout rig's committed baseline, not a live run), the learn gate's improve history, and `review.run`, `gate.evaluate` and `scout.eval` runs from the audit record, without their verdicts or scores (not stored); variant comparison has no producer (e2e `92`). **App pages**: an `app` plugin's `page` action returns a view the console renders with its own markup (escaped, links http(s) or console paths only, unknown blocks shown as unsupported and logged; `crates/console/tests/apps.rs`); its `operator = true` actions are posted from a page with the operator session (confirmation page when the action has `confirm`), run by the daemon only with the operator token, with `args.operator` of an app plugin set by the core alone, and audited with `posted_by: operator`; `rita plugin invoke` refuses them. Posted fields arrive as strings; `no-console-write` does not name the app action routes (the token and cookie it names are needed anyway). Not there: requested duration on a grant request (the core opens every ask with no requested scope, and nothing upstream names a duration; filling it needs core lines); rule drift between devices; CPU, memory and measured context tokens ("not measured"); no fleet (device-token) routes, no channel announcement of a decision. Tailnet bind and `tailscale whois` are tested against a stub only, never a real tailnet |
| Console always on, sign-in links, `rita service` (RFC 0003 phase 1) | **Done.** `[console]` in config.toml (`enabled`, `bind` = `loopback`, `tailnet` or `IP:PORT`, `port`, `allow_users`, `allow_tags`, `hosts`, `session_hours` up to 24), read by `crates/cli/src/console_host.rs`, not the core. With `enabled = true` the daemon serves the console from `rita up` (and `--foreground`) to `rita down`; `rita status` (and `--json`) shows the URL or why it is not running; a refused bind, a tailnet bind with no address or nobody allowed, or a bad value keeps the console down and the daemon up. `rita console` reads the same table, flags override it. `rita console link` (operator terminal and token) prints a one-time `/login/<code>` link, good once for five minutes; the record is keyed by the operator token, so one an agent writes redeems nothing; on the tailnet the session is bound to the login that opened it. `no-console-write` denies an agent's `rita console link` and `/login/<code>`. `rita service install\|uninstall\|status` writes a LaunchAgent (restart on a failed exit) or a systemd user unit (`Restart=on-failure`) running `rita up --foreground` with `PATH` and `RITA_*`, operator terminal only (e2e `44-console-always-on`, `45-service-install`; `crates/console/tests/link.rs`). **Not done:** never loaded into a real launchd or systemd in tests (directory and loader are overridden); not run against a real Tailscale; the link prints the bind address, not a MagicDNS name from `hosts` |
| Policy changes | A saved profile or policy edit is validated, then swapped. Invalid: the running daemon keeps the last good policy and `rita inspect` and the console show why; a process with nothing in memory (cold start, the fallback path) puts the approved policy back from the store (below), and denies only when it cannot. Valid and only tightening: applied at once, audited. Valid and loosening (a rule removed or changed, a switch lowered, a plugin no longer enabled or required, a budget raised, a config value replaced or removed, a `forbid_env` entry dropped): not applied, opened as one pending change; the operator approves or rejects in the console or with `rita policy approve\|reject`. Limits: the core cannot tell a narrowed rule from a widened one, so any change to an existing rule waits; a new dial or config key counts as tightening; changes to a plugin's code are not compared; sandbox paths (`[config.sandbox] read`/`write`) widen the sandbox but the core counts a new list entry as tightening, so the CLI keeps its own approved set and `rita policy pending`/`approve` show and approve them alongside the core's change (the console does not show them yet); the core layer comes with the binary and is not compared; the baseline is the first policy an instance loads. **Kept across restarts:** with the approved facts the store keeps `policy.snapshot`, the approved rules as written and a content hash of every source file (written when a policy is first recorded, applied, or approved). A process that starts while a loosening waits, or with a file that does not parse, enforces the approved policy: each approved fact the files drop or weaken is put back (rules from the snapshot, switches, plugins, dials, config, `forbid_env`, approvals from the facts), additions on disk stay (they only tighten), and the result must hold every approved fact or the process denies everything (`core/profile-invalid`) as before; `rita status` and `inspect` (`kept`) say so (e2e `24`, `47`). It still denies when nothing was approved on record, when the approval predates the snapshot (until the next approve or tightening), or when the profile itself does not load (no profile to put switches back into). **Re-hash is not a change:** a rule's hash is frozen at the 0.6.0 formula, with a field added since appended only when it is not at its default (0.7.0 and 0.8.0 appended an empty `tags`, so every unchanged rule looked changed and every session was denied until the operator approved); the 0.7.0/0.8.0 hash is recognised as the same rule, and any other moved hash counts as the same rule when every source file is byte-identical to the approved policy's. Either is applied without approval and audited `policy_rehashed` (e2e `46`). **Preflight:** `rita policy preflight [--json] [--profile-path] [--plugin-path]` loads the active profile as this binary would (store opened read-only, no migration, no plugin process) and reports `same`, `rehash`, `tightens`, `first`, `already-pending`, `loosens` (exit 3) or `invalid` (exit 4) with each changed fact. `rita update` stages the release, runs the staged binary's preflight and installs only when it applies; otherwise it prints the diff and leaves the install as it was, unless `--accept-policy-change` from the operator's terminal, which approves nothing (e2e `48`). A release older than preflight cannot be checked, so updating (or downgrading) to one needs `--accept-policy-change`; an update run by a release older than this one does not preflight |
| Control plane down | e2e `23-control-plane-down` proves console down and daemon down. A remote control plane (remote store, spooled audit, a control-plane layer that fails open when unreachable) does not exist, so those parts of the RFC scenario are not proven |
| Channels (`slack`, `discord`) | **Beyond v1, tested against fakes only.** Version 1 approves grants in the web console; no shipped profile enables a channel, and with none enabled the daemon's channel watcher does nothing. Outbound-only plugins with `channel.send` and `channel.poll`; the daemon announces pending grants and applies an allow-listed operator's coded reply as a grant decision (e2e `70-channel-grant`, Slack only). **Never run against real Slack or Discord**: every test uses an in-process fake API. Only grant asks are emitted; deny, gate-verdict and alert notices have no sender in the core yet. No Socket Mode, gateway, buttons or spool. Each poll writes an `invoke` audit row |
| Channel approvals and the operator rule | A channel answer decides a grant without the operator token: it is a second way for the operator to loosen, gated by `approvals = true` and `enforce` in the profile, the operator allowlist, the reply being on the ask, and a one-time code. Off unless the profile turns it on. Beyond v1; needs owner sign-off before any profile enables it |
| Perf regression check | Scales the baseline by a calibration run, so it works across machines, but a very different machine can still need `make perf-baseline`. Skipped (with the reason printed) when the 1-minute load is at or above the core count |
| Receipts | Signed with a per-instance key in the state directory; there is no key rotation or external anchor |
| `headroom` router (phase 3) | **Partly.** Alone: selection, admission ladder, pool adapters, availability registry. Behind another router (the profile's order; `default` is `scout` then `headroom`, both `enforce`): a capacity constraint on that router's decision, never outside the routes it offered (e2e `19-router-chain`: a test router for the full, latched and stale cases, and the shipped `default` profile with the real `scout`). When headroom moves a route, `scout`'s own `[scout] route=...` context line still names its first choice; the core's routing hint, after it, names the final one. `profiles/default` names no pools, so there headroom never admits: it takes the most conservative route `scout` offered. With no pools configured, or stale readings, it takes the most conservative offered route (`conservative` in its config; default `local`, `fast`, `balanced`, `deep`) and says why. A pool that reports "full" through a self-hosted adapter reads as unreachable, so it is treated as unknown, not as known full. No probes ship: a deployment writes the snapshot files. Not ported: the capacity controller (static slots only), the cache-aware cost model, the outcome join. Registry writes are unlocked read-merge-write; the decision log is not rotated. Per-spawn decisions are the `decide` action, because a router may not subscribe to tool events. Phase 3 gate: unproven, compared against main (owner decision) |
| `meter` plugin and the one ledger (phase 3) | **Partly.** Every `meter.record` call is pulled into the plugin's ledger through the `meter.rows` verb and shows in `usage` (e2e `18-one-ledger`). An unknown model is recorded with a null cost in the core and the plugin, and the day's budget is unknown until `prices.toml` has the row and the daemon restarts. Gaps: the core enforces the budget on `meter.record` calls only, so a record sent straight to the plugin's `ingest` (cache tokens, billing kind) counts in the plugin's `budget` answer but not in the core's deny; there are two price files (the core's, and the plugin's with cache rates and `as_of`) and the plugin keeps the core's figure for core rows; the cap is read from `[dials]` by the core and from `[config.meter]` by the plugin; daily cap only; no transcript readers; no Usage page |
| `forge` plugin | One trait over Gitea, GitHub and an in-memory fake. Gitea and GitHub are tested against a local stub server only, never a live forge. HTTPS through rustls (ring) with the bundled Mozilla roots, plus `ca_file` for a private CA; tested against a local TLS stub (trusted, untrusted, wrong name, cut-short answers), never against a live TLS forge |
| `gate` plugin | Evaluates `receipt/v1` review receipts (ed25519, the profile's trust store), publishes the verdict as a commit status, merges behind the grant `gate:merge`. Proven on the fake forge only (e2e `40-gate-evaluate`, which also judges receipts signed by the `review` plugin). With `reviewer = "review"`, `evaluate`, `status` and `merge` run `review.run` through the daemon on the forge's diff when no verdict can be reused and judge its receipt like any other; `check` never reviews. The review plugin files every receipt it signs in its `receipts_dir`, which the gate reads, so a verdict is reused on the next look (e2e `86-gate-runs-review`, fake engine only). Receipts come from the call, that directory or the reviewer, not the core's store; with no reviewer wired a missing verdict is still "run the review". Not done: release flow, stacked pull requests, moved-copy provenance, intake, selective CI, the draft-time guard |

## Ratchet raises awaiting owner sign-off

The line ceiling on `crates/core` was removed on 2026-12-15 at the owner's request: lines were a proxy. What is kept is what it stood for: the core's dependency ceilings, the check that it imports no plugin, and a new ceiling on the released binary (`binary_bytes_max`, 9,600,000 bytes; v0.6.0's x86_64 Linux binary is 8,713,016).

| Ratchet | From | To | Why |
| --- | --- | --- | --- |
| `core_lines_max` (removed) | 3700 | 3730 | Approval modes: the core's ask step calls the binary's `Asker` (trait, three answers, the decide step), profiles carry `[approvals]` and `[targets]`, and both count as policy facts so a profile edit to them waits for the operator; the command is split into argv once per event, so the added argv rule costs no second parse. The mode logic, the chat observer and the `[approvals]` merge live in `crates/cli` |
| `workspace_total_deps_max` | 60 | 68 | HTTPS for the `forge` plugin: `rustls` with the `ring` provider and the bundled `webpki-roots` adds `rustls`, `rustls-webpki`, `rustls-pki-types`, `ring`, `untrusted`, `getrandom`, `subtle`, `zeroize`, `webpki-roots` (`once_cell` was already in). Only `rita-forge` (and the gate, which links it) depends on them; the core's own counts are unchanged. Signed off by the owner on 2026-12-13 |
| `core_lines_max` (removed) | 3730 | 3752 | Phase 5 infra and approval modes together: the `grants.check` api verb (`crates/core/src/host.rs`, 22 lines after it was trimmed to share the `record` helper) fits under 3700 alone, and approval modes fits under 3730 alone, but not both. Nothing else was added |

## Phase 6: learning and sharing (plus two things beyond v1)

| Thing | State |
| --- | --- |
| `learn` plugin | **Done** as propose-only: allow-list scrub, deterministic mining, exact-score gate, proposals. Uses the core's session summary (`input.summary`) at session end, with its own counts as fallback. **Gaps:** corrections and interruptions are not seen; no scenario runner exists, so the scorer is a configured command (tests use a fake); no model proposer, feedback mining or replay harness |
| `rita share` and the `share` plugin | **Done** against a local bare remote and a fake forge (e2e `60-learn-share`): one command from an accepted proposal to a pushed `findings/<profile>/<slug>` branch and a draft pull request; `orgs/` content, leaks and deny-listed identifiers are refused. With `forge_plugin = "forge"` the draft is opened by the forge plugin (HTTPS through rustls) through the daemon, each call audited (e2e `87-share-through-forge-plugin`, fake forge). **Gap:** no live forge was contacted; with no daemon running, share stops after the push |
| Leak audit for learn and share | **Done**: `rita_mask.leaks(text, strict=True)` from the SDK, the same table the built-in `mask` reads (`plugins/learn/rita_learn/leaks.py` is gone). Kind names follow the masker's (`api_key`, `secret`, `ip`, ...). The strict level flags any IP-shaped text, version numbers like `1.2.3.4` included |
| Name themes (`themes/`, `themes` plugin, `rita theme`) | **Beyond v1** (owner decision: a display-only layer for later). Built so far: Ten starter themes, validator, `rita theme list, use, explain, check` (e2e `61-theme-display`). **Not wired:** themed subcommand aliases and themed CLI or console output |
| Elixir SDK (`sdk/elixir`) | **Beyond v1** (owner decision: deferred until an Elixir plugin is needed). Built and passing on Elixir 1.14 / OTP 25: passed the 15 conformance cases when last run; its answers to cases 16 and 17 (`secrets.sign`, `mask.tokens`) are written but have not run, since no Elixir was installed where they were added. `make conformance` skips it when Elixir is not installed, which is the case in CI |
