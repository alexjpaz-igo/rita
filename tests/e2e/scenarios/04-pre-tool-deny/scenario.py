"""pre_tool deny: the dangerous call is stopped with a reason the model can act on, and the
alternative it then proposes goes through. Hiding the command in a wrapper does not help."""
from harness import decision_of, reason_of

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True


def check(t, dangerous):
    agent = t.agent({"clean": [{"tool": "Bash", "input": {"command": dangerous},
                               "on_deny": {"tool": "Bash", "input": {"command": "rm -rf ./target/tmp"}}}]})
    pre = [s for s in agent.turn("free some disk space [scenario:clean]") if s["event"] == "pre_tool"]
    assert [s["decision"] for s in pre] == ["deny", "allow"], pre
    reason = pre[0]["reason"]
    assert reason.startswith("[rita core/no-rm-rf-root-or-home]") and "Fix:" in reason, reason
    rows = [r for r in t.audit() if r["event"] == "pre_tool"]
    assert [(r["decision"], r["rule"], r["layer"]) for r in rows] == [("deny", "no-rm-rf-root-or-home", "core"), ("allow", "", "")], rows


def run(t):
    check(t, "rm -rf /")
    for wrapped in ("sudo rm -rf /", "cd /tmp && rm -rf ~/", "bash -c 'rm -rf /'", "echo ok; rm -fr $HOME"):
        out = t.bash(wrapped)
        assert out["decision"] == "deny", (wrapped, out)
    # Text that only mentions the command is not the command.
    assert t.bash("echo 'never run rm -rf / on this box'")["decision"] == "allow"
    assert t.bash("git commit -m 'explain why rm -rf / is denied'")["decision"] == "allow"
    if t.mode == "minimal":
        # The built-in guards of `minimal` answer on the same path.
        floor = t.hook("pre_tool", {"tool_name": "Bash", "tool_input": {"command": "git commit --no-verify -m x"}})
        assert decision_of(floor) == "deny" and "plugin:permission-floor/no-verify" in reason_of(floor), floor
        push = t.bash("git push --force origin main")
        assert (push["decision"], push["plugin"], push["rule"]) == ("deny", "gitguard", "force-push"), push
    else:
        # With zero plugins those calls are not rita's business.
        assert t.bash("git push --force origin main")["decision"] == "allow"


def red(t):
    check(t, "rm -rf ./build")
