# e2e: the core loop

The real `rita` binary and daemon, in a throwaway home, driven by a fake agent and a scripted fake
model. No network, no real model, no real tools. Run it with `make e2e` (or `tests/e2e/run.py`
after `make build`).

Every scenario runs twice: with **zero plugins** (`zero`) and on top of the `minimal` profile
(`minimal`). Each has a seeded failure (`red`) that must turn it red, so a scenario that cannot
fail is itself a failure.

| Scenario | What it proves |
| --- | --- |
| `01-core-loop` | A whole session is recorded, the chain verifies, inputs are stored as hashes, receipts verify |
| `02-preflight` | A production credential in the environment fails the session; a failed session cannot use tools |
| `03-prompt-route` | A router's `decision/v1` comes back on the prompt; a crashing, stalling or wrong router never blocks |
| `04-pre-tool-deny` | A dangerous call is denied with a fix, wrappers do not hide it, the alternative goes through |
| `05-grant-flow` | ask, operator approval, allow, expiry; session scope, revoke, the eight-hour cap |
| `06-audit-before-reply` | If the audit row cannot be written the call is denied; the record cannot be edited |
| `07-plugin-crash` | Required plugin crash or timeout denies; optional is no opinion; missing switch is off with an alert |
| `08-daemon-down` | The hook client enforces core, profile policy and built-ins in-process and restarts the daemon |
| `09-deny-only-layering` | A profile cannot allow, redefine or switch off what is above it; an invalid profile is never applied (a cold process enforces the approved policy, or denies when the profile itself does not load) |
| `10-operator-token` | An agent cannot approve: not by command, not by socket, not by reading the token |
| `44-console-always-on` | `[console] enabled = true`: the daemon serves the console from `rita up` to `rita down` and `rita status` shows its URL; a `rita console link` link signs in once, used again or expired it is refused; an agent cannot mint one; a refused bind (all interfaces, LAN, tailnet with no tailscale) or `session_hours = 48` keeps the console down, the daemon up, and the reason in `rita status` |
| `45-service-install` | `rita service install` writes a LaunchAgent or systemd user unit running `rita up --foreground` with `PATH` and `RITA_*` (no secrets, no agent marker), loads it with the overridden loader, `uninstall` removes it; `--dry-run` writes nothing; an agent cannot install it |
| `42-repo-tags` | A call carries the tags of its checkout's git `origin`: a rule with `"tags": ["igo-org"]` refuses `gh issue create` in an InspectionGo checkout and with `-R InspectionGo/...`, and is nothing in a HavenSandbox checkout; under warn-only it warns only where it applies |
| `43-console-app-pages` | An `app` plugin's page in the console (fixture `app-demo`): its view rendered in the navigation's Apps group; Restart asks first, then runs only when the operator posts it, and the audit row says so; the agent cannot post it, invoke it through the CLI, send an operator invoke to the daemon without the token, or forge `args.operator`; the token never reaches the plugin |
| `50-deploy-single` | `rita deploy single` goes through the `compose` provider (fake `docker`): plan, apply with the plan's hash, verify, all audited; on a `prod` machine the apply waits for the operator; a compose file that publishes a port is never brought up |
| `51-infra-verbs` | Infra verbs on `fake-infra`, `k3s` and `fly` (fake `kubectl` and `fly`) are audited; a write on a `prod` target is refused until the operator approves, a grant id forged in the arguments changes nothing; `rita deploy k3s` |
| `11-review-receipt` | `review.run` signs a blocking and a clean `receipt/v1` with a key from the secret store; runs are audited and metered; a forged receipt does not verify |
| `12-scout-router` | The scout router: a `decision/v1` audit row in shadow, the route applied in enforce, the prompt let through when the router is stalled or killed |
| `13-loop-stages` | `loop.step` runs one stage; the machine runs the check itself, a claimed success with a failing check goes back, the ledger survives a killed daemon; a model that only claims success never reaches done |
| `14-agent-definitions` | `rita agent test` passes the shipped on-call and advisor against the fake model; a drifted definition fails; an invalid one cannot start; the registry outlives the daemon |
| `15-delegate-guard` | The delegate's guard denies; a refused brief is a stored result; a caller cannot raise its own limits |
| `16-claude-code-status` | `rita status`, as an agent runs it, reports the profile, switches, a pending grant, a deny and the metered spend against the budget, writes nothing and starts no daemon; the `/rita:review` script runs the real review plugin, labels the fake model and leaves a receipt |
| `17-session-end` | A session ends exactly once as closed, idle, process gone or daemon restart; each end is audited and delivers a counts-and-ids summary with no prompt text |
| `18-one-ledger` | A model call reported to the core lands in the meter plugin's ledger and `usage`; an unpriced call and a stale feeder are over budget, never under |
| `19-router-chain` | Two active routers cannot fight: the second (headroom) only constrains the first one's route by capacity; full moves to the offered alternative, stale or missing data takes the conservative route; both answers on one audit row |
| `20-console-write-rule` | `no-console-write` is a profile rule, on by default: under `minimal` and `default` an agent's console write is denied at the profile layer and a read goes through; a profile that does not extend `minimal` (core rules only) does not deny it |
| `21-console-grant` | ask, approval in the console with the operator token, allow, audited `granted`, expiry; the agent cannot use the console's write routes (its shell call denied by `no-console-write` under `minimal`; the server refuses without the token in both modes) |
| `22-console-bind` | `rita console` on anything but loopback or this node's confirmed tailnet address is a startup error; Host and Origin are checked |
| `23-control-plane-down` | With the console and then the daemon killed, rules still deny, grants still ask, and the console catches up from the store |
| `24-policy-loosen-pending` | A saved edit that loosens is not applied: it waits with a diff, the removed rule still denies (after a restart too, with other calls allowed), a revert withdraws it |
| `25-policy-approve` | The operator applies a pending change in the console with the token or with `rita policy approve`; a rejected change stays unapplied; all audited |
| `26-policy-agent-refused` | The agent cannot approve its own edit: not by its shell tool (core `no-self-grant`; `no-console-write` under `minimal`), the command, the console or the daemon's socket |
| `27-policy-tighten` | An edit that only tightens applies at once, with no approval and no token |
| `28-policy-broken-file` | A file that does not parse or validate is never applied; the last good policy keeps enforcing and the problem is shown |
| `46-policy-rehash` | An approved policy recorded with other rule hashes (as an older release recorded it) and byte-identical files: the restarted daemon applies the re-hash, audits `policy_rehashed`, says so in `rita status`, and nothing waits. Seeded red: a file one byte different waits |
| `47-policy-restart-keeps-approved` | With a loosening waiting, the fallback path and a cold-started daemon enforce the approved policy from the store: the removed rule denies, other calls are allowed, `rita status` says so; approving applies it. Seeded red: no copy of the approved rules on record denies everything |
| `48-update-preflight` | `rita update` against a fake release (this build, from a file URL) installs when preflight finds the same policy; refuses and leaves the install as it was when the files loosen, printing the diff; an agent cannot pass `--accept-policy-change`; the operator can, and the change still waits |
| `29-agent-run-finding` | A started on-call runs on its interval under the daemon: a session, audited tool calls, metered spend, a finding from the signals file in `rita agent runs`; a profile rule denies its tool |
| `30-agent-run-prod-ask` | A restart on a production-tagged target opens one pending grant (agent layer) and is not performed; after `rita grant approve` a later run performs it |
| `31-agent-run-budget` | A turn that would pass `usd_per_run` ends the run `budget_exhausted`; no tool call after the stop; the spend is counted |
| `32-agent-run-advisor` | `rita agent emit feedback.received` runs the advisor: ranked proposals with evidence, no raw personal data in the record |
| `33-agent-run-stop` | `rita agent stop`: no further runs; a hung run in flight is ended and recorded `stopped` |
| `34-agent-run-restart` | After SIGKILL and `rita up` the schedule resumes and run numbers continue |
| `35-agent-run-crash` | A crashing model is recorded `crashed` and retried with a doubling backoff, never hot |
| `37-sandbox` | Under `[switches] sandbox = "enforce"` a `command` agent's script cannot read the operator token with python `open()`, list the rita home, plant a file in `$HOME`, connect to a local TCP listener or signal the daemon, while it reads and writes its worktree and tmp; with the switch off it can do all of that; shadow runs unconfined and audits the ruleset; an unapproved profile path is not granted until `rita policy approve`; a path inside the rita home and `enforce` without Landlock are refused. Fails loudly below Landlock ABI 4 |
| `38-default-secret-files` | Under `default`, reading a credentials file (`.env`, `.env.local`, `~/.aws/credentials`, SSH private keys, `.netrc`, `.pgpass`) is denied through the Read tool (`no-secret-file-read`) and the shell (`no-secret-file-shell`), with the fix in Claude Code's message; `.env.example`, public keys and code still read. Seeded red: `minimal` lets the same reads through |
| `41-chat-policy-and-phrase` | With `policy_change` accepting chat, a waiting change is offered once per session with a code only the person sees; `approve <code>` applies it (`chat:reply`), another session cannot. `chat_phrase on`: "I approve." approves a dev ask and a waiting policy change (`chat:phrase`), never production, never headless, never while off |
| `40-gate-evaluate` | The merge gate judges a signed review receipt and publishes the verdict as a commit status on a fake forge; stale-head, tampered and fake-engine receipts and a clean verdict below the minimum review tier are refused; receipts signed by the `review` plugin are judged; each evaluation is audited; merge asks for a grant |
| `60-learn-share` | A session reaches the learn plugin, a proposal is recorded at session end, and `rita share` alone pushes the findings branch and opens a draft pull request; organisation content and deny-listed identifiers are refused |
| `61-theme-display` | A name theme changes displayed words and one key in the operator's local file; commands, files, audit rows and protocol fields stay canonical |
| `90-console-dial-tighten` | Lowering a budget dial in the console is audited and applies at once with the operator token; without it nothing moves; under `minimal` the agent's shell cannot reach the write route (`no-console-write`); the console never raises it |
| `91-console-config` | A plugin config edit takes the dial path: a new key is audited and applies at once as a number; a replaced value waits as the pending policy change, linked from every page's header, until the operator approves it; a secret-like value is never shown; under `minimal` the agent's shell cannot reach the write route and the parent's values are read-only |
| `91-console-dial-loosen` | A dial move that loosens is audited and waits as the pending policy change; the value in force stays until the operator approves it on the Policy page |
| `92-console-evals` | The Evals page shows the scout rig's shipped scores and the learn gate's kept and rejected candidates with scores before and after; it is read-only |
| `93-console-activity-place` | Activity shows each session's device and git checkout name (never the path), for open and ended sessions |
| `94-console-dial-no-daemon` | With no daemon the console's own engine judges a dial move the same way; an undecided loosening keeps the approved value in force until approved |
| `70-channel-grant` | A grant ask reaches a (fake) Slack with a one-time code; only an allow-listed operator's coded reply on the ask records the grant |
| `80-mask-tokens` | With a `mask-key` secret, the `mask` guard denies a secret by the same token the SDK's `rita_mask` gives under that key; tool output and prompts are named by token; the `mask.text` and `mask.leaks` actions agree with the library, scope included; the core makes the tokens (`mask.tokens`), so the sign-only key is never revealed; no value or key reaches the audit record |
| `85-loop-review-plugin` | The loop's REVIEW stage runs `review.run` through the daemon, verifies the signed receipt against the operator's keys, the tree and the diff, then ships; a blocking verdict goes back with the finding; a fake-engine receipt is refused without the test-only setting |
| `86-gate-runs-review` | With a reviewer wired, `gate.evaluate` runs the review on the pull request's diff, judges and publishes it; the receipt filed in the shared receipt directory is reused on the next look; `check` never starts a review |
| `87-share-through-forge-plugin` | `rita share` opens its draft pull request through the forge plugin and the daemon (audited `forge.list_prs`, `forge.open_pr`), reuses it the second time, never merges; without the forge plugin it stops after the push |
| `95-infra-raw-guards` | With `k3s`, `fly` and `compose` enabled, a raw `kubectl`, `fly` or `docker` write asks for `raw-<cli>` and names the provider's verbs (a deny in Claude Code); reads pass; the daemon down changes nothing |
| `96-turn-end` | Claude Code's `Stop` (`rita hook turn_end`) never blocks, writes one `turn_end` row, records an open chat ask denied at the end of the turn, leaves an allowed one alone, works with the daemon down, and is counted in the session summary |
| `97-model-aliases` | A router's route is bound to the profile's `[aliases]` model (`route.model` and a context line, also in Claude Code); an unbound alias is said, with the fix |
| `98-agent-model-binding` | A headless agent's `alias:triage` becomes the claude backend's `--model`; `--model` on start wins; unbound, the run is recorded crashed with the fix and `claude` never runs |
| `99-core-opt-in` | Core rules are opt-in until v1.0.0: off with no profile (with an alert naming the switches) and under `minimal` and `default` (off out loud, no alert); the shipped `secure` profile enforces all four at the core layer, its real-path check included, and lets a repo named `rita-operator` through; `shadow` records `shadow_deny` at the core layer and allows |

