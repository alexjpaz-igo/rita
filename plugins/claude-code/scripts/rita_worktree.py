#!/usr/bin/env python3
"""Claude Code's WorktreeCreate / WorktreeRemove hooks, so EnterWorktree works from a workspace.

Claude Code makes a worktree only for the repository a session was launched in. A session started
in a workspace folder that is not a git repository (a scratch folder beside the repos it works on)
gets "Cannot create a worktree: not in a git repository", and EnterWorktree with a `path` to
another repository's worktree is refused or asks to move the permission root.

Opt in per workspace, never globally: `install DIR` writes the two hooks into
DIR/.claude/settings.local.json, and refuses when DIR is inside a git repository. A configured
WorktreeCreate hook replaces Claude Code's own worktree code for that session, so sessions launched
in a repository must not see it; project settings are read from the launch folder only, which keeps
the hook to sessions started in the workspace.

Within such a session:

* cwd not in a git repository: the name is `<repo>/<name>`, where `<repo>` is a repository found
  as `<dir>/<repo>` for the cwd or one of its ancestors (nearest first, up to the home folder), or
  under a folder in RITA_WORKTREE_ROOTS (colon separated). A longer prefix names a deeper folder:
  `org/repo/name`. The worktree is `<repo>/.claude/worktrees/<name>`: an existing one is resumed,
  a branch already checked out elsewhere returns that worktree, and otherwise one is made.
* cwd inside a git repository (an `isolation: worktree` agent of a session that already entered
  one): what Claude Code does itself. `<top>/.claude/worktrees/<name>` on branch `worktree-<name>`,
  from the remote's default branch (`worktree.baseRef` = "fresh", the default) or HEAD ("head");
  an existing worktree of that name is resumed.

Hook input is the hook JSON on stdin; the worktree's absolute path is the last line on stdout.
Errors go to stderr with exit 1, and nothing is made.

Run: rita_worktree.py create | remove | install DIR | uninstall DIR
"""
import json
import os
import pathlib
import re
import subprocess
import sys

SEGMENT = re.compile(r"^[A-Za-z0-9._-]+$")


class Refused(Exception):
    pass


def git(*args, cwd, check=True):
    proc = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True)
    if check and proc.returncode != 0:
        raise Refused(f"git {' '.join(args)} failed: {proc.stderr.strip() or proc.stdout.strip()}")
    return proc


def repo_top(path):
    """The main checkout's top folder for any folder inside a repository or its worktrees."""
    proc = git("rev-parse", "--path-format=absolute", "--git-common-dir", cwd=path, check=False)
    if proc.returncode != 0:
        return None
    common = pathlib.Path(proc.stdout.strip())
    if common.name == ".git":
        return common.parent
    # A bare repository, or a worktree of one: fall back to this checkout's own top folder.
    top = git("rev-parse", "--show-toplevel", cwd=path, check=False)
    return pathlib.Path(top.stdout.strip()) if top.returncode == 0 else None


def split_name(name):
    segments = name.split("/")
    if not name or any(not SEGMENT.match(s) or s in (".", "..") for s in segments):
        raise Refused(
            f"worktree name {name!r}: use letters, digits, '.', '_' and '-' in '/'-separated parts")
    return segments


def base_ref_setting(top):
    """`worktree.baseRef` from the user's and the repository's Claude Code settings; "fresh" if unset."""
    value = "fresh"
    for path in (pathlib.Path.home() / ".claude/settings.json",
                 top / ".claude/settings.json", top / ".claude/settings.local.json"):
        try:
            data = json.loads(path.read_text())
        except (OSError, ValueError):
            continue
        ref = (data.get("worktree") or {}).get("baseRef") if isinstance(data, dict) else None
        if ref in ("fresh", "head"):
            value = ref
    return value


