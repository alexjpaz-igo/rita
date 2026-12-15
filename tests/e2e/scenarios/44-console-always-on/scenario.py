"""`[console] enabled = true` in config.toml: the daemon serves the console from `rita up` to `rita down`
and `rita status` shows its URL. A one-time link from `rita console link` (the operator's terminal only)
signs a browser in once; used again or expired, it is refused. An address the bind rule refuses keeps
the console down and the daemon up, and `rita status` says why."""
import hashlib
import hmac
import http.client
import json
import re
import time

from harness import FIXTURES

DAEMON = False
STUB = str(FIXTURES / "tailscale-stub/tailscale")
NO_TAILSCALE = "/nonexistent/tailscale"


def configure(t, console):
    """Keep config.toml's other lines and replace its [console] table."""
    path = t.home / "config.toml"
    text = path.read_text() if path.exists() else ""
    text = text.split("[console]")[0].rstrip("\n") + "\n\n[console]\n" + console
    path.write_text(text)


def up(t, tailscale=NO_TAILSCALE):
    t.up(env=dict(t.env, RITA_TAILSCALE_CMD=tailscale))


def console_state(t):
    code, out = t.rita("status", "--json", "--denies", "0")
    assert code == 0, out
    return json.loads(out[out.index("{"):])["console"]


def request(url, method, path, headers=None):
    host = url.split("://", 1)[1]
    ip, port = host.rsplit(":", 1)
    conn = http.client.HTTPConnection(ip, int(port), timeout=10)
    try:
        conn.putrequest(method, path, skip_host=True)
        conn.putheader("Host", host)
        if method != "GET":
            conn.putheader("Content-Length", "0")
        for k, v in (headers or {}).items():
            conn.putheader(k, v)
        conn.endheaders()
        r = conn.getresponse()
        return r.status, dict(r.getheaders()), r.read().decode()
    finally:
        conn.close()


def mint(t):
    code, out = t.operator("console", "link")
    assert code == 0, out
    m = re.search(r"(http://\S+)/login/([0-9a-f]{64})", out)
    assert m, out
    return m.group(1), m.group(2)


def forge_record(t, expires_ms):
    """A link record as the console writes it, keyed by the real operator token: only its expiry is ours."""
    token = (t.operator_dir / "operator.token").read_text().strip()
    code = hashlib.sha256(str(expires_ms).encode()).hexdigest()
    mac = hmac.new(token.encode(), f"rita-console-link/v1\n{code}\n{expires_ms}".encode(), hashlib.sha256).hexdigest()
    (t.home / "state/console-links" / hashlib.sha256(code.encode()).hexdigest()).write_text(
        json.dumps({"v": 1, "expires_ms": expires_ms, "mac": mac}))
    return code


def check(t, enabled):
    configure(t, f"enabled = {'true' if enabled else 'false'}\nport = 0\nsession_hours = 1\n")
    up(t)
    state = console_state(t)
    assert state["state"] == "running", state
    url = state["url"]
    assert url.startswith("http://127.0.0.1:"), state
    assert request(url, "GET", "/healthz")[0] == 200

    # A link signs in once.
    base, code = mint(t)
    assert base == url, (base, url)
    assert request(url, "GET", f"/login/{code}")[0] == 200, "opening the link spends nothing"
    status, headers, body = request(url, "POST", f"/login/{code}", {"Origin": url})
    assert status == 303, (status, body[:300])
    cookie = headers["Set-Cookie"]
    assert "HttpOnly" in cookie and "SameSite=Strict" in cookie and "Max-Age=3600" in cookie, cookie
    session = cookie.split(";")[0]
    whoami = json.loads(request(url, "GET", "/api/v1/whoami", {"Cookie": session})[2])
    assert whoami["operator"] is True, whoami
    status, headers, body = request(url, "POST", f"/login/{code}", {"Origin": url})
    assert status == 403 and "Set-Cookie" not in headers and "rita console link" in body, (status, body[:300])

    # An expired link is refused; the same record still in time is good.
    now = int(time.time() * 1000)
    late = forge_record(t, now - 1)
    assert request(url, "POST", f"/login/{late}", {"Origin": url})[0] == 403
    fresh = forge_record(t, now + 60_000)
    assert request(url, "POST", f"/login/{fresh}", {"Origin": url})[0] == 303

    # An agent cannot mint a link: not with no terminal and its marker, and under `minimal` not even ask.
    code_, out = t.rita("console", "link")
    assert code_ != 0 and "agent session" in out and "/login/" not in out, out
    if t.mode == "minimal":
        out = t.bash("rita console link")
        assert (out["decision"], out["rule"]) == ("deny", "no-console-write"), out

    # `rita down` stops the console with the daemon.
    t.down()
    assert console_state(t)["state"] == "down"
    try:
        request(url, "GET", "/healthz")
        raise AssertionError("the console outlived `rita down`")
    except OSError:
        pass

    # A refused address: the console stays down, the daemon stays up, and status says why.
    for console, tailscale, want in [
        ('bind = "0.0.0.0:0"\n', NO_TAILSCALE, "refusing to bind 0.0.0.0:0"),
        ('bind = "192.168.0.10:0"\n', STUB, "refusing to bind 192.168.0.10:0"),
        ('bind = "tailnet"\nallow_users = ["alice@example.com"]\n', NO_TAILSCALE, "tailscale ip"),
    ]:
        configure(t, "enabled = true\n" + console)
        up(t, tailscale)
        assert t.ping(), "the daemon is up"
        state = console_state(t)
        assert state["state"] == "refused" and want in state["reason"], (console, state)
        assert t.bash("ls")["decision"] == "allow", "the daemon still answers events"
        t.down()
    # A session longer than a day is a config error, shown the same way.
    configure(t, "enabled = true\nsession_hours = 48\n")
    up(t)
    state = console_state(t)
    assert t.ping() and state["state"] == "failed" and "24" in state["reason"], state


def run(t):
    check(t, True)


def red(t):
    # The console switched off: nothing serves it, so the checks must fail.
    check(t, False)
