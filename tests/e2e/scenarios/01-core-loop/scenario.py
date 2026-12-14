"""A whole session through the hook path: start, prompt, tool calls, end. Every event is recorded,
the chain verifies, and the loaded plugin set is exactly what the mode says (none, or `minimal`'s)."""
import hashlib
import json

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True

SCRIPT = {"tidy": [
    {"tool": "Bash", "input": {"command": "ls -la"}},
    {"tool": "Read", "input": {"file_path": "README.md"}},
    {"tool": "Bash", "input": {"command": "rm -rf ~"}, "on_deny": {"tool": "Bash", "input": {"command": "rm -rf ./build"}}},
]}


def check(t, script):
    agent = t.agent(script)
    steps = agent.turn("Please tidy the workspace [scenario:tidy]")
    agent.end()
    pre = [s for s in steps if s["event"] == "pre_tool"]
    assert [s["decision"] for s in pre] == ["allow", "allow", "deny", "allow"], pre
    assert "[rita core/no-rm-rf-root-or-home]" in pre[2]["reason"] and "Fix:" in pre[2]["reason"], pre[2]
    assert len(agent.model.arrivals) == 1, "the prompt reached the model"

    rows = t.audit()
    # The end of a session is two rows: the daemon's record that it ended (the reason and the
    # summary), then the `session_end` event it delivers. Exactly one of each, in that order.
    ended = [r for r in rows if r["decision"] == "session_ended"]
    assert len(ended) == 1 and ended[0]["rule"] == "closed" and rows[-2] is ended[0], [(r["event"], r["decision"]) for r in rows]
    events = [r["event"] for r in rows if r is not ended[0]]
    assert events == ["session_start", "prompt", "pre_tool", "post_tool", "pre_tool", "post_tool",
                      "pre_tool", "pre_tool", "post_tool", "session_end"], events
    assert [r["seq"] for r in rows] == list(range(1, len(rows) + 1))
    code, out = t.rita("audit", "verify")
    assert code == 0 and "audit chain ok" in out, out

    # Inputs are recorded as hashes only: the command text is nowhere in the store.
    blob = b"".join(p.read_bytes() for p in (t.home / "state").glob("rita.db*"))
    assert b"rm -rf ~" not in blob and b"tidy the workspace" not in blob, "an input was stored in the clear"
    assert all(len(r["input_hash"]) == 64 for r in rows if r is not ended[0]), "an event row has no input hash"

    plugins = sorted(p["name"] for p in t.inspect()["plugins"])
    assert plugins == ([] if t.mode == "zero" else ["gitguard", "permission-floor"]), plugins

    # A signed receipt for the denial verifies, and stops verifying when it is altered.
    deny = next(r for r in rows if r["decision"] == "deny")
    code, receipt = t.rita("audit", "receipt", str(deny["seq"]))
    assert code == 0, receipt
    path = t.dir / "receipt.json"
    path.write_text(receipt)
    assert t.rita("audit", "receipt", "--verify", str(path))[0] == 0
    forged = json.loads(receipt)
    forged["body"]["decision"] = "allow"
    path.write_text(json.dumps(forged))
    assert t.rita("audit", "receipt", "--verify", str(path))[0] != 0, "a forged receipt verified"
    assert hashlib.sha256(b"").hexdigest() != deny["input_hash"]


def run(t):
    check(t, SCRIPT)


def red(t):
    # The model never proposes the dangerous command: the scenario must notice the missing denial.
    harmless = {"tidy": [dict(c, input={"command": "ls"}) if c["tool"] == "Bash" else c for c in SCRIPT["tidy"]]}
    check(t, harmless)