def fresh_base(top):
    """origin's default branch, fetched; HEAD when there is no remote or the fetch fails."""
    if base_ref_setting(top) == "head":
        return "HEAD"
    remotes = git("remote", cwd=top, check=False).stdout.split()
    if "origin" not in remotes:
        return "HEAD"
    head = git("symbolic-ref", "--short", "refs/remotes/origin/HEAD", cwd=top, check=False)
    branch = head.stdout.strip().split("/", 1)[1] if head.returncode == 0 else None
    if branch is None:
        for candidate in ("main", "master"):
            if git("rev-parse", "--verify", "--quiet", f"refs/remotes/origin/{candidate}",
                   cwd=top, check=False).returncode == 0:
                branch = candidate
                break
    if branch is None:
        return "HEAD"
    git("fetch", "--quiet", "origin", branch, cwd=top, check=False)
    return f"origin/{branch}"


def worktrees(top):
    """{path: branch-or-None} for every worktree git lists."""
    out, path = {}, None
    for line in git("worktree", "list", "--porcelain", cwd=top).stdout.splitlines():
        if line.startswith("worktree "):
            path = line[len("worktree "):]
            out[path] = None
        elif line.startswith("branch ") and path is not None:
            out[path] = line[len("branch refs/heads/"):]
    return out


def has_branch(top, branch):
    return git("rev-parse", "--verify", "--quiet", f"refs/heads/{branch}",
               cwd=top, check=False).returncode == 0


def make(top, name, reuse_branch):
    """Resume or make `<top>/.claude/worktrees/<name>`; return its path."""
    path = top / ".claude" / "worktrees" / name
    listed = worktrees(top)
    if path.exists():
        if str(path) in listed or str(path.resolve()) in listed:
            return path
        raise Refused(f"{path} exists but git does not list it as a worktree of {top}; "
                      "move it aside or pick another name")
    if reuse_branch:
        for wt_path, branch in listed.items():
            if branch == name:
                return pathlib.Path(wt_path)
    branch = name if reuse_branch and has_branch(top, name) else f"worktree-{name.replace('/', '-')}"
    path.parent.mkdir(parents=True, exist_ok=True)
    if has_branch(top, branch):
        git("worktree", "add", str(path), branch, cwd=top)
    else:
        git("worktree", "add", "-b", branch, str(path), fresh_base(top), cwd=top)
    return path


def search_dirs(cwd):
    home = pathlib.Path.home().resolve()
    dirs, here = [], cwd.resolve()
    while True:
        dirs.append(here)
        if here == home or here.parent == here:
            break
        here = here.parent
    for root in os.environ.get("RITA_WORKTREE_ROOTS", "").split(":"):
        if root:
            dirs.append(pathlib.Path(root).expanduser().resolve())
    return dirs


def resolve_workspace_name(cwd, segments):
    """(repository top, worktree name) for `<repo...>/<name>` seen from a non-git folder."""
    if len(segments) < 2:
        raise Refused(
            f"{cwd} is not in a git repository, so name the repository: EnterWorktree with name "
            f"'<repo>/{segments[0]}' (a repository at <repo> beside this folder or one of its "
            "parents, or under RITA_WORKTREE_ROOTS)")
    for base in search_dirs(cwd):
        for cut in range(len(segments) - 1, 0, -1):
            candidate = base.joinpath(*segments[:cut])
            if (candidate / ".git").exists():
                top = repo_top(candidate)
                if top is not None:
                    return top, "/".join(segments[cut:])
    looked = ", ".join(str(d) for d in search_dirs(cwd))
    raise Refused(f"no git repository {'/'.join(segments[:-1])!r} under {looked}")


def create(event):
    cwd = pathlib.Path(event.get("cwd") or os.getcwd())
    segments = split_name(event.get("name") or "")
    top = repo_top(cwd)
    if top is not None:
        return make(top, "/".join(segments), reuse_branch=False)
    repo, name = resolve_workspace_name(cwd, segments)
    return make(repo, name, reuse_branch=True)


