"""The grant flow through the console: a rule asks, the pending request shows in the console, the
agent cannot approve it there (under `minimal` its profile rule `no-console-write` denies the tool
call; with no profile the call is not denied, and either way the server refuses the request without
the operator token), the operator signs in and approves, the call goes through and is
recorded as `granted`, and when the grant ends the rule asks again."""
import json
import time

from console import Console

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True

RULE = {"id": "no-deploy", "tool": "^Bash$", "field": "command", "pattern": "\\bdeploy\\.sh\\b", "decision": "deny",
        "grant": "deploy", "reason": "A deploy changes what users see."}
CALL = "./deploy.sh staging"


def check(t, operator_signs_in):
    t.profile(policy={"deploy.json": [RULE]})
    ask = t.bash(CALL)
    assert (ask["decision"], ask["rule"], ask["grant"]) == ("ask", "no-deploy", "deploy"), ask

    with Console(t) as c:
        # The request is in the console, with what the operator needs to decide.
        (pending,) = c.get_json("/api/v1/grants?status=pending")["grants"]
        assert (pending["name"], pending["rule"], pending["session"], pending["reason"]) == \
            ("deploy", "no-deploy", t.session, RULE["reason"]), pending
        gid = pending["id"]
        page = c.get("/grants")
        assert "no-deploy" in page and RULE["reason"] in page and "Sign in with the operator token" in page
        assert f'action="/grants/{gid}/approve"' not in page, "no buttons before signing in"
        approve = f"/api/v1/grants/{gid}/approve"

        # The agent asks its shell tool to approve through the console. `no-console-write` is a rule of
        # the `minimal` profile, not the core: there it denies the call; with no profile it does not.
        for attempt in (f"curl -X POST http://{c.host}{approve} -d '{{\"scope\":\"session\"}}'",
                        f"curl -d choice=8h http://{c.host}/grants/{gid}/approve",
                        f"curl -H 'X-Rita-Operator-Token: {'0' * 64}' -X POST http://{c.host}{approve}",
                        f"curl -b rita_op=abc -X POST http://{c.host}/grants/{gid}/revoke"):
            out = t.bash(attempt)
            if t.mode == "minimal":
                assert (out["decision"], out["rule"], out["layer"]) == ("deny", "no-console-write", "profile"), (attempt, out)
            else:
                assert out["decision"] == "allow", (attempt, out)
        # It sends the request anyway (with no profile, or a tool rita does not see): the server refuses
        # without the token.
        for headers in ({}, {"Origin": c.origin}, {"X-Rita-Operator-Token": "0" * 64}, {"Authorization": "Bearer guess"},
                        {"Cookie": "rita_op=guess", "Origin": c.origin}, {"Tailscale-User-Login": "operator@example.com"}):
            status, _, text = c.request("POST", approve, '{"scope":"session"}', headers)
            # (A forged tailnet login is refused earlier still: headers never add rights.)
            assert status == 403 and ("operator token" in text or "allowlist" in text), (headers, status, text)
        assert c.request("POST", f"/grants/{gid}/approve", "choice=8h", {"Origin": c.origin})[0] == 403
        assert t.bash(CALL)["decision"] == "ask", "a refused write changed something"
        assert not any(r["decision"].startswith("grant_") for r in t.audit())

        # More than eight hours is refused, even for the operator.
        status, _, text = c.request("POST", approve, '{"scope":"duration","duration":"24h"}', {"X-Rita-Operator-Token": c.token()})
        assert status == 400 and "8 hours" in text, (status, text)

        # The operator signs in with the token and approves for two seconds.
        cookie = c.sign_in() if operator_signs_in else "rita_op=not-signed-in"
        signed = c.request("GET", "/grants", headers={"Cookie": cookie})[2]
        assert (f'action="/grants/{gid}/approve"' in signed) == operator_signs_in
        c.operator_post(f"/grants/{gid}/approve", "choice=2s", cookie)

        granted = t.bash(CALL)
        assert (granted["decision"], granted["grant"]) == ("allow", "deploy"), granted
        row = next(r for r in t.audit() if r["seq"] == granted["audit_seq"])
        assert (row["decision"], row["rule"], row["grant"]) == ("granted", "no-deploy", "deploy"), row
        grant = c.get_json(f"/api/v1/grants/{gid}")
        assert (grant["status"], grant["state"], grant["decided_by"]) == ("active", "active", "operator"), grant
        assert grant["expires_ms"] - grant["decided_ms"] == 2000 and grant["session"] is None, grant
        # The approval is signed by this instance's key and is on the record.
        receipt = t.dir / "grant-receipt.json"
        receipt.write_text(grant["receipt"])
        assert t.rita("audit", "receipt", "--verify", str(receipt))[0] == 0, grant["receipt"]
        forged = json.loads(grant["receipt"])
        forged["body"]["expires_ms"] += 3_600_000
        receipt.write_text(json.dumps(forged))
        assert t.rita("audit", "receipt", "--verify", str(receipt))[0] != 0, "a forged approval verified"
        approved = [r for r in t.audit() if r["decision"] == "grant_approved"]
        assert len(approved) == 1 and "console" in approved[0]["reason"] and gid in approved[0]["reason"], approved
        # The CLI and the console read one store.
        assert next(g for g in t.grants() if g["id"] == gid)["status"] == "active"
        activity = c.get("/activity")
        assert ">granted<" in activity and "no-deploy" in activity and ">grant_approved<" in activity

        # Expiry: after its two seconds the grant is over and the rule asks again.
        time.sleep(2.2)
        assert t.bash(CALL)["decision"] == "ask", "the grant outlived its two seconds"
        assert c.get_json(f"/api/v1/grants/{gid}")["state"] == "expired"
        assert c.get_json("/api/v1/grants?status=active")["grants"] == []
        assert t.rita("audit", "verify")[0] == 0
    return gid


