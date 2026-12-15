"""`rita service install` writes a user service that runs `<rita> up --foreground` with the installing
shell's PATH and RITA_* settings, loads it with launchctl (macOS) or systemctl --user (Linux), and
`uninstall` takes it away. `--dry-run` writes nothing. An agent cannot install it: the service's
environment chooses the daemon's profile. Nothing here reaches the real launchd or systemd: the
directory and the loader are the test overrides."""
import os
import stat

from harness import RITA

DAEMON = False
MODES = ("zero",)


def setup(t):
    loader = t.dir / "loader.sh"
    log = t.dir / "loader.log"
    loader.write_text(f"#!/bin/sh\necho \"$*\" >> {log}\n")
    loader.chmod(loader.stat().st_mode | stat.S_IEXEC)
    target = t.dir / "services"
    return target, log, {"RITA_SERVICE_DIR": str(target), "RITA_SERVICE_LOADER": str(loader),
                         "RITA_PROFILE_PATH": "/opt/example/profiles", "RITA_SLACK_TOKEN": "not-carried"}


def check(t, agent_refused):
    target, log, extra = setup(t)
    for os_name, name, loads in [("macos", "dev.rita.daemon.plist", "bootstrap gui/"), ("linux", "rita.service", "--user enable --now rita.service")]:
        env = dict(t.operator_env, RITA_SERVICE_OS=os_name, **extra)
        code, out = t.operator("service", "install", "--dry-run", env=env)
        assert code == 0 and "up" in out and "--foreground" in out and "RITA_PROFILE_PATH" in out, out
        assert not (target / name).exists() and not log.exists(), "a dry run writes and loads nothing"
        # An agent's shell: no terminal, its marker set.
        code, out = t.rita("service", "install", env=dict(t.env, RITA_SERVICE_OS=os_name, **extra))
        assert (code != 0 and "agent session" in out) == agent_refused, out
        assert (target / name).exists() != agent_refused, "nothing written for the agent"
        code, out = t.operator("service", "install", env=env)
        assert code == 0, out
        text = (target / name).read_text()
        assert str(RITA.resolve()) in text and "--foreground" in text, text
        assert "RITA_PROFILE_PATH" in text and "/opt/example/profiles" in text and "PATH" in text, text
        assert "RITA_SLACK_TOKEN" not in text and "CLAUDECODE" not in text and "RITA_SERVICE_" not in text, text
        assert str(t.home / "state/daemon.log") in text, text
        assert loads in log.read_text() and f"ran: {'launchctl' if os_name == 'macos' else 'systemctl'}" in out, out
        code, out = t.operator("service", "status", env=env)
        assert code == 0 and "present" in out, out
        code, out = t.operator("service", "uninstall", env=env)
        assert code == 0 and not (target / name).exists(), out
        os.remove(log)


def run(t):
    check(t, True)


def red(t):
    # Claim the agent is refused when the checks run with an operator environment for the agent too.
    t.env = dict(t.operator_env)
    check(t, True)
