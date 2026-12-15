"""The e2e harness: a real `rita` binary and daemon in a throwaway home, driven like an agent would.

Nothing here talks to a network or a model. `T` gives a scenario:

    t.profile(body, policy={...})   write the scenario's profile (it extends `minimal` in minimal mode)
    t.hook(event, payload)          run `rita hook <event> --adapter claude-code`, as Claude Code does
    t.raw(event, input)             the same through the raw adapter: returns rita's own outcome
    t.agent(script)                 a fake agent driven by a scripted fake model
    t.operator("grant", ...)        a command from the operator's terminal (a real pty)
    t.rita(...)                     a command with no terminal, as an agent or a script would run it
    t.audit()                       the audit record, oldest first
"""
import json
import os
import pathlib
import pty
import shutil
import signal
import socket
import subprocess
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parents[3]
RITA = pathlib.Path(os.environ.get("RITA_BIN", ROOT / "target/release/rita"))
FIXTURES = ROOT / "tests/e2e/fixtures"
AGENT_MARKERS = ("CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CODEX_SANDBOX", "RITA_AGENT_SESSION")
# How the daemon is started: "local" (`rita up`, as on a laptop) or "single" (the command line and
# environment of deploy/single/rita.service, as a supervised foreground process). Set by run.py --deploy.
DEPLOY = os.environ.get("RITA_E2E_DEPLOY", "local")


def single_unit():
    """(argv after the binary, environment) from deploy/single/rita.service."""
    argv, env = [], {}
    for line in (ROOT / "deploy/single/rita.service").read_text().splitlines():
        if line.startswith("ExecStart="):
            argv = line.split("=", 1)[1].split()[1:]
        elif line.startswith("Environment="):
            key, _, value = line.split("=", 1)[1].partition("=")
            env[key] = value
    assert argv and "RITA_HOME" in env, "deploy/single/rita.service has no ExecStart or no RITA_HOME"
    assert "Restart=always" in (ROOT / "deploy/single/rita.service").read_text(), "rita.service must restart the daemon (up_single relies on it)"
    return argv, env


# Core rules are opt-in until v1.0.0: a scenario that relies on them sets `CORE = True`, and every
# profile the harness writes for it switches them on, as the `secure` profile does.
CORE_SWITCHES = ("no-rm-rf-root-or-home", "no-self-grant", "no-hook-forgery", "no-state-tamper")


def with_core(body):
    lines = "".join(f'{name} = "enforce"\n' for name in CORE_SWITCHES)
    if "[switches]\n" in body:
        return body.replace("[switches]\n", "[switches]\n" + lines, 1)
    return body + "\n[switches]\n" + lines


