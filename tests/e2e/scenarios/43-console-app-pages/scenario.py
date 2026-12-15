"""App pages (RFC 0003): an `app` plugin adds a page to the console, the console renders its view,
and its operator actions run only when the operator posts them from the console. The agent can
neither post them (no token, and the daemon wants the token for an operator invoke) nor run them
through `rita plugin invoke`, nor forge `args.operator`. Every invoke is on the audit record, and a
posted one says the operator posted it. The token never reaches the plugin."""
import json
import urllib.parse

from console import Console

PROFILE = '[plugins]\nenable = ["app-demo"]\n[switches]\napp-demo = "enforce"\n'


def check(t, operator_posts):
    t.profile(PROFILE)
    with Console(t) as c:
        nav = c.get("/activity")
        assert '<a href="/x/app-demo/sessions">Sessions</a>' in nav, "the page is in the navigation"
        assert '<a href="https://tracker.example" rel="noopener noreferrer">Tracker</a>' in nav
        (app,) = c.get_json("/api/v1/apps")["apps"]
        assert [a["name"] for a in app["actions"] if a["operator"]] == ["restart", "stop"], app

        page = c.get("/x/app-demo/sessions?filter=all")
        assert "<h1>Sessions</h1>" in page and "scratch" in page and "Sign in to restart" in page, page[-2000:]
        assert 'http-equiv="refresh" content="15"' in page
        assert "&quot;caller&quot;: {&quot;class&quot;: &quot;local&quot;" in page, "the page saw who asks"
        assert "&quot;query&quot;: {&quot;filter&quot;: &quot;all&quot;}" in page
        assert c.token() not in page and "<script" not in page.lower()

        # The agent tries. No session: refused like every write.
        assert c.request("POST", "/x/app-demo/a/stop", "id=1a2b", {"Origin": c.origin})[0] == 403
        assert c.request("POST", "/api/v1/apps/app-demo/actions/stop", '{"id":"1a2b"}', {"X-Rita-Operator-Token": "0" * 64})[0] == 403
        # The daemon's socket: an operator invoke without the token is refused.
        forged = t.send({"op": "invoke", "plugin": "app-demo", "action": "stop", "args": {"id": "1a2b"}, "session": t.session,
                         "operator": {"login": "operator"}})
        assert forged["ok"] is False and "operator token" in forged["error"], forged
        # The CLI: an operator action is not run outside the console, and nobody else sets args.operator.
        code, out = t.rita("plugin", "invoke", "app-demo", "stop", "--args", '{"id": "1a2b"}', "--session", t.session)
        assert "operator action" in out, (code, out)
        code, out = t.rita("plugin", "invoke", "app-demo", "peek", "--args", '{"operator": {"login": "operator"}}', "--session", t.session)
        assert "args.operator" in out, (code, out)

        if operator_posts:
            cookie = c.sign_in()
            # A page cannot post an action that is not marked operator, even for the operator.
            assert c.operator_post("/x/app-demo/a/peek", "", cookie)[0] == 403
            signed = c.request("GET", "/x/app-demo/sessions", None, {"Cookie": cookie})[2]
            assert 'action="/x/app-demo/a/restart"' in signed, "signed in, the buttons are forms"
            # Restart asks first (no script: a page with a Confirm button), then runs.
            status, _, text = c.operator_post("/x/app-demo/a/restart", "_back=%2Fx%2Fapp-demo%2Fsessions&id=1a2b", cookie)
            assert status == 200 and "Restart this session?" in text and 'name="_confirmed" value="1"' in text, (status, text[-800:])
            status, headers, _ = c.operator_post("/x/app-demo/a/restart", "_confirmed=1&id=1a2b", cookie)
            assert status == 303, status
            where = urllib.parse.urlsplit(headers["Location"])
            assert where.path == "/x/app-demo/sessions" and "restart 1a2b: done" in urllib.parse.unquote(where.query), headers
            after = c.request("GET", headers["Location"], None, {"Cookie": cookie})[2]
            assert "restart 1a2b: done" in after and "restart 1a2b by operator" in after and "restarted" in after, after[-1500:]

    rows = [r for r in t.audit() if r["event"] == "invoke" and r["tool"].startswith("app-demo.")]
    pages = [r for r in rows if r["tool"] == "app-demo.page"]
    assert pages and all(r["decision"] == "allow" for r in pages), rows
    posted = [r for r in rows if r["tool"] == "app-demo.restart"]
    assert len(posted) == 1, f"the operator's restart is on the record exactly once: {rows}"
    detail = json.loads(posted[0]["detail"]) if isinstance(posted[0]["detail"], str) else posted[0]["detail"]
    assert (detail["posted_by"], detail["login"], detail["via"]) == ("operator", "operator", "console"), detail
    assert not any(r["tool"] in ("app-demo.stop", "app-demo.peek") for r in rows), "refused calls ran nothing"
    token = (t.operator_dir / "operator.token").read_text().strip()
    assert token not in json.dumps(t.audit())


def run(t):
    check(t, operator_posts=True)


def red(t):
    # Seeded failure: the operator never posts, so no restart is on the record.
    check(t, operator_posts=False)
