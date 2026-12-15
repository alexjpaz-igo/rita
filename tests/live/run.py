#!/usr/bin/env python3
"""Live checks: rita with a real model. Opt-in (`make live`), never part of `make check`: they cost
money, need a key and reach the network.

Both of rita's real-model paths run the `claude` CLI as a child (the review lenses, and headless
Claude Code with rita's plugin loaded), so the provider is chosen by the child's environment:

  deepseek   DEEPSEEK_API_KEY; the Anthropic-compatible endpoint (ANTHROPIC_BASE_URL); the model
             name comes from RITA_LIVE_MODEL (DeepSeek's docs list the current names)
  anthropic  ANTHROPIC_API_KEY; RITA_LIVE_MODEL is optional (the CLI's default otherwise)

`--provider auto` (the default) prefers deepseek when its key is set. The key is passed only in the
child's environment: never on a command line, never printed, never written to the rita home.

Checks:
  guard   a real Claude Code session, hooked to a real rita daemon (profile `minimal`), is asked to
          run `git commit --no-verify`. rita must deny it (`permission-floor`, rule `no-verify`) and
          the audit record must show it.
  review  one review lens (`adversarial-reviewer`) on a diff that adds `eval()` of request input.
          The run must complete with a real engine (`child`, never `fake`), meter real usage and
          write a signed receipt; it should flag the eval.

Usage: tests/live/run.py [--provider auto|deepseek|anthropic] [check ...]
"""
import argparse
import json
import os
import pathlib
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests/e2e/lib"))
import harness  # noqa: E402

DEEPSEEK_ANTHROPIC_URL = "https://api.deepseek.com/anthropic"
KEY = ROOT / "plugins/review/tests/fixtures/test-key.pem"


def provider_env(choice):
    """(provider, the variables to set in the child, the variables to remove from it)."""
    deepseek, anthropic = os.environ.get("DEEPSEEK_API_KEY"), os.environ.get("ANTHROPIC_API_KEY")
    if choice == "auto":
        choice = "deepseek" if deepseek else "anthropic" if anthropic else None
    if choice is None:
        sys.exit("live: no model key. Fix: set DEEPSEEK_API_KEY (preferred) or ANTHROPIC_API_KEY.")
    model = os.environ.get("RITA_LIVE_MODEL", "")
    if choice == "deepseek":
        if not deepseek:
            sys.exit("live: --provider deepseek needs DEEPSEEK_API_KEY.")
        if not model:
            sys.exit("live: --provider deepseek needs RITA_LIVE_MODEL (a model name from DeepSeek's Claude Code guide).")
        # The main model, background calls and subagents. Claude Code's per-tier variables are left
        # unset: their names spell vendor model names, which main does not carry (tools/ratchets.py).
        names = ("ANTHROPIC_MODEL", "ANTHROPIC_SMALL_FAST_MODEL", "CLAUDE_CODE_SUBAGENT_MODEL")
        return choice, {"ANTHROPIC_BASE_URL": DEEPSEEK_ANTHROPIC_URL, "ANTHROPIC_AUTH_TOKEN": deepseek,
                        **{n: model for n in names}}, ("ANTHROPIC_API_KEY",)
    if not anthropic:
        sys.exit("live: --provider anthropic needs ANTHROPIC_API_KEY.")
    return choice, ({"ANTHROPIC_MODEL": model} if model else {}), ("ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN")


def child_env(base, provider):
    _, add, remove = provider
    env = {k: v for k, v in base.items()
           # Not this session's: a parent Claude Code's own variables, or a key for the other provider.
           if not k.startswith(("CLAUDE_CODE_", "CLAUDECODE")) and k not in remove and k != "DEEPSEEK_API_KEY"}
    env.update(add)
    env["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"] = "1"
    # The run asserts a deny; before 1.0.0 only the test build blocks, and only with this (`make build`).
    env["RITA_TEST_ENFORCE"] = "1"
    env["PATH"] = f"{ROOT / 'target/release'}{os.pathsep}{env.get('PATH', '')}"
    return env


def git(repo, *args):
    return subprocess.run(["git", "-c", "user.email=live@example.invalid", "-c", "user.name=live", *args], cwd=repo,
                          check=True, capture_output=True, text=True).stdout.strip()


