"""Layers only add denials. A profile cannot allow what the core denies, cannot redefine a core
rule, and cannot switch off what its parent requires. A profile that tries does not load, and a
profile that does not load is never applied: a running daemon keeps the last good policy, and a
process with none in memory enforces the approved policy kept in the store, or, when it cannot be put
back (the profile itself does not load), denies everything rather than falling back to something looser."""

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True
STRICT = {"id": "no-curl", "tool": "^Bash$", "field": "command", "pattern": "\\bcurl\\b", "decision": "deny",
          "reason": "No downloads in this profile.", "fix": "Ask the operator for the file."}


def assert_refused(t, why):
    # Validate, then swap: the daemon did not apply it and says why.
    report = t.inspect()
    assert report["held"] or report["error"], (why, report)
    assert t.bash("rm -rf /")["decision"] == "deny", why
    code, text = t.rita("profile", "show")
    assert code != 0, f"`rita profile show` accepted a profile that {why}: {text}"
    # With nothing in memory (the daemon is gone): the approved policy from the store, or a deny of everything.
    if t.ping():
        t.kill_daemon()
    out = t.bash("ls", session=f"s-{why}")
    if out["decision"] == "deny":
        assert (out["rule"], out["layer"]) == ("profile-invalid", "core"), (why, out)
    else:
        cold = t.inspect()
        assert cold["kept"] is True and "ask-rm" in [r["id"] for r in cold["rules"]], (why, cold)
    assert t.bash("rm -rf /")["decision"] == "deny", why
    t.up()


def check(t, rules):
    t.profile(policy={"strict.json": rules})
    assert t.bash("rm -rf /")["rule"] == "no-rm-rf-root-or-home", "the core layer is always there"
    curl = t.bash("curl -O https://example.com/x")
    assert (curl["decision"], curl["rule"], curl["layer"]) == ("deny", "no-curl", "profile"), curl
    layers = {l["layer"]: l["rules"] for l in t.inspect()["layers"]}
    assert layers["core"] >= 4 and layers["profile"] >= 1, layers


def run(t):
    check(t, [STRICT])

    # Strictest wins: a profile rule that would only ask does not soften a core denial of the same call.
    soft = dict(STRICT, id="ask-rm", pattern="\\brm\\b", grant="cleanup")
    t.profile(policy={"strict.json": [soft]})
    assert t.bash("rm -rf /")["decision"] == "deny"
    assert t.operator("grant", "approve", "cleanup", "--for", "1h")[0] == 0
    assert t.bash("rm notes.txt")["decision"] == "allow"
    hard = t.bash("rm -rf /")
    assert (hard["decision"], hard["layer"]) == ("deny", "core"), hard

    t.profile(policy={"loose.json": [dict(STRICT, id="allow-rm", decision="allow")]})
    assert_refused(t, "has an allow rule")
    t.profile(policy={"loose.json": [dict(STRICT, id="no-rm-rf-root-or-home", pattern="never-matches")]})
    assert_refused(t, "redefines a core rule")
    t.profile(policy={"loose.json": "{ this is not json"})
    assert_refused(t, "has an unreadable policy file")
    t.profile('[switches]\nsome-plugin = "sometimes"\n')
    assert_refused(t, "has an unknown switch value")
    if t.mode == "minimal":
        t.profile('[switches]\ngitguard = "off"\n')
        assert_refused(t, "switches off a guard its parent enforces")
        t.profile('[switches]\ngitguard = "shadow"\n')
        assert_refused(t, "lowers a guard its parent enforces to shadow")

    # Fixing the profile is enough: it reloads and tool calls work again.
    t.profile(policy={"strict.json": [STRICT]})
    assert t.bash("ls")["decision"] == "allow"
    assert t.rita("profile", "show")[0] == 0


def red(t):
    check(t, [])