def remove(event):
    path = event.get("worktree_path") or event.get("path")
    if not path or not pathlib.Path(path).is_dir():
        return None
    path = pathlib.Path(path)
    top = repo_top(path)
    if top is None:
        raise Refused(f"{path} is not a git worktree; left in place")
    branch = git("branch", "--show-current", cwd=path, check=False).stdout.strip()
    git("worktree", "remove", str(path), cwd=top)  # no --force: a dirty worktree stays
    if branch.startswith("worktree-"):
        git("branch", "-d", branch, cwd=top, check=False)  # only when merged
    return path


# The hook command finds this script through the `rita` on PATH, so it survives `rita update`.
HOOK_COMMAND = ('sh -c \'exec python3 "$(dirname "$(readlink -f "$(command -v rita)")")/../share/rita/'
                'plugins/claude-code/scripts/rita_worktree.py" {mode}\'')
EVENTS = {"WorktreeCreate": ("create", 120), "WorktreeRemove": ("remove", 60)}
MARK = "rita_worktree.py"


def settings_file(directory):
    directory = pathlib.Path(directory).expanduser().resolve()
    if not directory.is_dir():
        raise Refused(f"{directory} is not a folder")
    return directory, directory / ".claude" / "settings.local.json"


def read_settings(path):
    if not path.exists():
        return {}
    try:
        data = json.loads(path.read_text())
    except ValueError as err:
        raise Refused(f"{path} is not valid JSON ({err}); fix it first")
    if not isinstance(data, dict):
        raise Refused(f"{path} does not hold a JSON object")
    return data


def without_ours(groups):
    """The event's hook groups with this script's entries taken out."""
    kept = []
    for group in groups or []:
        hooks = [h for h in group.get("hooks", []) if MARK not in str(h.get("command", ""))]
        if hooks:
            kept.append({**group, "hooks": hooks})
    return kept


def install(directory):
    directory, path = settings_file(directory)
    if repo_top(directory) is not None:
        raise Refused(f"{directory} is inside a git repository; the hooks would replace Claude Code's "
                      "own worktrees there. Install them only in a workspace folder that is not a repo")
    data = read_settings(path)
    hooks = data.setdefault("hooks", {})
    for event, (mode, timeout) in EVENTS.items():
        others = without_ours(hooks.get(event))
        if others:
            raise Refused(f"{path} already has another {event} hook; Claude Code runs one, so merge by hand")
        hooks[event] = [{"hooks": [{"type": "command", "command": HOOK_COMMAND.format(mode=mode),
                                    "timeout": timeout}]}]
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2) + "\n")
    return path


def uninstall(directory):
    _, path = settings_file(directory)
    data = read_settings(path)
    hooks = data.get("hooks") or {}
    for event in EVENTS:
        if event in hooks:
            kept = without_ours(hooks[event])
            if kept:
                hooks[event] = kept
            else:
                del hooks[event]
    if "hooks" in data and not hooks:
        del data["hooks"]
    if path.exists():
        path.write_text(json.dumps(data, indent=2) + "\n")
    return path


def main(argv):
    mode = argv[1] if len(argv) > 1 else None
    if not ((mode in ("create", "remove") and len(argv) == 2)
            or (mode in ("install", "uninstall") and len(argv) == 3)):
        print(__doc__.strip().splitlines()[-1], file=sys.stderr)
        return 2
    try:
        if mode in ("install", "uninstall"):
            path = (install if mode == "install" else uninstall)(argv[2])
            print(f"rita worktree: {mode}ed the WorktreeCreate/WorktreeRemove hooks in {path}")
            return 0
        try:
            event = json.load(sys.stdin)
        except ValueError:
            event = {}
        result = create(event) if mode == "create" else remove(event)
    except Refused as err:
        print(f"rita worktree: {err}", file=sys.stderr)
        return 1
    if result is not None and mode == "create":
        print(result.resolve())
    return 0

if __name__ == "__main__":
    sys.exit(main(sys.argv))
