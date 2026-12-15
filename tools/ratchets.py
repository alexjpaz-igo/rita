#!/usr/bin/env python3
"""CI ratchets: the properties of the repository that must not erode.

1. The core stays small: a ceiling on its dependencies, and on the size of the released binary
   (`--binary <path>`, run on full builds only: `make size`, CI and the release workflow).
2. The core does not import plugins: no plugin crate in its dependencies, no source pulled in by path.
3. The shared tree is generic: no organisation identifier outside orgs/<org>/, and no vendor
   model name anywhere (models are aliases). The words are stored as hashes in ratchets.json so
   this repository does not itself contain them; an organisation module adds its own words in
   orgs/<org>/identifiers.txt.
4. Every plugin is a self-contained directory: plugin.toml and README.md.
5. Nothing listens beyond loopback: no wildcard bind address in the source.

    tools/ratchets.py            check
    tools/ratchets.py --self-test  prove each check can fail
    tools/ratchets.py --binary target/release/rita   the binary-size ceiling (full release profile)
"""
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
CFG = json.loads((ROOT / "tools/ratchets.json").read_text())
SKIP_DIRS = {".git", ".claude", "target", "__pycache__", "node_modules", "results"}
# The RFC is the historical design record and is not rewritten.
EXEMPT = {"docs/rfcs/0001-rta-control-plane.md", "tools/private-words.txt"}  # private-only files: they hold the list itself
# Files that may name the organisation branch of this repository.
ORG_EXEMPT = {"README.md"}
TEXT = {".rs", ".py", ".toml", ".json", ".md", ".sh", ".yml", ".yaml", ".sql", ".txt", ".lock", ""}


def files(root=ROOT):
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root)
        if path.is_file() and not (set(rel.parts) & SKIP_DIRS) and path.suffix in TEXT and rel.name != "Cargo.lock":
            yield rel, path


def words(text):
    # Whole words, plus the parts of camelCase and snake_case words.
    found = set(re.findall(r"[a-z0-9]+", text.lower()))
    found |= {w.lower() for w in re.findall(r"[A-Za-z][a-z0-9]+|[A-Z]+(?![a-z])", text)}
    return found


_seen = {}


def digest(word):
    if word not in _seen:
        _seen[word] = hashlib.sha256(word.encode()).hexdigest()[:16]
    return _seen[word]


sub_digest = digest


def check_generic(root=ROOT):
    problems = []
    orgs, models = set(CFG["org_denylist_sha256_16"]), set(CFG["model_denylist_sha256_16"])
    # Private additions: hashes in tools/ratchets.private.json (private repository only), and
    # words in RITA_ORG_DENYLIST (CI secret), hashed here so the public tree names nothing.
    private = root / "tools" / "ratchets.private.json"
    if private.exists():
        orgs |= set(json.loads(private.read_text()).get("org_denylist_sha256_16", []))
    orgs |= {digest(w.strip().lower()) for w in os.environ.get("RITA_ORG_DENYLIST", "").replace(",", "\n").splitlines() if w.strip()}
    plain = {}
    for ids in root.glob("orgs/*/identifiers.txt"):
        for line in ids.read_text().splitlines():
            if line.strip() and not line.startswith("#"):
                plain[line.strip().lower()] = ids.parent.name
    for rel, path in files(root):
        name = rel.as_posix()
        if name in EXEMPT or name == "tools/ratchets.json":
            continue
        try:
            found = words(path.read_text(errors="replace") + " " + name)
        except OSError:
            continue
        hashed = {digest(w): w for w in found}
        # Long identifiers are also found inside longer words (FooBarClient, foobar_client).
        for w in found:
            for n in CFG["org_denylist_substring_lengths"]:
                for i in range(len(w) - n + 1) if len(w) > n else ():
                    hashed.setdefault(sub_digest(w[i:i + n]), w[i:i + n])
        for h in models & hashed.keys():
            problems.append(f"{name}: names a vendor model ({hashed[h]!r}). Use an alias: local, fast, balanced, deep.")
        in_org = rel.parts[0] == "orgs" and len(rel.parts) > 1
        if name not in ORG_EXEMPT:
            for h in orgs & hashed.keys():
                if not (in_org and rel.parts[1] != "example"):
                    problems.append(f"{name}: organisation identifier {hashed[h]!r} in the shared tree. Move it to that organisation's module on its branch.")
            for word, org in plain.items():
                if word in found and not (in_org and rel.parts[1] == org):
                    problems.append(f"{name}: identifier {word!r} belongs to orgs/{org}/ and must stay there.")
    return problems


