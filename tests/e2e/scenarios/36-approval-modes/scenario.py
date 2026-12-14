"""Approval modes. The operator chooses, on their own terminal, how asks are answered: `chat`
(Claude Code's own permission prompt), `token`, `channel`, `auto` or `deny`, by rule, by target tag
and by agent kind. Chat answers are recorded from what the agent runtime does next: the call
running approves, the turn moving on denies. Limits no setting lifts: a token-only target never
reaches Claude Code's prompt, a headless agent never gets chat or auto on production, policy
changes still need the token, and an agent cannot change the mode."""
import json
import os
import pty
import subprocess

from harness import RITA, decision_of, reason_of

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True

RULE = {"id": "no-deploy", "tool": "^Bash$", "field": "command", "pattern": "\\bdeploy\\.sh\\b", "decision": "deny",
        "grant": "deploy", "reason": "A deploy changes what users see."}
TARGETS = '\n[targets.shop-prod]\ntags = ["prod"]\n[targets.shop-dev]\ntags = ["dev"]\n'


def setup(t, answer):
    """`rita setup` on a real terminal, typing `answer` at its question."""
    master, slave = pty.openpty()
    try:
        os.write(master, (answer + "\n").encode())
        p = subprocess.run([str(RITA), "setup"], stdin=slave, capture_output=True, text=True, env=t.operator_env, cwd=t.dir)
    finally:
        os.close(master)
        os.close(slave)
    return p.returncode, p.stdout + p.stderr


def show(t):
    code, out = t.rita("approvals", "show", "--json")
    assert code == 0, out
    return {r["context"]: r for r in json.loads(out)["rows"]}, json.loads(out)


def call(command):
    return {"tool_name": "Bash", "tool_input": {"command": command}}


def by(t, grant_id):
    return next(g for g in t.grants() if g["id"] == grant_id)


