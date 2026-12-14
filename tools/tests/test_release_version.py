"""tools/release_version.py: the bump each merged pull request asks for, and the version it plans."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release_version import level_of, plan  # noqa: E402


def pr(n, title, labels=(), body=""):
    return n, title, list(labels), body


class Levels(unittest.TestCase):
    def test_labels_win(self):
        self.assertEqual(level_of("Fix a typo", ["release:minor"]), ("minor", False))
        self.assertEqual(level_of("Add a command", ["release:none"]), ("none", False))
        self.assertEqual(level_of("Fix a typo", ["release:patch", "release:rc"]), ("patch", True))

    def test_title_markers(self):
        self.assertEqual(level_of("Rework the store [major]"), ("major", False))
        self.assertEqual(level_of("Docs only [no release]"), ("none", False))
        self.assertEqual(level_of("Try the new router [minor] [rc]"), ("minor", True))
        self.assertEqual(level_of("Try it [rc]"), ("patch", True))

    def test_conventional_prefixes(self):
        self.assertEqual(level_of("feat(cli): rita init"), ("minor", False))
        self.assertEqual(level_of("fix: reset keeps the plugin"), ("patch", False))
        self.assertEqual(level_of("feat!: drop the v0 hook format"), ("major", False))
        self.assertEqual(level_of("refactor: store", body="BREAKING CHANGE: new schema"), ("major", False))

    def test_plain_titles(self):
        self.assertEqual(level_of("Add the live-e2e label"), ("minor", False))
        self.assertEqual(level_of("Approve chat asks by reply"), ("patch", False))
        self.assertEqual(level_of("rita init: check the install"), ("minor", False))
        self.assertEqual(level_of("claude-code clean/reset leave an empty plugin"), ("patch", False))


class Plans(unittest.TestCase):
    TAGS = ["beta", "v0.2.0", "v0.3.0", "v0.4.0"]

    def test_the_highest_level_of_a_stack_wins(self):
        p = plan(self.TAGS, "0.4.0", [pr(10, "fix: a"), pr(11, "Add b"), pr(12, "c")])
        self.assertEqual((p["version"], p["tag"], p["level"], p["prerelease"]), ("0.5.0", "v0.5.0", "minor", "false"))
        self.assertEqual(p["prs"], "10,11,12")

    def test_patch_and_none(self):
        self.assertEqual(plan(self.TAGS, "0.4.0", [pr(1, "Tidy the guide")])["version"], "0.4.1")
        self.assertEqual(plan(self.TAGS, "0.4.0", [pr(1, "x [no release]")])["version"], "")
        self.assertEqual(plan(self.TAGS, "0.4.0", [])["version"], "", "nothing merged: beta only")

    def test_major_before_one_is_minor(self):
        self.assertEqual(plan(self.TAGS, "0.4.0", [pr(1, "x [major]")])["version"], "0.5.0")
        self.assertEqual(plan(["v1.2.3"], "1.2.3", [pr(1, "x [major]")])["version"], "2.0.0")

    def test_rc_suffix_counts_up_then_the_plain_release(self):
        first = plan(self.TAGS, "0.4.0", [pr(1, "Add x [rc]")])
        self.assertEqual((first["version"], first["prerelease"]), ("0.5.0-rc.1", "true"))
        second = plan(self.TAGS + ["v0.5.0-rc.1"], "0.4.0", [pr(1, "Add x [rc]"), pr(2, "fix: y [rc]")])
        self.assertEqual(second["version"], "0.5.0-rc.2")
        final = plan(self.TAGS + ["v0.5.0-rc.1", "v0.5.0-rc.2"], "0.4.0", [pr(1, "Add x"), pr(3, "fix: z")])
        self.assertEqual((final["version"], final["prerelease"]), ("0.5.0", "false"))

    def test_a_version_set_by_hand_is_used(self):
        p = plan(self.TAGS, "1.0.0", [pr(1, "fix: x")])
        self.assertEqual((p["version"], p["level"]), ("1.0.0", "manual"))
        self.assertEqual(plan(self.TAGS, "0.3.0", [pr(1, "fix: x")])["version"], "0.4.1", "an older Cargo.toml is ignored")


if __name__ == "__main__":
    unittest.main()
