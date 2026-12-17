"""The WorktreeCreate / WorktreeRemove hook script against real git repositories in a temp folder.

Run: python3 -m unittest discover -s plugins/claude-code/tests  (or `rita test claude-code`).
"""
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
SCRIPT = HERE.parent / "scripts/rita_worktree.py"


def sh(*args, cwd):
    return subprocess.run(args, cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


class WorktreeHook(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = pathlib.Path(self.tmp.name).resolve()
        self.home = root / "home"
        self.env = {**os.environ, "HOME": str(self.home), "GIT_CONFIG_GLOBAL": os.devnull,
                    "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
                    "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"}
        self.env.pop("RITA_WORKTREE_ROOTS", None)
        # origin (bare) -> clone at home/dev/org/app; a workspace at home/dev/org/work/scratch.
        self.origin = root / "origin.git"
        sh("git", "init", "-q", "--bare", "-b", "main", str(self.origin), cwd=root)
        seed = root / "seed"
        sh("git", "init", "-q", "-b", "main", str(seed), cwd=root)
        sh("git", "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-q", "--allow-empty", "-m", "one", cwd=seed)
        sh("git", "push", "-q", str(self.origin), "main", cwd=seed)
        self.repo = self.home / "dev/org/app"
        self.repo.parent.mkdir(parents=True)
        sh("git", "clone", "-q", str(self.origin), str(self.repo), cwd=root)
        # origin moves on after the clone: a fresh worktree must start from the fetched tip.
        sh("git", "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-q", "--allow-empty", "-m", "two", cwd=seed)
        sh("git", "push", "-q", str(self.origin), "main", cwd=seed)
        self.tip = sh("git", "rev-parse", "HEAD", cwd=seed)
        self.workspace = self.home / "dev/org/work/scratch"
        self.workspace.mkdir(parents=True)

    def tearDown(self):
        self.tmp.cleanup()

    def run_hook(self, mode, event, env=None):
        return subprocess.run([sys.executable, str(SCRIPT), mode], input=json.dumps(event),
                              capture_output=True, text=True, env={**self.env, **(env or {})})

    def create(self, cwd, name, **kw):
        return self.run_hook("create", {"hook_event_name": "WorktreeCreate", "cwd": str(cwd), "name": name}, **kw)

    def test_in_a_repository_it_matches_claude_codes_own_layout(self):
        proc = self.create(self.repo, "feature")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        path = pathlib.Path(proc.stdout.strip().splitlines()[-1])
        self.assertEqual(path, self.repo / ".claude/worktrees/feature")
        self.assertEqual(sh("git", "branch", "--show-current", cwd=path), "worktree-feature")
        self.assertEqual(sh("git", "rev-parse", "HEAD", cwd=path), self.tip, "fresh base = fetched origin/main")
        again = self.create(self.repo, "feature")
        self.assertEqual(again.stdout.strip(), str(path), "an existing worktree is resumed")

    def test_from_a_worktree_it_uses_the_main_checkout(self):
        first = pathlib.Path(self.create(self.repo, "one").stdout.strip())
        proc = self.create(first, "two")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout.strip(), str(self.repo / ".claude/worktrees/two"))

    def test_base_ref_head(self):
        (self.repo / ".claude").mkdir()
        (self.repo / ".claude/settings.json").write_text(json.dumps({"worktree": {"baseRef": "head"}}))
        path = pathlib.Path(self.create(self.repo, "local").stdout.strip())
        self.assertEqual(sh("git", "rev-parse", "HEAD", cwd=path), sh("git", "rev-parse", "HEAD", cwd=self.repo))

    def test_workspace_names_the_repository(self):
        proc = self.create(self.workspace, "app/sla-ntfy")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        path = pathlib.Path(proc.stdout.strip())
        self.assertEqual(path, self.repo / ".claude/worktrees/sla-ntfy")
        self.assertEqual(sh("git", "branch", "--show-current", cwd=path), "worktree-sla-ntfy")

    def test_workspace_resumes_an_existing_worktree(self):
        made = pathlib.Path(self.create(self.repo, "sla-ntfy").stdout.strip())
        (made / "work.txt").write_text("in progress")
        proc = self.create(self.workspace, "app/sla-ntfy")
        self.assertEqual(proc.stdout.strip(), str(made))
        self.assertTrue((made / "work.txt").exists())

    def test_workspace_reuses_a_checked_out_branch(self):
        other = self.repo.parent / "elsewhere"
        sh("git", "worktree", "add", "-q", "-b", "fix-it", str(other), cwd=self.repo)
        proc = self.create(self.workspace, "app/fix-it")
        self.assertEqual(proc.stdout.strip(), str(other))

    def test_workspace_checks_out_an_existing_branch(self):
        sh("git", "branch", "topic", cwd=self.repo)
        path = pathlib.Path(self.create(self.workspace, "app/topic").stdout.strip())
        self.assertEqual(sh("git", "branch", "--show-current", cwd=path), "topic")

    def test_workspace_longer_prefix_and_roots(self):
        nested = self.create(self.workspace, "org/app/deep")
        self.assertEqual(nested.returncode, 0, nested.stderr)
        self.assertEqual(nested.stdout.strip(), str(self.repo / ".claude/worktrees/deep"))
        elsewhere = self.home / "elsewhere"
        elsewhere.mkdir()
        refused = self.create(elsewhere, "app/x")
        self.assertEqual(refused.returncode, 1)
        found = self.create(elsewhere, "app/x", env={"RITA_WORKTREE_ROOTS": str(self.home / "dev/org")})
        self.assertEqual(found.returncode, 0, found.stderr)

    def test_workspace_without_a_repository_says_how(self):
        proc = self.create(self.workspace, "lonely")
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(proc.stdout, "")
        self.assertIn("'<repo>/lonely'", proc.stderr)

    def test_bad_names_are_refused(self):
        for name in ("", "../escape", "app/../x", "a b"):
            proc = self.create(self.workspace, name)
            self.assertEqual(proc.returncode, 1, name)
        self.assertFalse((self.home / "dev/org/escape").exists())

    def test_remove_keeps_dirty_work_and_drops_clean(self):
        clean = pathlib.Path(self.create(self.repo, "clean").stdout.strip())
        dirty = pathlib.Path(self.create(self.repo, "dirty").stdout.strip())
        (dirty / "wip.txt").write_text("unsaved")
        ok = self.run_hook("remove", {"hook_event_name": "WorktreeRemove", "worktree_path": str(clean)})
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertFalse(clean.exists())
        self.assertNotIn("worktree-clean", sh("git", "branch", cwd=self.repo), "merged branch deleted")
        kept = self.run_hook("remove", {"hook_event_name": "WorktreeRemove", "worktree_path": str(dirty)})
        self.assertEqual(kept.returncode, 1)
        self.assertTrue((dirty / "wip.txt").exists())


class Install(unittest.TestCase):
    """Opt-in per workspace: the hooks replace Claude Code's own worktrees wherever they apply."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.tmp.name).resolve()
        self.env = {**os.environ, "HOME": str(self.root / "home"), "GIT_CONFIG_GLOBAL": os.devnull}
        self.workspace = self.root / "home/work/scratch"
        self.workspace.mkdir(parents=True)

    def tearDown(self):
        self.tmp.cleanup()

    def run_script(self, *args, stdin="", env=None, cwd=None):
        return subprocess.run([sys.executable, str(SCRIPT), *args], input=stdin, capture_output=True,
                              text=True, env={**self.env, **(env or {})}, cwd=cwd)

    def settings(self):
        return json.loads((self.workspace / ".claude/settings.local.json").read_text())

    def test_the_plugin_never_ships_them(self):
        hooks = json.loads((HERE.parent / "hooks/hooks.json").read_text())["hooks"]
        self.assertNotIn("WorktreeCreate", hooks, "global: would replace Claude Code's worktrees in every repo")
        self.assertNotIn("WorktreeRemove", hooks)

    def test_install_refuses_a_repository(self):
        repo = self.root / "home/repo"
        sh("git", "init", "-q", str(repo), cwd=self.root)
        (repo / "sub").mkdir()
        proc = self.run_script("install", str(repo / "sub"))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("inside a git repository", proc.stderr)
        self.assertFalse((repo / "sub/.claude").exists())

    def test_install_keeps_other_settings_and_is_idempotent(self):
        (self.workspace / ".claude").mkdir()
        (self.workspace / ".claude/settings.local.json").write_text(json.dumps(
            {"permissions": {"allow": ["Bash(ls:*)"]}, "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}}))
        for _ in range(2):
            proc = self.run_script("install", str(self.workspace))
            self.assertEqual(proc.returncode, 0, proc.stderr)
        data = self.settings()
        self.assertEqual(data["permissions"], {"allow": ["Bash(ls:*)"]})
        self.assertIn("Stop", data["hooks"])
        self.assertEqual(len(data["hooks"]["WorktreeCreate"]), 1)
        self.assertIn("rita_worktree.py\" create", data["hooks"]["WorktreeCreate"][0]["hooks"][0]["command"])
        self.assertEqual(self.run_script("uninstall", str(self.workspace)).returncode, 0)
        data = self.settings()
        self.assertNotIn("WorktreeCreate", data["hooks"])
        self.assertNotIn("WorktreeRemove", data["hooks"])
        self.assertIn("Stop", data["hooks"])

    def test_install_will_not_clobber_another_hook(self):
        (self.workspace / ".claude").mkdir()
        other = {"hooks": {"WorktreeCreate": [{"hooks": [{"type": "command", "command": "jj-worktree"}]}]}}
        (self.workspace / ".claude/settings.local.json").write_text(json.dumps(other))
        proc = self.run_script("install", str(self.workspace))
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(self.settings(), other)

    def test_installed_command_finds_the_script_through_rita(self):
        """Lay out an install like `rita update` does, put its bin on PATH, and run the hook command."""
        opt = self.root / "opt/rita-x"
        scripts = opt / "share/rita/plugins/claude-code/scripts"
        scripts.mkdir(parents=True)
        shutil.copy(SCRIPT, scripts / SCRIPT.name)
        (opt / "bin").mkdir()
        (opt / "bin/rita").write_text("#!/bin/sh\n")
        (opt / "bin/rita").chmod(0o755)
        link = self.root / "bin"
        link.mkdir()
        (link / "rita").symlink_to(opt / "bin/rita")
        self.assertEqual(self.run_script("install", str(self.workspace)).returncode, 0)
        command = self.settings()["hooks"]["WorktreeCreate"][0]["hooks"][0]["command"]
        proc = subprocess.run(["sh", "-c", command], input=json.dumps({"cwd": str(self.workspace), "name": "solo"}),
                              capture_output=True, text=True,
                              env={**self.env, "PATH": f"{link}:{os.environ['PATH']}"})
        self.assertEqual(proc.returncode, 1)
        self.assertIn("rita worktree: ", proc.stderr, "the installed copy ran and answered")
        self.assertIn("'<repo>/solo'", proc.stderr)


if __name__ == "__main__":
    unittest.main()
