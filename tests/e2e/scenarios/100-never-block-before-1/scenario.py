"""Before 1.0.0 rita never blocks a prompt or a tool call, whatever the cause. Through the real hooks,
with no test switch: a core rule under `secure` and a grant rule are allowed with a warning and are
on the record as `shadow_deny`, each warning naming its record (`(audit <hash>)`, which `rita inspect
--explain` takes); a profile that does not parse, with the daemon gone (the cold start
that used to deny everything), still lets tool calls and the prompt through; a hook payload that is
not JSON and a store that cannot be opened do too. Seeded red: the test build with
RITA_TEST_ENFORCE=1 blocks the same calls."""
import json
import re
import subprocess

from harness import RITA

DEPLOY = {"id": "no-deploy", "tool": "^Bash$", "field": "command", "pattern": "\\bdeploy\\b",
          "decision": "deny", "grant": "deploy", "reason": "Deploys need the operator."}


def released(t):
    """The agent's environment as a release sees it: no test switch."""
    return {k: v for k, v in t.env.items() if k != "RITA_TEST_ENFORCE"}


def allowed(out, what):
    assert out["decision"] == "allow", (what, out)
    assert any("not blocked" in c for c in out.get("context", [])), (what, out)


def check(t, env):
    # The daemon runs as a release would: the same environment as the hooks.
    if t.ping():
        t.kill_daemon()
    t.up(env=env)
    t.activate("secure")
    allowed(t.bash("rm -rf /", env=env), "a core rule")
    cc = t.hook("pre_tool", {"tool_name": "Bash", "tool_input": {"command": "rm -rf /"}}, env=env)
    assert cc.get("hookSpecificOutput", {}).get("permissionDecision") not in ("deny", "ask"), cc

    t.profile("", policy={"deploy.json": [DEPLOY]})
    deploy = t.bash("make deploy", env=env)
    allowed(deploy, "a rule that names a grant")
    # The warning names its audit record, and that reference finds it.
    ref = next((m.group(1) for c in deploy["context"] if (m := re.search(r"\(audit ([0-9a-f]{7})\)$", c))), None)
    assert ref, deploy["context"]
    code, text = t.rita("inspect", "--explain", ref, env=env)
    assert code == 0 and "shadow_deny" in text and '"no-deploy"' in text, (code, text)
    code, text = t.rita("inspect", "--explain", "fffffff", env=env)
    assert code != 0 and "no audit record" in text, (code, text)
    code, out = t.rita("grant", "list", "--json", env=env)
    assert '"pending"' not in out, f"no grant is requested: {out}"

    rows = [(r["decision"], r["rule"]) for r in t.audit()]
    assert ("shadow_deny", "no-rm-rf-root-or-home") in rows and ("shadow_deny", "no-deploy") in rows, rows
    assert not [r for r in rows if r[0] in ("deny", "ask")], rows

    # A profile that does not parse, and no daemon: the hook evaluates in its own process.
    if t.ping():
        t.kill_daemon()
    (t.home / "profiles/e2e/profile.toml").write_text("[profile\nthis is not toml\n")
    for cmd in ("ls", "rm -rf /"):
        assert t.bash(cmd, env=env)["decision"] == "allow", cmd
    assert t.raw("prompt", {"prompt": "fix the profile"}, env=env)["decision"] == "allow"

    # A payload that is not JSON, and a store that cannot be opened.
    p = subprocess.run([str(RITA), "hook", "pre_tool", "--adapter", "claude-code"], input="{ not json",
                       capture_output=True, text=True, env=env, cwd=t.workspace)
    assert p.returncode == 0 and '"deny"' not in p.stdout, (p.returncode, p.stdout, p.stderr)
    blocked_home = t.dir / "not-a-directory"
    blocked_home.write_text("")
    no_store = dict(env, RITA_HOME=str(blocked_home))
    out = t.bash("ls", env=no_store)
    assert out["decision"] == "allow", out


def run(t):
    check(t, released(t))


def red(t):
    # Seeded failure: the test build with blocking switched back on denies the same calls.
    check(t, t.env)
