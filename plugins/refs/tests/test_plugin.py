"""Tests for refs. Run with `rita test refs`."""
import importlib.util
import json
import pathlib
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("refs_main", HERE / "main.py")
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)

INDEX = HERE / "fixtures/index.json"


def search(query, response):
    return {"tool_name": "ToolSearch", "tool_input": {"query": query}, "tool_response": response}


class RefsTest(unittest.TestCase):
    def setUp(self):
        m._told.clear()
        self.tmp = tempfile.TemporaryDirectory()
        self.state = self.tmp.name

    def tearDown(self):
        self.tmp.cleanup()

    def misses(self):
        p = pathlib.Path(self.state) / "misses.jsonl"
        return [json.loads(line)["tool"] for line in p.read_text().splitlines()] if p.exists() else []

    def test_seeded_red_a_cited_miss_names_the_rule_once_per_session(self):
        ev = search("select:mcp__plugin_igo_igo-sentry__sentry_list_issues", m.NO_MATCH)
        text = m.handle(ev, "s1", self.state, str(INDEX))
        self.assertIn("igo-observability/rules/igo-observability.md:12", text)
        self.assertIn("/checkout/skills/igo-observability", text)
        self.assertIn("rita refs check igo-observability", text)
        self.assertIsNone(m.handle(ev, "s1", self.state, str(INDEX)), "told once per session and name")
        self.assertIsNotNone(m.handle(ev, "s2", self.state, str(INDEX)))
        self.assertEqual(self.misses(), ["mcp__plugin_igo_igo-sentry__sentry_list_issues"] * 3)

    def test_a_found_tool_is_no_miss(self):
        ev = search("select:mcp__sentry__search_issues", '{"name": "mcp__sentry__search_issues"}')
        self.assertIsNone(m.handle(ev, "s", self.state, str(INDEX)))
        self.assertEqual(self.misses(), [])

    def test_a_partial_select_misses_only_the_absent_name(self):
        ev = search("select:mcp__sentry__search_issues,mcp__sentry__sentry_list_issues", '{"name": "mcp__sentry__search_issues"}')
        self.assertEqual(m.missing_names(ev["tool_name"], ev["tool_input"], ev["tool_response"]), ["mcp__sentry__sentry_list_issues"])

    def test_an_uncited_miss_is_recorded_but_silent(self):
        ev = search("select:mcp__nobody__cites_this", m.NO_MATCH)
        self.assertIsNone(m.handle(ev, "s", self.state, str(INDEX)))
        self.assertEqual(self.misses(), ["mcp__nobody__cites_this"])

    def test_a_server_pattern_alone_does_not_blame_the_rule(self):
        # The rule says "use the sentry server"; a wrong guess at one of its tools is not the rule's fault.
        self.assertEqual(m.citations(json.loads(INDEX.read_text()), "mcp__sentry__made_up"), [])

    def test_no_such_tool_error_and_keyword_search(self):
        self.assertEqual(m.missing_names("Agent", {}, {"error": "No such tool available: mcp__x__y"}), ["mcp__x__y"])
        self.assertEqual(m.missing_names("ToolSearch", {"query": "sentry issues"}, m.NO_MATCH), [], "a keyword search names no tool")

    def test_no_index_is_harmless(self):
        ev = search("select:mcp__plugin_igo_igo-sentry__sentry_list_issues", m.NO_MATCH)
        self.assertIsNone(m.handle(ev, "s", self.state, str(pathlib.Path(self.state) / "absent.json")))


if __name__ == "__main__":
    unittest.main()
