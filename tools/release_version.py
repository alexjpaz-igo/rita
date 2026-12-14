#!/usr/bin/env python3
"""The next release version, worked out from what was merged, and writing it into the tree.

`release.yml` runs this after `check` passes on main. Nobody opens a version-bump pull request:

    next --sha SHA   Print the plan as KEY=VALUE lines (for $GITHUB_OUTPUT): version, tag, level,
                     prerelease, prs. Empty `version` means nothing is released (beta only).
    set VERSION      Write VERSION into every file that carries it (Cargo.toml, Cargo.lock, the
                     Python and Elixir SDKs, the install links in the READMEs, tools/package.sh).

How the bump is chosen, for the pull requests merged since the latest stable tag (their numbers are
the `(#N)` that GitHub's squash merge puts at the end of each commit subject). Each PR gets a level;
the release takes the highest:

1. A label: `release:major`, `release:minor`, `release:patch`, `release:none`.
2. A marker at the end of the title: `[major]`, `[minor]`, `[patch]`, `[no release]`.
3. A conventional prefix: `feat:` is minor, `fix:` and the rest are patch, and `!:` or a
   `BREAKING CHANGE` line in the body is major.
4. Otherwise the title's first word: Add, New, Introduce, Support, Allow or Enable is minor;
   anything else is patch. A title like `rita init: ...` (a new command) is minor too.

Before 1.0.0 a major change bumps the minor version (0.x semver). A suffix makes a pre-release:
the label `release:rc` or the title marker `[rc]` publishes `X.Y.Z-rc.N` (N counts up per X.Y.Z)
as a GitHub pre-release; the next release without it is the plain `X.Y.Z`. A version set by hand
in Cargo.toml, above the latest tag and not yet released, is used as it is.
"""
import json
import os
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LEVELS = ["none", "patch", "minor", "major"]
SEMVER = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)(?:-rc\.(\d+))?$")
MINOR_WORDS = {"add", "adds", "new", "introduce", "introduces", "support", "supports", "allow", "allows", "enable", "enables"}


def parse(v):
    m = SEMVER.match(v.strip())
    if not m:
        return None
    major, minor, patch, rc = m.groups()
    return int(major), int(minor), int(patch), (int(rc) if rc else None)


def fmt(t):
    base = f"{t[0]}.{t[1]}.{t[2]}"
    return base if t[3] is None else f"{base}-rc.{t[3]}"


def level_of(title, labels=(), body=""):
    """(level, rc) for one pull request."""
    labels = {l.lower() for l in labels}
    rc = "release:rc" in labels or bool(re.search(r"\[rc\]\s*$", title, re.I))
    for lvl in ("none", "major", "minor", "patch"):
        if f"release:{lvl}" in labels:
            return lvl, rc
    marker = re.search(r"\[(major|minor|patch|no release|skip release)\]\s*(\[rc\])?\s*$", title, re.I)
    if marker:
        word = marker.group(1).lower()
        return ("none" if "release" in word else word), rc
    conventional = re.match(r"^(\w+)(\([^)]*\))?(!)?:", title)
    if conventional:
        if conventional.group(3) or "BREAKING CHANGE" in (body or ""):
            return "major", rc
        return ("minor" if conventional.group(1).lower() == "feat" else "patch"), rc
    first = re.split(r"[\s:]+", title.strip(), maxsplit=1)[0].lower() if title.strip() else ""
    if first in MINOR_WORDS or re.match(r"^rita [a-z-]+:", title.strip()):
        return "minor", rc
    return "patch", rc


def bump(base, level, major_zero=True):
    major, minor, patch = base[:3]
    if level == "major" and major == 0 and major_zero:
        level = "minor"
    if level == "major":
        return major + 1, 0, 0, None
    if level == "minor":
        return major, minor + 1, 0, None
    return major, minor, patch + 1, None


def plan(tags, cargo_version, prs):
    """tags: every tag name; prs: [(number, title, labels, body)]. Returns a dict for GITHUB_OUTPUT."""
    versions = [t for t in (parse(x) for x in tags) if t]
    stable = sorted(v for v in versions if v[3] is None)
    latest = stable[-1] if stable else (0, 0, 0, None)
    out = {"version": "", "tag": "", "level": "none", "prerelease": "false", "prs": ",".join(str(p[0]) for p in prs)}
    cargo = parse(cargo_version)
    if cargo and cargo[3] is None and cargo[:3] > latest[:3] and cargo not in versions:
        out.update(version=fmt(cargo), tag="v" + fmt(cargo), level="manual")
        return out
    levels = [level_of(t, l, b) for _, t, l, b in prs]
    level = max((lvl for lvl, _ in levels), key=LEVELS.index, default="none")
    if level == "none":
        return out
    nxt = bump(latest, level)
    if any(rc for lvl, rc in levels if lvl != "none"):
        n = max((v[3] for v in versions if v[:3] == nxt[:3] and v[3] is not None), default=0) + 1
        nxt = nxt[:3] + (n,)
        out["prerelease"] = "true"
    out.update(version=fmt(nxt), tag="v" + fmt(nxt), level=level)
    return out


