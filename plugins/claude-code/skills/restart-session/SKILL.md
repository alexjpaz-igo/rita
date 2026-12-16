---
name: restart-session
description: Restart Claude Code sessions with `rita claude-code restart` - this background session (the default), sessions named by id, or every background session on the machine (--all) - so they pick up a new Claude binary, rita rules, skills, plugins or MCP servers. Each keeps its name, conversation and Remote Control. Use when the operator says "restart this session", "restart yourself", "restart all sessions", "respawn", or when a sync or update says a restart is needed.
---

# Restart sessions

`rita claude-code restart` restarts **background** Claude Code sessions with `claude respawn`. Each
comes back under the same name, resumes its conversation, keeps Remote Control and re-runs its
SessionStart hooks, so new rules, skills, plugins, MCP servers and the current Claude binary load.

`claude respawn` refuses to run inside the session it restarts. rita gets around that by checking the
ids against `claude agents --json` and then starting a detached process, outside this session and with
its `CLAUDE*` variables removed. That process waits `--delay` seconds (15 by default) and respawns each
session, this one last. The operator can type `/rita:restart [all | <id>...]` to do the same.

| Ask | Command |
| --- | --- |
| this session | `rita claude-code restart` |
| some sessions | `rita claude-code restart <id> <id>` (ids: `claude agents`) |
| every background session | `rita claude-code restart --all` |
| check first | add `--dry-run` |

## Steps

1. **Finish first.** Restarting this session ends the current turn mid-flight. Before it, commit or
   save anything in progress, and don't start background work that the restart would cut off.
2. **Check:** run the same command with `--dry-run`. It names every session it would restart and marks
   this one. With `--all`, other sessions may be in the middle of work; name them to the operator if
   they didn't ask for all.
3. **Run it as the last tool call of the turn.** Use `--delay 30` if the reply is long.
4. **Reply in the same turn, short:** what is restarting, the delay, and the log path it printed
   (`<state>/claude-code/restart.log`), in case a session doesn't come back.
5. After the restart this session is idle on its resumed conversation. If the operator wanted
   something done after the restart, say so in step 4.

## Limits

- Only the sessions the operator asked for. Restart others, or `--all`, only on their word.
- **Interactive sessions** (a terminal, not `claude --bg`) cannot be respawned. `--all` counts them and
  leaves them alone. Tell the operator to `/exit` in each one and run `claude --continue`.
- Don't tell a background session's operator to `/exit` and resume; restart it.
- If a session doesn't come back: read the log. The fallback is `claude respawn <id>` from the
  operator's own terminal.
