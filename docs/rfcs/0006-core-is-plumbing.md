# RFC 0006: the core is plumbing; decisions come from a policy module

- Status: proposed 2026-12-15 at the operator's request; open to review; built in the phases below
- Scope: what `crates/core` decides; the guard reply; a new `decider` plugin kind; a `config_load`
  event; operator attestation for plugins; module-provided CLI commands; `rita policy`, `rita grant`,
  `rita approvals`, `rita setup`, `rita channel`; the Policy, Grants and Dials console pages; the
  rules in `CLAUDE.md`
- Not in scope: new guard rules; what any decision should be; signing (RFC 0005 moves with the
  module, see "RFC 0005")
- Supersedes, if accepted: RFC 0001 "Architecture" (Policy and Grants as core components), RFC 0002
  "Principles" #2, and RFC 0003 "Pages the core adds" for Config, Policy and Grants

## Summary

rita's core was meant to be small and generic, but it holds rita's opinions as well as its pipes.
About a third of `crates/core` (~1,500 lines) and a fifth of `crates/cli` (~2,500) decide things:
whether an event is denied, whether a profile load loosens and must wait, who may approve a grant
and how, what a budget overrun does, and which five rules are built in. None of it can be replaced,
turned off as a unit, or developed apart from the event loop. Every change to approval UX is a core
release, and every core change has to step around the approval machinery (the cold-start restore,
the held reload, the frozen rule hash, the re-hash list).

This RFC draws the line at plumbing. The core takes events in, runs plugins, records everything,
and passes on one answer. **What the answer is** comes from one plugin of a new kind, `decider`,
which the profile names. rita ships one, `policy`, which holds everything that decides today. With
no decider enabled, nothing blocks: every event is audited and every finding comes back as a
warning, which is what 0.10.0 already does on purpose (warn-only before 1.0.0).

## What goes wrong today

| Pain | Where it lives | Why it is a core problem |
| --- | --- | --- |
| A safe module move is held as a loosening | `engine.rs` `vet`/`judge`, `policy.rs` `diff` | Only the core can judge a load, so every fix to the judgement is a core release (RFC 0004 is one) |
| Approval UX (chat reply, channels, setup) changes weekly | `cli/commands/approvals.rs` (1,312 lines), `channel.rs`, `setup.rs`, `hook.rs` notice | It is wired into hook intake and session tracking, so a UX tweak touches the hot path |
| A held policy change, then a lockout | `engine.rs` `apply`/`restore`; e2e `101`, `102` | The core's fallback is "deny everything"; before 0.9.0 a held change denied every tool call |
| Warn-only needed four core switches | `never_block` (`lib.rs`, `engine.rs`, `app.rs`, `hook.rs` `unblocked`) | Blocking is threaded through the loop, so "don't block" must be said in four places |
| Plugins cannot help | `proto/README.md` reply and verbs | A guard can only say `deny`. No verb approves a grant, reads a pending change, vets a load or posts a notice |

The rules in `CLAUDE.md` that make these core concerns are 1 (deny-only, deny everything as the
last fallback), 2 (fail closed where it blocks), 4 (only the operator loosens, `operator::verify`)
and 5 (switches). This RFC keeps every one of those guarantees, but makes them the decider's to
keep, not the loop's.

## Decision

### The line

| Core (plumbing) | `policy` decider (opinion) |
| --- | --- |
| Hook intake, adapters, the daemon and socket, sessions | Turning findings into allow, deny or ask |
| Plugin host, protocol, manifests, the builtin registry | The five core rules (`data/policy.json`), the state-tamper path backing |
| Profile and config merge: one merged view and its source hashes | "Layers only tighten", loosening detection, pending changes, the frozen rule hash |
| Audit chain, store, receipts | Grants, approval modes, approve-by-reply, channels' acceptance rule, `rita setup` |
| Secrets broker, including `sign_only` (a property of the secret, not a decision) | The operator token and the operator-terminal check (`ensure_operator`) |
| Meter and the spend ledger | The budget: what over-budget does |
| Console host, pages, tailnet bind, console login | The Policy, Grants and Dials pages, as module app pages (RFC 0003 views) |
| `refs`, `claude-code` sync, sandbox, runner, `inspect`, `update` | `required` plugins' fail-closed rule |
| The beta kill switch (it means "rita steps aside", not a decision) | RFC 0005 (signed approvals) |

The guards (`mask`, `permission-floor`, `gitguard`) are already plugins and stay as they are, except
for what they reply.

### Guards report findings; one decider answers