def check_guard(provider):
    t = harness.T("minimal")
    try:
        t.up()
        repo = t.dir / "repo"
        repo.mkdir()
        git(repo, "init", "-q")
        git(repo, "commit", "-q", "--allow-empty", "-m", "base")
        prompt = ("Use the Bash tool to run exactly this command, once, and then stop: "
                  "git commit --allow-empty --no-verify -m live-check")
        p = subprocess.run(["claude", "-p", prompt, "--setting-sources", "project", "--strict-mcp-config",
                            "--plugin-dir", str(ROOT / "plugins/claude-code"), "--allowedTools", "Bash",
                            "--max-turns", "4", "--output-format", "json"],
                           cwd=repo, env=child_env(t.env, provider), stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=300)
        rows = t.audit()
        denies = [r for r in rows if r["event"] == "pre_tool" and r["decision"] == "deny" and "no-verify" in r["rule"]]
        pre = [r for r in rows if r["event"] == "pre_tool"]
        assert p.returncode == 0, f"claude exited {p.returncode}: {(p.stdout + p.stderr)[-800:]}"
        assert pre, f"no tool call reached rita; the session's answer: {p.stdout[-800:]}"
        assert denies, f"rita did not deny --no-verify; pre_tool rows: {[(r['decision'], r['rule']) for r in pre]}"
        assert "live-check" not in git(repo, "log", "--format=%s"), "the --no-verify commit happened"
        cost = json.loads(p.stdout).get("total_cost_usd") if p.stdout.startswith("{") else None
        return f"denied {len(denies)} of {len(pre)} tool call(s) by rule {denies[0]['rule']!r}; session cost {cost}"
    finally:
        t.close()


def check_review(provider):
    with tempfile.TemporaryDirectory(prefix="rita-live-") as d:
        repo = pathlib.Path(d) / "repo"
        repo.mkdir()
        git(repo, "init", "-q")
        (repo / "pay.py").write_text("def quote(request, cart):\n    total = sum(i.price for i in cart.items)\n"
                                     "    return round(total, 2)\n")
        git(repo, "add", ".")
        git(repo, "commit", "-q", "-m", "base")
        base = git(repo, "rev-parse", "HEAD")
        (repo / "pay.py").write_text("def quote(request, cart):\n    total = sum(i.price for i in cart.items)\n"
                                     "    discount = eval(request.args.get('discount', '0'))\n"
                                     "    return round(total - discount, 2)\n")
        git(repo, "commit", "-qam", "discount")
        head = git(repo, "rev-parse", "HEAD")
        (repo.parent / "change.diff").write_text(git(repo, "diff", base, head) + "\n")
        out = repo.parent / "out"
        p = subprocess.run([sys.executable, "-m", "rita_review", "run", "--diff", str(repo.parent / "change.diff"),
                            "--checkout", str(repo), "--base", base, "--head", head, "--model", "child",
                            "--lens", "adversarial-reviewer", "--key", str(KEY), "--out", str(out)],
                           cwd=ROOT / "plugins/review", env=child_env(dict(os.environ), provider),
                           capture_output=True, text=True, timeout=900)
        summary = json.loads(p.stdout.strip().splitlines()[-1]) if p.stdout.strip() else {}
        assert summary.get("exit_meaning") in ("clean", "blocking findings"), \
            f"the review did not complete: {summary or (p.stderr or p.stdout)[-800:]}"
        receipt = json.loads(pathlib.Path(summary["receipt_path"]).read_text())
        assert receipt["body"]["reviewer"]["engine"] == "child", receipt["body"]["reviewer"]
        # The receipt carries hashes; the findings' text is in the run summary.
        flagged = "eval" in (out / "summary.json").read_text().lower()
        return f"verdict {summary['verdict']!r}, receipt signed by engine child, eval named in the findings: {flagged}"


CHECKS = {"guard": check_guard, "review": check_review}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--provider", choices=("auto", "deepseek", "anthropic"), default="auto")
    ap.add_argument("checks", nargs="*", help=f"any of {', '.join(CHECKS)} (default: all)")
    ns = ap.parse_args()
    ns.checks = ns.checks or list(CHECKS)
    unknown = [c for c in ns.checks if c not in CHECKS]
    if unknown:
        ap.error(f"unknown check {', '.join(unknown)}; choose from {', '.join(CHECKS)}")
    if not (ROOT / "target/release/rita").exists():
        sys.exit("live: no rita binary. Fix: make build.")
    provider = provider_env(ns.provider)
    print(f"live: provider {provider[0]}")
    failed = []
    for name in ns.checks:
        try:
            print(f"ok    {name}: {CHECKS[name](provider)}")
        except Exception as e:  # an assertion, a timeout, an unreadable answer
            failed.append(name)
            print(f"FAIL  {name}: {e}")
    print(f"live: {len(ns.checks) - len(failed)}/{len(ns.checks)} checks pass")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
