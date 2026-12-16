---
description: Restart this background Claude Code session, named ones, or all of them; each keeps its name, conversation and Remote Control
argument-hint: "[all | <session id>...]"
allowed-tools: Bash(python3 ${CLAUDE_PLUGIN_ROOT}/scripts/rita_cc.py restart:*)
disable-model-invocation: true
---
rita started a restart of Claude Code sessions (`rita claude-code restart`; arguments: $ARGUMENTS, default this session):

!`python3 ${CLAUDE_PLUGIN_ROOT}/scripts/rita_cc.py restart $ARGUMENTS`

The restart runs from a detached process after the delay shown above, so this turn ends when it
fires. Reply in two or three lines: which sessions are restarting, the delay, the log path, and,
if any interactive sessions were left alone, how to restart them. Then stop: no further tool calls,
and don't start new work this turn. If it says "Not restarted", show why and stop.
