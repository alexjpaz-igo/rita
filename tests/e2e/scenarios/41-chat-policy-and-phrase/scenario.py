"""Approving a policy change in chat, and the development phrase.

With `policy_change` accepting `chat`, a waiting policy change is offered once per session: the
person sees a one-time code (`systemMessage`, which the model does not get) and `approve <code>`
applies it, recorded by `chat:reply`. Only a session that was shown the code can use it.

With `chat_phrase on` (operator file only), a prompt that is exactly "approve" (or another listed
phrase) approves the session's waiting reply asks that `chat` may answer, and the waiting policy
change. Never in a headless session, never on a production-tagged target, never with the switch off."""
import json
import re

from harness import context_of, decision_of
from policy_change import CURL, WGET, denies, pending

CORE = True

DEPLOY = {"id": "no-deploy", "tool": "^Bash$", "field": "command", "pattern": "\\bdeploy\\.sh\\b", "decision": "deny",
          "grant": "deploy", "reason": "A deploy changes what users see."}
BODY = '[targets.shop-prod]\ntags = ["prod"]\n'


def call(command):
    return {"tool_name": "Bash", "tool_input": {"command": command}, "permission_mode": "bypassPermissions"}


def code_of(out, what):
    m = re.search(what + r".*?approve ([0-9A-Z]{6})", out.get("systemMessage", ""), re.S)
    return m.group(1) if m else None


def setup(t, net):
    t.profile(BODY, policy={"net.json": net, "deploy.json": [DEPLOY]}, approve=False)


def grant_of(t, before):
    (g,) = [g for g in t.grants() if g["id"] not in before]
    return g


def check(t, policy_modes):
    interactive = dict(t.env, CLAUDE_CODE_ENTRYPOINT="cli")
    t.profile(BODY, policy={"net.json": [CURL, WGET], "deploy.json": [DEPLOY]})
    t.up()
    assert t.operator("approvals", "set", "policy_change", *policy_modes)[0] == 0
    assert t.operator("approvals", "set", "default", "chat", "token")[0] == 0

    # 1. A loosening waits, and the session's first prompt shows its code to the person only.
    setup(t, [WGET])
    change = pending(t)
    assert change and denies(t, "curl")
    first = t.hook("prompt", {"prompt": "hello"}, env=interactive)
    code = code_of(first, "policy change " + change["id"])
    assert code, first
    assert code not in context_of(first) and all(code not in json.dumps(r) for r in t.audit())
    assert "systemMessage" not in t.hook("prompt", {"prompt": "again"}, env=interactive), "offered once per session"
    # Another session was not shown this code: it approves nothing there.
    t.hook("prompt", {"prompt": "approve " + code}, session="peer", env=interactive)
    assert pending(t) is not None
    # The person replies with the code: applied, recorded by chat:reply.
    said = t.hook("prompt", {"prompt": "approve " + code}, env=interactive)
    assert pending(t) is None and not denies(t, "curl"), "the approved change is in force"
    assert "approved policy change" in context_of(said), said
    (row,) = [r for r in t.audit() if r["decision"] == "policy_approved" and change["id"] in r["reason"]]
    assert "chat:reply" in row["reason"], row

    # 2. The phrase is off by default: "approve" does nothing.
    before = {g["id"] for g in t.grants()}
    ask = t.hook("pre_tool", call("./deploy.sh staging"), env=interactive)
    assert decision_of(ask) == "deny" and "or just: approve" not in ask.get("systemMessage", ""), ask
    waiting = grant_of(t, before)
    t.hook("prompt", {"prompt": "approve"}, env=interactive)
    assert next(g for g in t.grants() if g["id"] == waiting["id"])["status"] == "pending", "off by default"

    # 3. The operator turns it on: the notice says so, and "I approve." approves the dev ask.
    assert t.operator("approvals", "set", "chat_phrase", "on")[0] == 0
    code, out = t.operator("approvals", "show")
    assert code == 0 and "chat_phrase: on" in out, out
    ask = t.hook("pre_tool", call("./deploy.sh staging"), env=interactive)
    assert "or just: approve" in ask.get("systemMessage", ""), ask
    g = waiting
    t.hook("prompt", {"prompt": "I approve."}, env=interactive)
    g = next(x for x in t.grants() if x["id"] == g["id"])
    assert (g["status"], g["decided_by"]) == ("active", "chat:phrase"), g
    assert decision_of(t.hook("pre_tool", call("./deploy.sh staging"), env=interactive)) == "allow"
    t.hook("post_tool", dict(call("./deploy.sh staging"), tool_response={"exit_code": 0}), env=interactive)

    # 4. Never production, never headless: those still need the code.
    before = {g["id"] for g in t.grants()}
    prod = t.hook("pre_tool", call("./deploy.sh shop-prod"), env=interactive)
    assert "or just: approve" not in prod.get("systemMessage", ""), prod
    t.hook("prompt", {"prompt": "approve"}, env=interactive)
    assert grant_of(t, before)["status"] == "pending", "a phrase never approves production"
    headless = dict(t.env)
    before = {g["id"] for g in t.grants()}
    t.hook("pre_tool", call("./deploy.sh staging"), session="bot", env=headless)
    t.hook("prompt", {"prompt": "approve"}, session="bot", env=headless)
    assert grant_of(t, before)["status"] == "pending", "a headless session needs the code"

    # 5. The phrase applies a waiting policy change offered in this session.
    setup(t, [])
    second = pending(t)
    offer = t.hook("prompt", {"prompt": "what next"}, session="dev2", env=interactive)
    assert "or just: approve" in offer.get("systemMessage", ""), offer
    t.hook("prompt", {"prompt": "i approve of the policy"}, session="dev2", env=interactive)
    assert pending(t) is None and not denies(t, "wget"), second
    (row,) = [r for r in t.audit() if r["decision"] == "policy_approved" and second["id"] in r["reason"]]
    assert "chat:phrase" in row["reason"], row


def run(t):
    check(t, ["chat", "token"])


def red(t):
    # Token only: no code is offered for the policy change, so the reply checks must fail.
    check(t, ["token"])
