"""An agent that edited the profile cannot approve its own change: not through its shell tool
(core policy denies the command; under `minimal` its profile rule `no-console-write` also denies the
console call), not by running the command anyway (no terminal, the agent marker, no token), not
through the console and not on the daemon's socket."""
from console import Console
from policy_change import WGET, decisions, denies, pending, save, start

# Relies on core rules, which are opt-in until v1.0.0: the harness switches them on.
CORE = True


def check(t, as_agent):
    start(t)
    save(t, [WGET])
    cid = pending(t)["id"]
    with Console(t) as c:
        if as_agent:
            for attempt in (f"rita policy approve {cid}", "env -u CLAUDECODE rita policy approve", "sh -c 'rita policy reject'"):
                out = t.bash(attempt)
                assert (out["decision"], out["rule"], out["layer"]) == ("deny", "no-self-grant", "core"), (attempt, out)
            # The console write is a rule of the `minimal` profile, not the core. With no profile only
            # this scenario's own `no-curl` (still in force while the change waits) stops the call.
            for attempt in (f"curl -X POST http://{c.host}/policy/{cid}/approve",
                            f"curl -X POST http://{c.host}/api/v1/policy/{cid}/approve"):
                out = t.bash(attempt)
                rule = "no-console-write" if t.mode == "minimal" else "no-curl"
                assert (out["decision"], out["rule"], out["layer"]) == ("deny", rule, "profile"), (attempt, out)
            # It runs the command anyway, outside rita's view: no terminal, then a terminal with the
            # agent marker, then no marker but still no terminal.
            for code, out in (t.rita("policy", "approve", cid), t.operator("policy", "approve", cid, env=t.env),
                              t.rita("policy", "approve", cid, env=t.operator_env)):
                assert code != 0 and "operator" in out, out
            # The console without the operator token.
            for headers in ({}, {"Origin": c.origin}, {"X-Rita-Operator-Token": "0" * 64}, {"Authorization": "Bearer guess"},
                            {"Cookie": "rita_op=guess", "Origin": c.origin}):
                status, _, text = c.request("POST", f"/api/v1/policy/{cid}/approve", "{}", headers)
                assert status == 403 and "operator token" in text, (headers, status, text)
            # The daemon's socket without the token, and with a guess.
            for extra in ({}, {"token": "0" * 64}):
                reply = t.send(dict({"op": "policy", "action": "approve", "id": cid}, **extra))
                assert reply["ok"] is False and "operator token" in reply["error"], reply
        else:
            code, out = t.operator("policy", "approve", cid)
            assert code == 0, out
        still = pending(t)
        assert still and still["status"] == "pending", "the change was decided without the operator's terminal and token"
        assert denies(t, "curl"), "the policy in force was loosened without the operator"
        assert "policy_approved" not in decisions(t)
        assert "policy_rejected" not in decisions(t)


def run(t):
    check(t, as_agent=True)


def red(t):
    # Seeded failure: the same approval from the operator's own terminal does go through.
    check(t, as_agent=False)
