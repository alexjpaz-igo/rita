#!/usr/bin/env python3
"""The conformance suite: recorded request and reply pairs every SDK must pass.

    proto/conformance/run.py --name python -- python3 sdk/python/conformance_plugin.py
    proto/conformance/run.py --schemas          # check the repository's manifests, profiles, policy files and views

Each file in cases/ is one exchange with a fresh process of the SDK's conformance plugin (its
behaviour is fixed in proto/README.md). `send` lines go to the plugin's stdin; each `expect` is the
next line it must write, compared as JSON. In an expected `error` only `code` is compared. Every
message is also checked against the JSON Schemas in proto/schema. Standard library only.
"""
import argparse
import json
import pathlib
import queue
import subprocess
import sys
import threading

HERE = pathlib.Path(__file__).resolve().parent
SCHEMAS = HERE.parent / "schema"
ROOT = HERE.parent.parent
_cache = {}


def schema(name):
    if name not in _cache:
        _cache[name] = json.loads((SCHEMAS / name).read_text())
    return _cache[name]


def _type_ok(value, t):
    return {
        "object": isinstance(value, dict), "array": isinstance(value, list), "string": isinstance(value, str),
        "boolean": isinstance(value, bool), "null": value is None,
        "integer": isinstance(value, int) and not isinstance(value, bool),
        "number": isinstance(value, (int, float)) and not isinstance(value, bool),
    }[t]


def validate(value, sch, base, path="$"):
    """A small JSON Schema checker: the keywords proto/schema uses. Returns a list of problems."""
    if "$ref" in sch:
        ref = sch["$ref"]
        if ref.startswith("#/"):
            target = base
            for part in ref[2:].split("/"):
                target = target[part]
            return validate(value, target, base, path)
        other = schema(ref)
        return validate(value, other, other, path)
    errs = []
    if "const" in sch and value != sch["const"]:
        errs.append(f"{path}: expected {sch['const']!r}, got {value!r}")
    if "const" in sch and isinstance(sch["const"], int) and isinstance(value, float):
        errs.append(f"{path}: expected the integer {sch['const']}, got a float")
    if "enum" in sch and value not in sch["enum"]:
        errs.append(f"{path}: {value!r} is not one of {sch['enum']}")
    if "type" in sch:
        types = sch["type"] if isinstance(sch["type"], list) else [sch["type"]]
        if not any(_type_ok(value, t) for t in types):
            return errs + [f"{path}: expected {' or '.join(types)}, got {type(value).__name__}"]
    if "oneOf" in sch:
        hits = sum(1 for s in sch["oneOf"] if not validate(value, s, base, path))
        if hits != 1:
            errs.append(f"{path}: matches {hits} of the oneOf alternatives, expected exactly 1")
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if "minimum" in sch and value < sch["minimum"]:
            errs.append(f"{path}: {value} is below {sch['minimum']}")
        if "maximum" in sch and value > sch["maximum"]:
            errs.append(f"{path}: {value} is above {sch['maximum']}")
    if isinstance(value, str):
        if len(value) < sch.get("minLength", 0):
            errs.append(f"{path}: shorter than {sch['minLength']}")
        if "pattern" in sch:
            import re
            if not re.search(sch["pattern"], value):
                errs.append(f"{path}: {value!r} does not match {sch['pattern']}")
    if isinstance(value, list):
        if len(value) < sch.get("minItems", 0):
            errs.append(f"{path}: fewer than {sch['minItems']} items")
        if "items" in sch:
            for i, item in enumerate(value):
                errs += validate(item, sch["items"], base, f"{path}[{i}]")
    if isinstance(value, dict):
        if "propertyNames" in sch:
            for key in value:
                errs += validate(key, sch["propertyNames"], base, f"{path}.{key}(name)")
        props = sch.get("properties", {})
        for key in sch.get("required", []):
            if key not in value:
                errs.append(f"{path}: missing {key!r}")
        for key, item in value.items():
            if key in props:
                errs += validate(item, props[key], base, f"{path}.{key}")
            elif sch.get("additionalProperties") is False:
                errs.append(f"{path}: unknown field {key!r}")
            elif isinstance(sch.get("additionalProperties"), dict):
                errs += validate(item, sch["additionalProperties"], base, f"{path}.{key}")
    return errs


def check(value, name):
    sch = schema(name)
    return validate(value, sch, sch)


def schema_for(msg, to_plugin):
    if "api" in msg or "api_reply" in msg:
        return "api.schema.json"
    if to_plugin:
        return "invoke.schema.json" if "invoke" in msg else "request.schema.json"
    return "reply.schema.json"


