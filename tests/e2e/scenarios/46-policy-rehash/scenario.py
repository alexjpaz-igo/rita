"""A release that hashes an unchanged rule differently does not open a policy change. The approved
policy here is recorded as an older release recorded it (same rules, other hashes); the daemon that
starts with byte-identical files applies the re-hash, audits it `policy_rehashed` and says so in
`rita status`. Nothing waits and nothing is denied that was not denied before."""
import json
import sqlite3

from policy_change import decisions, denies, pending, start


def as_an_older_release(t):
    """Rewrite the approved facts so every profile rule carries a hash this release never gives it."""
    db = sqlite3.connect(t.home / "state/rita.db")
    try:
        (value,) = db.execute("SELECT value FROM kv WHERE ns = 'core' AND key = 'policy.approved'").fetchone()
        facts = json.loads(value)
        moved = [k for k in facts if k.startswith("rule ")]
        for k in moved:
            facts[k] = facts[k].rsplit(" ", 1)[0] + " 0000000000000000"
        db.execute("UPDATE kv SET value = ? WHERE ns = 'core' AND key = 'policy.approved'", (json.dumps(facts),))
        db.commit()
    finally:
        db.close()
    return moved


def check(t, touch):
    start(t)
    t.kill_daemon()
    moved = as_an_older_release(t)
    assert "rule no-curl" in moved and "rule no-wget" in moved, moved
    if touch:
        # The same rules, one byte more: not the files the approved policy was read from.
        net = t.home / "profiles/e2e/policy/net.json"
        net.write_text(net.read_text() + "\n")
    t.up()

    assert pending(t) is None, "an unchanged rule that only hashes differently must not wait for the operator"
    report = t.inspect()
    assert report["held"] is None and report["kept"] is False and report["error"] is None, report
    assert len(report["rehashed"]["rules"]) == len(moved), report["rehashed"]
    assert denies(t, "curl") and denies(t, "wget") and t.bash("ls")["decision"] == "allow"
    assert "policy_rehashed" in decisions(t) and "policy_pending" not in decisions(t)
    code, text = t.rita("status")
    assert code == 0 and "re-hashed" in text and "not a change" in text, text


def run(t):
    check(t, touch=False)


def red(t):
    # Seeded failure: a policy file that changed by one byte is not a re-hash; the moved hashes wait.
    check(t, touch=True)
