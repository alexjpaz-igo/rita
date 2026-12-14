# RFC 0002: rita on top: entry points, decisions and modules

- Status: draft, for review
- Scope: the CLI, the console, the protocol (a minor version), both SDKs, the module layout
- Not in scope: any one organisation's module; model vendors (models stay aliases)

## Summary

rita sits on top of every way an operator works with agents. Claude Code is one entry point; a
terminal prompt (`rita ask`, `rita chat`), the console, a chat channel and other harnesses are
others. Whatever comes in becomes the same event, meets the same policy, is routed by the same
routers, and is carried out by one of a few executors: run a script, delegate to a model or an
agent, call a module, or refuse. Everything is audited against who asked and which module acted.

Capabilities come from **modules**: someone else's Claude Code plugin, an MCP server, a rita plugin
in any language, or a container. rita does not ask a module to be rewritten for it. It inspects
what a module adds, installs it in its own directory without touching anything else, runs it in
shadow first, attributes everything it does, and lets the operator configure or disable it per
module, per piece and per profile.

## Motivation

1. **Pulling in a plugin clobbers.** Installing another person's agent plugin copies skills, agents,
   hooks and settings into one shared place. Names collide silently, and nothing says what the
   plugin will do, what it reads, or how it ties into what is already there.
2. **One harness is not the whole job.** The same rules, routes and audit should apply whether work
   starts in Claude Code, at a terminal, from the console, from a chat channel, or in another agent.
3. **Most of it exists.** The event loop, policy, routers (`scout`, `headroom`), grants and channels
   (`slack`, `discord`), the console, headless agent runs (`agents`, `delegate`), the kernel
   sandbox and a language-neutral wire protocol are on `main`. What is missing is the joins.

## Principles

1. **On top, not inside.** rita never needs a harness or a module changed to govern it. An adapter
   or a wrapper translates; the thing itself stays as its author shipped it.
2. **Deny-only still holds.** A module, an entry point or an executor adds capability or adds
   denials. Nothing loosens what a layer above denies; loosening stays an operator action.
3. **Nothing silently wins.** Two owners of one name is an error that names both.
4. **See it before you trust it.** Inspect, then shadow, then enforce. Every module starts in shadow.
5. **Everything has an owner.** Each audit row names the entry point, the module and the piece of it.
6. **The protocol is the product.** An SDK is a convenience; a module in a language without one
   speaks JSON lines, and the conformance kit says whether it is right.

## Architecture

```
 entry points          Claude Code · rita ask/chat · console · slack/discord · other harnesses
      │  (adapters: harness JSON → rita events; outcome → harness answer)
      ▼
 core event loop       policy (deny/ask) → routers (decision/v1) → grants → audit
      │
      ▼
 executors             script:<name> · model:<alias> · agent:<id> · module:<name>.<action> · refuse
      │
      ▼
 modules               harness plugins · MCP servers · rita plugins · containers
```

### Entry points

| Entry point | How it arrives | Exists |
| --- | --- | --- |
| Claude Code | hooks through the `claude-code` adapter | yes |
| `rita ask "<prompt>"` | one prompt, one answer, from a terminal | no (this RFC) |
| `rita chat` | a terminal conversation; each turn is a `prompt` event | no (this RFC) |
| Console | a prompt box on the console's session page, over loopback | routes exist; prompt box no |
| Slack, Discord | channel plugins; today notices and grant asks, later prompts | partly |
| Other harnesses | an adapter per harness (hooks if it has them, else run it as an `agent:` executor) | no |

Every entry point produces a `prompt` event with `input.entry` naming it (`claude-code`, `cli`,
`console`, `channel:slack`, ...), so policy can treat entry points differently, for example
`deny` long-running delegation from a chat channel.

### `rita ask` and `rita chat`

```
$ rita ask "how many open tickets are assigned to me?"
route: module:tickets.search  (rule: "tickets", 0.9)  ·  policy: allowed  ·  audit #8812
3 open: ...
```

1. The prompt becomes a `prompt` event (`entry = "cli"`). Policy runs first: a deny ends here, with
   the rule and the fix.
2. The routers decide, as today, and return `decision/v1`. Today's routes (`script:<name>`, `local`,
   `fast`, `balanced`, `deep`) gain two forms: `agent:<id>` (a headless agent definition) and
   `module:<name>.<action>` (an action a module declares).