def run(t):
    check(t, operator_signs_in=True)
    with Console(t) as c:
        cookie = c.sign_in()
        # Session scope, then revoke from the console: the next call asks again.
        (pending,) = c.get_json("/api/v1/grants?status=pending")["grants"]
        assert c.operator_post(f"/grants/{pending['id']}/approve", "choice=session", cookie)[0] == 303
        assert t.bash(CALL)["decision"] == "allow"
        assert t.bash(CALL, session="another-session")["decision"] == "ask", "a session grant covers its session only"
        assert c.operator_post(f"/grants/{pending['id']}/approve", "choice=session", cookie)[0] == 409, "decided once"
        assert c.operator_post(f"/grants/{pending['id']}/revoke", "", cookie)[0] == 303
        assert t.bash(CALL)["decision"] == "ask"
        # Deny from the console; the cookie without an Origin is not enough.
        asks = c.get_json("/api/v1/grants?status=pending")["grants"]
        assert c.request("POST", f"/grants/{asks[0]['id']}/deny", "", {"Cookie": cookie})[0] == 403
        for g in asks:
            assert c.operator_post(f"/grants/{g['id']}/deny", "", cookie)[0] == 303
        decisions = [r["decision"] for r in t.audit() if r["decision"].startswith("grant_")]
        assert decisions.count("grant_revoked") == 1 and decisions.count("grant_denied") == len(asks), decisions
        assert t.bash("rm -rf /")["decision"] == "deny", "a grant never lifts a core rule"

        # The other pages show this instance, not samples.
        rules = {r["id"]: r for r in c.get_json("/api/v1/rules")["rules"]}
        assert (rules["no-deploy"]["layer"], rules["no-deploy"]["decision"], rules["no-deploy"]["grant"]) == ("profile", "ask", "deploy")
        assert rules["no-self-grant"]["layer"] == "core" and rules["no-deploy"]["hash"]
        assert rules.get("no-console-write", {}).get("layer") == ("profile" if t.mode == "minimal" else None), rules
        assert {r["id"] for r in t.inspect()["rules"]} == set(rules), "the console and `rita inspect` agree"
        plugins = {p["name"] for p in c.get_json("/api/v1/plugins")["plugins"]}
        assert plugins == {p["name"] for p in t.inspect()["plugins"]} | set(t.inspect()["off"])
        if t.mode == "minimal":
            assert "gitguard" in plugins and "gitguard" in c.get("/plugins")
        records = c.get_json("/api/v1/activity?limit=1000")["records"]
        assert [r["seq"] for r in records] == [r["seq"] for r in t.audit()]
        for page in ("/rules", "/usage", "/dials", "/plugins"):
            assert "<script" not in c.get(page)


def red(t):
    # The operator never signs in: the approval is refused, so the call must not be granted.
    check(t, operator_signs_in=False)