# --- reading the repository -------------------------------------------------------------------

def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, check=True, capture_output=True, text=True).stdout


def merged_prs(since, sha):
    """PR numbers from squash-merge subjects `... (#N)` in since..sha (all history when no tag)."""
    span = f"{since}..{sha}" if since else sha
    nums = []
    for subject in git("log", "--format=%s", span).splitlines():
        m = re.search(r"\(#(\d+)\)\s*$", subject)
        if m and int(m.group(1)) not in nums:
            nums.append(int(m.group(1)))
    return nums


def pr_details(repo, number):
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    req = urllib.request.Request(f"https://api.github.com/repos/{repo}/pulls/{number}",
                                 headers={"Accept": "application/vnd.github+json", **({"Authorization": f"Bearer {token}"} if token else {})})
    with urllib.request.urlopen(req, timeout=20) as r:
        pr = json.load(r)
    return number, pr.get("title") or "", [l["name"] for l in pr.get("labels") or []], pr.get("body") or ""


def cargo_version():
    m = re.search(r'^\[workspace\.package\][^\[]*?^version = "([^"]+)"', (ROOT / "Cargo.toml").read_text(), re.M | re.S)
    return m.group(1) if m else ""


def cmd_next(sha):
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    tags = git("tag", "-l", "v*").split()
    stable = sorted((t for t in tags if parse(t) and parse(t)[3] is None), key=parse)
    since = stable[-1] if stable else ""
    prs = [pr_details(repo, n) for n in merged_prs(since, sha)] if repo else []
    for n, title, labels, _ in prs:
        lvl, rc = level_of(title, labels)
        print(f"#{n} {lvl}{' rc' if rc else ''}: {title}", file=sys.stderr)
    for k, v in plan(tags, cargo_version(), prs).items():
        print(f"{k}={v}")


# --- writing the version ----------------------------------------------------------------------

def pep440(v):
    t = parse(v)
    return f"{t[0]}.{t[1]}.{t[2]}" + (f"rc{t[3]}" if t[3] is not None else "")


def cmd_set(version):
    if not parse(version):
        sys.exit(f"release_version: {version!r} is not X.Y.Z or X.Y.Z-rc.N")
    old = cargo_version()
    stable = parse(version)[3] is None

    def sub(path, pattern, repl, count=0):
        p = ROOT / path
        text = p.read_text()
        new, n = re.subn(pattern, repl, text, count=count, flags=re.M)
        if n == 0:
            sys.exit(f"release_version: nothing to change in {path} for {pattern!r}")
        p.write_text(new)

    toml = (ROOT / "Cargo.toml").read_text()
    head, _, rest = toml.partition("[workspace.package]")
    rest = re.sub(r'^version = "[^"]+"', f'version = "{version}"', rest, count=1, flags=re.M)
    (ROOT / "Cargo.toml").write_text(head + "[workspace.package]" + rest)
    # Cargo.lock: only the workspace's own packages (no `source` line) carry its version.
    lock = (ROOT / "Cargo.lock").read_text()
    blocks = lock.split("\n[[package]]\n")
    for i, b in enumerate(blocks):
        if "\nsource = " not in b and f'version = "{old}"' in b and b.lstrip().startswith("name = "):
            blocks[i] = b.replace(f'version = "{old}"', f'version = "{version}"', 1)
    (ROOT / "Cargo.lock").write_text("\n[[package]]\n".join(blocks))
    sub("sdk/python/pyproject.toml", r'^version = "[^"]+"', f'version = "{pep440(version)}"', 1)
    sub("sdk/python/rita_channel/__init__.py", r'^VERSION = "[^"]+"', f'VERSION = "{version}"', 1)
    sub("sdk/elixir/mix.exs", r'version: "[^"]+"', f'version: "{version}"', 1)
    if stable:
        # Install links name the latest stable release; a release candidate leaves them alone.
        sub("README.md", r"rita_sdk-\d+\.\d+\.\d+-py3", f"rita_sdk-{version}-py3")
        sub("sdk/python/README.md", r"download/v\d+\.\d+\.\d+/rita_sdk-\d+\.\d+\.\d+", f"download/v{version}/rita_sdk-{version}")
        sub("tools/package.sh", r"rita-\d+\.\d+\.\d+-x86_64", f"rita-{version}-x86_64")
    print(f"set {old} -> {version}")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "next":
        cmd_next(sys.argv[2])
    elif len(sys.argv) == 4 and sys.argv[1] == "next" and sys.argv[2] == "--sha":
        cmd_next(sys.argv[3])
    elif len(sys.argv) == 3 and sys.argv[1] == "set":
        cmd_set(sys.argv[2])
    else:
        sys.exit(__doc__)
