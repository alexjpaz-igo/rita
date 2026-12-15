"""With no daemon, a dial move from the console is judged by the console's own engine the same way:
lowering a budget applies; a loosening is held, and each process (with nothing in memory) enforces
the approved value read back from the store until the operator approves it. The approval applies it."""
import json

from console import Console

DAEMON = False
DIALS = "[dials]\nbudget_usd_per_day = 20\nsession_idle_minutes = 30\n"


def pending(t):
    code, out = t.rita("policy", "pending", "--json")
    assert code == 0, out
    return json.loads(out)


def check(t, approve):
    t.profile(DIALS)
    assert t.ping() is None, "this scenario runs with no daemon"
    with Console(t) as c:
        token = {"X-Rita-Operator-Token": c.token()}
        status, _, text = c.request("POST", "/api/v1/dials/budget_usd_per_day", '{"value":"5"}', token)
        assert status == 200 and json.loads(text)["applied"] is True, (status, text)
        assert t.inspect()["profile"]["dials"]["budget_usd_per_day"] == 5 and pending(t) is None
        assert t.bash("ls")["decision"] == "allow"

        status, _, text = c.request("POST", "/api/v1/dials/session_idle_minutes", '{"value":"90"}', token)
        answer = json.loads(text)
        assert status == 200 and answer["applied"] is False and answer["value"] == "30", (status, text)
        change = pending(t)
        assert change["id"] == answer["policy_change"] and "changed: dial session_idle_minutes: 30 -> 90" in change["diff"]
        # A process with nothing in memory enforces the approved policy while the loosening is undecided.
        assert t.bash("ls")["decision"] == "allow"
        report = t.inspect()
        assert report["kept"] is True and report["profile"]["dials"]["session_idle_minutes"] == 30, report

        if approve:
            assert c.request("POST", f"/api/v1/policy/{change['id']}/approve", "{}", token)[0] == 200
        assert pending(t) is None, "the change still waits"
        assert t.bash("ls")["decision"] == "allow"
        assert t.inspect()["profile"]["dials"]["session_idle_minutes"] == 90
        assert t.ping() is None, "nothing started a daemon"


def run(t):
    check(t, approve=True)


def red(t):
    # Seeded failure: the operator never approves, so the loosening never applies.
    check(t, approve=False)
