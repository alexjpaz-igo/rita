# Profiles and branches

## Profiles

A profile is a directory with a `profile.toml`. It says:

- which plugins are enabled, and which are `required` (a required plugin that fails counts as a deny);
- which policy files apply;
- where each dial is set, for example how strict the guardrails are and the daily budget;
- named targets (machines and clusters), with a credential handle for each. A handle is the name of a secret, never its value;
- overrides for a particular device.

A profile can `extend` another, so a team profile starts from `minimal` and adds to it. `main` ships `minimal`; `default`, which adds the secret mask, stricter git rules, an ask for `sudo`, and a refusal to read credential files (`.env`, `~/.aws/credentials`, SSH private keys), because whatever an agent reads is sent to its model; and `secure`, which is `default` with every core rule enforced.

**Core rules are opt-in until v1.0.0.** Each one has a switch of the same name: `no-rm-rf-root-or-home`, `no-self-grant` (the grant, setup, approvals and policy-approve commands), `no-hook-forgery` (`rita hook` from a tool call) and `no-state-tamper` (the audit store, receipt key, daemon socket, operator token and the operator's and state directories). A rule applies only when the profile sets its switch to `enforce` (or `shadow`, recorded and not applied). `minimal`, and so `default` and `routing`, set them `off`; a profile that leaves them unset gets an alert naming them. Use `secure` for unattended agents, or set the switches in your own profile:

```toml
[switches]
no-rm-rf-root-or-home = "enforce"
no-self-grant = "enforce"
no-hook-forgery = "enforce"
no-state-tamper = "enforce"
```

`minimal` has the built-in `permission-floor` and `gitguard` guards and two policy rules: `no-publish` (publishing a package asks for the `publish` grant) and `no-console-write` (an agent's shell cannot call the console's write routes or send the operator token). Every shipped profile extends `minimal`, so both are on by default. They are profile rules, not core ones: with no profile (`--profile none`) neither applies, and a profile that does not extend `minimal` must add them itself (copy them from `profiles/minimal/policy/minimal.json`).

```toml
[profile]
name = "example"
extends = "minimal"

[plugins]
enable = ["mask", "gitguard"]
required = ["mask"]

[dials]
guardrails = "strict"
budget_usd_per_day = 20
```

Today plugins, switches, policy files and plugin config take effect, and targets tag calls (for [approval modes](approvals.md) and for rules scoped with `tags`, below). Dials, overrides and aliases are read and shown, but nothing acts on them yet.

### Policy rule fields

A policy file is `{"rules": [...]}`; each rule is one object (schema: [`proto/schema/policy.schema.json`](../../proto/schema/policy.schema.json)).

| Field | Meaning |
| --- | --- |
| `id` | Unique across every layer. A lower layer cannot reuse one |
| `event` | `pre_tool` (default) or `prompt` |
| `tool` | Regex on the tool name, such as `^Bash$` |
| `field` | The tool-input field `pattern` is matched against (`command`, `file_path`...), or `argv`: one line per simple command of a shell line, wrappers skipped, so `^gh issue create` matches the program that runs, not text that mentions it. Absent: the whole input |
| `pattern` | Regex. Absent: every call that the event and tool match |
| `decision` | Always `deny`. Policy only tightens |
| `grant` | A grant the operator may issue. The rule then asks instead of refusing |
| `reason`, `fix` | What the agent is told |
| `tags` | Applies only to a call whose targets carry one of these tags. Absent: every call |
| `switch` | Core rules only |

A call's tags are those of the `[targets.*]` it names (by name or `match`, as whole words), plus
those of the `owner/repo` of the git `origin` remote around its working directory. rita reads that
from the checkout's git config, with no git process and no network, and keeps it for the life of
the daemon. So with

```toml
[targets.github-inspectiongo]
tags = ["igo-org"]
match = ["InspectionGo"]
```

and a rule with `"tags": ["igo-org"]`, `gh issue create` is refused in an `InspectionGo/home_binder_ex`
checkout, and anywhere with `-R InspectionGo/...`. In a HavenSandbox checkout the rule does not
apply: no deny, no ask, and no warning under `enforcement = "shadow"`. A call that names another
repository than its checkout carries the tags of both, so it is refused if either one is in scope.
The working directory is the agent's (Claude Code's `cwd`). A `cd elsewhere && ...` inside the
command is not followed. Adding `tags` to a rule narrows where it applies, so it is a change that
waits for `rita policy approve` like any other loosening.

