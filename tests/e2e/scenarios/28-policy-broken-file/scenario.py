"""Reload on save is validate-then-swap. A file that does not parse, or a profile that does not
validate, is never applied, not even in part: the last good policy stays in force and the
problem is shown by `rita inspect` and the console. Fixing the file applies it."""
from console import Console
from policy_change import CURL, WGET, SCP, denies, pending, save, start


def check(t, warm):
    start(t)
    if not warm:
        t.kill_daemon()
    for broken, body, names in (("{ this is not json", "", "policy e2e"),
                                ([CURL, WGET, SCP], '[switches]\nsome-plugin = "sometimes"\n', "sometimes")):
        save(t, broken, body)
        assert denies(t, "curl") and denies(t, "wget"), "the last good rules must still deny"
        assert t.bash("ls")["decision"] == "allow", "a broken file must not stop work while the last good policy holds"
        assert not denies(t, "scp"), "nothing of a profile that does not validate is applied"
        report = t.inspect()
        assert report["error"] is None and names in report["held"], report["held"]
        assert pending(t) is None, "a broken file is not a change to approve"
        code, text = t.rita("inspect")
        assert "NOT APPLIED" in text and names in text, text
        with Console(t) as c:
            assert names in c.get_json("/api/v1/policy")["held"]
            assert "The last reload was not applied" in c.get("/policy")

    save(t, [CURL, WGET, SCP])
    assert denies(t, "scp") and t.inspect()["held"] is None


def run(t):
    check(t, warm=True)


def red(t):
    # Seeded failure: with the daemon gone nothing is in memory. The unreadable file is covered by the
    # approved policy kept in the store, but a profile that does not validate cannot be put back, so it
    # denies everything.
    check(t, warm=False)