class T:
    def __init__(self, mode, core=False):
        self.mode = mode  # "zero" (no profile, no plugins) or "minimal"
        self.core = core  # every profile switches the core rules on
        self.dir = pathlib.Path(tempfile.mkdtemp(prefix="rita-e2e-"))
        self.home = self.dir / "home"
        self.operator_dir = self.dir / "operator"
        self.workspace = self.dir / "workspace"
        self.workspace.mkdir(parents=True)
        base = {k: v for k, v in os.environ.items() if not k.startswith("RITA_") and k not in AGENT_MARKERS}
        base.update(
            RITA_HOME=str(self.home),
            RITA_OPERATOR_DIR=str(self.operator_dir),
            RITA_ROOT=str(ROOT),
            RITA_PLUGIN_PATH=str(FIXTURES / "plugins"),
            RITA_NO_AUTOSTART="1",
            # The scenarios test enforcement, which a release does not do before 1.0.0. The test build
            # (feature test-enforce) blocks again with this; 100-never-block-before-1 runs without it.
            RITA_TEST_ENFORCE="1",
        )
        self.operator_env = dict(base)
        # An agent's processes carry the marker its runtime sets.
        self.env = dict(base, CLAUDECODE="1")
        self.session = "e2e-session"
        self.home.mkdir()
        # The active profile is named in config.toml, which the daemon watches.
        if core:
            self.profile()
        elif mode == "minimal":
            self.activate("minimal")

    # --- setup -------------------------------------------------------------------------------

    def activate(self, name, approve=True):
        (self.home / "config.toml").write_text(f'profile = "{name}"\n')
        if approve:
            # Setting a scenario up is the operator's act: a change that loosens the policy in
            # force waits for the operator, so approve it as they would, from their terminal.
            self.operator("policy", "approve")
        if self.ping():
            reply = self.send({"op": "reload"})
            assert reply and reply["ok"], reply

    def profile(self, body="", policy=None, name="e2e", extends=True, approve=True):
        """Write the scenario's profile and make it active. `policy` maps file name to a rules list.

        In `minimal` mode the profile extends `minimal`; in `zero` mode it stands alone, so the
        scenario still runs with zero plugins unless it enables one itself. With `core`, the profile
        also switches every core rule on."""
        d = self.home / "profiles" / name
        (d / "policy").mkdir(parents=True, exist_ok=True)
        head = f'[profile]\nname = "{name}"\n'
        if self.mode == "minimal" and extends:
            head += 'extends = "minimal"\n'
        files = []
        for fname, rules in (policy or {}).items():
            content = rules if isinstance(rules, str) else json.dumps({"rules": rules}, indent=1)
            (d / "policy" / fname).write_text(content)
            files.append(f"policy/{fname}")
        if self.core:
            body = with_core(body)
        if files:
            body += "\n[policy]\nfiles = " + json.dumps(files) + "\n"
        (d / "profile.toml").write_text(head + body)
        self.activate(name, approve)

    # --- the daemon --------------------------------------------------------------------------

    def send(self, request, timeout=5.0):
        """One raw request on the daemon's socket, as any local process could send it."""
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(timeout)
        try:
            s.connect(str(self.home / "state/rita.sock"))
            s.sendall((json.dumps(request) + "\n").encode())
            return json.loads(s.makefile().readline() or "null")
        except OSError:
            return None
        finally:
            s.close()

    def ping(self):
        return self.send({"op": "ping"}, timeout=1.0)

    def up(self, env=None):
        if DEPLOY == "single":
            return self.up_single(env)
        code, out = self.rita("up", env=env)
        assert code == 0, f"rita up failed: {out}"

    def up_single(self, env=None):
        """Start the daemon as deploy/single does: the unit's ExecStart and Environment, with its
        two system paths (/var/lib/rita, /etc/rita/profiles) placed under this scenario's home."""
        argv, unit_env = single_unit()
        place = {"/var/lib/rita": str(self.home), "/etc/rita/profiles": str(self.home / "profiles")}
        child_env = dict(env or self.env)
        child_env.update({k: place.get(v, v) for k, v in unit_env.items()})
        # The unit has Restart=always: a start that exits (the lock of a daemon killed a moment ago is
        # not yet released) is started again, as the supervisor would. Five starts at most.
        for _ in range(5):
            with open(self.dir / "single-daemon.log", "ab") as log:
                self.single = subprocess.Popen([str(RITA), *argv], stdin=subprocess.DEVNULL, stdout=log, stderr=log, env=child_env,
                                               cwd=self.dir, start_new_session=True)
            deadline = time.time() + 10
            while time.time() < deadline and self.single.poll() is None:
                if self.ping():
                    return
                time.sleep(0.02)
            if self.single.poll() is None:
                break
            time.sleep(0.2)
        raise AssertionError(f"the daemon did not answer: {(self.dir / 'single-daemon.log').read_text()}")

    def down(self):
        self.rita("down")

    def kill_daemon(self):
        """SIGKILL: no shutdown path runs, the socket file is left behind."""
        p = self.ping()
        assert p, "no daemon to kill"
        os.kill(p["pid"], signal.SIGKILL)
        for _ in range(200):
            if not self.ping():
                return
            time.sleep(0.01)
        raise AssertionError("the daemon survived SIGKILL")

    def wait_for_daemon(self, seconds=10):
        deadline = time.time() + seconds
        while time.time() < deadline:
            if self.ping():
                return True
            time.sleep(0.02)
        return False

    # --- commands ----------------------------------------------------------------------------

    def rita(self, *args, stdin="", env=None):
        """Run rita with no terminal (stdin is a pipe). Returns (exit code, stdout + stderr)."""
        p = subprocess.run([str(RITA), *args], input=stdin, capture_output=True, text=True, env=env or self.env, cwd=self.workspace)
        return p.returncode, p.stdout + p.stderr

    def operator(self, *args, env=None):
        """Run rita from the operator's terminal: stdin is a real pty and no agent marker is set."""
        master, slave = pty.openpty()
        try:
            p = subprocess.run([str(RITA), *args], stdin=slave, capture_output=True, text=True,
                               env=env or self.operator_env, cwd=self.dir)
        finally:
            os.close(master)
            os.close(slave)
        return p.returncode, p.stdout + p.stderr

    def hook(self, event, payload=None, session=None, env=None):
        """One Claude Code hook invocation. Returns the hook's JSON output ({} when it printed nothing)."""
        body = {"session_id": session or self.session, "cwd": str(self.workspace), "hook_event_name": event}
        body.update(payload or {})
        started = time.perf_counter()
        p = subprocess.run([str(RITA), "hook", event, "--adapter", "claude-code"], input=json.dumps(body),
                           capture_output=True, text=True, env=env or self.env, cwd=self.workspace)
        self.last_ms = (time.perf_counter() - started) * 1000
        assert p.returncode == 0, f"hook {event} exited {p.returncode}: {p.stderr}"
        return json.loads(p.stdout) if p.stdout.strip() else {}

    def raw(self, event, input=None, session=None, env=None):
        """One event through the raw adapter. Returns rita's own outcome (decision, rule, audit_seq, via...)."""
        body = {"session": session or self.session, "input": dict({"cwd": str(self.workspace)}, **(input or {}))}
        p = subprocess.run([str(RITA), "hook", event, "--adapter", "raw"], input=json.dumps(body),
                           capture_output=True, text=True, env=env or self.env, cwd=self.workspace)
        assert p.stdout.strip(), f"raw hook {event} printed nothing: {p.stderr}"
        return json.loads(p.stdout)

    def bash(self, command, **kw):
        """The outcome of a Bash tool call."""
        return self.raw("pre_tool", {"tool_name": "Bash", "tool_input": {"command": command}}, **kw)

    def audit(self):
        code, out = self.rita("audit", "--json", "-n", "0")
        assert code == 0, out
        rows = [json.loads(line) for line in out.splitlines() if line.startswith("{")]
        return sorted(rows, key=lambda r: r["seq"])

    def inspect(self):
        code, out = self.rita("inspect", "--json")
        assert code == 0, out
        return json.loads(out)

    def grants(self):
        code, out = self.rita("grant", "list", "--all", "--json")
        assert code == 0, out
        return json.loads(out)

    def agent(self, script):
        from fake_agent import FakeAgent, FakeModel
        return FakeAgent(self, FakeModel(script))

    def close(self):
        p = self.ping()
        self.down()
        if p:
            try:
                os.kill(p["pid"], signal.SIGKILL)
            except OSError:
                pass
        single = getattr(self, "single", None)
        if single is not None:
            if single.poll() is None:
                single.kill()
            single.wait()
        shutil.rmtree(self.dir, ignore_errors=True)


def decision_of(hook_output):
    """allow, deny or ask, read from a Claude Code PreToolUse or UserPromptSubmit hook output."""
    if hook_output.get("decision") == "block":
        return "deny"
    return hook_output.get("hookSpecificOutput", {}).get("permissionDecision", "allow")


def reason_of(hook_output):
    return hook_output.get("reason") or hook_output.get("hookSpecificOutput", {}).get("permissionDecisionReason", "")


def context_of(hook_output):
    return hook_output.get("hookSpecificOutput", {}).get("additionalContext", "")
