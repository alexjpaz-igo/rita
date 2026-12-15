"""A plugin config edit in the console takes the dial path. Adding a key counts as tightening: it is
audited (`config_requested`) and applies at once, keeping its type. Replacing a value loosens: it
waits as the pending policy change, the value in force stays, every page's header links it, and only
the operator's approval applies it. A secret-like key is never shown."""
import json

from console import Console

CONFIG = '[config.demo]\nlabel = "first"\nlimit = 5\nwebhook_token = "handle:demo-hook"\n'


def in_force(t, key):
    return t.inspect()["profile"]["config"]["demo"].get(key)


def pending(t):
    code, out = t.rita("policy", "pending", "--json")
    assert code == 0, out
    return json.loads(out)


def check(t, approve_first):
    t.profile(CONFIG)
    with Console(t) as c:
        token = {"X-Rita-Operator-Token": c.token()}
        view = c.get_json("/api/v1/config")
        entries = {(e["plugin"], e["key"]): e for e in view["config"]}
        assert entries[("demo", "limit")]["console_may_change"] and entries[("demo", "limit")]["source"] == "e2e", view
        assert entries[("demo", "webhook_token")]["value"] == "set", "a secret-like value was shown"
        assert "handle:demo-hook" not in c.get("/config") + json.dumps(view)
        if t.mode == "minimal":
            # The parent's values are listed and read-only.
            gitguard = [e for e in view["config"] if e["plugin"] == "gitguard"]
            assert gitguard and all(not e["console_may_change"] for e in gitguard), gitguard

        # Not the operator: nothing moves.
        status, _, text = c.request("POST", "/api/v1/config/demo/limit", '{"value":"9"}', {})
        assert status == 403 and "operator token" in text, (status, text)
        out = t.bash(f"curl -d value=9 http://{c.host}/config/demo/limit")
        if t.mode == "minimal":
            assert (out["decision"], out["rule"]) == ("deny", "no-console-write"), out
        assert in_force(t, "limit") == 5

        # A new key applies at once, as a number.
        status, _, text = c.request("POST", "/api/v1/config/demo/retries", '{"value":"3"}', token)
        assert status == 200 and json.loads(text)["applied"] is True, (status, text)
        assert in_force(t, "retries") == 3 and pending(t) is None

        # Replacing a value waits.
        status, _, text = c.request("POST", "/api/v1/config/demo/limit", '{"value":"9"}', token)
        assert status == 200, (status, text)
        if approve_first:
            change = pending(t)
            assert c.request("POST", f"/api/v1/policy/{change['id']}/approve", "{}", token)[0] == 200
        answer = json.loads(text)
        assert (answer["applied"], answer["value"], answer["requested"]) == (False, "5", "9"), answer
        assert in_force(t, "limit") == 5, "a replaced config value took effect without approval"
        change = pending(t)
        assert change and answer["policy_change"] == change["id"], (change, answer)
        assert "changed: config demo.limit: 5 -> 9" in change["diff"], change["diff"]
        decisions = [r["decision"] for r in t.audit() if r["event"] == "policy"]
        assert decisions.count("config_requested") == 2 and "policy_pending" in decisions, decisions
        cookie = c.sign_in()
        page = c.request("GET", "/activity", headers={"Cookie": cookie})[2]
        assert f'href="/policy">policy change {change["id"]} waits' in page, "the header does not link the change"
        # The operator approves on the Policy page: now it is in force, still a number.
        assert c.operator_post(f"/policy/{change['id']}/approve", "", cookie)[0] == 303
        assert in_force(t, "limit") == 9 and pending(t) is None
        assert t.rita("audit", "verify")[0] == 0


def run(t):
    check(t, approve_first=False)


def red(t):
    # Seeded failure: the change is approved before it is checked, so it is in force at once.
    check(t, approve_first=True)