3. The core picks the **executor** for the route:

| Route | Executor | Notes |
| --- | --- | --- |
| `script:<name>` | runs the profile's script by that name in the sandbox | no model call |
| `local`, `fast`, `balanced`, `deep` | one model call through the profile's `[aliases]` | metered |
| `agent:<id>` | a headless run of `agents/<id>.toml` (`delegate` for another vendor's CLI) | sandboxed, budgeted |
| `module:<name>.<action>` | invokes the action on the module (an `invoke` request) | the module's own capabilities apply |
| refuse | the policy or router said no | the answer says why and what to do instead |

4. The executor's own tool calls come back through the same loop as `pre_tool` events (an agent run
   already does this), so policy sees them whatever started the work.
5. `--dry-run` prints the route, the executor and the policy answer, and does nothing. `--route`
   forces a route (still subject to policy). `rita chat` keeps a session, so the session's
   history, budget and grants carry across turns.

### A downloadable decision model

The choice `rita ask` makes (script, alias, agent, module action, or refuse) is a classification
over a small, fixed set of routes. It can be made by a small model that runs on the operator's
machine, with no network and no per-call cost:

- **A router plugin like any other.** `decide` (kind `router`) returns `decision/v1`, so it sits in
  the router chain with `scout` and `headroom`, starts in shadow, and is compared against them in
  the audit before it is trusted. Policy still runs first and still has the last word; the model
  only proposes a route.
- **Built from rita's own data.** Training examples come from scrubbed audit and session outcomes
  (the routes taken, the ones that worked, the ones an operator overrode), the same material
  `scout`'s proven-runs and nearest-episodes layers and the `learn` plugin already use. A
  per-operator fine-tune stays local; the shipped base model is trained on public examples only.
- **Shipped as a release artifact.** A versioned file on the release (weights, the route
  vocabulary, the module actions it was trained against, and a sha256), fetched by
  `rita model pull decide` or by `install.sh` on request. It is loaded by the plugin, not the core;
  the core stays free of a model runtime.
- **Bounded.** A hard deadline (a router that misses it has no opinion), a confidence below which
  it abstains, and a fixed route vocabulary: it cannot invent a route that is not in the profile.
- **Evaluated in CI.** A held-out set of prompts with expected routes; a release does not publish a
  model that scores below the previous one.

### Tool kinds (harness-neutral)

Today adapters map tools onto Claude Code's names (`Bash`, `Write`, `Edit`). That makes every rule
and guard Claude Code-shaped, and blind to a shell or a write that arrives any other way (an MCP
tool, another harness). This RFC adds `input.kind` beside `tool_name`:

| Kind | Fields | Examples |
| --- | --- | --- |
| `shell` | `command` | Bash; a shell MCP tool; another harness's exec |
| `read` | `path` | Read, Grep, Glob, `cat` |
| `write` | `path` | Write, Edit, MultiEdit, NotebookEdit |
| `net` | `url` or `host` | WebFetch; an HTTP MCP tool |
| `mcp` | `server`, `tool` | any MCP tool without a better kind |
| `other` | none | everything else |

Adapters set it (they know their harness); policy rules and SDK helpers match on `kind` first and
`tool_name` second. Existing rules on `tool_name` keep working. The SDK's `Request::command()`
returns the command of any `shell` call, not only of a tool named `Bash`.

## Modules

A module is a directory. rita reads what is already there and needs no new format for it:

| What rita finds | Kind of module | How rita runs it |
| --- | --- | --- |
| `.claude-plugin/plugin.json` (skills, agents, commands, hooks, `.mcp.json`) | harness plugin | the harness loads it; rita installs, enables and governs it |
| an MCP server (`.mcp.json`, or `[mcp]` in `module.toml`) | MCP server | behind the rita MCP gateway (below) |
| `plugin.toml` (one or more) | rita plugin | the plugin host, over the wire protocol |
| `[run] container` in a manifest | container | the plugin host, the same protocol over the container's stdio |

An optional `module.toml` carries only what rita adds: the name and version, the rita version it
needs, what it may touch, and the profiles and policy it ships.

