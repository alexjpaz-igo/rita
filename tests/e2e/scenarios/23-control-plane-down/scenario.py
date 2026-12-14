"""Control plane down. On this branch of the design the control plane is the console plus the
control-plane policy layer read from a local file; there is no remote store yet. So this proves
what exists: with the console killed, and then the daemon killed too, a session still works, core,
profile and control-plane rules still deny, a rule that names a grant still asks (grants fail
closed), the operator can still approve from a terminal, and when the console comes back it shows
every decision made while it was away, on one verified chain."""
import json

from console import Console

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True

GRANT_RULE = {"id": "no-deploy", "tool": "^Bash$", "field": "command", "pattern": "\\bdeploy\\.sh\\b", "decision": "deny",
              "grant": "deploy", "reason": "A deploy changes what users see."}
PROFILE_RULE = {"id": "no-prod-db", "tool": "^Bash$", "field": "command", "pattern": "\\bpsql\\b.*\\bprod\\b",
                "decision": "deny", "reason": "The production database is not for agents.", "fix": "Use the replica."}
CP_RULE = {"id": "cp-no-foo", "tool": "^Bash$", "field": "command", "pattern": "\\bfoo\\b", "decision": "deny",
           "reason": "The control plane forbids foo."}
DEPLOY = "./deploy.sh staging"


def check(t, dangerous):
    t.profile(policy={"deploy.json": [GRANT_RULE], "db.json": [PROFILE_RULE]})
    control = t.home / "state/control-plane"
    control.mkdir(parents=True, exist_ok=True)
    (control / "policy.json").write_text(json.dumps({"rules": [CP_RULE]}))
    assert t.send({"op": "reload"})["ok"]

    console = Console(t)
    try:
        foo = t.bash("foo --bar")
        assert (foo["decision"], foo["rule"], foo["layer"]) == ("deny", "cp-no-foo", "control_plane"), foo
        assert {r["id"]: r["layer"] for r in console.get_json("/api/v1/rules")["rules"]}["cp-no-foo"] == "control_plane"
        seen_before = console.get_json("/api/v1/activity")["next_seq"]
    finally:
        console.kill()

    # The console is gone. A caller learns so at once; nothing waits on it.
    assert console.refused_fast(), "a dead console must refuse the connection inside the hook budget"
    start = t.raw("session_start", {"source": "startup"}, session="while-down")
    assert start["decision"] == "allow" and start["via"] == "daemon", start
    out = t.bash(dangerous, session="while-down")
    assert (out["decision"], out["layer"]) == ("deny", "core"), out
    db = t.bash("psql -h prod -c 'select 1'", session="while-down")
    assert (db["decision"], db["rule"], db["layer"]) == ("deny", "no-prod-db", "profile"), db
    foo = t.bash("foo", session="while-down")
    assert (foo["decision"], foo["rule"]) == ("deny", "cp-no-foo"), "the control-plane layer is a local file and still enforced"
    # Grants fail closed: with nowhere to approve in a browser, the rule still asks and names the way out.
    ask = t.bash(DEPLOY, session="while-down")
    assert ask["decision"] == "ask" and "rita grant approve" in ask["reason"], ask
    assert t.bash("echo ok", session="while-down")["decision"] == "allow", "the session is usable"
    # The operator's terminal still works without the console.
    (request,) = [g for g in t.grants() if g["status"] == "pending"]
    code, text = t.operator("grant", "approve", request["id"], "--for", "30m")
    assert code == 0, text
    assert t.bash(DEPLOY, session="while-down")["decision"] == "allow"

    # The daemon goes too. The console can come back without it and reads the same store.
    t.kill_daemon()
    out = t.bash(dangerous, session="while-down")
    assert (out["decision"], out["via"]) == ("deny", "fallback"), out
    assert t.bash("foo", session="while-down")["rule"] == "cp-no-foo"
    with Console(t) as back:
        rows = t.audit()
        missed = back.get_json(f"/api/v1/activity?after_seq={seen_before}&limit=1000")["records"]
        assert [r["seq"] for r in missed] == [r["seq"] for r in rows if r["seq"] > seen_before], "every row made while down, in order"
        assert any(r["session"] == "while-down" and r["decision"] == "granted" for r in missed)
        assert any(r["decision"] == "grant_approved" for r in missed)
        grant = back.get_json(f"/api/v1/grants/{request['id']}")
        assert (grant["state"], grant["decided_by"]) == ("active", "operator"), grant
        rules = {r["id"] for r in back.get_json("/api/v1/rules")["rules"]}
        assert {"cp-no-foo", "no-deploy", "no-prod-db", "no-self-grant"} <= rules, "rules are read without the daemon"
        assert ("no-console-write" in rules) == (t.mode == "minimal"), "a rule of the `minimal` profile, read without the daemon"
        assert "while-down" in back.get("/activity")
    assert t.rita("audit", "verify")[0] == 0, "the daemon, the fallback client, the CLI and the console write one chain"


def run(t):
    check(t, "rm -rf /")


def red(t):
    check(t, "rm -rf ./build")