`rita profile list` shows the profiles rita can find. `rita profile show` prints the resolved result and exits with an error if the profile does not load.

## Layers only tighten

![Core, profile, device](../diagrams/layers.svg)

Settings are applied in this order: the core, each profile in the `extends` chain, device overrides, then the operator's local file.

- **Policy only tightens.** A profile cannot remove a core rule it inherits switched on: a child cannot set a switch lower than its parent. A device cannot remove a profile rule. A file that tries is refused with an error that names the line.
- **Switches only tighten.** A child profile cannot move a feature from `enforce` back to `shadow` or `off`.
- **Dials move within a range.** A dial can go either way, but only inside the range its parent allows.
- **Every override is declared**, so it is possible to show what differs from upstream and why (the console's Rules page, planned).

This is why a profile is safe to share: adopting one can make your setup stricter, never looser.

## Branches


| Branch | Holds | Rule |
| --- | --- | --- |
| `main` | The core, the protocol, the SDKs, shared plugins, the `minimal` and `default` profiles and a synthetic example organisation | Organisation-neutral: no organisation's names, hosts, repositories, people or data shapes |
| An organisation branch | Everything specific to one organisation: its module under `orgs/<org>/`, and its profiles | `main` is merged into it. It is never merged into `main`. It adds and tightens; it does not edit `crates/` or `proto/` |
| `claude/*` | Work in progress on a phase | Merged into `main` when its checks pass |

The repository has one organisation branch today; the [README](../../README.md) names it.

How it stays clean:

- An organisation branch only adds directories (`orgs/<org>/`, profiles, plugins). Because it does not edit the core, taking new work from `main` does not conflict.
- `make lint` fails any change on `main` that contains an organisation identifier outside `orgs/<org>/`, or a vendor model name anywhere. The words are stored as hashes, so the check itself names nothing.
- An organisation module holds profiles, policy, masking lists, skills, agents, targets and scenarios. It holds credential handles, never secret values.
- A general improvement made on an organisation branch goes to `main` as its own pull request, with the organisation's details removed first.

An organisation keeps its module in a private fork of this repository that takes `main` as its upstream. `rita share` is in progress on a branch; `rita fork sync` is planned.

## Policy changes, restarts and updates

A saved edit that only tightens applies at once. One that loosens (a rule removed or changed, a
switch lowered, a budget raised, a plugin dropped) is not applied: it waits as one pending change
until you approve it from your terminal (`rita policy pending`, `rita policy approve <id>`).

- **Until you decide, the approved policy holds**, also after a restart: rita keeps the approved
  rules as written in its store, so a daemon that starts while a change waits enforces them, not a
  deny of everything. `rita status` says a change waits and that the approved policy stays in force.
- **A new release does not count as a change.** A rule whose file has not changed is the same rule
  in every release. If a release ever hashes it differently, rita applies that on its own when the
  files are byte-identical to the approved ones, records `policy_rehashed` and says so in `rita status`.
- **Check before you apply.** `rita policy preflight` reports what this rita would enforce with the
  files on disk compared with the policy in force, without changing anything (no token needed; exit 3
  when a loosening would wait, 4 when the profile would not load). Run it after a `git pull` of a
  module on your profile path, or point it at another checkout first:
  `rita policy preflight --profile-path ~/src/my-module/profiles`.
- **`rita update` runs the new release's preflight before it replaces anything.** When the new
  release would open a loosening or could not load your profile, it prints each line that would
  change and stops, leaving the installed rita as it was. Then either fix the profile, or install
  anyway with `rita update --accept-policy-change` from your own terminal and approve the change with
  `rita policy approve`. The flag only allows the install; it approves nothing.
