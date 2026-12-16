# Using rita from Claude Code

Claude Code is a first-class way in to rita. It is also a worker rita can launch (see [agents](agents.md)). This page is about the first: you work in Claude Code as usual, and rita checks and records what happens.

## What the plugin does

The rita plugin for Claude Code lives in `plugins/claude-code/`. It has three parts.

| Part | What it does | Built? |
| --- | --- | --- |
| Hooks | Send each session start, prompt, tool call and session end to rita | Built |
| Skills | `dev-loop`: the loop's stages and the evidence each needs | Built |
| Slash commands | `/rita:status`, `/rita:grants`, `/rita:spend` (read-only) and `/rita:review` (the review plugin on your working-tree diff) | Built |
| Status line and panel | A mod: rita's state under the prompt and `/rita-panel` beside the chat (read-only) | Built; enable it as in the plugin README |

![From a prompt in Claude Code to rita and back](../diagrams/claude-code-path.svg)

A hook is a command Claude Code runs at a fixed point, for example before every tool call. The rita hook is a thin client: it hands the event to the rita daemon over a Unix socket and returns the answer. If the daemon is not running, the client applies the core rules, the profile's rules and the built-in guards itself, and starts the daemon again. Plugins that run as separate processes do not run in that fallback, so one marked `required` counts as a deny until the daemon is back.

The hooks are tested against Claude Code's documented hook format with a fake agent in CI, and were run once by hand against a live headless Claude Code session; the commands and results are in `plugins/claude-code/README.md`.

## Install

```sh
make build && export PATH="$PWD/target/release:$PATH"
rita up
claude --plugin-dir plugins/claude-code
```

`rita` must be on your `PATH`, because the hooks call it by name.

### Skill plugins: rules, skills and agents

The hooks carry policy, grants and audit, not a `skill` plugin's text. To give Claude Code the
`rules/`, `skills/` and `agents/` of every skill plugin the active profile enables:

```sh
rita claude-code sync              # builds one plugin under rita's state; changes nothing in Claude Code
claude --plugin-dir plugins/claude-code --plugin-dir "$(rita paths state)/claude-code/plugin"
rita claude-code sync --register   # or: add both to CLAUDE_CODE_PLUGIN_DIRS in ~/.claude/settings.json
```

Skills appear as `rita-skills:<name>`, agents as they are, and the rules arrive as context at session
start. Run `sync` again after changing the profile. Every generated file is listed with its sha256 in
`manifest.json` beside it, and that list is what cleaning goes by:

| Command | What it does |
| --- | --- |
| `rita claude-code status` | What was generated, what you edited since, what was registered |
| `rita claude-code clean` | Removes the generated files and the command links, keeping (and naming) any you edited unless `--force`, and takes back only the `CLAUDE_CODE_PLUGIN_DIRS` entries `--register` added |
| `rita claude-code reset` | `clean --force`, then Claude Code's settings as they were before rita: the original bytes, kept by `--register` in `settings.before-rita.json`, when nothing else in the file changed; otherwise the current file without rita's entries. Then rita's `claude-code` state is gone |
| `rita claude-code restart [<id>...\|--all]` | Restarts background Claude Code sessions with `claude respawn`: the one it runs in (the default), the named ones, or all of them, the calling one last. It runs from a detached process with no `CLAUDE*` variables, after `--delay` seconds (default 15), so a session can restart itself. Each keeps its name, conversation and Remote Control. Log: `<state>/claude-code/restart.log`. Interactive sessions are left alone |

### Commands on PATH

A skill plugin may also ship `commands/<name>`: executables the operator types, such as
`igo-login-viewer` (a rule says `! igo-login-viewer`). `sync` links each executable there into
`~/.local/bin` (where rita itself is installed; `RITA_COMMANDS_DIR` moves it) and lists the link in
the manifest. Hidden files, `*.md` and `*.test.*` are skipped.

- A file already at that name that rita did not link is never replaced: `sync` names it and skips it.
- One command name from two enabled plugins is refused, like a skill name.
- A command the plugin drops, or a plugin the profile switches off, is unlinked at the next `sync`.
- `clean` and `reset` remove every link that still points where `sync` put it; a link you changed
  since is kept and named. `status` lists the linked commands.

`sync` also writes the index of every tool the rules name, which the `refs` plugin uses to point a
session at the stale rule when one of those tools does not exist. `rita refs check` checks every
tool, link and declared name in those files against its source: see [rule references](rule-references.md).

All of them take `--dry-run`. `--register` rewrites the settings file as sorted, two-space JSON; `reset`
puts the original back. `CLAUDE_CONFIG_DIR` moves the settings file, as it does for Claude Code.

## What you will see

Most of the time, nothing. A tool call that is allowed runs with no visible delay, and Claude Code's own permission prompts are untouched. rita's check takes about 3 ms (p95) against a budget of 50 ms.

| Situation | What Claude Code shows | What to do |
| --- | --- | --- |
| A tool call breaks a rule | The call is blocked with a message that names the rule and a fix | Usually nothing: the agent reads the fix and tries the allowed way |
| A tool call needs a grant | With the `token` mode (default): the call is stopped with the grant id. With `chat`: Claude Code's own prompt asks you | Decide; see below |
| A prompt is refused | The prompt is blocked with a reason, for example the budget is used up | Fix the cause the message names |
| A plugin adds context | Extra text reaches the agent, for example a routing hint | Nothing |

Everything, allowed or not, is written to the audit record. `rita audit` shows it.

## Answering an ask

How you answer depends on the approval mode you chose with `rita setup` (`rita approvals show` lists it). With `chat`, Claude Code's own permission prompt asks you: allow, and rita records the grant as approved via chat; deny, and it records the denial. With `token` (the default), the request appears as pending. Approve it from your own terminal, not from inside the agent's session, then let the agent retry:

```sh
rita grant list                    # see what is pending
rita grant approve <id> --for 2h   # every session, for two hours (8h at most)
rita grant approve <id> --session <session-id>   # only that session
rita grant deny <id>
```

The agent cannot do this for you. The grant command needs a real terminal, no agent session around it, and the operator token; core rules stop the agent from reading that token or running the command. The console (planned, phase 2) will show the same list with approve and deny buttons. More in [approvals](approvals.md).

## Tips

- If something is blocked and you think it should not be, `rita inspect` shows what is loaded and `rita audit` shows which rule fired.
- rita only sees tool calls that reach a hook. A tool the agent runtime runs without calling the hook is outside it.
- Do not paste the operator token into a session, and do not ask the agent to approve for you. It will be refused, and the attempt is recorded.
- Other agents (pi, Codex) are planned through the same adapter contract. Anything with no hooks can call `rita gate` before running a command.
