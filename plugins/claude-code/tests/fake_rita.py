#!/usr/bin/env python3
"""A fake `rita` for the slash-command and MCP tests. It answers `status --json`, `audit --json`
and `plugin invoke` from files named in the environment, logs every argv, and fails loudly on
`grant`: the commands must never call it."""
import json
import os
import sys

args = sys.argv[1:]
with open(os.environ["FAKE_RITA_LOG"], "a") as log:
    log.write(json.dumps(args) + "\n")
if "grant" in args:
    print("fake rita: a slash command ran `rita grant`", file=sys.stderr)
    sys.exit(99)
if args[:2] == ["status", "--json"]:
    if os.environ.get("FAKE_RITA_FAIL"):
        print("rita: the store cannot be opened", file=sys.stderr)
        sys.exit(1)
    print(open(os.environ["FAKE_RITA_STATUS"]).read())
    sys.exit(0)
if args[:2] == ["audit", "--json"]:
    # The audit query: the rows in FAKE_RITA_AUDIT, filtered as `rita audit` filters them.
    rows = json.load(open(os.environ["FAKE_RITA_AUDIT"]))
    opts = dict(zip(args[2::2], args[3::2]))
    rows = [r for r in rows if opts.get("--session", r["session"]) == r["session"]
            and opts.get("--decision", r["decision"]) == r["decision"]]
    for r in rows[-int(opts.get("-n", "30")):]:
        print(json.dumps(r))
    sys.exit(0)
if args[:4] == ["plugin", "invoke", "review", "run"]:
    reply = json.load(open(os.environ["FAKE_RITA_INVOKE"]))
    print(json.dumps(reply))
    sys.exit(0 if reply.get("ok") else 1)
if args[:2] == ["claude-code", "restart"]:
    if "deadbeef" in args:
        print("rita claude-code restart: no background session deadbeef is running on this machine", file=sys.stderr)
        sys.exit(1)
    print("restarting 1 session(s) in 15s: me (1df3252c), this session\nlog: /state/claude-code/restart.log")
    sys.exit(0)
print(f"fake rita: unexpected {args}", file=sys.stderr)
sys.exit(2)