```toml
[module]
name = "tickets"
version = "0.3.0"
requires_rita = ">=0.3"
description = "Tickets: find, create and comment; backed by Airtable."

[capabilities]                       # declared, shown at inspect time, enforced where rita can
secrets = ["airtable-pat:tickets"]   # handles, never values
writes = ["airtable:tickets"]
net = ["api.airtable.com"]

[actions]                            # what `module:tickets.<action>` can route to
search = { summary = "find tickets", reads_only = true }
create = { summary = "open a ticket", grant = "ticket-write" }   # a grant: asked, not assumed

[provides]
profiles = "profiles"                # profiles another profile may `include`
policy = ["policy/ticket-writes.json"]
```

### The commands

| Command | What it does |
| --- | --- |
| `rita module show <path-or-git-url>` | Without installing: everything the module adds (hooks and their events, skills, agents, slash commands, MCP servers and their tools, rita plugins, actions, profiles, policy), what it asks for (secrets, writes, network), its context cost, and every overlap or clash with what is installed. |
| `rita module add <path-or-git-url>` | Copies or clones into `~/.config/rita/modules/<name>/`, pinned to a commit. Touches nothing else. Starts **off**. |
| `rita module shadow <name>` | Its hooks and guards run and are recorded; their answers do not take effect. Its actions answer `--dry-run` only. |
| `rita module enable <name>[.<piece>]` | On, for the active profile; a piece is one skill, agent, hook, command, MCP tool or action. |
| `rita module disable <name>[.<piece>]` | Off, the same way. |
| `rita module check` | Loads every installed module together and fails on any clash or any profile that does not load. Runs in a module's own CI too (`setup-rita`). |
| `rita module why <audit-id>` | Which entry point, module, piece and rule produced that row. |

Enabling is per profile (`[modules] enable = ["tickets", "voice.reviewer"]`), so a work profile and
a personal profile can differ. A profile composes others with `include = ["slack-notify"]`;
`extends` stays a single parent.

### No clobbering

- **Separate directories.** Nothing is copied into a harness's own config. For Claude Code the
  adapter hands the enabled harness plugins to `claude` as plugin directories
  (`CLAUDE_CODE_PLUGIN_DIRS` or `--plugin-dir`); `rita agent` does the same for headless runs.
- **One owner per name.** Skills, agents, slash commands, MCP servers and tools, rita plugins,
  profiles, policy rule ids and actions are namespaced by module. Two modules exporting the same
  bare name is an error at `add`, `enable` and `check` time, naming both. A module never shadows a
  built-in.
- **Config does not collide.** Each plugin's settings live under `[config.<plugin>]`; with unique
  names, two modules cannot set each other's keys. Two `include`d profiles setting one key
  differently is an error.
- **Hooks compose.** Two modules hooking one event both run; for decisions the deny-only rule
  already composes (any deny denies). A module's hook that would loosen is refused at load.

## Integrating any plugin: five levels

An agent reaches a module's capabilities, and rita governs them, at one of five levels. Each level
is a superset of the one above it in what rita can see and stop.