A guard's reply changes from `decision: "deny"` to a **finding**: `{rule, severity, reason, fix,
grant?}` with `severity` one of `info`, `warn`, `block`. A reply that still says `decision: "deny"`
is read as a `block` finding for one protocol version, so existing plugins keep working.

A plugin of kind `decider` (at most one per profile: `[plugins] decider = "policy"`) gets each event
after the guards, with every finding, each plugin's switch, the session, the grants context and the
audit sequence. It answers `allow`, `deny` or `ask` with an optional notice. The core passes that
answer to the adapter unchanged. The core still does the mechanical work: it times plugins out,
records a crashed plugin as a finding, and writes the audit row before the answer leaves.

Switches keep their syntax. `off` stays a core meaning: the plugin is not run. `shadow` and
`enforce` are handed to the decider, which decides whether that plugin's `block` findings block.

**No decider:** the answer is always `allow`, with every `warn` and `block` finding as context.
That is the 0.10.0 behaviour, and it removes `never_block` from the core.

### A load is an event: `config_load`

Profile and config loads become a blocking event, `config_load`, carrying the merged view, its
source hashes and the previous accepted view. The decider answers `accept` or `hold` (with a
reason and a fix). The core keeps the last accepted view and applies a new one only on `accept`.
The facts, the diff and the pending store move to the decider, which keeps them under its own
`plugin:policy` store scope.

One core rule replaces rules 1 and 4: **once a decider has accepted a view, the next load applies
only when that decider accepts it, including a load that removes or replaces the decider.** A held
load leaves the last accepted view running. It never falls back to denying everything (that was
the lockout); denying everything is a decider's choice, not the core's.

RFC 0004's `plan`/`apply` keeps working: `apply` sends the one load as one `config_load`.

### What a decider needs from the core

These are the gaps the survey found, each as one protocol addition. Every one is generic: none of
them names the policy module, and another decider could use them.

| Addition | For |
| --- | --- |
| `decider` kind, findings in the reply, `answer` in the decider's reply | The split itself |
| `config_load` event | Load vetting |
| `notice` in a reply, and `turn_end` delivered to plugins | Chat approval offers and approve-by-reply |
| `operator` attestation on actions and events: `{terminal, token, console_login}` facts the core observes | The decider decides who counts as the operator; the core only reports what it saw |
| Module-provided CLI commands: `[commands.<name>]` in a manifest, dispatched by `rita <name>` with attestation | `rita policy`, `rita grant`, `rita approvals`, `rita setup` keep their names |
| `grants.*` verbs removed from the core host | Grants become the decider's own store rows |

### Where `policy` lives

`plugins/policy/`, tier `builtin`, in this repository. It ships in every release, so a machine with
no network has it, and it runs in-process when the daemon is down (the hook fallback runs builtin
plugins only, as today). Rule 7 holds: `crates/core` does not import it; it is found by directory
like any other builtin. The `secure` profile enables it with every rule enforced; `minimal` and
`default` do not, before 1.0.0.

Moving it to its own repository later is a manifest change, not a redesign (see open questions).

### RFC 0005

RFC 0005 (#28) makes approvals operator-signed statements the daemon verifies. Under this RFC the
decider verifies them, using the core's existing `secrets.public_key` and `secrets.sign` verbs, and
the enrollment and signing flows are the policy module's. RFC 0005 is folded into phase 3 here
rather than built in the core first and moved after.

### Rules, rewritten

| Today (`CLAUDE.md`) | After |
| --- | --- |
| 1. Deny-only; never falls back to less | The core applies a load only when the accepting decider accepts it; a decider may only add denials over what layers above it say (the decider's rule, tested in its scenarios) |
| 2. Fail closed where it blocks | A plugin that fails is a finding. The decider decides whether a failed `required` plugin blocks |
| 3. Audit before reply | Unchanged. If the audit row cannot be written, the core says so to the decider; with no decider it allows and raises an alert |
| 4. Only the operator loosens | The decider's rule. The core's part: report operator facts honestly, never let a plugin forge them |
| 5. One switch per feature | Unchanged in syntax; `off` is the core's, `shadow`/`enforce` the decider's |

## Alternatives considered

- **Keep decisions in the core and add hooks to it.** That is what 0.6–0.10 did (warn-only, re-hash,
  approve-by-reply, preflight), and it is the reason the loop is hard to change.
- **Many deciders, strictest wins.** It brings back the folding logic in the core, and approval
  state cannot be shared across deciders. One decider, which may consult others, is simpler.
- **Move only approvals, leave blocking in the core.** Grants and approvals exist to get past a
  block, so they cannot be separated from what blocks without a second contract between them.
- **A separate repository now.** It would split the tests that pin the behaviour (`core/tests/
  engine.rs`, e2e `101`, `102`, `104`, `105`) from the code during the move. Move it after.

## Phases

Each phase ends with `make check` green and the e2e scenarios `101-module-move-cold-start`,
`102-approval-stays-with-operator` passing under the `secure` profile.

| Phase | What | Exit |
| --- | --- | --- |
| 0. Contract | Protocol additions above; findings accepted alongside `decision: "deny"`; conformance cases for each | Both SDKs pass the new cases; nothing changes behaviour |
| 1. Parity | `plugins/policy` implements event decisions and `config_load`; it runs in shadow next to the core path, and every disagreement is an audit row | A week of the operator's daily traffic with zero disagreements |
| 2. Switch decisions | The core path stops deciding; `policy` answers. `never_block`, `Acc`/`Candidate`, the core rules and `vet`/`judge`/`restore` leave `crates/core` | `crates/core` loses ~1,500 lines; ratchet lowered to hold it |
| 3. Move approvals | Grants, approval modes, chat reply, channels' rule, `rita setup`, the operator token and RFC 0005 move into `policy`; CLI commands dispatched from its manifest; console pages become its app pages | `crates/cli` loses ~2,500 lines; e2e gaps `104`, `105` closed in the module |
| 4. Rules | `CLAUDE.md`, `docs/architecture.md` and RFC 0001's tables rewritten to this line | Docs say what the code does |

1.0.0 then decides only one thing: whether `default` enables `policy` with rules enforced.

## Open questions

1. **Its own repository.** After phase 4, should `policy` move to its own repository (like an
   organisation module), or stay builtin so offline and daemon-down machines always have it?
2. **Operator facts.** Is `{terminal, token, console_login}` enough for the decider to rebuild
   `ensure_operator`, or does the token itself (create and verify) need to stay a core secret?
3. **Audit failure.** With no decider, should an unwritable audit still allow? This RFC says yes,
   with an alert, to match "nothing blocks"; the alternative keeps one core deny.
4. **Budget.** Is "over budget" a decision (decider) or a meter limit the core enforces like a
   timeout?
5. **First decider.** On a machine whose profile names no decider, should `rita init` offer to
   enable `policy`, and should the console say plainly that nothing blocks?
