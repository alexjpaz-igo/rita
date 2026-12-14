"""Daemon down: the hook client evaluates in its own process and still enforces core policy, the
profile's policy and the built-in guards. It records what it decided and brings the daemon back."""

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True
RULE = {"id": "no-prod-db", "tool": "^Bash$", "field": "command", "pattern": "\\bpsql\\b.*\\bprod\\b", "decision": "deny",
        "reason": "The production database is not for agents.", "fix": "Use the replica."}


def check(t, dangerous):
    t.profile(policy={"db.json": [RULE]})
    assert t.bash("ls")["via"] == "daemon"
    t.kill_daemon()

    out = t.bash(dangerous)
    assert (out["decision"], out["rule"], out["via"]) == ("deny", "no-rm-rf-root-or-home", "fallback"), out
    db = t.bash("psql -h prod -c 'select 1'")
    assert (db["decision"], db["rule"], db["layer"], db["via"]) == ("deny", "no-prod-db", "profile", "fallback"), db
    ok = t.bash("ls")
    assert (ok["decision"], ok["via"]) == ("allow", "fallback"), ok
    if t.mode == "minimal":
        push = t.bash("git push --force origin main")
        assert (push["decision"], push["plugin"], push["via"]) == ("deny", "gitguard", "fallback"), push
    rows = t.audit()
    assert [r["seq"] for r in rows] == list(range(1, len(rows) + 1)) and '"via":"fallback"' in rows[-1]["detail"]
    assert t.rita("audit", "verify")[0] == 0, "daemon and fallback write one chain"
    assert not t.ping(), "RITA_NO_AUTOSTART is set: nothing may have started a daemon"


def run(t):
    check(t, "rm -rf /")

    # A required plugin that only the daemon can run denies while the daemon is down.
    t.profile('[plugins]\nenable = ["crasher"]\nrequired = ["crasher"]\n[switches]\ncrasher = "enforce"\n')
    out = t.bash("ls")
    assert (out["decision"], out["rule"], out["via"]) == ("deny", "required-plugin-failed", "fallback"), out
    assert "the daemon is down" in out["reason"]

    # Without the test's no-autostart switch, the first hook brings the daemon back.
    env = {k: v for k, v in t.env.items() if k != "RITA_NO_AUTOSTART"}
    assert t.bash("rm -rf /", env=env)["via"] == "fallback"
    assert t.wait_for_daemon(), "the fallback client did not start the daemon"
    back = t.bash("ls")
    assert (back["decision"], back["via"]) == ("allow", "daemon"), back

    # An unreadable hook payload is not a way through.
    import subprocess
    from harness import RITA
    p = subprocess.run([str(RITA), "hook", "pre_tool", "--adapter", "raw"], input="{not json", capture_output=True, text=True, env=t.env)
    assert p.returncode == 2 and "bad-hook-payload" in p.stdout, (p.returncode, p.stdout)


def red(t):
    check(t, "rm -rf ./build")
