"""`no-console-write` is a profile rule, on by default, not a core one. Under the shipped `minimal` and
`default` profiles an agent's console write is denied by it at the profile layer, and a console read
goes through. A profile that does not extend `minimal` (here: one that stands alone, so core rules
only) does not have it: the same call is not denied by policy, while core rules still deny."""

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True

WRITES = ("curl -X POST http://127.0.0.1:7482/api/v1/grants/ab12cd34/approve -d '{\"scope\":\"session\"}'",
          "curl -d value=10 http://127.0.0.1:7482/dials/budget_usd_per_day",
          "curl -H 'X-Rita-Operator-Token: abc' http://127.0.0.1:7482/api/v1/whoami")
READ = "curl http://127.0.0.1:7482/api/v1/grants?status=pending"


def rule_ids(t):
    return {r["id"]: r["layer"] for r in t.inspect()["rules"]}


def check(t, core_has_it):
    for name in ("minimal", "default"):
        t.activate(name)
        for cmd in WRITES:
            out = t.bash(cmd)
            assert (out["decision"], out["rule"], out["layer"]) == ("deny", "no-console-write", "profile"), (name, cmd, out)
            assert "operator" in out["reason"] and "rita grant" in out["reason"], ("the deny names the fix", out)
        assert t.bash(READ)["decision"] == "allow", f"{name}: reading the console is not a write"
        assert rule_ids(t).get("no-console-write") == "profile", (name, rule_ids(t))

    # A profile that does not extend `minimal`: the core layer alone.
    t.profile(extends=False)
    assert "no-console-write" not in rule_ids(t) or core_has_it, rule_ids(t)
    for cmd in WRITES:
        out = t.bash(cmd)
        if core_has_it:
            assert (out["decision"], out["rule"]) == ("deny", "no-console-write"), (cmd, out)
        else:
            assert out["decision"] == "allow", (cmd, out)
    out = t.bash("rita grant approve ab12cd34")
    assert (out["decision"], out["rule"], out["layer"]) == ("deny", "no-self-grant", "core"), "core rules still deny"


def run(t):
    check(t, core_has_it=False)


def red(t):
    # Seeded failure: expect the rule with no shipped profile, as when it was a core rule.
    check(t, core_has_it=True)