def check_binary_size(path):
    size = pathlib.Path(path).stat().st_size
    if size > CFG["binary_bytes_max"]:
        return [f"{path} is {size:,} bytes; the ceiling is {CFG['binary_bytes_max']:,}. Move the feature into a plugin or drop "
                "a dependency, or raise the ceiling in tools/ratchets.json and say why in the commit."]
    return []


def cargo_toml_deps(path):
    text = path.read_text()
    section = re.search(r"^\[dependencies\]\n(.*?)(?=^\[|\Z)", text, re.S | re.M)
    return [l.split("=")[0].split(".")[0].strip() for l in (section.group(1) if section else "").splitlines() if l.strip() and not l.startswith("#")]


def check_core_deps(root=ROOT):
    problems = []
    direct = cargo_toml_deps(root / "crates/core/Cargo.toml")
    if len(direct) > CFG["core_direct_deps_max"]:
        problems.append(f"crates/core has {len(direct)} direct dependencies; the ceiling is {CFG['core_direct_deps_max']}.")
    for package, key in (("-p rita-core", "core_total_deps_max"), ("--workspace", "workspace_total_deps_max")):
        out = subprocess.run(f"cargo tree {package} -e normal --prefix none --offline", shell=True, capture_output=True, text=True, cwd=root)
        if out.returncode != 0:
            problems.append(f"cargo tree failed: {out.stderr.strip()[:300]}")
            continue
        total = len({l.split(" (")[0] for l in out.stdout.splitlines() if l.strip()})
        if total > CFG[key]:
            problems.append(f"`cargo tree {package}` lists {total} crates; the ceiling {key} is {CFG[key]}.")
    return problems


def check_core_imports(root=ROOT):
    problems = []
    plugin_crates = {"rita-builtins", "rita-cli", "rita-console"}
    for manifest in root.glob("plugins/*/rust/Cargo.toml"):
        found = re.search(r'^name\s*=\s*"([^"]+)"', manifest.read_text(), re.M)
        if found:
            plugin_crates.add(found.group(1))
    for crate in ("core", "store"):
        for dep in cargo_toml_deps(root / f"crates/{crate}/Cargo.toml"):
            if dep in plugin_crates:
                problems.append(f"crates/{crate} depends on {dep}. The core does not import plugins or front ends.")
        for path in (root / f"crates/{crate}").glob("**/*.rs"):
            text = path.read_text()
            rel = path.relative_to(root)
            if re.search(r'#\[path\s*=\s*"[^"]*plugins/', text) or re.search(r'include(_str|_bytes)?!\([^)]*plugins/', text):
                problems.append(f"{rel}: pulls plugin source into the core by path.")
            if re.search(r"\buse\s+(rita_builtins|rita_cli|rita_console)\b", text):
                problems.append(f"{rel}: the core uses a front-end or plugin crate.")
    return problems


def check_plugins(root=ROOT):
    problems = []
    for d in sorted(p for p in (root / "plugins").iterdir() if p.is_dir()):
        for needed in ("plugin.toml", "README.md"):
            if not (d / needed).is_file():
                problems.append(f"plugins/{d.name}: {needed} is missing.")
    return problems


