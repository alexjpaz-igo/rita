"""Before 1.0.0 nothing blocks, but approving stays the operator's (lesson: agents trying to settle
their own asks). With a release's behaviour (no test switch), a rule that names a grant lets the call
through with a warning and opens no request. The operator pre-approves by name from their terminal.
An agent session cannot approve or revoke a grant, or approve a policy change: not with its marker
set, not with the marker taken out (`env -u CLAUDECODE`, no terminal). Seeded red: the operator's
own terminal is let through, so a check that expects a refusal there fails."""

RULE = {"id": "no-deploy", "tool": "^Bash$", "field": "command", "pattern": "\\bdeploy\\.sh\\b", "decision": "deny",
        "grant": "deploy", "reason": "A deploy changes what users see."}


def agent_envs(t):
    agent = {k: v for k, v in t.env.items() if k != "RITA_TEST_ENFORCE"}
    unmarked = {k: v for k, v in agent.items() if k != "CLAUDECODE"}
    return {"agent": agent, "marker removed": unmarked}


def refused(t, env, *args):
    code, out = t.rita(*args, env=env)
    return code != 0 and ("Only the operator" in out or "operator terminal" in out or "own terminal" in out), (code, out)


def check(t, envs):
    released = agent_envs(t)["agent"]
    if t.ping():
        t.kill_daemon()
    t.up(env=released)
    t.profile(policy={"deploy.json": [RULE]})
    out = t.bash("./deploy.sh staging", env=released)
    assert out["decision"] == "allow" and any("not blocked" in c for c in out.get("context", [])), out
    assert not [g for g in t.grants() if g["status"] == "pending"], "a warning opens no request"

    for label, env in envs.items():
        for args in (("grant", "approve", "deploy", "--for", "1h"), ("grant", "revoke", "deploy"),
                     ("policy", "approve")):
            ok, detail = refused(t, env, *args)
            assert ok, (label, args, detail)
    assert not [g for g in t.grants() if g["status"] == "active"], "no agent made a grant"

    code, out = t.operator("grant", "approve", "deploy", "--for", "1h")
    assert code == 0, out
    assert [g for g in t.grants() if g["status"] == "active"], "the operator's grant is active"


def run(t):
    check(t, agent_envs(t))


def red(t):
    # Seeded failure: the operator's own environment (a terminal, no agent marker) is not refused.
    operator = {k: v for k, v in t.operator_env.items() if k != "RITA_TEST_ENFORCE"}
    def as_operator(*args, env=None):
        return t.operator(*args, env=env)
    t.rita = as_operator
    check(t, {"operator": operator})
