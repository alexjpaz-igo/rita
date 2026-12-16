"""The mask's most common false positives stay quiet through the real hooks (lesson: about a fifth of
all mask events were a commit trailer's no-reply address; SSH remotes and millisecond timestamps
followed). A commit with a Co-Authored-By no-reply trailer, a GitHub no-reply author, an SSH remote
and a millisecond timestamp get no mask warning; a person's address in the same kind of command
still does, and its value never reaches the agent. Seeded red: a person's address in the trailer."""
import json

PROFILE = '[plugins]\nenable = ["mask"]\n[switches]\nmask = "enforce"\n[config.mask]\npii = "deny"\n'
QUIET = [
    'git commit -m "fix: tidy" -m "Co-Authored-By: Example Bot <noreply@example.com>"',
    "git -c user.email=12345+someone@users.noreply.github.com commit --amend --no-edit",
    "git remote add origin git@example.com:team/repo.git",
    "rita audit --since 1797345888184",
]
PERSON = "dana.whitfield@example.com"


def warned(out):
    return [c for c in out.get("context", []) if "mask/" in c or "rita mask" in c]


def check(t, quiet):
    env = {k: v for k, v in t.env.items() if k != "RITA_TEST_ENFORCE"}
    if t.ping():
        t.kill_daemon()
    t.up(env=env)
    t.profile(PROFILE)
    for cmd in quiet:
        out = t.bash(cmd, env=env)
        assert out["decision"] == "allow" and not warned(out), (cmd, out)
    out = t.bash(f'git commit -m "x" -m "Reviewed-By: Dana <{PERSON}>"', env=env)
    assert out["decision"] == "allow" and warned(out), out
    assert PERSON not in json.dumps(out), "the value never reaches the agent"


def run(t):
    check(t, QUIET)


def red(t):
    # Seeded failure: a person's address in the trailer is (rightly) flagged.
    check(t, [f'git commit -m "fix" -m "Co-Authored-By: Dana <{PERSON}>"'])