| Level | The module is | rita can | Needs from the author |
| --- | --- | --- | --- |
| 0 Described | anything with a manifest rita can read | show, enable, disable, attribute | nothing |
| 1 Harness plugin | a Claude Code plugin (or another harness's) | the above, plus police every tool call it causes through the harness hooks | nothing |
| 2 MCP server | an MCP server | the above, plus see and police each MCP tool call by name and arguments, from any MCP-capable agent | nothing |
| 3 rita plugin | a process speaking the wire protocol | the above, plus typed events, actions, decisions, api calls back into rita, conformance tests | a manifest and the JSON-lines loop (or an SDK) |
| 4 Container | a level-3 plugin, or an MCP server, in an image | the above, plus isolation: no host filesystem but declared mounts, no network but declared hosts, resource limits | an image |

### The MCP gateway (level 2)

`rita mcp` is an MCP server that fronts every enabled module's MCP servers and actions. An agent
is given one MCP server, rita; rita forwards each tool call to the module that owns it, after a
`pre_tool` event with `kind = "mcp"` (or a better kind the module declares) has passed policy, and
audits the call and its outcome. Tool names are `<module>.<tool>`, so two modules' tools cannot
collide. A harness that speaks MCP needs no other integration to use governed module tools.

### Containers (level 4)

```toml
[run]
container = { image = "ghcr.io/example/tickets:0.3.0", digest = "sha256:...",
              mounts = [{ host = "${workspace}", at = "/work", read_only = true }],
              net = ["api.airtable.com"], memory = "512m", cpus = 1 }
```

The plugin host starts `podman` (or `docker`) with `run -i --rm`, the image pinned by digest, the
declared mounts only, a network policy that allows only the declared hosts, and the module's
secrets passed by handle through the api (`secret.get`), never as environment variables in the
image. The wire protocol runs over the container's stdin and stdout exactly as for a process, so a
module moves between levels 3 and 4 by changing its manifest, not its code. Without a container
runtime, a level-4 module does not load (fail closed), with the fix in the message.

## The SDK

Both SDKs gain, keeping their current shape:

- `kind`-aware request helpers: `req.kind`, `req.shell_command()`, `req.paths()` (read or write),
  `req.mcp()` (`server`, `tool`, arguments).
- `actions`: declare an action with a handler; the SDK answers `invoke` requests and describes the
  actions for `rita module show`.
- A module test kit: `rita module check` in-process, plus fixtures for a fake rita (events in,
  replies out) and for the MCP gateway, so a module's own CI tests it without a daemon.
- For level 4: a base image recipe per SDK (Python standard library; a static Rust binary).

A worked example per level lives in `examples/modules/`: a described-only module, a Claude Code
plugin, an MCP server, a Python plugin with one action, and the same plugin in a container. Each
passes `rita module check` and the protocol conformance cases in CI.

## Worked examples

- **Tickets on Airtable.** A rita plugin (level 3) with `search`, `create` and `comment` actions,
  or an MCP server (level 2), plus the skills that tell the agent how to use them. Its `create`
  carries a grant, so a write is asked for, not assumed. `rita ask "open a ticket for the login
  bug"` routes to `module:tickets.create`; Claude Code reaches the same action as an MCP tool
  through the gateway. Both are audited the same way.
- **A writing voice.** A harness plugin (level 1): rules, skills and reviewer agents. rita installs
  it per profile, and `rita module disable voice.reviewer` turns off one reviewer without
  touching the rest.
- **Someone else's plugin.** `rita module show <url>` shows it adds a `PreToolUse` hook on every
  tool, two slash commands, an MCP server with a `shell` tool, and needs one secret; one slash
  command clashes with an installed one. `add`, then `shadow`, then read `rita module why` on what
  its hook would have done, then `enable` all but the clashing command.
- **A chat module.** `slack-notify` sends notices and grant asks; included into any profile with
  `include = ["slack-notify"]`. Later the channel also accepts prompts, as an entry point.

## Phases

| Phase | Delivers | Depends on |
| --- | --- | --- |
| 1 | `module show`, `add`, `enable`, `disable`, `shadow`, `check`; Claude Code plugins installed as plugin directories; clashes as errors; audit attribution | the release layout (done) |
| 2 | tool kinds in the protocol, both adapters and the SDKs | protocol 1.x minor |
| 3 | `rita ask` and `rita chat`; executors for `script:`, aliases, `agent:`, `module:` | 1, 2 |
| 4 | `rita mcp`, the gateway | 1, 2 |
| 5 | the container tier | 3 or 4 |
| 6 | more entry points: the console's prompt box, channels as prompt sources, a second harness adapter | 3 |
| 7 | the `decide` router: a small local decision model, built and evaluated in CI, shipped as a release artifact | 3, audit data |

## Open questions

1. Should `rita chat` stream the executor's output, or answer per turn?
2. The second harness: which one first, and does it have hooks (an adapter) or is it run headless
   as an `agent:` executor only?
3. MCP gateway transport: stdio only, or also loopback HTTP for the console?
4. Container runtime: require rootless `podman`, or accept `docker`?
5. Module distribution: git URL plus a pinned commit is enough to start; is a registry ever wanted?
6. The decision model: which runtime (a small classifier, or a small generative model), what size
   budget, and whether the base model ships in every release or is pulled on demand.
7. A module's skills cost context on every prompt. Should rita budget context per profile and refuse
   to enable past it?
