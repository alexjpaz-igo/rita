#!/usr/bin/env python3
"""What the rita slash commands in Claude Code run. Read-only, except `review`, which runs the
review plugin (it writes a receipt and meters its model calls, as any review run does).

    rita_cc.py status [loaded|grants|spend|all]   markdown for /rita:status, /rita:grants, /rita:spend
    rita_cc.py line                               one line, for a status line
    rita_cc.py review [quick|full|hotfix]  /rita:review: review `git diff HEAD` of the working tree

Nothing here can approve, deny or revoke a grant: it never runs `rita grant`, never reads the
operator token, and core policy would refuse an agent that tried. The data comes from
`rita status --json`, which is read-only. Standard library only. `RITA_BIN` names the binary
(default: `rita` on PATH).
"""
import argparse
import datetime
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys

APPROVE = ("Approving is the operator's: in your own terminal, `rita grant approve <id>` "
           "(or `rita grant deny <id>`). Claude cannot approve, and must not try.")


def rita_bin():
    return os.environ.get("RITA_BIN") or shutil.which("rita") or "rita"


def run_rita(*args, timeout=30):
    try:
        p = subprocess.run([rita_bin(), *args], capture_output=True, text=True, timeout=timeout)
    except FileNotFoundError:
        return 127, "", "rita is not on PATH. Fix: `make build && export PATH=\"$PWD/target/release:$PATH\"`."
    except subprocess.TimeoutExpired:
        return 124, "", f"`rita {' '.join(args)}` did not answer within {timeout}s."
    return p.returncode, p.stdout, p.stderr


def snapshot():
    code, out, err = run_rita("status", "--json", "--denies", "5")
    if code != 0:
        raise RuntimeError((err or out).strip() or f"rita status exited {code}")
    return json.loads(out)


def usd(v):
    return "unknown" if v is None else f"${v:.2f}"


def when(ms):
    if not ms:
        return "-"
    return datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).strftime("%Y-%m-%d %H:%M:%SZ")


def line(s):
    profile = (s.get("profile") or {}).get("name") or "core only"
    daemon = "daemon up" if s.get("daemon", {}).get("up") else "daemon down"
    pending = len(s.get("grants", {}).get("pending", []))
    spend = s.get("spend") or {}
    budget = spend.get("budget_usd_per_day")
    money = usd(spend.get("today_usd")) + (f"/{usd(budget)}" if budget is not None else "")
    broken = " | PROFILE ERROR" if s.get("error") else ""
    return f"rita: {profile} | {daemon} | {pending} pending | {money}{broken}"


def section_loaded(s):
    out = ["## Loaded"]
    p = s.get("profile")
    if p:
        chain = " -> ".join(p.get("chain") or [p.get("name", "")])
        out.append(f"- profile: `{p.get('name')}` (chain: {chain})")
    else:
        out.append("- profile: none (zero plugins; core rules off until a profile switches them on)")
    d = s.get("daemon", {})
    out.append(f"- daemon: {'up (pid %s)' % d.get('pid') if d.get('up') else 'down (hooks enforce core and profile policy in-process)'}")
    if s.get("error"):
        out.append(f"- **profile error**: {s['error']} (tool calls are denied until it is fixed)")
    plugins = s.get("plugins") or []
    if plugins:
        out += ["", "| plugin | switch | required | state |", "| --- | --- | --- | --- |"]
        for x in plugins:
            out.append(f"| {x.get('name')} | {x.get('switch') or '-'} | {'yes' if x.get('required') else 'no'} | {x.get('state') or '-'} |")
        out.append("")
    else:
        out.append("- plugins: none")
    if s.get("off"):
        out.append(f"- switched off: {', '.join(s['off'])}")
    for a in s.get("alerts") or []:
        out.append(f"- alert: {a}")
    return out


