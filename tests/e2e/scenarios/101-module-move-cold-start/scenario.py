"""A module update that moves a plugin away, then a daemon restart, never locks the agent out (lesson:
profile-invalid lockouts, 2026-12-14/15). The profile enables a plugin from a module directory and is
approved. The pull removes the plugin's directory and the profile stops enabling it (it moved to a
module that is not installed yet): an approved switch is dropped, a loosening that waits. The daemon
then restarts with nothing in memory. Whether rita blocks or not (a release, and the test build with
RITA_TEST_ENFORCE=1), tool calls and the operator's prompt go through, nothing is denied, the
approved policy is what is enforced, and the session's alert names the change that waits, until the
operator approves it. Seeded red: without the operator's approval the change still waits."""
import shutil

from harness import FIXTURES


def check(t, enforce, approve=True):
    module = t.dir / f"module-{int(enforce)}"
    plugin = module / "voice"
    shutil.copytree(FIXTURES / "plugins/crasher", plugin)
    toml = plugin / "plugin.toml"
    toml.write_text(toml.read_text().replace('name = "crasher"', 'name = "voice"'))
    path = f"{module}:{t.env['RITA_PLUGIN_PATH']}"
    t.env, t.operator_env = (dict(e, RITA_PLUGIN_PATH=path) for e in (t.env, t.operator_env))
    if not enforce:
        t.env.pop("RITA_TEST_ENFORCE", None)
        t.operator_env.pop("RITA_TEST_ENFORCE", None)
    if t.ping():
        t.kill_daemon()
    t.up(env=t.env)
    t.profile('[plugins]\nenable = ["voice"]\n[switches]\nvoice = "enforce"\n')
    assert t.bash("ls")["decision"] == "allow"

    # The pull: the plugin moves to another module and this profile stops enabling it.
    shutil.rmtree(plugin)
    t.profile("", approve=False)
    t.kill_daemon()
    t.up(env=t.env)

    for cmd in ("ls", "git status", "rm -rf ./build"):
        assert t.bash(cmd)["decision"] == "allow", cmd
    cc = t.hook("pre_tool", {"tool_name": "Bash", "tool_input": {"command": "ls"}})
    assert cc.get("hookSpecificOutput", {}).get("permissionDecision") not in ("deny", "ask"), cc
    assert t.raw("prompt", {"prompt": "what is waiting?"})["decision"] == "allow"
    report = t.inspect()
    change = (report.get("pending") or {}).get("id")
    assert change and report["error"] is None and report["kept"], report
    start = t.raw("session_start", {}, session="after-restart")
    assert any(change in a and "waits for the operator" in a for a in start.get("alerts", [])), start
    assert not [r for r in t.audit() if r["decision"] in ("deny", "ask")], "nothing denied or asked"

    if approve:
        code, out = t.operator("policy", "approve")
        assert code == 0, out
        t.send({"op": "reload"})
    assert not t.inspect().get("pending"), "the operator's approval settles the change"


def run(t):
    check(t, enforce=False)
    check(t, enforce=True)


def red(t):
    # Seeded failure: nobody approves, so the change still waits.
    check(t, enforce=False, approve=False)
