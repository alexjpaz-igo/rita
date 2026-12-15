# rita for pi

`rita.ts` is a [pi](https://pi.dev) extension that hands pi's tool calls to rita through the `raw`
hook adapter (`rita hook <event> --adapter raw`), so pi gets the same policy, audit and warnings
as Claude Code.

    pi -e sdk/pi/rita.ts                     # one session
    cp sdk/pi/rita.ts ~/.pi/agent/extensions/ # every session

- `tool_call` → `pre_tool`. pi's tool names are mapped to the names rita's rules use (`bash` →
  `Bash`, `read` → `Read`, ...; `path` is also passed as `file_path`). A `deny` or `ask` blocks the
  call with rita's reason. That only happens with blocking on: no 0.x release blocks.
- rita's warnings are appended to the tool's result, so the agent reads them.
- `tool_result` → `post_tool`, `session_start`, and `agent_end` → `turn_end`.
- If rita cannot be reached, or prints nothing, the call goes ahead: rita failing never stops the
  agent. `RITA_BIN` names the binary (default `rita` on `PATH`).

Tested live by `tests/live/run.py --agent pi` (guard, warn, self-approve).