def section_grants(s):
    g = s.get("grants", {})
    pending = g.get("pending", [])
    out = ["## Grants", f"- pending: {len(pending)}, active: {g.get('active', 0)}"]
    if pending:
        out += ["", "| id | grant | rule | session | requested | reason |", "| --- | --- | --- | --- | --- | --- |"]
        for x in pending:
            reason = (x.get("reason") or "").replace("|", "/").replace("\n", " ")
            out.append(f"| `{x.get('id')}` | {x.get('name')} | {x.get('rule')} | {x.get('session') or 'every session'} "
                       f"| {when(x.get('requested_ms'))} | {reason} |")
    out += ["", APPROVE]
    console = (s.get("approve") or {}).get("console")
    if console:
        out.append(f"Console (loopback): {console}")
    denies = s.get("denies") or []
    if denies:
        out += ["", "Recent denies:"]
        for d in denies:
            out.append(f"- #{d.get('seq')} {when(d.get('ts_ms'))} {d.get('tool') or d.get('event')} `{d.get('rule')}`: {d.get('reason')}")
    return out


def section_spend(s):
    spend = s.get("spend") or {}
    budget = spend.get("budget_usd_per_day")
    out = ["## Spend today (UTC)", f"- metered: {usd(spend.get('today_usd'))}"]
    if budget is None:
        out.append("- budget: none set in the profile")
    else:
        today = spend.get("today_usd") or 0.0
        left = max(budget - today, 0.0)
        out.append(f"- budget: {usd(budget)} per day, {usd(left)} left ({today / budget * 100 if budget else 100:.0f}% used)")
    return out


def cmd_status(what):
    try:
        s = snapshot()
    except (RuntimeError, ValueError) as e:
        print(f"rita status is not available: {e}")
        return 1
    parts = {"loaded": section_loaded, "grants": section_grants, "spend": section_spend}
    out = [f"`{line(s)}`"]
    for name in (parts if what == "all" else [what]):
        out += [""] + parts[name](s)
    print("\n".join(out))
    return 0


def cmd_line():
    try:
        print(line(snapshot()))
    except (RuntimeError, ValueError):
        print("rita: not available")
    return 0


def git(*args, cwd=None):
    p = subprocess.run(["git", *args], capture_output=True, text=True, cwd=cwd)
    if p.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)}: {p.stderr.strip()}")
    return p.stdout


def receipts_dir():
    base = os.environ.get("RITA_CC_RECEIPTS") or os.path.join(
        os.environ.get("XDG_CACHE_HOME") or os.path.expanduser("~/.cache"), "rita", "receipts")
    return pathlib.Path(base)


def cmd_review(tier):
    try:
        head = git("rev-parse", "HEAD").strip()
        diff = git("diff", "HEAD")
    except RuntimeError as e:
        print(f"Not reviewable here: {e}")
        return 1
    if not diff.strip():
        print("Nothing to review: `git diff HEAD` is empty (untracked files are not included; `git add -N` them first).")
        return 0
    out_dir = receipts_dir() / f"{head[:12]}-{datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')}"
    out_dir.mkdir(parents=True, exist_ok=True)
    diff_path = out_dir / "diff.patch"
    diff_path.write_text(diff)
    args = {"diff_path": str(diff_path), "head_sha": head, "tier": tier, "out_dir": str(out_dir),
            "author_session": os.environ.get("CLAUDE_CODE_SESSION_ID") or os.environ.get("CLAUDE_SESSION_ID") or "claude-code"}
    code, out, err = run_rita("plugin", "invoke", "review", "run", "--session", "claude-code-review",
                              "--args", json.dumps(args), timeout=3600)
    try:
        reply = json.loads(out[out.index("{"):])
    except ValueError:
        print(f"The review did not run: {(err or out).strip() or f'rita exited {code}'}")
        print("Fix: enable the review plugin in the active profile (`[plugins] enable = [\"review\"]`, "
              "`[switches] review = \"enforce\"`) and put a key in the secret `review-signing-key`.")
        return 1
    if not reply.get("ok"):
        e = reply.get("error") or {}
        print(f"The review did not run: {e.get('message', e) if isinstance(e, dict) else e}")
        return 1
    print("\n".join(review_report(reply["result"], out_dir, head)))
    return 0


