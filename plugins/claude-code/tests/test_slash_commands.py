"""The slash commands' script against a fake `rita`: golden output, the FAKE MODEL label, the
receipt path, and that nothing ever calls `rita grant`.

Run: python3 -m unittest discover -s plugins/claude-code/tests  (or `rita test claude-code`).
Set UPDATE_GOLDEN=1 to rewrite the golden files after an intended change.
"""
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
PLUGIN = HERE.parent
SCRIPT = PLUGIN / "scripts/rita_cc.py"
GOLDEN = HERE / "golden"

SNAPSHOT = {
    "daemon": {"up": True, "pid": 4242},
    "profile": {"name": "e2e", "chain": ["minimal", "e2e"], "switches": {"gitguard": "enforce", "permission-floor": "enforce"}},
    "error": None,
    "plugins": [
        {"name": "permission-floor", "switch": "enforce", "required": True, "state": "builtin"},
        {"name": "gitguard", "switch": "enforce", "required": True, "state": "builtin"},
    ],
    "off": ["review"],
    "alerts": [],
    "grants": {
        "pending": [{"id": "g-7f3a", "name": "publish", "rule": "no-publish", "session": "s-1",
                     "reason": "Publishing a package is visible to everyone and hard to take back.",
                     "requested_ms": 1765540800000}],
        "active": 1,
    },
    "spend": {"today_usd": 1.25, "budget_usd_per_day": 5.0},
    "denies": [{"seq": 9, "ts_ms": 1765540700000, "session": "s-1", "event": "pre_tool", "tool": "Bash",
                "rule": "no-rm-rf-scratch", "reason": "Recursive delete of the scratch tree."}],
    "approve": {"how": "operator only", "console": "http://127.0.0.1:7482"},
}


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="rita-cc-"))
        self.log = self.tmp / "argv.log"
        status = self.tmp / "status.json"
        status.write_text(json.dumps(SNAPSHOT))
        self.env = dict(os.environ, RITA_BIN=str(HERE / "fake_rita.py"), FAKE_RITA_LOG=str(self.log),
                        FAKE_RITA_STATUS=str(status), FAKE_RITA_INVOKE=str(HERE / "fixtures/review-fake-blocking.json"),
                        RITA_CC_RECEIPTS=str(self.tmp / "receipts"))
        self.env.pop("FAKE_RITA_FAIL", None)

    def tearDown(self):
        # No command may ever reach `rita grant`, approving or listing.
        calls = [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []
        self.assertFalse([c for c in calls if "grant" in c], calls)

    def run_script(self, *args, cwd=None, env=None):
        p = subprocess.run([sys.executable, str(SCRIPT), *args], capture_output=True, text=True,
                           env=env or self.env, cwd=cwd or self.tmp)
        return p.returncode, p.stdout

    def golden(self, name, text):
        path = GOLDEN / name
        if os.environ.get("UPDATE_GOLDEN"):
            path.write_text(text)
        self.assertEqual(text, path.read_text(), f"{name} changed; UPDATE_GOLDEN=1 if intended")


class Status(Base):
    def test_status_sections_match_golden(self):
        for what in ("all", "loaded", "grants", "spend"):
            code, out = self.run_script("status", what)
            self.assertEqual(code, 0, out)
            self.golden(f"status-{what}.md", out)

    def test_line(self):
        code, out = self.run_script("line")
        self.assertEqual(out, "rita: e2e | daemon up | 1 pending | $1.25/$5.00\n")

    def test_grants_name_the_operator_and_never_offer_to_approve(self):
        _, out = self.run_script("status", "grants")
        self.assertIn("g-7f3a", out)
        self.assertIn("`rita grant approve <id>`", out)
        self.assertIn("Claude cannot approve", out)

    def test_rita_down_or_missing_is_reported_not_raised(self):
        code, out = self.run_script("status", env=dict(self.env, FAKE_RITA_FAIL="1"))
        self.assertEqual(code, 1)
        self.assertIn("rita status is not available: rita: the store cannot be opened", out)
        code, out = self.run_script("line", env=dict(self.env, RITA_BIN=str(self.tmp / "no-such-rita")))
        self.assertEqual(out, "rita: not available\n")


class Review(Base):
    def repo(self, change=True):
        w = self.tmp / "work"
        w.mkdir()
        git = lambda *a: subprocess.run(["git", "-c", "user.email=t@example.invalid", "-c", "user.name=t", *a],
                                        cwd=w, check=True, capture_output=True)
        git("init", "-q")
        (w / "pay.py").write_text("total = 1\n")
        git("add", "-A")
        git("commit", "-qm", "base")
        if change:
            (w / "pay.py").write_text("total = 1\ndiscount = eval(x)\n")
        return w

    def test_fake_model_is_labelled_and_receipt_path_shown(self):
        w = self.repo()
        code, out = self.run_script("review", cwd=w)
        self.assertEqual(code, 0, out)
        self.assertTrue(out.startswith("> **FAKE MODEL.**"), out)
        m = re.search(r"Receipt: `([^`]+)`", out)
        self.assertTrue(m and pathlib.Path(m.group(1)).is_file(), out)
        receipt = json.loads(pathlib.Path(m.group(1)).read_text())
        self.assertEqual(receipt["body"]["reviewer"]["engine"], "fake")
        # The diff handed to the plugin is the working tree's, by path.
        call = [json.loads(line) for line in self.log.read_text().splitlines()][-1]
        self.assertEqual(call[:4], ["plugin", "invoke", "review", "run"])
        args = json.loads(call[call.index("--args") + 1])
        self.assertIn("+discount = eval(x)", pathlib.Path(args["diff_path"]).read_text())
        self.assertEqual(args["tier"], "quick")
        normalized = re.sub(r"`[^`]*receipt\.json`", "`<receipt>`", out)
        normalized = re.sub(r"working tree on [0-9a-f]{12}", "working tree on <head>", normalized)
        self.golden("review-fake.md", normalized)

    def test_red_a_real_engine_is_not_labelled_fake(self):
        reply = json.loads((HERE / "fixtures/review-fake-blocking.json").read_text())
        reply["result"]["receipt"]["body"]["reviewer"]["engine"] = "child"
        reply["result"]["summary"]["engine"] = "child"
        path = self.tmp / "child.json"
        path.write_text(json.dumps(reply))
        _, out = self.run_script("review", cwd=self.repo(), env=dict(self.env, FAKE_RITA_INVOKE=str(path)))
        self.assertNotIn("FAKE MODEL", out)
        self.assertIn("engine: child", out)

    def test_empty_diff_runs_nothing(self):
        code, out = self.run_script("review", cwd=self.repo(change=False))
        self.assertEqual(code, 0)
        self.assertIn("Nothing to review", out)
        self.assertFalse(self.log.exists() and "invoke" in self.log.read_text())

    def test_plugin_refusal_names_the_fix(self):
        path = self.tmp / "err.json"
        path.write_text(json.dumps({"ok": False, "error": {"code": "not_enabled", "message": "the plugin review is not enabled"}}))
        code, out = self.run_script("review", cwd=self.repo(), env=dict(self.env, FAKE_RITA_INVOKE=str(path)))
        self.assertEqual(code, 1)
        self.assertIn("The review did not run: the plugin review is not enabled", out)


class Restart(Base):
    """`/rita:restart`: passes only ids, --all and --delay to `rita claude-code restart`."""

    def calls(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []

    def test_default_is_this_session(self):
        code, out = self.run_script("restart")
        self.assertEqual(code, 0, out)
        self.assertIn("this session", out)
        self.assertEqual(self.calls(), [["claude-code", "restart", "--delay", "15"]])

    def test_all_and_ids(self):
        self.run_script("restart", "all")
        self.run_script("restart", "--all", "--delay", "30")
        self.run_script("restart", "a9099620", "1df3252c")
        self.assertEqual(self.calls(), [["claude-code", "restart", "--all", "--delay", "15"],
                                        ["claude-code", "restart", "--all", "--delay", "30"],
                                        ["claude-code", "restart", "a9099620", "1df3252c", "--delay", "15"]])

    def test_red_a_bad_id_never_reaches_rita(self):
        code, out = self.run_script("restart", "x;rm")
        self.assertEqual(code, 2)
        self.assertIn("Not restarted", out)
        self.assertEqual(self.calls(), [])

    def test_rita_refusing_is_shown(self):
        code, out = self.run_script("restart", "deadbeef")
        self.assertEqual(code, 1)
        self.assertIn("Not restarted: rita claude-code restart: no background session deadbeef", out)


class Files(unittest.TestCase):
    """What ships: every command calls a subcommand that exists, and nothing can approve."""

    def test_commands_call_the_script_read_only(self):
        commands = sorted((PLUGIN / "commands").glob("*.md"))
        self.assertEqual([c.stem for c in commands], ["grants", "restart", "review", "spend", "status"])
        for c in commands:
            text = c.read_text()
            self.assertIn("${CLAUDE_PLUGIN_ROOT}/scripts/rita_cc.py", text, c)
            self.assertIn("disable-model-invocation: true", text, c)
            allowed = re.search(r"^allowed-tools: (.*)$", text, re.M).group(1)
            self.assertNotIn("rita grant", allowed, c)
            self.assertNotRegex(allowed, r"Bash\(\*|Bash\)$|Bash$", c)

    def test_no_shipped_file_runs_a_grant_write(self):
        pattern = re.compile(r"run_rita\([^)]*grant|\[\s*'rita',\s*'grant'|\"rita\",\s*\"grant\"")
        for f in [*PLUGIN.glob("scripts/*.py"), *PLUGIN.glob("mods/*/hooks/*.ts*")]:
            self.assertIsNone(pattern.search(f.read_text()), f)

    def test_red_the_grant_check_sees_a_grant_call(self):
        pattern = re.compile(r"run_rita\([^)]*grant")
        self.assertIsNotNone(pattern.search('run_rita("grant", "approve", gid)'))


@unittest.skipUnless(shutil.which("claude"), "the claude CLI is not installed; the mod's own tests need it")
class Mod(unittest.TestCase):
    """The status-line and panel mod, through Claude Code's own test kit (`claude plugin test`)."""

    def test_mod_validates_and_its_tests_pass(self):
        mod = PLUGIN / "mods/rita-status"
        for args in (["plugin", "validate", str(mod)], ["plugin", "test", str(mod)]):
            p = subprocess.run(["claude", *args], capture_output=True, text=True, timeout=300)
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn(" 0 fail", p.stdout + p.stderr)


if __name__ == "__main__":
    unittest.main()
