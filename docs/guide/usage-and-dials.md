# Usage, budgets and dials

What rita costs, what the work costs, and the settings that trade one against the other.

## One ledger

![Metering and the budget check](../diagrams/metering-budget.svg)

Every model call is priced and written to one ledger before it returns. Prices come from one table in the core, keyed by model alias (`local`, `fast`, `balanced`, `deep`), not from each plugin's settings.

| Part | State |
| --- | --- |
| The meter, the price table and budgets in the core | Built |
| Usage by plugin, model and day in the console | Planned (phases 2 and 3) |
| Routers and the capacity ("headroom") meter | In progress on branches (phase 3) |

## Budgets

- A call that would go over the cap is refused, and the run ends as `over_budget`.
- **Missing data is never headroom.** If the reading is stale or missing, the answer is "stop", not "go".
- Nothing automated can raise a budget. That is a standing change and needs the operator; see [approvals](approvals.md).

## `rita inspect`

```sh
rita inspect             # what is loaded, what it blocks, what it costs
rita inspect --explain   # advice from the record
```

`inspect` reports, for every installed piece: the rules in effect and which layer they come from, the context tokens it adds to a session, and its declared cost. `--explain` answers three questions from the audit record: which rules never fire, which fire and are always granted, and which plugins cost tokens without being used.

## Switches

Every feature has one switch with three settings.

| Setting | Meaning |
| --- | --- |
| `off` | Not called. A missing setting means off, with an alert |
| `shadow` | Called and recorded, but its answer is not applied; a deny it would have made reaches the agent as a warning |
| `enforce` | Its answer is applied |

A child profile can move a switch towards `enforce`, never back.

### Warn-only: `enforcement`

`enforcement` is the switch over every deny, from any layer: core rules, the profile's and the control plane's policy, plugin guards, the budget, preflight. Under `shadow`, nothing is blocked and nothing waits for a grant: each deny is recorded as a `shadow_deny` row and shown to the agent as a warning (`rita warning (shadow, not blocked): [rita <layer>/<rule>] <reason> Fix: <fix> (audit <ref>)`), on `pre_tool` and `prompt` events. `<ref>` is the first 7 characters of that row's chain hash: cite it when reporting the warning, and `rita inspect --explain <ref>` opens the record. A row that could not be written leaves the warning without a reference; a dry run (`--explain -`) records nothing and names none. A missing switch means `enforce`, so a profile that never names it behaves as before. Like any switch, a child can tighten it (`enforcement = "enforce"` under a warn-only parent) but not loosen it. A profile that does not load still denies, warn-only or not. A reload that loosens the policy in force is not applied and waits for the operator (`rita policy approve <id>`); until then the approved policy stays in force, blocking included, also after a restart. Turning warn-only on is such a loosening, so it applies once the operator approves it.

```toml
[switches]
enforcement = "shadow"   # warn, never block; a child profile can set "enforce"
```

### The operator's prompt is never blocked

A `prompt` event (Claude Code's `UserPromptSubmit`) is never denied, whatever the switches: an invalid profile, a pending loosening, a spent budget or a failed preflight. Refusing the prompt would lock the operator out of the session that fixes the cause. Each deny the prompt would have met reaches the agent as a `rita warning (shadow, not blocked)` line and is recorded as a `shadow_deny` row. Tool calls still fail closed.

### Kill switch (beta only)

On a beta release (`rita update --channel beta`), rita steps aside entirely when either is set:

- `RITA_KILL=1` in the agent's environment (start the agent with it), or
- a file named `kill` in the operator's directory: `touch ~/.config/rita-operator/kill` from any terminal. It applies from the next hook, with no restart. `rm` it to turn rita back on.

While it is on, every hook is allowed and nothing is evaluated or recorded. A stable release and a dev build ignore both.

## Dials

A dial is a named preset over ordinary settings, so its effect can be read and compared.

| Dial | Low end | High end |
| --- | --- | --- |
| Guardrails | Core rules only | All profile guards required; asks become denies |
| Autonomy | Ask before each risky step | Check once at the start, then run |
| Budget | Tight caps per run and per day | Loose caps, still under a hard total |
| Context | Rules and skills loaded on demand | Everything loaded at the start |
| Routing | Always the default model | The cheapest route the router trusts |
| Learning | Off | Propose, and apply after tests pass |

Planned: today dials in a profile are read and shown by `rita profile show`, but nothing acts on them. The console's Dials page is phase 3.
