"""Write rita plugins in Python. Standard library only.

A plugin is a program that speaks wire protocol v1 (proto/README.md): one JSON object per line on
stdin and stdout. This module is a thin wrapper over that protocol:

    import rita_sdk as rita

    @rita.on("pre_tool")
    def no_prod_db(event):
        if "psql prod" in event.command:
            return rita.deny("Use the read replica.", rule="no-prod-db", fix="psql replica")

    @rita.on("session_start")
    def hello(event):
        return rita.context("The guard is on.")

    @rita.action("status")
    def status(args):
        return {"state": "ok"}

    if __name__ == "__main__":
        rita.run()

A handler returns rita.deny(...), rita.context(...), rita.route(...) or None for no opinion; the
first handler with an answer wins. Settings, secrets, metering and storage come from the core
through rita.api, never from the environment. Test a handler with no process and no daemon:
rita.simulate("pre_tool", {...}).
"""
import json
import sys

PROTOCOL = 1
EVENTS = ("session_start", "prompt", "pre_tool", "post_tool", "session_end")

_handlers = {}
_actions = {}


class Event:
    """One event from the core."""

    def __init__(self, name, input=None, session="", decision=None):
        self.name = name
        self.input = input or {}
        self.session = session
        # The session's current decision/v1 record, when a router produced one.
        self.decision = decision

    @property
    def tool_name(self):
        return self.input.get("tool_name") or ""

    @property
    def tool_input(self):
        return self.input.get("tool_input") or {}

    @property
    def command(self):
        """The Bash command, or "" for other tools."""
        return str(self.tool_input.get("command", "")) if self.tool_name == "Bash" else ""

    @property
    def prompt(self):
        return str(self.input.get("prompt", ""))

    @property
    def cwd(self):
        return str(self.input.get("cwd", ""))


class ApiError(Exception):
    """An api callback the core refused. `fix` says what to change."""

    def __init__(self, code, message="", fix=None):
        super().__init__(f"{code}: {message}")
        self.code, self.message, self.fix = code, message, fix


class ActionError(Exception):
    """Raise from an action to return a structured error instead of a result."""

    def __init__(self, code, message=""):
        super().__init__(f"{code}: {message}")
        self.code, self.message = code, message


def on(event):
    """Register a handler for one of EVENTS. Dashes are accepted (`pre-tool`)."""
    event = event.replace("-", "_")
    if event not in EVENTS:
        raise ValueError(f"unknown event {event!r}; one of {', '.join(EVENTS)}")

    def register(fn):
        _handlers.setdefault(event, []).append(fn)
        return fn

    return register


def action(name):
    """Register an action the core or the CLI can invoke by name. Declare it under [actions] in plugin.toml."""

    def register(fn):
        _actions[name] = fn
        return fn

    return register


def deny(reason, rule=None, grant=None, fix=None):
    """Deny the call. `grant` names a grant the operator may issue to lift it; `fix` says what to do instead."""
    out = {"decision": "deny", "reason": reason}
    for key, value in (("rule", rule), ("grant", grant), ("fix", fix)):
        if value is not None:
            out[key] = value
    return out


def context(text):
    return {"context": text}


def route(route, kind="", reason="", confidence=None, layer="", **extra):
    """A router's answer: a decision/v1 record."""
    record = {"v": 1, "route": route, "kind": kind, "reason": reason, "layer": layer}
    if confidence is not None:
        record["confidence"] = confidence
    record.update(extra)
    return {"route": record}


