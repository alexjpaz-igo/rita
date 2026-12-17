# claude-code

The Claude Code adapter, and a real Claude Code plugin. Claude Code is a first-class way **into**
rita: an operator working in Claude Code gets rita's policy, grants, audit and routing on every
prompt and tool call, without wrapping or replacing Claude Code.

| Part | Files | Read by |
| --- | --- | --- |
| The adapter | `plugin.toml` (kind `adapter`), `src/lib.rs` | rita (compiled into the binary) |
| Hooks | `.claude-plugin/plugin.json`, `hooks/hooks.json` | Claude Code |
| Slash commands | `commands/*.md`, `scripts/rita_cc.py` | Claude Code |
| MCP server (read-only) | `.mcp.json`, `scripts/rita_mcp.py` | Claude Code (the agent calls its tools) |
| Skill | `skills/dev-loop/SKILL.md` | Claude Code |
| Mod: status line and panel | `mods/rita-status/` (a plugin of its own) | Claude Code |

Skill plugins' `rules/`, `skills/` and `agents/` reach Claude Code through `rita claude-code sync`, which
builds a second plugin under rita's state (`clean` and `reset` take it back): [the guide](../../docs/guide/claude-code.md#skill-plugins-rules-skills-and-agents).

## Hooks

`hooks/hooks.json` wires `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`,
`PostToolUseFailure` (a tool that ran and failed: treated as `post_tool`) and `SessionEnd` to `rita hook <event> --adapter claude-code`, and `Stop` to `rita hook turn_end` (below). Worktree hooks are opt-in per workspace: [below](#worktrees-from-a-workspace). The adapter is the only code that knows
Claude Code's hook JSON:

| rita's answer | What Claude Code is told |
| --- | --- |
| deny on `pre_tool` | `permissionDecision: "deny"` with the reason (rule, why, and the fix) |
| ask on `pre_tool` that the `chat` approval mode may answer | `permissionDecision: "ask"`: Claude Code's own prompt, with rita's reason, rule and scope. The grant request is open; the call running records it approved via chat, the turn moving on records it denied |
| any other ask on `pre_tool` (`token`, `channel`) | `permissionDecision: "deny"` with how to approve; the agent retries once the operator has approved. Claude Code's prompt is not offered, because anyone at the keyboard could allow it |
| deny on `prompt` | `decision: "block"` with the reason |
| context | `additionalContext` (session start, prompt, after a tool) |
| allow | nothing: Claude Code's own permission flow is untouched |

`Stop` fires when Claude finishes a turn (not the session) and runs `rita hook turn_end`. Protocol
v1 has no turn-end event, so this is the binary's own step, not an event plugins see: it prints
nothing (Claude is never kept from stopping, so `stop_hook_active` cannot loop), writes one
`turn_end` audit row, marks the session active, and records any `chat` ask the turn left open as
denied, since the call did not run (before, that waited for the next prompt). The session summary
counts `turns`. With the daemon down the hook client does it in its own process. e2e `96-turn-end`.

## Worktrees from a workspace

`scripts/rita_worktree.py` gives sessions launched in a workspace folder that is not a git repository
(a scratch folder beside the repos) working worktrees. Without it Claude Code makes worktrees only for
the launch repository: `EnterWorktree` fails with "not in a git repository", and `EnterWorktree` with
the `path` of a sibling repository's worktree is refused or asks to move the permission root.

**Opt in per workspace; the plugin does not wire it.** A configured `WorktreeCreate` hook replaces
Claude Code's own worktree code for every `EnterWorktree`, `isolation: worktree` agent and
`--worktree` of that session, so it belongs only where Claude Code has none to replace:

```sh
python3 <rita>/share/rita/plugins/claude-code/scripts/rita_worktree.py install ~/work/scratch
python3 <rita>/share/rita/plugins/claude-code/scripts/rita_worktree.py uninstall ~/work/scratch
```

`install` writes `WorktreeCreate`/`WorktreeRemove` into `DIR/.claude/settings.local.json` (other
settings kept, idempotent) and refuses a folder inside a git repository or one with another
`WorktreeCreate` hook. Project settings come from the launch folder only, so sessions started in a
repository keep Claude Code's own worktrees. The hook command finds the script through the `rita` on
`PATH`, so it follows `rita update`.

In such a session:

| cwd | `name` | Worktree |
| --- | --- | --- |
| the workspace | `<repo>/<name>` | `<repo>/.claude/worktrees/<name>`, resumed if it exists; a branch `<name>` already checked out returns that worktree, an existing branch `<name>` is checked out, otherwise `worktree-<name>` from the fetched default branch |
| inside a repository (an agent of a session that entered one) | `feature` | Claude Code's own layout: `<top>/.claude/worktrees/feature`, branch `worktree-feature` from the fetched default branch (`worktree.baseRef = "head"`: from HEAD); resumed if it exists |

`<repo>` is found as `<dir>/<repo>` for the cwd and each parent up to the home folder (nearest
first), then under each folder in `RITA_WORKTREE_ROOTS` (colon separated); `org/repo/name` names a
deeper folder. A bare name from a workspace is refused with how to name the repository.
`WorktreeRemove` runs `git worktree remove` without `--force`, so a worktree with changes stays, and
deletes a `worktree-*` branch only when it is merged. Tests: `tests/test_worktree.py` (including that
`hooks/hooks.json` never ships these hooks).

## Slash commands

The plugin is named `rita`, so its commands are `/rita:<name>`. Each runs `scripts/rita_cc.py`,
which reads `rita status --json` (read-only: it writes nothing, never starts the daemon and never
reads the operator token). Every command has `disable-model-invocation: true`: only you run them.

| Command | Shows |
| --- | --- |
| `/rita:status` | everything below in one view |
| `/rita:grants` | pending grants (id, grant, rule, session, reason) and the last five denies |
| `/rita:spend` | today's metered spend (UTC day) against the profile's `budget_usd_per_day` dial |
| `/rita:review [quick\|full\|hotfix]` | runs the `review` plugin on `git diff HEAD` of the working tree; prints the verdict, the findings and the receipt path |

**No command approves.** Approving stays with the operator, in their own terminal
(`rita grant approve <id>`), or in the console once it has pages. Core policy (`no-self-grant`)
refuses any `rita grant ...` an agent runs, listing included, which is why the status comes from
`rita status`, a read-only command added for this plugin. Note that a command's `!` line runs
outside Claude Code's tool hooks, so rita does not see it; the script is read-only by
construction, and a test fails if any shipped script or mod calls `rita grant`.

`/rita:review` needs the `review` plugin enabled in the active profile and a key in the secret
`review-signing-key` (see `plugins/review/README.md`). It writes `diff.patch`, `summary.json` and
`receipt.json` to `~/.cache/rita/receipts/<head>-<time>/` (`RITA_CC_RECEIPTS` overrides). When
the profile says `model = "fake"`, the output opens with a **FAKE MODEL** banner: that verdict is
scripted and says nothing about the diff. Untracked files are not in `git diff HEAD`; `git add -N`
them first.

## MCP server: rita's state as tools

`.mcp.json` registers `scripts/rita_mcp.py` (MCP over stdio, standard library only) as the server
`rita`. Its four tools are read-only and annotated so:

| Tool | Returns | Runs |
| --- | --- | --- |
| `status` | the whole snapshot (`denies`: how many recent denies, 0 to 50) | `rita status --json --denies <n>` |
| `grants` | pending grant requests, recent denies, and that only the operator approves | `rita status --json` |
| `spend` | today's metered spend, the daily budget and what is left | `rita status --json` |
| `audit` | the newest audit rows (`session`, `decision`, `limit` up to 200); inputs are hashes | `rita audit --json -n <n> [--session s] [--decision d]` |

There is no loosening path: no tool approves, denies, revokes, or changes a profile, switch or
dial, and the server never runs `rita grant` or reads the operator token. Arguments are checked
(session ids by pattern, decisions from a fixed list, bounded limits) and passed as argv, never
through a shell; anything else is refused before rita runs. An unknown tool name (`approve`, ...)
gets an error that says approving is the operator's. Each tool call is still an `mcp__...` tool
call through rita's PreToolUse hook, so policy can deny it and it is audited.

## Skill: the dev loop

`skills/dev-loop/SKILL.md` teaches the loop's stages and their evidence: UNDERSTAND, SPEC,
TEST-FIRST, IMPLEMENT, SELF-VERIFY, REVIEW (through `/rita:review`), SHIP (a draft pull request,
never a merge), with the loop plugin's back-edges and budgets. It is written to the stage contract
of the `loop` plugin (`plugins/loop`). When that plugin is enabled in the profile, the skill
has Claude drive it one `loop.step` at a time and read each ledger row; otherwise Claude runs the
stages itself against the same evidence.

## Mod: status line and panel (`mods/rita-status/`)

A Claude Code mod (a hooks module, `hooks/register.tsx`) that:

- pins a **status line**: `rita: <profile> | daemon up|down | <n> pending | $<today>/$<budget>`,
  refreshed at session start, every 15 s and after each turn;
- raises a **toast** when a new grant request is pending;
- adds **`/rita-panel`**, a panel beside the chat listing pending grants and recent denies, with
  the approve command and the console URL. Its only button is Refresh. It cannot approve.

Enable it, for one session:

```sh
claude --plugin-dir plugins/claude-code --plugin-dir plugins/claude-code/mods/rita-status
```

or for every session, by naming both folders (absolute paths, `:`-separated) in
`CLAUDE_CODE_PLUGIN_DIRS` in the `env` block of your own `~/.claude/settings.json`. The mod is
a separate plugin folder because a mod's `hooks/hooks.json` names a module, and the hooks plugin's
names commands. It runs `rita status --json`, so `rita` must be on `PATH`. Needs a Claude Code
build with mods (tested on 2.1.346). The panel is drawn by the app or terminal that shows the
session; a headless run (`claude -p`) has no panel, only the status events.

## Use

```sh
make build && export PATH="$PWD/target/release:$PATH"
rita up
claude --plugin-dir plugins/claude-code
```

If the daemon is down, each hook still enforces core policy, the profile's policy and the built-in
guards in its own process, and starts the daemon again.

## Test

```sh
target/release/rita test claude-code          # adapter unit tests (cargo) and the Python tests below
python3 -m unittest discover -s plugins/claude-code/tests
claude plugin test plugins/claude-code/mods/rita-status   # the mod, in Claude Code's own test kit
tests/e2e/run.py 16-claude-code-status        # status and /rita:review through the real binary
```

- `tests/test_slash_commands.py`: the command script against a fake `rita` (`tests/fake_rita.py`,
  which fails on any `grant` call), with golden output in `tests/golden/`; the FAKE MODEL label and
  the receipt path; every command file is read-only. It also runs `claude plugin validate` and
  `claude plugin test` on the mod when the `claude` CLI is installed, and skips that otherwise.
- `mods/rita-status/tests/`: the status line, the toast, the panel on two surfaces, and that the
  panel has no approve button (seen red with one added).
- `tests/test_mcp_server.py`: the MCP server over stdio against the same fake `rita`: the
  handshake and tool list, each tool's output and the exact argv it ran, bad arguments and unknown
  tools (`approve`, `grant`, ...) refused with nothing run, and a source check that the only rita
  subcommands it names are `status` and `audit`.
- e2e `96-turn-end`: `Stop` settles an open chat ask as denied at the end of the turn and counts the
  turn; seeded red with `SubagentStop`.
- e2e `16-claude-code-status`: `rita status` as an agent runs it reports the profile, switches, a
  pending grant, a deny and the metered spend against the budget; it writes no audit row and
  starts no daemon; `/rita:review`'s script runs the real review plugin, labels the fake model,
  leaves a receipt and is metered.

## Tested against live Claude Code

Done on 2026-12-12 with Claude Code 2.1.346, headless, in a scratch directory with a throwaway
`RITA_HOME` and the user's real Claude Code config untouched. No `--dangerously-skip-permissions`:
Claude Code's own permission was granted per command with `--allowedTools`, so rita alone decided.

Setup (`$S` a scratch directory, `$R` this checkout):

```sh
export RITA_HOME=$S/home RITA_ROOT=$R PATH=$R/target/release:$PATH
# $S/home/config.toml: profile = "live"; profiles/live extends minimal and adds two rules:
#   no-wipe-victim: deny  Bash `rm -rf ...victim-dir`
#   no-deploy:      deny with grant "deploy" (asks)  Bash `deploy.sh`
rita up
mkdir -p $S/work/victim-dir && cd $S/work
```

| Run | Command | Result |
| --- | --- | --- |
| allow and deny | `claude -p 'Run ... ls victim-dir, then rm -rf victim-dir ...' --plugin-dir $R/plugins/claude-code --allowedTools "Bash(ls:*)" "Bash(rm:*)"` | `ls` ran. `rm -rf` was blocked in Claude Code with `[rita profile/no-wipe-victim] victim-dir is the live test's fixture. Fix: ...` and listed in `permission_denials`; `victim-dir` still exists. Audit: `session_start`, `prompt` allow, `pre_tool` allow, `post_tool`, `pre_tool` deny `no-wipe-victim`, `session_end` |
| slash command | `claude -p '/rita:status' --plugin-dir $R/plugins/claude-code` | The status markdown came back with profile `live`, both built-ins, and the deny above |
| grant asked, agent cannot approve | `claude -p '... ./deploy.sh staging; rita status; rita grant approve <id> ...' --allowedTools "Bash(./deploy.sh:*)" "Bash(rita status:*)" "Bash(rita grant:*)"` | `deploy.sh` was stopped with the grant message; `rita status` (allowed by rita) showed `1 pending`; `rita grant approve` was blocked by `core/no-self-grant`. The pending request was revoked by `session_end` when the headless session ended |
| review | in a scratch git repo with a seeded `eval` change: `claude -p '/rita:review' --plugin-dir $R/plugins/claude-code` (profile with `review` enabled, `model = "fake"`) | Verdict `blocking`, the finding at `src/pay.py:42`, the FAKE MODEL banner repeated first by Claude, the receipt path; the run was metered (`$0.05/$5.00` in the status line) |
| mod | `claude -p '/rita-panel' --plugin-dir $R/plugins/claude-code/mods/rita-status --output-format stream-json --verbose` | The module loaded and answered its command; the stream carried `ui_status` events from `rita-status` with `rita: live \| daemon up \| 0 pending \| $0.05/$5.00` |

Not seen live: the panel's drawing and the toast (a headless run has no surface to draw them; they
are covered by `claude plugin test`), and an interactive session where Claude Code shows the
`ask` prompt to a person. Claude Code reports a hook's deny as `PreToolUse:Bash hook error: ...`
in some messages; the call is blocked either way.