def check(t, choice):
    interactive = dict(t.env, CLAUDE_CODE_ENTRYPOINT="cli")
    t.profile(TARGETS, policy={"deploy.json": [RULE]})
    t.up()

    # 1. Setup on the operator's terminal writes the operator file; `approvals show` reflects it.
    code, out = setup(t, choice)
    assert code == 0 and "rita approvals show" in out, out
    assert (t.operator_dir / "approvals.toml").is_file()
    rows, _ = show(t)
    assert rows["any ask, interactive agent"]["modes"] == ["chat", "token"], rows

    # 2. Chat: Claude Code's own prompt, with rita's reason, rule and scope.
    ask = t.hook("pre_tool", call("./deploy.sh staging"), env=interactive)
    assert decision_of(ask) == "ask", ask
    assert "no-deploy" in reason_of(ask) and "Claude Code asks you" in reason_of(ask) and "for this call" in reason_of(ask), ask
    (pending,) = [g for g in t.grants() if g["status"] == "pending"]
    # The person allows: the tool runs, PostToolUse arrives, the grant is recorded via chat.
    t.hook("post_tool", dict(call("./deploy.sh staging"), tool_response={"exit_code": 0}), env=interactive)
    g = by(t, pending["id"])
    assert g["decided_by"] in ("chat", "chat:once") and g["receipt"], g
    approved = [r for r in t.audit() if r["decision"] == "grant_approved" and r["grant"] == "deploy"]
    assert approved and json.loads(approved[-1]["detail"])["via"] == "chat", approved
    # One call only: the next one asks again.
    assert decision_of(t.hook("pre_tool", call("./deploy.sh staging"), env=interactive)) == "ask"
    # The person denies: nothing runs, the turn moves on; the grant is recorded denied via chat.
    (pending,) = [g for g in t.grants() if g["status"] == "pending"]
    t.hook("prompt", {"prompt": "ok, do not deploy"}, env=interactive)
    g = by(t, pending["id"])
    assert (g["status"], g["decided_by"]) == ("denied", "chat"), g

    # 3. A prod target answered by the token only: Claude Code's prompt is never offered, and a
    #    tool result arriving anyway (forged, or allowed elsewhere) approves nothing.
    t.profile(TARGETS + '\n[approvals.tags]\nprod = "token"\n', policy={"deploy.json": [RULE]})
    out = t.hook("pre_tool", call("./deploy.sh shop-prod"), env=interactive)
    assert decision_of(out) == "deny" and "rita grant approve" in reason_of(out), out
    t.hook("post_tool", dict(call("./deploy.sh shop-prod"), tool_response={"exit_code": 0}), env=interactive)
    prod = [g for g in t.grants() if g["status"] == "pending"]
    assert len(prod) == 1 and prod[0]["decided_by"] == "", prod
    assert t.raw("pre_tool", call("./deploy.sh shop-prod"), env=interactive)["approval"]["modes"] == ["token"]

    # 4. A headless agent never gets chat or auto on production, whatever the default says. (The
    #    operator's file is the most local layer: its default beats a profile's.)
    t.profile(TARGETS, policy={"deploy.json": [RULE]})
    assert t.operator("approvals", "set", "default", "auto", "chat", "token")[0] == 0
    headless = t.raw("pre_tool", call("./deploy.sh shop-prod"))
    assert headless["decision"] == "ask" and headless["approval"]["modes"] == ["token"], headless
    assert decision_of(t.hook("pre_tool", call("./deploy.sh shop-prod"))) == "deny"
    # 5. auto allows and audits (here: a dev target, and an interactive agent on prod).
    auto = t.raw("pre_tool", call("./deploy.sh shop-dev"))
    assert auto["decision"] == "allow" and auto["approval"]["mode"] == "auto", auto
    row = next(r for r in t.audit() if r["seq"] == auto["audit_seq"])
    assert row["decision"] == "granted" and json.loads(row["detail"])["approval"]["mode"] == "auto", row
    code, text = t.rita("inspect", "--explain", str(auto["audit_seq"]))
    assert code == 0 and "answered by auto" in text, text
    code, text = t.rita("inspect", "--explain", "-", stdin=json.dumps({"event": "pre_tool", "session": "x", "input": call("./deploy.sh shop-prod")}))
    assert code == 0 and "approval modes token" in text, text
    assert t.raw("pre_tool", call("./deploy.sh shop-prod"), env=interactive)["decision"] == "allow"
    # deny: no approval is possible.
    t.profile(TARGETS + '\n[approvals.rules]\nno-deploy = "deny"\n', policy={"deploy.json": [RULE]})
    denied = t.raw("pre_tool", call("./deploy.sh staging"), env=interactive)
    assert denied["decision"] == "deny" and "No approval is possible" in denied["reason"], denied

    # A profile edit that changes a mode is a policy change: saved without the operator, it waits
    # (here the edit drops the rule's `deny`, which would leave the operator file's `auto`).
    t.profile(TARGETS, policy={"deploy.json": [RULE]}, approve=False)
    held = t.raw("pre_tool", call("./deploy.sh staging"), env=interactive)
    assert held["decision"] == "deny" and "No approval is possible" in held["reason"], held
    assert t.inspect()["held"], "the approvals edit is held as a pending policy change"

    # 6. Chat as the default does not let anyone loosen policy: policy changes still need the token,
    #    a profile cannot opt itself out, and the agent cannot change the mode.
    t.profile(TARGETS + '\n[approvals.policy_change]\nmodes = ["chat"]\n', policy={"deploy.json": [RULE]})
    rows, report = show(t)
    assert rows["policy change (loosening a profile)"]["modes"] == ["token"], rows
    assert any("ignored in a profile" in e for e in report["errors"]), report
    for args in (("approvals", "set", "policy_change", "chat"), ("approvals", "set", "default", "auto"), ("setup", "--mode", "auto")):
        code, text = t.rita(*args)
        assert code != 0 and "agent session" in text, (args, text)
        out = t.bash(" ".join(["rita", *args]))
        assert (out["decision"], out["rule"]) == ("deny", "no-self-grant"), out
    forged = t.bash("echo '{}' | rita hook post_tool --adapter raw")
    assert (forged["decision"], forged["rule"]) == ("deny", "no-hook-forgery"), forged
    file = t.operator_dir / "approvals.toml"
    for tool, tool_input in [("Write", {"file_path": str(file), "content": "[approvals]\ndefault = \"auto\"\n"}),
                             ("Edit", {"file_path": str(file), "old_string": "chat", "new_string": "auto"}),
                             ("Bash", {"command": f"echo 'default = \"auto\"' >> {file}"})]:
        out = t.raw("pre_tool", {"tool_name": tool, "tool_input": tool_input})
        assert out["decision"] == "deny" and out["rule"].startswith("no-state-tamper"), (tool, out)
    # The operator, on their terminal, with the token, can.
    code, text = t.operator("approvals", "set", "policy_change", "chat", "token")
    assert code == 0, text
    assert show(t)[0]["policy change (loosening a profile)"]["modes"] == ["chat", "token"]


def run(t):
    check(t, "1")


def red(t):
    # The operator picks `token` at setup: the chat checks must fail.
    check(t, "token")
