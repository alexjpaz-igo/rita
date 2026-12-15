"""Unit tests for the Python SDK. Run: python3 -m unittest discover -s sdk/python/tests"""
import io
import json
import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[3]
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent.parent))
import rita_sdk as rita  # noqa: E402


def bash(command):
    return {"tool_name": "Bash", "tool_input": {"command": command}}


class SdkTest(unittest.TestCase):
    def setUp(self):
        rita._handlers.clear()
        rita._actions.clear()

        @rita.on("pre-tool")
        def guard(event):
            if event.command == "boom":
                raise RuntimeError("seeded")
            word = rita.api.config("word") or "zebra"
            if word in event.command:
                return rita.deny("no", rule="r", fix="f", grant="g")

        @rita.on("prompt")
        def router(event):
            return rita.route("fast", kind="build", reason="short", confidence=0.5, layer="rule", alternatives=["deep"])

        @rita.action("status")
        def status(args):
            if args.get("target") == "nowhere":
                raise rita.ActionError("unknown_target", "no such target")
            return {"ok": True}

    def test_simulate_calls_handlers_as_functions(self):
        self.assertEqual(rita.simulate("pre_tool", bash("ls")), {})
        self.assertEqual(rita.simulate("pre_tool", bash("a zebra")), {"decision": "deny", "reason": "no", "rule": "r", "grant": "g", "fix": "f"})
        self.assertEqual(rita.simulate("pre_tool", bash("a llama"), config={"word": "llama"})["decision"], "deny")
        self.assertEqual(rita.simulate("prompt", {"prompt": "x"})["route"], {
            "v": 1, "route": "fast", "kind": "build", "reason": "short", "layer": "rule", "confidence": 0.5, "alternatives": ["deep"]})
        self.assertEqual(rita.simulate("post_tool", {}), {})

    def test_view_helpers_build_valid_views(self):
        sys.path.insert(0, str(ROOT / "proto/conformance"))
        import run as conformance  # noqa: E402
        v = rita.view
        page = v.page("Sessions", [
            v.notice("2 sessions"), v.heading("Now", level=3), v.text("plain"), v.code("$ ls"),
            v.kv({"State": v.status("running", "ok"), "Docs": v.cell_link("docs", "https://docs.example")}),
            v.table(["Name", "State"], [["a", v.status("idle")],
                                        v.row(["b", "c"], [v.action("Restart", "restart", {"id": "1a2b"}, style="stop")])],
                    empty="none"),
            v.list(["x", v.status("warn", "warn")]),
            v.form("spawn", [v.field("name", required=True, label="Name"), v.field("on", "toggle", value=True),
                             v.field("mode", "select", options=["a", {"value": "b", "label": "Bee"}])], submit="Start"),
            v.button("Stop", "stop", {"id": 7}), v.link("Tracker", "https://tracker.example"),
        ], refresh_s=15)
        self.assertEqual(conformance.check(page, "view.schema.json"), [])
        self.assertEqual(conformance.check(v.redirect("/x/app/sessions", notice="ok"), "view.schema.json"), [])
        # Seeded red: the schema refuses what the console would not render.
        self.assertNotEqual(conformance.check(v.page("x", [v.link("x", "javascript:alert(1)")]), "view.schema.json"), [])
        self.assertNotEqual(conformance.check(v.redirect("https://evil.example"), "view.schema.json"), [])

    def test_simulate_invoke(self):
        self.assertEqual(rita.simulate_invoke("status", {}), {"result": {"ok": True}})
        self.assertEqual(rita.simulate_invoke("status", {"target": "nowhere"})["error"]["code"], "unknown_target")
        self.assertEqual(rita.simulate_invoke("missing")["error"]["code"], "unknown_action")

    def test_unknown_event_is_refused_at_registration(self):
        with self.assertRaises(ValueError):
            rita.on("keypress")

    def serve(self, lines):
        stdin = io.StringIO("".join(json.dumps(x) + "\n" if not isinstance(x, str) else x + "\n" for x in lines))
        stdout = io.StringIO()
        rita.run(stdin, stdout)
        return [json.loads(x) for x in stdout.getvalue().splitlines()]

    def test_run_speaks_the_wire_protocol_with_api_calls(self):
        out = self.serve([
            {"v": 1, "id": "1", "event": "pre_tool", "input": bash("a llama")},
            {"api_reply": "a1", "ok": True, "value": "llama"},
            {"v": 1, "id": "2", "invoke": "status", "args": {}},
        ])
        self.assertEqual(out[0], {"api": "config.get", "id": "a1", "args": {"key": "word"}})
        self.assertEqual(out[1]["decision"], "deny")
        self.assertEqual(out[1]["id"], "1")
        self.assertEqual(out[2], {"result": {"ok": True}, "id": "2"})

    def test_errors_are_replies_not_crashes(self):
        import contextlib
        with contextlib.redirect_stderr(io.StringIO()):
            out = self.serve([
                "not json",
                {"v": 2, "id": "2", "event": "prompt"},
                {"v": 1, "id": "3", "event": "pre_tool", "input": bash("boom")},
                {"v": 1, "id": "4", "event": "session_end"},
            ])
        self.assertEqual([o.get("error", {}).get("code") for o in out], ["bad_request", "unsupported_version", "handler_error", None])
        self.assertEqual(out[3], {"id": "4"})


if __name__ == "__main__":
    unittest.main()