def check_bind(root=ROOT):
    problems = []
    wildcard = re.compile(r"""["'](0\.0\.0\.0|\[?::\]?)(:\d+)?["']""")
    for rel, path in files(root):
        if rel.suffix in {".rs", ".py"} and rel.parts[0] in {"crates", "sdk", "plugins"} and "test" not in rel.as_posix():
            for n, line in enumerate(path.read_text(errors="replace").splitlines(), 1):
                if line.strip() == "#[cfg(test)]":
                    break  # tests name the addresses the code must refuse
                if wildcard.search(line):
                    problems.append(f"{rel}:{n}: a wildcard bind address. Listen on 127.0.0.1 or a Unix socket.")
    return problems


CHECKS = [check_core_deps, check_core_imports, check_generic, check_plugins, check_bind]


def self_test():
    """Seed one violation per check in a scratch copy of the relevant files and see each check fail."""
    import shutil
    import tempfile
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="rita-ratchet-"))
    try:
        for part in ("crates/core", "crates/store", "plugins", "orgs", "tools"):
            shutil.copytree(ROOT / part, tmp / part, ignore=shutil.ignore_patterns("target", "__pycache__"))
        seeded = {}
        big = tmp / "rita-too-big"
        with open(big, "wb") as f:
            f.truncate(CFG["binary_bytes_max"] + 1)
        seeded["binary size"] = check_binary_size(big)
        big.unlink()
        manifest = tmp / "crates/core/Cargo.toml"
        manifest.write_text(manifest.read_text().replace("[dependencies]\n", '[dependencies]\nrita-builtins = { path = "../builtins" }\n'))
        seeded["core imports (dependency)"] = check_core_imports(tmp)
        (tmp / "crates/core/src/sneak.rs").write_text('#[path = "../../../plugins/mask/src/lib.rs"]\nmod mask;\n')
        seeded["core imports (path)"] = [p for p in check_core_imports(tmp) if "sneak.rs" in p]
        (tmp / "plugins/mask/src/org.rs").write_text("// for the example" + "corp deployment\n")
        seeded["generic (org module word)"] = check_generic(tmp)
        (tmp / "plugins/mask/src/org.rs").write_text("// tuned for " + "son" + "net\nlet zqx" + "plantedorg = 1;\n")
        before = os.environ.get("RITA_ORG_DENYLIST", "")
        os.environ["RITA_ORG_DENYLIST"] = before + ",zqx" + "plantedorg"
        try:
            found = check_generic(tmp)
        finally:
            os.environ["RITA_ORG_DENYLIST"] = before
        seeded["generic (model name)"] = [p for p in found if "vendor model" in p]
        seeded["generic (hashed org word)"] = [p for p in found if "organisation identifier" in p]
        (tmp / "plugins/mask/src/org.rs").unlink()
        (tmp / "plugins/mask/README.md").unlink()
        seeded["plugin layout"] = check_plugins(tmp)
        (tmp / "crates/core/src/listen.rs").write_text('let addr = "0.0.0.0:8080";\n')
        seeded["bind"] = check_bind(tmp)
        missed = [name for name, problems in seeded.items() if not problems]
        for name in seeded:
            print(f"{'MISSED' if name in missed else 'red   '}  {name}")
        return 1 if missed else 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main():
    if "--self-test" in sys.argv:
        return self_test()
    if "--binary" in sys.argv:
        path = sys.argv[sys.argv.index("--binary") + 1]
        problems = check_binary_size(path)
        print("ratchets: FAIL\n  " + problems[0] if problems else
              f"ratchets: ok (binary {pathlib.Path(path).stat().st_size:,}/{CFG['binary_bytes_max']:,} bytes)")
        return 1 if problems else 0
    problems = [p for check in CHECKS for p in check()]
    if problems:
        print("ratchets: FAIL\n  " + "\n  ".join(problems))
        return 1
    print(f"ratchets: ok (core {len(cargo_toml_deps(ROOT / 'crates/core/Cargo.toml'))}/{CFG['core_direct_deps_max']} direct dependencies)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