def matches(expected, got):
    """JSON equality, except that in an `error` only `code` is compared."""
    if isinstance(expected, dict) and isinstance(got, dict):
        if set(expected) != set(got):
            return False
        return all(
            (got[k].get("code") == v.get("code") if k == "error" and isinstance(got[k], dict) else matches(v, got[k]))
            for k, v in expected.items()
        )
    if isinstance(expected, bool) or isinstance(got, bool):
        return expected is got
    return expected == got


def run_case(case, command):
    proc = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, cwd=ROOT)
    lines = queue.Queue()
    threading.Thread(target=lambda: [lines.put(l) for l in proc.stdout], daemon=True).start()
    try:
        for i, step in enumerate(case["exchange"]):
            at = f"step {i + 1}"
            if "send_raw" in step:
                proc.stdin.write(step["send_raw"] + "\n")
                proc.stdin.flush()
            elif "send" in step:
                if step.get("schema", True):
                    problems = check(step["send"], schema_for(step["send"], True))
                    if problems:
                        return f"{at}: the case's own message breaks the schema: {problems[0]}"
                proc.stdin.write(json.dumps(step["send"]) + "\n")
                proc.stdin.flush()
            else:
                try:
                    line = lines.get(timeout=10)
                except queue.Empty:
                    return f"{at}: no line within 10 s; expected {json.dumps(step['expect'])}"
                try:
                    got = json.loads(line)
                except ValueError:
                    return f"{at}: not JSON: {line!r}"
                problems = check(got, schema_for(got, False))
                if problems:
                    return f"{at}: the plugin's message breaks the schema: {problems[0]}"
                if not matches(step["expect"], got):
                    return f"{at}: expected {json.dumps(step['expect'], sort_keys=True)}, got {json.dumps(got, sort_keys=True)}"
        proc.stdin.close()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            return "the plugin did not exit when stdin closed"
        return None
    finally:
        if proc.poll() is None:
            proc.kill()


def check_repo_files():
    """Every manifest, profile and policy file in the repository, against its schema."""
    import tomllib
    failures, count = [], 0
    targets = [("plugins/*/plugin.toml", "manifest.schema.json"), ("tests/**/plugin.toml", "manifest.schema.json"),
               ("profiles/*/profile.toml", "profile.schema.json"), ("orgs/*/profiles/*/profile.toml", "profile.schema.json"),
               ("profiles/**/policy/*.json", "policy.schema.json"), ("orgs/**/policy/*.json", "policy.schema.json"),
               ("crates/core/data/policy.json", "policy.schema.json")]
    for pattern, name in targets:
        for path in sorted(ROOT.glob(pattern)):
            count += 1
            data = tomllib.loads(path.read_text()) if path.suffix == ".toml" else json.loads(path.read_text())
            failures += [f"{path.relative_to(ROOT)}: {p}" for p in check(data, name)]
    # Views (proto/schema/view.schema.json): every ok-*.json must pass, every bad-*.json must fail.
    for path in sorted((HERE / "views").glob("*.json")):
        count += 1
        problems = check(json.loads(path.read_text()), "view.schema.json")
        if path.name.startswith("ok-"):
            failures += [f"views/{path.name}: {p}" for p in problems]
        elif not problems:
            failures.append(f"views/{path.name}: a bad view passed the schema, so the schema proves nothing")
    for path in sorted((HERE / "cases").glob("*.json")):
        for step in json.loads(path.read_text())["exchange"]:
            msg = step.get("expect")
            if msg is not None:
                count += 1
                failures += [f"{path.name}: {p}" for p in check(msg, schema_for(msg, False))]
    return count, failures


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--name", default="sdk")
    ap.add_argument("--schemas", action="store_true", help="check the repository's files against the schemas")
    ap.add_argument("command", nargs="*", help="the SDK's conformance plugin, after --")
    args = ap.parse_args()
    if args.schemas:
        count, failures = check_repo_files()
        for f in failures:
            print(f"FAIL  {f}")
        print(f"schemas: {count} file(s) and message(s) checked, {len(failures)} problem(s)")
        return 1 if failures else 0
    if not args.command:
        ap.error("give the conformance plugin's command after --")
    cases = [json.loads(p.read_text()) for p in sorted((HERE / "cases").glob("*.json"))]
    failed = 0
    for case in cases:
        problem = run_case(case, args.command)
        if problem:
            failed += 1
            print(f"FAIL  {args.name}  {case['name']}: {problem}")
    print(f"conformance[{args.name}]: {len(cases) - failed}/{len(cases)} cases pass")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
