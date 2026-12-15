"""A saved edit that would loosen the standing policy is not applied. It waits as one pending
change with a readable diff, in `rita policy pending`, `rita inspect` and the console, and the rule
it would remove still denies, also after a restart (the approved policy is kept in the store).
Reverting the edit withdraws it."""
from console import Console
from policy_change import CURL, WGET, SCP, decisions, denies, pending, save, start

NARROWED = dict(CURL, pattern="\\bcurl\\s+--insecure\\b")


def check(t, approve):
    start(t)
    # Remove a rule, and add another in the same save: none of it is applied.
    t.profile(policy={"net.json": [WGET, SCP]}, approve=approve)
    change = pending(t)
    assert change and change["status"] == "pending", "a loosening edit must wait for the operator"
    assert any(line.startswith("removed: rule no-curl") for line in change["diff"]), change["diff"]
    assert any(line.startswith("added: rule no-scp") for line in change["diff"]), change["diff"]
    assert denies(t, "curl"), "the rule the edit removes must still deny"
    assert not denies(t, "scp"), "a held change is not half applied"
    assert "policy_pending" in decisions(t)

    report = t.inspect()
    assert change["id"] in report["held"] and report["pending"]["id"] == change["id"], report["held"]
    code, text = t.rita("inspect")
    assert "NOT APPLIED" in text and "removed: rule no-curl" in text, text
    with Console(t) as c:
        state = c.get_json("/api/v1/policy")
        assert state["change"]["id"] == change["id"] and state["change"]["diff"] == change["diff"], state
        page = c.get("/policy")
        assert "removed: rule no-curl" in page and "Sign in with the operator token" in page
        assert f'action="/policy/{change["id"]}/approve"' not in page, "no buttons before signing in"

    # A restart does not let it through, and does not stop work either: with nothing in memory the
    # approved policy is read back from the store and enforced until the operator decides.
    t.kill_daemon()
    assert denies(t, "curl") and t.bash("ls")["decision"] == "allow"
    t.up()
    assert denies(t, "curl") and t.bash("ls")["decision"] == "allow"
    report = t.inspect()
    assert report["kept"] is True and change["id"] in report["held"] and report["pending"]["id"] == change["id"], report

    # Putting the file back withdraws the change.
    save(t, [CURL, WGET])
    assert pending(t) is None and t.inspect()["held"] is None
    assert denies(t, "curl") and t.bash("ls")["decision"] == "allow"
    assert "policy_withdrawn" in decisions(t)

    # A narrowed rule waits as well: the core cannot tell narrower from wider, so any change to a rule does.
    save(t, [NARROWED, WGET])
    assert any(line.startswith("changed: rule no-curl") for line in pending(t)["diff"])
    assert denies(t, "curl")


def run(t):
    check(t, approve=False)


def red(t):
    # Seeded failure: the operator approves the edit, so it is applied and nothing waits.
    check(t, approve=True)
