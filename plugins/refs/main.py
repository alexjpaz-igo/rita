#!/usr/bin/env python3
"""refs: when a session looks a tool up and it does not exist, say which loaded rule names it.

`rita claude-code sync` (or `rita refs index`) writes `<state>/index.json`: every tool name or
pattern the profile's rules, skills and agents cite, and the files that cite it. On `post_tool`
this plugin reads the call for a miss:

- `ToolSearch` with `select:a,b` where a name is not in the answer, or the answer is
  "No matching deferred tools found";
- any tool answer that says "No such tool available: <name>".

Each miss is appended to `<state>/misses.jsonl` (`rita refs check` reads it: a cited tool that
was missed and not called since is broken). When a rule cites the missed name, the agent gets one
line of context, once per session and name, naming the file and the fix.
"""
import json
import os
import re
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import rita_sdk as rita  # noqa: E402

NO_MATCH = "No matching deferred tools found"
NO_SUCH = re.compile(r"No such tool available:\s*`?([A-Za-z0-9_\-]+)")
_told = set()


def text_of(response):
    return response if isinstance(response, str) else json.dumps(response)


def missing_names(tool_name, tool_input, response):
    """The tool names this call looked for and did not find."""
    text = text_of(response)
    out = [m.group(1) for m in NO_SUCH.finditer(text)]
    query = str((tool_input or {}).get("query", "")) if tool_name == "ToolSearch" else ""
    if query.startswith("select:"):
        names = [n.strip() for n in query[len("select:"):].split(",") if n.strip()]
        if NO_MATCH in text:
            out.extend(names)
        else:
            out.extend(n for n in names if f'"{n}"' not in text and f"'{n}'" not in text)
    return list(dict.fromkeys(out))


def overlaps(a, b):
    """Two names, either may end in `*`, that can name the same tool (as `rita refs` reads them)."""
    pa, pb = a.endswith("*"), b.endswith("*")
    if pa and pb:
        return a[:-1].startswith(b[:-1]) or b[:-1].startswith(a[:-1])
    if pa:
        return b.startswith(a[:-1])
    if pb:
        return a.startswith(b[:-1])
    return a == b


def citations(index, name):
    """Files that cite `name` exactly, or by a pattern that is more than a server prefix."""
    out = []
    for cited, where in (index.get("tools") or {}).items():
        # `mcp__x__*` in a rule says "this server", not "this tool": a missed tool of a server the
        # rule names by pattern is still that rule's problem only when the rule names it exactly.
        if cited == name or (not cited.endswith("*") and overlaps(cited, name)):
            out.extend(where)
    return sorted(set(out))


def load_index(path):
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def record(state, name):
    if not state:
        return
    os.makedirs(state, exist_ok=True)
    with open(os.path.join(state, "misses.jsonl"), "a", encoding="utf-8") as f:
        f.write(json.dumps({"tool": name, "ts_ms": int(time.time() * 1000)}) + "\n")


def advice(name, where, plugins):
    plugin = where[0].split("/", 1)[0]
    home = plugins.get(plugin, "")
    files = ", ".join(where[:3]) + (f" and {len(where) - 3} more" if len(where) > 3 else "")
    return (
        f"rita refs: the tool `{name}` does not exist in this session, but {files} {'names' if len(where) == 1 else 'name'} it, "
        f"so {'that file is' if len(where) == 1 else 'those files are'} stale. "
        f"Finish the task with a tool that does exist (search ToolSearch by keyword), then fix the rule where it lives"
        f"{f' ({home})' if home else ''} as a draft pull request, and confirm with `rita refs check {plugin}`."
    )


def handle(event_input, session, state, index_path):
    names = missing_names(event_input.get("tool_name") or "", event_input.get("tool_input"), event_input.get("tool_response"))
    if not names:
        return None
    index = load_index(index_path) if index_path else {}
    lines = []
    for name in names:
        record(state, name)
        where = citations(index, name)
        if where and (session, name) not in _told:
            _told.add((session, name))
            lines.append(advice(name, where, index.get("plugins") or {}))
    return "\n".join(lines) or None


def _paths():
    state = rita.api.path("state") or ""
    index = rita.api.config("index_path")
    if index and not os.path.isabs(index):
        index = os.path.join(rita.api.path("plugin") or "", index)
    return state, index or (os.path.join(state, "index.json") if state else "")


@rita.on("post_tool")
def seen(event):
    state, index = _paths()
    text = handle(event.input, event.session, state, index)
    return rita.context(text) if text else None


@rita.action("misses")
def misses(args):
    state, _ = _paths()
    try:
        with open(os.path.join(state, "misses.jsonl"), encoding="utf-8") as f:
            rows = [json.loads(line) for line in f if line.strip()]
    except OSError:
        rows = []
    return {"misses": rows[-int(args.get("limit") or 50):]}


if __name__ == "__main__":
    rita.run()
