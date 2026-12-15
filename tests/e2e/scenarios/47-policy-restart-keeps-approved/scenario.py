"""A daemon that starts while a loosening waits keeps enforcing the policy the operator approved,
read back from the store: a call the approved policy allows is allowed, the rule the edit removes
still denies, and the change still waits (`rita status` says both). The fallback path (no daemon)
does the same. Approving applies the change."""
import sqlite3

from policy_change import CURL, WGET, denies, pending, save, start


def check(t, copy):
    start(t)
    t.kill_daemon()
    save(t, [WGET])  # removes no-curl: a loosening, saved while no daemon runs
    if not copy:
        db = sqlite3.connect(t.home / "state/rita.db")
        db.execute("DELETE FROM kv WHERE ns = 'core' AND key = 'policy.snapshot'")
        db.commit()
        db.close()
    # The fallback path, then a daemon that starts cold.
    for stage in ("no daemon", "restarted daemon"):
        if stage == "restarted daemon":
            t.up()
        ls = t.bash("ls")
        assert ls["decision"] == "allow", f"{stage}: a waiting change must not deny everything: {ls}"
        assert denies(t, "curl") and denies(t, "wget"), f"{stage}: the approved rules must still deny"
        change = pending(t)
        assert change and any(line.startswith("removed: rule no-curl") for line in change["diff"]), change
        report = t.inspect()
        assert report["kept"] is True and change["id"] in report["held"], report
    code, text = t.rita("status")
    assert code == 0 and f"policy change {change['id']} waits" in text and "approved policy stays in force" in text, text
    code, text = t.rita("status", "--line")
    assert "policy change waits" in text and "PROFILE ERROR" not in text, text

    assert t.operator("policy", "approve")[0] == 0
    assert not denies(t, "curl") and denies(t, "wget") and pending(t) is None
    assert t.inspect()["kept"] is False
    save(t, [CURL, WGET])


def run(t):
    check(t, copy=True)


def red(t):
    # Seeded failure: with no copy of the approved rules on record there is nothing to put back, and
    # the restarted process denies everything.
    check(t, copy=False)
