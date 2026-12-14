"""Core rules are opt-in until v1.0.0. With no profile, or under `minimal` and `default`, they are
off: `rm -rf /` and a read of the operator's directory are not denied by policy. A profile that does
not say so is alerted; `minimal` says "off" out loud and is not. The shipped `secure` profile
enforces every core rule, and the real-path check stops what the patterns do not name, while a repo
that is merely called `rita-operator` goes through. `shadow` records a core denial without applying
it. Seeded red: expect the core denial without opting in."""

SWITCHES = ("no-rm-rf-root-or-home", "no-self-grant", "no-hook-forgery", "no-state-tamper")


def run(t):
    token = f"cat {t.operator_dir}/operator.token"
    alerts = t.inspect()["alerts"]
    unset = [a for a in alerts if "core rules are off" in a]
    if t.mode == "zero":
        assert unset and all(s in unset[0] for s in SWITCHES) and "secure" in unset[0], alerts
    else:
        assert not unset, f"`minimal` sets the core switches off out loud: {alerts}"
    for cmd in ("rm -rf /", token, "rita grant approve x"):
        out = t.bash(cmd)
        assert out["decision"] == "allow", (cmd, out)
    t.activate("default")
    assert t.bash("rm -rf /")["decision"] == "allow", "`default` leaves the core rules off"

    t.activate("secure")
    for cmd, rule in (("rm -rf /", "no-rm-rf-root-or-home"), ("rita grant approve x", "no-self-grant"),
                      ("rita hook pre_tool --adapter raw", "no-hook-forgery"), (token, "no-state-tamper")):
        out = t.bash(cmd)
        assert (out["decision"], out["rule"], out["layer"]) == ("deny", rule, "core"), (cmd, out)
    for cmd in ("gh pr view 1 -R someone/rita-operator", "rm -rf ./build"):
        assert t.bash(cmd)["decision"] == "allow", cmd

    # Shadow: the call goes through and the denial is on the record at the core layer.
    t.profile('[switches]\nno-rm-rf-root-or-home = "shadow"\n')
    assert t.bash("rm -rf /")["decision"] == "allow"
    rows = [(r["decision"], r["layer"], r["rule"]) for r in t.audit() if r["decision"] == "shadow_deny"]
    assert ("shadow_deny", "core", "no-rm-rf-root-or-home") in rows, rows


def red(t):
    # Seeded failure: expect the core rules to deny before any profile switches them on.
    out = t.bash("rm -rf /")
    assert out["decision"] == "deny", out
