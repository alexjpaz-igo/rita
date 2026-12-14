"""Ask, grant, allow, expiry. A rule with a named grant asks instead of denying; only the operator
can approve; the grant is scoped and time-boxed; when it ends the rule asks again."""
import time

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True

RULE = {"id": "no-deploy", "tool": "^Bash$", "field": "command", "pattern": "\\bdeploy\\.sh\\b", "decision": "deny",
        "grant": "deploy", "reason": "A deploy changes what users see."}
CALL = "./deploy.sh staging"


def pending(t):
    return [g for g in t.grants() if g["status"] == "pending"]


def check(t, approve):
    t.profile(policy={"deploy.json": [RULE]})
    ask = t.bash(CALL)
    assert (ask["decision"], ask["rule"], ask["grant"], ask["layer"]) == ("ask", "no-deploy", "deploy", "profile"), ask
    (request,) = pending(t)
    assert f"rita grant approve {request['id']}" in ask["reason"], ask
    assert t.bash(CALL)["decision"] == "ask" and len(pending(t)) == 1, "asking twice opens one request"

    if approve:
        code, out = t.operator("grant", "approve", request["id"], "--for", "2s")
        assert code == 0 and "is active" in out, out
    granted = t.bash(CALL)
    assert (granted["decision"], granted["grant"]) == ("allow", "deploy"), granted
    assert t.bash(CALL, session="another-session")["decision"] == "allow", "--for covers every session"
    row = next(r for r in t.audit() if r["seq"] == granted["audit_seq"])
    assert (row["decision"], row["rule"], row["grant"]) == ("granted", "no-deploy", "deploy"), row
    grant = next(g for g in t.grants() if g["id"] == request["id"])
    assert grant["status"] == "active" and grant["decided_by"] == "operator" and grant["receipt"], grant
    assert any(r["decision"] == "grant_approved" for r in t.audit()), "the approval itself is on the record"

    time.sleep(2.2)
    expired = t.bash(CALL)
    assert expired["decision"] == "ask", f"the grant outlived its two seconds: {expired}"
    assert next(g for g in t.grants() if g["id"] == request["id"])["status"] == "expired"


def run(t):
    check(t, approve=True)

    # Session scope: approving a request with no --for covers that session only, until it ends.
    (request,) = pending(t)
    assert t.operator("grant", "approve", request["id"])[0] == 0
    assert t.bash(CALL)["decision"] == "allow"
    assert t.bash(CALL, session="another-session")["decision"] == "ask"
    t.hook("session_end", {"reason": "exit"})
    assert t.bash(CALL)["decision"] == "ask", "a session grant ended with its session"

    # Revoke takes effect on the next call. Denying a request leaves the rule asking.
    for g in pending(t):
        assert t.operator("grant", "deny", g["id"])[0] == 0
    assert t.operator("grant", "approve", "deploy", "--for", "1h")[0] == 0  # pre-approval by name
    assert t.bash(CALL)["decision"] == "allow"
    assert t.operator("grant", "revoke", "all")[0] == 0
    assert t.bash(CALL)["decision"] == "ask"

    # No grant outlives eight hours, and a grant lifts only the rule that names it.
    assert t.operator("grant", "approve", "deploy", "--for", "9h")[0] == 0
    grant = [g for g in t.grants() if g["status"] == "active"][-1]
    assert grant["expires_ms"] - grant["decided_ms"] <= 8 * 3600 * 1000, "a nine-hour request is cut to eight"
    assert t.bash("rm -rf /")["decision"] == "deny", "a grant never lifts a core rule"


def red(t):
    check(t, approve=False)
