# Rule references

A rule is judgment in prose ("compare to the baseline", "search Sentry first") plus names of
things that belong to someone else: tools, files, projects. The prose rarely goes stale. The names
do, quietly: a server is replaced, a folder moves, a project is renamed, and the rule keeps telling
agents to call something that is not there. `rita refs` treats those names as data and checks
each one against the source that owns it, so nobody has to tend them by hand.

## What is checked

| Reference | Found how | Checked against |
| --- | --- | --- |
| A tool | Every `mcp__…` token, a skill's `allowed-tools`, an agent's `tools`, and `requires: tools` | Offline: the `refs.toml` of the plugin that provides it. Online: also Claude Code's MCP config and every tool a session has called |
| A link | Every relative markdown link outside a code fence, with its `#anchor` | The file (and heading) on disk |
| A GitHub link | `https://github.com/<owner>/<repo>/blob/<ref>/<path>` | Online: the repo's tree at that ref, one `gh api` call per repo |
| Anything else | Declared in front matter, by kind | The resolver the owning plugin names in `refs.toml` |

```yaml
---
requires:
  sentry_project: [home_binder_ex]
  tools: ["mcp__sentry__*"]
---
```

A placeholder such as `mcp__plugin_igo_<name>__<tool>` is read as the pattern `mcp__plugin_igo_*`.
A line with `refs: ignore` on it is skipped, for prose that names a retired tool on purpose.

## Who answers: `refs.toml`

A plugin that offers tools, or owns a kind of name, says so beside its `plugin.toml`. Only `rita
refs` reads this file, so a plugin that ships one still loads on an older rita.

```toml
[provides]
tools = ["mcp__sentry__*"]
setup = "claude mcp add --transport http sentry https://mcp.sentry.dev/mcp, then sign in with /mcp"
[resolve]
sentry_project = ["python3", "bin/refs.py"]   # stdin {"kind","values"}; stdout {"ok": [...], "missing": [...]}
```

A plugin that replaced a server lists the old server's tool names under `[retired]`, with what
replaced them. Those names carry no `mcp__` prefix, so this is how they are found: any code span
that starts with one (`` `aws_search_logs(...)` ``) is `missing`, and the note is the replacement.
The list is the retired server's frozen vocabulary; it never needs tending.

```toml
[retired]
"sentry_*" = "the hosted Sentry server: mcp__sentry__search_issues, get_issue_details"
aws_search_logs = "bin/aws-shell.sh <account> -- aws logs filter-log-events ..."
```

`[provides] tools` is the plugin's contract: what it expects agents to have. Offline (CI) the
contract is enough. Online, the contract has to be met: a declared server that Claude Code does
not have configured is `missing`, and the note prints the plugin's `setup` line. The claude-code
adapter declares Claude Code's built-in tools the same way.

## Statuses

| Status | Meaning | Fails the check |
| --- | --- | --- |
| `ok` | Declared and, online, configured or seen in use | no |
| `missing` | No provider, no such file, or a resolver said no | yes |
| `missed` | A session looked it up and it did not exist, and none has called it since | yes |
| `warn` | Worth a look: a missing `#anchor`, a server configured for one project only, a kind nobody resolves | no |
| `unverified` | Not checked: offline, a claude.ai connector, or a resolver that could not answer | no |

## Learning from use

The audit record already holds every tool call, so the inventory of tools that really exist builds
itself. The `refs` plugin watches for the other half: a `ToolSearch` that finds nothing, or "No
such tool available". When a loaded rule cites the missing name, the agent gets one line naming the
file, where its plugin lives, and the fix (finish the task with a tool that exists, then send the
rule fix as a draft pull request). The miss is recorded, and `rita refs check` fails on that
reference until the file is fixed or a later session calls the tool.

## Commands

```sh
rita refs check                         # the profile's enabled skill plugins, online; exit 1 when one is broken
rita refs check --offline skills/*      # CI: providers and files only
rita refs check igo-observability --all # every reference of one plugin, with its status
rita refs index                         # the index the refs plugin reads (claude-code sync writes it too)
rita test <skill-plugin>                # runs the offline check as one of its layers
```

Turn on the in-session half in a profile:

```toml
[plugins]
enable = ["refs"]
[switches]
refs = "enforce"
```