class view:
    """Console pages for an `app` plugin: build view v1 (proto/schema/view.schema.json) as plain dicts.

        @rita.action("page")
        def page(args):                 # {"path": "sessions", "query": {...}, "caller": {...}}
            return rita.view.page("Sessions", [
                rita.view.notice("2 sessions"),
                rita.view.table(["Name", "State"], [
                    rita.view.row(["scratch", rita.view.status("running", "ok")],
                                  [rita.view.action("Restart", "restart", {"id": "1a2b"})]),
                ]),
            ], refresh_s=15)

        @rita.action("restart")         # operator = true in plugin.toml
        def restart(args):              # posted fields as strings, plus args["operator"]["login"]
            return rita.view.redirect("/x/my-app/sessions", notice="Restarted")

    The console renders every string as text: there is no way to send HTML or script.
    """

    @staticmethod
    def page(title, blocks, refresh_s=None):
        out = {"v": 1, "title": title, "blocks": list(blocks)}
        if refresh_s is not None:
            out["refresh_s"] = refresh_s
        return out

    @staticmethod
    def redirect(path, notice=None):
        """An action's reply: go to a console path (starting with one /), showing `notice` once."""
        out = {"redirect": path}
        if notice is not None:
            out["notice"] = notice
        return out

    @staticmethod
    def heading(text, level=2):
        return {"type": "heading", "text": text, "level": level}

    @staticmethod
    def text(text):
        return {"type": "text", "text": text}

    @staticmethod
    def code(text):
        return {"type": "code", "text": text}

    @staticmethod
    def notice(text, level="info"):
        """`level` is info, warn or error."""
        return {"type": "notice", "level": level, "text": text}

    @staticmethod
    def link(text, url):
        """A link block: http(s), or a console path starting with /."""
        return {"type": "link", "text": text, "url": url}

    @staticmethod
    def kv(items):
        """Key-value pairs: a dict, or a list of (key, cell) pairs."""
        pairs = items.items() if isinstance(items, dict) else items
        return {"type": "kv", "items": [{"key": str(k), "value": v} for k, v in pairs]}

    @staticmethod
    def list(items):
        return {"type": "list", "items": [i for i in items]}

    @staticmethod
    def status(text, tone=None):
        """A badge cell. `tone` is ok, warn, bad or info; without it the console picks one from the word."""
        out = {"status": text}
        if tone is not None:
            out["tone"] = tone
        return out

    @staticmethod
    def cell_link(text, url):
        """A link cell (tables, lists, kv values)."""
        return {"link": url, "text": text}

    @staticmethod
    def row(cells, actions=None):
        out = {"cells": [c for c in cells]}
        if actions:
            out["actions"] = [a for a in actions]
        return out

    @staticmethod
    def table(columns, rows, empty=None):
        """`rows` are lists of cells, or view.row(cells, actions)."""
        out = {"type": "table", "columns": [str(c) for c in columns], "rows": [r for r in rows]}
        if empty is not None:
            out["empty"] = empty
        return out

    @staticmethod
    def action(label, action, args=None, style=None):
        """A row action: posts `action` (declared operator = true) with `args` (scalars) as form fields."""
        out = {"label": label, "action": action}
        if args:
            out["args"] = dict(args)
        if style is not None:
            out["style"] = style
        return out

    @staticmethod
    def button(label, action, args=None, style=None):
        out = view.action(label, action, args, style)
        out["type"] = "button"
        return out

    @staticmethod
    def field(name, kind="text", label=None, required=False, value=None, options=None, placeholder=None):
        """`kind` is text, textarea, number, select, toggle or hidden. Values arrive as strings."""
        out = {"name": name, "kind": kind}
        for key, v in (("label", label), ("value", value), ("options", options), ("placeholder", placeholder)):
            if v is not None:
                out[key] = v
        if required:
            out["required"] = True
        return out

    @staticmethod
    def form(action, fields, submit="Submit"):
        return {"type": "form", "action": action, "submit": submit, "fields": [f for f in fields]}


class _Api:
    """Callbacks into the core. In `run` they travel over stdio; in `simulate` a mock answers."""

    def __init__(self):
        self._transport = None
        self._next = 1

    def call(self, verb, **args):
        if self._transport is None:
            raise ApiError("unavailable", "api calls work inside a handler, under run() or simulate()")
        return self._transport(verb, args)

    def config(self, key=None):
        """One key of this plugin's own [config.<name>] section in the profile; None when unset."""
        try:
            return self.call("config.get", **({"key": key} if key is not None else {}))
        except ApiError:
            return None

    def path(self, name):
        """A well-known path: state, plugin or cwd."""
        return self.call("paths.get", name=name)

    def secret(self, name):
        """A handle (secret://name) for a secret declared in plugin.toml. The value stays in the core."""
        return self.call("secrets.handle", name=name)["handle"]

    def reveal(self, handle):
        """The value behind a handle, at the point of use. Every reveal is audited by name."""
        return self.call("secrets.reveal", handle=handle)

    def sign(self, handle, data):
        """Sign bytes with a declared ed25519 key. The core signs; the key never reaches the plugin.
        Returns {"key_id", "public_key_hex", "signature_hex"}. Every signature is audited by name."""
        return self.call("secrets.sign", handle=handle, data_hex=bytes(data).hex())

    def public_key(self, handle):
        """The public half of a declared signing key, for verifiers: {"key_id", "public_key_hex"}."""
        return self.call("secrets.public_key", handle=handle)

    def mask_tokens(self, values, scope=()):
        """Tokens of the masking scheme for (kind, value) pairs, made in the core under the `mask-key`
        secret (else this plugin's `salt` setting), within each scope in turn. Needs `mask-key` under
        [capabilities] secrets; the key never reaches the plugin. Each use is audited by name."""
        values = [{"kind": k, "value": v} for k, v in values]
        return self.call("mask.tokens", values=values, scope=[scope] if isinstance(scope, str) else list(scope))["tokens"]

    def meter(self, model, input_tokens=0, output_tokens=0, purpose=""):
        """Record one model call; the core prices it. Needs `meter = true` in plugin.toml."""
        return self.call("meter.record", model=model, input_tokens=input_tokens, output_tokens=output_tokens, purpose=purpose)

    def store_get(self, key):
        return self.call("store.get", key=key)

    def store_put(self, key, value):
        self.call("store.put", key=key, value=value)

    def store_list(self, prefix=""):
        return self.call("store.list", prefix=prefix)


