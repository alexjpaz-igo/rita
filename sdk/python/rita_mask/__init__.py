"""rita's deterministic masking, for Python plugins: the `Masker` and the leak audit.

One scheme, one pattern table. The patterns live in `table.json` beside this file; the built-in
`mask` guard compiles the same file into the binary, so the two cannot drift. Both must turn the
vectors in `proto/mask/vectors.json` into the same text. The contract is in `proto/README.md`
("Masking").

A token is `<KIND:hhhhhhhh>`: the first 8 hex characters of HMAC-SHA256(key, "KIND:" +
lower(strip(value))). Under one key the same value always gets the same token, so "who touched
what" survives masking without the value. `Masker.scoped(name)` derives a key for one scope (a
session, say), so the same value gets a different token in another scope.

Standard library only, like the rest of the SDK. Nothing is read from the environment: a plugin
passes the key (from its config, or from a secret it declared) and its settings.
"""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import re

_HERE = os.path.dirname(os.path.abspath(__file__))
TABLE = json.load(open(os.path.join(_HERE, "table.json"), encoding="utf-8"))

DEFAULT_CONFIG = {
    "secrets": True,                # keys, tokens, private keys, connection strings, assigned secrets
    "emails": True,
    "phones": True,
    "street_addresses": True,
    "ips": "private_only_keep",     # mask public addresses, keep private ones; "keep" turns it off
    "person_names": "allowlist",    # names after a cue word, unless allow-listed; "off" turns it off
    "allow_names": [],              # capitalised words that are never a person (products, vendors)
    "allow_emails": [],             # addresses that are never personal data: "x@example.com", or "@example.com" for a domain
    "name_cues": [],                # extra cue words, added to the table's
    "people": [],                   # known full names; every occurrence is masked
}
_OFF = (False, None, "off", "keep")
# A token already in the text: never masked again, so masking is idempotent.
TOKEN_RE = re.compile(r"<[A-Z][A-Z0-9_]*:[0-9a-f]{8}>")


def _compile(entry):
    flags = (re.I if "i" in entry.get("flags", "") else 0) | (re.S if "s" in entry.get("flags", "") else 0)
    return re.compile(entry["re"], flags)


PATTERNS = [dict(e, rx=_compile(e)) for e in TABLE["patterns"]]
SECRET_KINDS = frozenset(e["kind"] for e in PATTERNS if e["class"] == "secret")
PII_KINDS = frozenset({e["kind"] for e in PATTERNS if e["class"] == "pii"} | {"PERSON"})


_DIGITS = "0123456789"


def _word(c):
    """A word character: a letter, a digit or an underscore."""
    return c.isalnum() or c == "_"


