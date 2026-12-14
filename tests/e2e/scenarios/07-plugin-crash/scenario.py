"""A required plugin that crashes or misses its deadline denies. An optional one has no opinion.
Either way the failure is on the record and the plugin is restarted for the next call."""
import time

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True

PROFILE = '[plugins]\nenable = ["crasher"]\n{required}[switches]\ncrasher = "enforce"\n'


def check(t, required):
    t.profile(PROFILE.format(required='required = ["crasher"]\n' if required else ""))
    assert t.bash("ls")["decision"] == "allow"
    for command, why in (("crash-now", "crashed"), ("stall-now", "missed its deadline")):
        started = time.perf_counter()
        out = t.bash(f"echo {command}")
        took = time.perf_counter() - started
        assert (out["decision"], out["rule"], out["plugin"]) == ("deny", "required-plugin-failed", "crasher"), out
        assert why in out["reason"] and "Fix:" in out["reason"], out
        assert took < 1.5, f"the deadline is 300 ms; the answer took {took:.2f}s"
        assert why in next(r for r in t.audit() if r["seq"] == out["audit_seq"])["detail"]
        assert t.bash("ls")["decision"] == "allow", "the plugin was not restarted"
    measured = next(p for p in t.inspect()["plugins"] if p["name"] == "crasher")["measured"]
    assert measured["timeouts"] == 1 and measured["errors"] == 1, measured


def run(t):
    check(t, required=True)
    # Optional: the same failures are no opinion. The call goes through and the failure is recorded.
    t.profile(PROFILE.format(required=""))
    for command, why in (("crash-now", "crashed"), ("stall-now", "missed its deadline")):
        out = t.bash(f"echo {command}")
        assert out["decision"] == "allow", out
        assert why in next(r for r in t.audit() if r["seq"] == out["audit_seq"])["detail"]
    # Optional never means "core policy off".
    assert t.bash("echo crash-now; rm -rf /")["decision"] == "deny"
    # A required plugin that is not there at all fails preflight and denies.
    t.profile('[plugins]\nenable = ["no-such-plugin"]\nrequired = ["no-such-plugin"]\n[switches]\nno-such-plugin = "enforce"\n')
    out = t.bash("ls", session="fresh")
    assert out["decision"] == "deny", out
    # A plugin that is enabled with no switch is off, and says so.
    t.profile('[plugins]\nenable = ["crasher"]\n')
    report = t.inspect()
    assert "crasher" in report["off"] and any("crasher" in a for a in report["alerts"]), report["alerts"]
    assert t.bash("echo crash-now")["decision"] == "allow"


def red(t):
    check(t, required=False)