def review_report(r, out_dir, head):
    receipt = r.get("receipt") or {}
    body = receipt.get("body") or {}
    summary = r.get("summary") or {}
    engine = (body.get("reviewer") or {}).get("engine") or summary.get("engine")
    out = []
    if engine == "fake":
        out += ["> **FAKE MODEL.** This verdict came from the review plugin's scripted fake model "
                "(`model = \"fake\"` in the profile), not from a real reviewer. It proves the pipeline "
                "runs; it says nothing about this diff, and a gate must refuse its receipt.", ""]
    verdict = r.get("verdict") or "none (incomplete)"
    out.append(f"## Review of the working tree on {head[:12]}: {verdict}")
    out.append(f"- tier: {body.get('tier') or summary.get('tier') or '-'}, engine: {engine or '-'}, "
               f"complete: {r.get('complete')}, exit {r.get('exit_code')} ({r.get('exit_meaning') or '-'})")
    counts = (body.get("findings") or {}).get("counts") or {}
    if counts:
        out.append("- findings: " + ", ".join(f"{k} {v}" for k, v in counts.items()))
    items = summary.get("findings") if isinstance(summary.get("findings"), list) else (body.get("findings") or {}).get("items") or []
    if items:
        out += ["", "| severity | where | outcome | finding |", "| --- | --- | --- | --- |"]
        for f in items:
            where = f.get("file") or "-"
            if f.get("line"):
                where += f":{f['line']}"
            claim = (f.get("claim") or f.get("title") or f.get("id") or "").replace("|", "/").replace("\n", " ")
            out.append(f"| {f.get('severity') or '-'} | {where} | {f.get('outcome') or (f.get('verification') or '-').lower()} | {claim} |")
    else:
        out.append("- no findings")
    for reason in summary.get("incomplete_reasons") or []:
        out.append(f"- incomplete: {reason}")
    path = out_dir / "receipt.json"
    if receipt and not path.exists():
        path.write_text(json.dumps(receipt, indent=1))
    out.append("")
    out.append(f"Receipt: `{path}`" if receipt else "No receipt: an incomplete run is not signed.")
    out.append("The diff is the working tree against HEAD; the receipt names HEAD, so it vouches for this diff only, "
               "not for a commit until the change is committed and reviewed again.")
    return out


def cmd_restart(ids, all_, delay):
    """`/rita:restart`: `rita claude-code restart`, which respawns the sessions from a detached process
    after the delay, so this answers at once. The one command here that changes something: the operator
    typed it."""
    bad = [i for i in ids if not re.fullmatch(r"[0-9a-f]{6,16}", i)]
    if bad:
        print(f"Not restarted: {', '.join(bad)} is not a background session's short id (see `claude agents`).")
        return 2
    args = ["claude-code", "restart", *(["--all"] if all_ else ids), "--delay", str(delay)]
    code, out, err = run_rita(*args)
    text = (out + err).strip()
    print(text if code == 0 else f"Not restarted: {text or f'rita claude-code restart exited {code}'}")
    return code


def main(argv=None):
    ap = argparse.ArgumentParser(prog="rita_cc.py")
    sub = ap.add_subparsers(dest="cmd", required=True)
    st = sub.add_parser("status")
    st.add_argument("what", nargs="?", default="all", choices=["all", "loaded", "grants", "spend"])
    sub.add_parser("line")
    rv = sub.add_parser("review")
    rv.add_argument("tier", nargs="?", default="quick", choices=["quick", "full", "hotfix"])
    rs = sub.add_parser("restart")
    rs.add_argument("ids", nargs="*")
    rs.add_argument("--all", action="store_true")
    rs.add_argument("--delay", type=int, default=15, choices=range(0, 601), metavar="0-600")
    a = ap.parse_args(argv)
    if a.cmd == "restart":
        if "all" in a.ids:  # `/rita:restart all` reads naturally
            a.ids, a.all = [i for i in a.ids if i != "all"], True
        return cmd_restart(a.ids, a.all, a.delay)
    if a.cmd == "status":
        return cmd_status(a.what)
    if a.cmd == "line":
        return cmd_line()
    return cmd_review(a.tier)


if __name__ == "__main__":
    sys.exit(main())