def _luhn(value):
    ds = [int(c) for c in value if c in _DIGITS]
    if len(ds) < 13:
        return False
    total = sum(d if i % 2 == 0 else (d * 2) % 10 + (d * 2) // 10 for i, d in enumerate(reversed(ds)))
    return total % 10 == 0


def _public_ip(value):
    parts = [int(p) if p and all(c in _DIGITS for c in p) else 256 for p in value.split(".")]
    if len(parts) != 4 or any(p > 255 for p in parts):
        return False
    a, b = parts[0], parts[1]
    return not (a in (10, 127, 100) or (a == 192 and b == 168) or (a == 172 and 16 <= b <= 31))


def check(name, text, start, end, value):
    """The named checks the table uses where a pattern would need lookaround. `start` and `end`
    bound the whole match; `value` is the part that becomes the token."""
    before = text[start - 1] if start > 0 else ""
    after = text[end] if end < len(text) else ""
    if not name:
        return True
    if name == "luhn":
        return _luhn(value)
    if name == "card":
        digits = "".join(c for c in value if c in _DIGITS)
        return _luhn(value) and not (len(digits) == 13 and digits[0] == "1")
    if name == "not-service-email":
        local, _, domain = value.lower().partition("@")
        service = local in ("noreply", "no-reply", "donotreply", "do-not-reply", "git") or domain == "users.noreply.github.com"
        return not service
    if name == "not-sha1":
        return len(value) != 40
    if name == "has-digit":
        return any(c in _DIGITS for c in value)
    if name == "not-placeholder":
        return not value.startswith("secret://") and not all(c in "x*." for c in value)
    if name == "standalone":
        return not (before and (_word(before) or before == "-")) and not (after and (_word(after) or after == "-"))
    if name == "public-ip":
        return _public_ip(value)
    if name == "hostname":
        nxt = text[end + 1] if end + 1 < len(text) else ""
        return not (before and (_word(before) or before in "/.-")) and not (after == "." and nxt.isascii() and nxt.isalpha())
    if name == "long-secret":
        return (not (before and (before.isascii() and before.isalnum() or before in "+/=_-"))
                and any(c in _DIGITS for c in value) and any(c.isascii() and c.isalpha() for c in value)
                and not all(c in "0123456789abcdef" for c in value))
    if name == "person":
        return not (before and (_word(before) or before in "@/.-")) and not (after and (_word(after) or after in "@-"))
    raise ValueError(f"unknown check {name!r} in the mask table")


def _matches(rx, text, group=0, check_name="", taken=()):
    """Every accepted match of one pattern, leftmost first: `(start, end, value)` of the group. A
    match the check refuses, or that overlaps a span already taken, is retried one character on."""
    pos = 0
    while pos <= len(text):
        m = rx.search(text, pos)
        if not m:
            return
        s, e = m.span(group)
        if e > s and check(check_name, text, m.start(), m.end(), m.group(group)) and not any(s < b and a < e for a, b in taken):
            yield s, e, m.group(group)
            pos = m.end() if m.end() > m.start() else m.start() + 1
        else:
            pos = m.start() + 1


class Masker:
    def __init__(self, key, config: dict | None = None, people=()):
        if isinstance(key, str):
            key = key.encode()
        if not isinstance(key, (bytes, bytearray)) or not key:
            raise ValueError("the key must be non-empty bytes or text")
        self.key = bytes(key)
        self.salt = self.key                       # the earlier name
        self.config = {**DEFAULT_CONFIG, **(config or {})}
        self._allow = {str(n).lower() for n in self.config.get("allow_names") or []}
        self._allow_emails = [a for a in (str(e).strip().lower() for e in self.config.get("allow_emails") or []) if a]
        cues = list(TABLE["name_cues"]) + [str(c) for c in self.config.get("name_cues") or []]
        self._cue = re.compile(r"\b(?:" + "|".join(re.escape(c) for c in cues) + r")\s+([A-Z][a-z]{2,})(\s[A-Z][a-z]{2,})?\b")
        self._people = self._people_rx(list(self.config.get("people") or []) + list(people))

    def scoped(self, scope: str) -> "Masker":
        """The same masker under a key derived for one scope: HMAC-SHA256(key, "scope:" + scope)."""
        derived = hmac.new(self.key, f"scope:{scope}".encode(), hashlib.sha256).digest()
        return Masker(derived, self.config)._with_people(self._people)

    def _with_people(self, rx):
        self._people = rx
        return self

    def token(self, kind: str, value: str) -> str:
        h = hmac.new(self.key, f"{kind}:{value.lower().strip()}".encode(), hashlib.sha256).hexdigest()[:8]
        return f"<{kind}:{h}>"

    def _people_rx(self, names):
        """One alternation over the known people: full names, and each part of 3+ letters that is not
        a common word or allow-listed. A possessive is matched with the name."""
        names = {n.strip() for n in names if n and n.strip() and not n.startswith("#")}
        common = set(TABLE["common_words"])
        parts = set()
        for n in names:
            parts.add(n)
            for w in n.split():
                if len(w) >= 3 and w.lower() not in common and w.lower() not in self._allow:
                    parts.add(w)
        if not parts:
            return None
        alt = "|".join(re.escape(x) for x in sorted(parts, key=lambda x: (-len(x), x)))
        return re.compile(rf"(?:{alt})(?:'s)?")

    def _email_allowed(self, value):
        """An address `allow_emails` lists: the exact address, or any address at a listed `@domain`."""
        v = value.strip().lower()
        return any(v.endswith(a) if a.startswith("@") else v == a for a in self._allow_emails)

    def _on(self, switch):
        return not switch or self.config.get(switch) not in _OFF

    def scan(self, text: str | None) -> list[dict]:
        """Every secret and piece of personal data in a text, leftmost first, without overlaps:
        `{"kind", "class", "token", "start", "end"}`. Values are never returned."""
        text = text or ""
        taken = [m.span() for m in TOKEN_RE.finditer(text)]
        found = []

        def take(kind, cls, s, e, value):
            taken.append((s, e))
            found.append({"kind": kind, "class": cls, "token": self.token(kind, value), "start": s, "end": e})

        for p in PATTERNS:
            if p.get("mask", True) and self._on(p.get("switch", "")):
                for s, e, value in list(_matches(p["rx"], text, p.get("group", 0), p.get("check", ""), taken)):
                    if p["kind"] == "EMAIL" and self._email_allowed(value):
                        taken.append((s, e))   # kept as written, and no other pattern reads inside it
                        continue
                    take(p["kind"], p["class"], s, e, value)
        if self._on("person_names"):
            for m in self._cue.finditer(text):
                s, e = m.start(1), m.end(2) if m.group(2) else m.end(1)
                if m.group(1).lower() not in self._allow and not any(s < b and a < e for a, b in taken):
                    take("PERSON", "pii", s, e, text[s:e])
            if self._people:
                for s, e, value in list(_matches(self._people, text, 0, "person", taken)):
                    take("PERSON", "pii", s, e, value.removesuffix("'s"))
        return sorted(found, key=lambda f: f["start"])

    def mask(self, text: str | None, found: list | None = None) -> str:
        """The text with every finding replaced by its token. `found`, when given, collects one
        `(kind, token)` per replacement."""
        if not text:
            return text or ""
        out, at = [], 0
        for f in self.scan(text):
            out.append(text[at:f["start"]])
            out.append(f["token"])
            at = f["end"]
            if found is not None:
                found.append((f["kind"], f["token"]))
        out.append(text[at:])
        return "".join(out)

    def mask_obj(self, o, found: list | None = None):
        """Mask every string value inside a JSON-like object (keys are left alone)."""
        if isinstance(o, str):
            return self.mask(o, found)
        if isinstance(o, list):
            return [self.mask_obj(x, found) for x in o]
        if isinstance(o, dict):
            return {k: self.mask_obj(v, found) for k, v in o.items()}
        return o

    def selftest(self) -> dict:
        """Proof that the masker is live: a planted email and a planted key must both become tokens."""
        probe = "x a@b.co sk-ant-api03-" + "A" * 30
        out = self.mask(probe)
        checks = {
            "two_tokens": len(TOKEN_RE.findall(out)) == 2,
            "email_gone": "a@b.co" not in out,
            "key_gone": "sk-ant-" not in out,
            "deterministic": out == self.mask(probe),
            "no_leaks": leaks(out) == [],
        }
        return {"ok": all(checks.values()), "checks": checks}


def leaks(text: str | None, strict: bool = False) -> list[str]:
    """The kinds of secret and personal data still readable in a text, lower case, sorted; never the
    values. The default level is every secret, e-mail, phone, SSN and card the masker would mask,
    so `leaks(masker.mask(x)) == []` while the masker is fully on. `strict` adds what may not leave
    a device although masking keeps it: any IP address, host names, home paths, long key-like runs."""
    text = text or ""
    levels = ("core", "strict") if strict else ("core",)
    kinds = set()
    for p in PATTERNS:
        if p.get("leak") in levels and p["kind"].lower() not in kinds:
            if next(_matches(p["rx"], text, p.get("group", 0), p.get("check", "")), None):
                kinds.add(p["kind"].lower())
    return sorted(kinds)


def audit(texts, strict: bool = False) -> list[dict]:
    """Leak audit over many texts: `[{"index": i, "kinds": [...]}]` for each text that still leaks."""
    out = []
    for i, t in enumerate(texts):
        kinds = leaks(t if isinstance(t, str) else str(t), strict)
        if kinds:
            out.append({"index": i, "kinds": kinds})
    return out


__all__ = ["DEFAULT_CONFIG", "PATTERNS", "PII_KINDS", "SECRET_KINDS", "TABLE", "TOKEN_RE", "Masker", "audit", "check", "leaks"]
