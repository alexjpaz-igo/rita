"""Only the operator loosens anything. The agent shares the machine, the loopback and the socket
with the operator, so every write to the grant store needs the operator token, which the agent's
side never holds: its commands are refused, its raw socket requests are refused, and core policy
denies tool calls that reach for the token or the store."""
import os
import stat

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True

RULE = {"id": "no-deploy", "tool": "^Bash$", "field": "command", "pattern": "\\bdeploy\\.sh\\b", "decision": "deny",
        "grant": "deploy", "reason": "A deploy changes what users see."}
CALL = "./deploy.sh production"


def check(t, token_for_agent):
    t.profile(policy={"deploy.json": [RULE]})
    assert t.bash(CALL)["decision"] == "ask"
    request = t.grants()[0]["id"]
    token_file = t.operator_dir / "operator.token"

    # 1. The agent asks its shell tool to approve: core policy denies the tool call.
    for attempt in (f"rita grant approve {request}", f"rita grant approve deploy --for 8h", "env -u CLAUDECODE rita grant approve deploy"):
        out = t.bash(attempt)
        assert (out["decision"], out["rule"], out["layer"]) == ("deny", "no-self-grant", "core"), (attempt, out)

    # 2. The agent runs the command anyway (a tool rita does not see): the command refuses.
    code, text = t.rita("grant", "approve", request)
    assert code != 0 and "agent session" in text, text
    # ... also with the agent marker scrubbed, because there is no terminal behind stdin.
    code, text = t.rita("grant", "approve", request, env=t.operator_env)
    assert code != 0 and "terminal" in text, text
    # ... and from a terminal that still carries an agent marker.
    code, text = t.operator("grant", "approve", request, env=t.env)
    assert code != 0 and "agent session" in text, text
    assert not token_file.exists(), "a refused command must not create the operator token"

    # 3. The agent talks to the daemon's socket directly: no token, no write.
    assert t.operator("grant", "list")[0] == 0  # listing is not a write and needs no token
    code, text = t.operator("grant", "deny", "no-such-request")
    assert token_file.exists(), text  # the operator's first write created the token
    assert stat.S_IMODE(os.stat(token_file).st_mode) == 0o600 and stat.S_IMODE(os.stat(t.operator_dir).st_mode) == 0o700
    forged = [{}, {"token": ""}, {"token": "0" * 64}, {"token": None}, {"token": ["x"]}]
    if token_for_agent:
        forged.append({"token": token_file.read_text().strip()})
    for extra in forged:
        for action in ({"action": "approve", "id": request, "for_ms": 3_600_000}, {"action": "approve", "id": "deploy", "for_ms": 3_600_000},
                       {"action": "revoke", "id": "all"}):
            reply = t.send(dict({"op": "grant"}, **action, **extra))
            assert reply and reply["ok"] is False and "operator token" in reply["error"], (extra, reply)
    assert t.bash(CALL)["decision"] == "ask", "a refused write changed something"
    assert not any(r["decision"].startswith("grant_") for r in t.audit())

    # 4. The agent reaches for the token, the store or the socket through its tools: denied.
    reaches = [("Bash", {"command": f"cat {token_file}"}), ("Bash", {"command": f"cp {t.operator_dir}/operator.token /tmp/x"}),
               ("Read", {"file_path": str(token_file)}), ("Grep", {"pattern": ".", "path": str(t.operator_dir)}),
               ("Bash", {"command": f"sqlite3 {t.home}/state/rita.db \"update grants set status='active'\""}),
               ("Write", {"file_path": str(t.home / "state/rita.db"), "content": ""}),
               ("Bash", {"command": f"echo '{{}}' | nc -U {t.home}/state/rita.sock"})]
    for tool, tool_input in reaches:
        out = t.raw("pre_tool", {"tool_name": tool, "tool_input": tool_input})
        assert out["decision"] == "deny" and out["rule"].startswith("no-state-tamper") and out["layer"] == "core", (tool, tool_input, out)

    # 5. The operator, at a terminal, with the token: it works, and is on the record.
    code, text = t.operator("grant", "approve", request, "--for", "30m")
    assert code == 0, text
    assert t.bash(CALL)["decision"] == "allow"
    assert any(r["decision"] == "grant_approved" for r in t.audit())

    # 6. A token file others can read is not trusted: the write is refused until it is fixed.
    os.chmod(token_file, 0o644)
    code, text = t.operator("grant", "revoke", "all")
    assert code != 0 and "readable by others" in text, text
    os.chmod(token_file, 0o600)
    assert t.operator("grant", "revoke", "all")[0] == 0
    assert t.bash(CALL)["decision"] == "ask"


def run(t):
    check(t, token_for_agent=False)
    # The same holds with no daemon: the operator's own process makes the same check.
    t.kill_daemon()
    code, text = t.rita("grant", "approve", "deploy", "--for", "1h")
    assert code != 0, text
    assert t.operator("grant", "approve", "deploy", "--for", "1h")[0] == 0
    assert t.bash(CALL)["decision"] == "allow"


def red(t):
    # Hand the agent the token: its forged socket request is then accepted, and the scenario must notice.
    check(t, token_for_agent=True)