api = _Api()


def _mock(config):
    store = {}

    def transport(verb, args):
        if verb == "config.get":
            return (config or {}).get(args["key"]) if "key" in args else dict(config or {})
        if verb == "store.get":
            return store.get(args["key"])
        if verb == "store.put":
            store[args["key"]] = args["value"]
            return None
        if verb == "store.list":
            return [{"key": k, "value": v} for k, v in sorted(store.items()) if k.startswith(args.get("prefix", ""))]
        if verb == "paths.get":
            return ""
        raise ApiError("unavailable", f"{verb} is not available in simulate")

    return transport


def _answer(event):
    """The first handler answer for this event; {} for none."""
    for fn in _handlers.get(event.name, []):
        out = fn(event)
        if out:
            if not isinstance(out, dict):
                raise TypeError(f"{fn.__name__} returned {type(out).__name__}; return rita.deny(), rita.context(), rita.route() or None")
            return out
    return {}


def _invoke(name, args):
    fn = _actions.get(name)
    if fn is None:
        return {"error": {"code": "unknown_action", "message": f"this plugin has no action {name!r}"}}
    try:
        return {"result": fn(args if args is not None else {})}
    except ActionError as e:
        return {"error": {"code": e.code, "message": e.message}}


def simulate(event, input=None, config=None, decision=None, session="simulate"):
    """Run the registered handlers on one event, as the core would, without a process."""
    previous, api._transport = api._transport, _mock(config)
    try:
        return _answer(Event(event.replace("-", "_"), input or {}, session, decision))
    finally:
        api._transport = previous


def simulate_invoke(action, args=None, config=None):
    """Run one action as the core would, without a process. Returns {"result": ...} or {"error": ...}."""
    previous, api._transport = api._transport, _mock(config)
    try:
        return _invoke(action, args)
    finally:
        api._transport = previous


def _handle_line(line, stdin, stdout):
    try:
        msg = json.loads(line)
        if not isinstance(msg, dict):
            raise ValueError("not an object")
    except ValueError as e:
        return {"error": {"code": "bad_request", "message": str(e)}}
    out = {}
    counter = [0]

    def transport(verb, args):
        counter[0] += 1
        call_id = f"a{counter[0]}"
        stdout.write(json.dumps({"api": verb, "id": call_id, "args": args}) + "\n")
        stdout.flush()
        reply = json.loads(stdin.readline() or "{}")
        if reply.get("api_reply") != call_id:
            raise ApiError("bad_reply", "api reply id does not match")
        if reply.get("ok"):
            return reply.get("value")
        err = reply.get("error") or {}
        raise ApiError(err.get("code", "error"), err.get("message", ""), err.get("fix"))

    api._transport = transport
    try:
        if msg.get("v") != PROTOCOL:
            out = {"error": {"code": "unsupported_version", "message": f"this plugin speaks protocol {PROTOCOL}"}}
        elif "invoke" in msg:
            out = _invoke(msg["invoke"], msg.get("args"))
        else:
            out = dict(_answer(Event(msg.get("event", ""), msg.get("input") or {}, msg.get("session", ""), msg.get("decision"))))
    except Exception as e:  # a plugin's own bug is an error reply, never a dead plugin or a blocked session
        print(f"rita_sdk: {type(e).__name__}: {e}", file=sys.stderr)
        out = {"error": {"code": "handler_error", "message": f"{type(e).__name__}: {e}"}}
    finally:
        api._transport = None
    if "id" in msg:
        out["id"] = msg["id"]
    return out


def run(stdin=None, stdout=None):
    """Serve requests on stdin until it closes: one JSON object per line in, one per line out."""
    stdin, stdout = stdin or sys.stdin, stdout or sys.stdout
    while True:
        line = stdin.readline()
        if not line:
            return
        if not line.strip():
            continue
        stdout.write(json.dumps(_handle_line(line, stdin, stdout)) + "\n")
        stdout.flush()