## Deploy modes

`tests/e2e/run.py --deploy single` runs the same scenarios against a daemon started the way
`deploy/single/rita.service` starts it: the unit's `ExecStart` and `Environment`, as a supervised
foreground process, with `/var/lib/rita` and `/etc/rita/profiles` moved into the throwaway home. It
does not run under systemd. `make e2e` runs both `local` (the default) and `single`.

## Add a scenario

Create `scenarios/<name>/scenario.py`. Nothing else needs to change.

```python
"""One sentence: what this proves."""

def check(t, guard_on):
    t.profile('[plugins]\nenable = ["my-plugin"]\n[switches]\nmy-plugin = "enforce"\n' if guard_on else "")
    out = t.bash("something the guard stops")
    assert out["decision"] == "deny", out

def run(t):          # must pass
    check(t, True)

def red(t):          # must fail: the same checks with the guard taken away
    check(t, False)
```

`t` is `lib/harness.py:T`: `t.profile`, `t.hook` (Claude Code's hook format), `t.raw` and `t.bash`
(rita's own outcome), `t.agent(script)` (fake agent and model), `t.operator(...)` (a command from
the operator's terminal, on a real pty), `t.rita(...)` (a command with no terminal, as an agent
runs it), `t.send(...)` (a raw request on the daemon socket), `t.audit()`, `t.inspect()`,
`t.grants()`, `t.kill_daemon()`. `lib/fakeforge.py` gives a scenario a fake forge (pull requests,
statuses, comments, merges) in a file that the `forge` and `gate` plugins use with `kind = "fake"`. `lib/console.py` runs `rita console` for a scenario and talks HTTP to it. `t.profile` sets
the profile up as the operator would, so a change that loosens is approved on the way;
`t.profile(..., approve=False)` only saves the files, as an agent could (`lib/policy_change.py`). Optional module settings: `MODES = ("minimal",)` to run in one
mode, `DAEMON = False` to start with no daemon, `CORE = True` for a scenario that relies on core
rules: they are opt-in until v1.0.0, so every profile the harness writes then switches them on.

Test plugins live in `fixtures/plugins/<name>/` and are found through `RITA_PLUGIN_PATH`. A
scenario that needs its own fixture adds a directory there.
