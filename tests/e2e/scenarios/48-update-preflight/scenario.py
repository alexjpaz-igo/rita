"""`rita update` asks the new release about the policy before it replaces anything. The release is
staged, its `rita policy preflight` runs against this machine's profile and store, and only a policy
that matches or tightens the one in force is installed. A loosening is shown line by line and the
install is left as it was; `--accept-policy-change` from the operator's terminal installs anyway and
approves nothing. An agent cannot pass it. The fake release is this build, served from a file URL."""
import hashlib
import os
import platform
import pty
import shutil
import subprocess
import tarfile

from harness import ROOT, RITA
from policy_change import WGET, denies, pending, start

DAEMON = False
TARGETS = {("Linux", "x86_64"): "x86_64-unknown-linux-gnu", ("Linux", "aarch64"): "aarch64-unknown-linux-gnu",
           ("Linux", "arm64"): "aarch64-unknown-linux-gnu", ("Darwin", "arm64"): "aarch64-apple-darwin"}


def name():
    return "rita-" + TARGETS[(platform.system(), platform.machine())]


def package(root):
    """`<root>/<name>/bin/rita` and `share/rita/install.sh`, as a release tarball unpacks."""
    pkg = root / name()
    (pkg / "bin").mkdir(parents=True)
    (pkg / "share/rita").mkdir(parents=True)
    shutil.copy(RITA, pkg / "bin/rita")
    shutil.copy(ROOT / "install.sh", pkg / "share/rita/install.sh")
    return pkg


def release(t):
    """A release served from a file URL: the tarball and its sha256."""
    rel = t.dir / "release"
    package(rel / "stage")
    tar = rel / f"{name()}.tar.gz"
    with tarfile.open(tar, "w:gz") as tf:
        tf.add(rel / "stage" / name(), arcname=name())
    (rel / f"{tar.name}.sha256").write_text(f"{hashlib.sha256(tar.read_bytes()).hexdigest()}  {tar.name}\n")
    return "file://" + str(rel)


def install(t):
    """The release in force, laid out as install.sh lays it out, with a marker an update removes."""
    base = t.dir / "opt/rita"
    shutil.rmtree(base, ignore_errors=True)
    pkg = package(base)
    (pkg / "IN-FORCE").write_text("the release in force\n")
    return pkg


def update(t, pkg, *args, operator=False):
    env = dict(t.operator_env if operator else t.env, RITA_RELEASE_URL=t.url, BIN_DIR=str(t.dir / "bin"))
    if not operator:
        p = subprocess.run([str(pkg / "bin/rita"), "update", *args], capture_output=True, text=True, env=env, cwd=t.workspace)
        return p.returncode, p.stdout + p.stderr
    master, slave = pty.openpty()
    try:
        p = subprocess.run([str(pkg / "bin/rita"), "update", *args], stdin=slave, capture_output=True, text=True, env=env, cwd=t.dir)
    finally:
        os.close(master)
        os.close(slave)
    return p.returncode, p.stdout + p.stderr


def replaced(pkg):
    return not (pkg / "IN-FORCE").exists()


def staged_left(t):
    return [p.name for p in (t.dir / "opt").iterdir() if p.name.startswith(".rita-update")]


def check(t, loosen):
    t.url = release(t)
    start(t)
    pkg = install(t)
    code, out = update(t, pkg)
    assert code == 0 and replaced(pkg) and "policy preflight: same" in out, out
    assert (t.dir / "bin/rita").resolve() == (pkg / "bin/rita").resolve(), "the binary is linked where BIN_DIR says"

    pkg = install(t)
    if loosen:
        # Saved with nothing running, so nothing has judged it yet: only the new release's preflight sees it.
        net = t.home / "profiles/e2e/policy/net.json"
        net.write_text('{"rules": [' + __import__("json").dumps(WGET) + "]}")
    code, out = update(t, pkg)
    assert code == 1 and not replaced(pkg), f"a loosening must stop the install: {out}"
    assert "removed: rule no-curl" in out and "[loosens]" in out and "not installed" in out, out
    assert "rita policy approve" in out and "--accept-policy-change" in out, out
    assert not staged_left(t), staged_left(t)

    code, out = update(t, pkg, "--accept-policy-change")
    assert code == 1 and not replaced(pkg) and "operator" in out, f"an agent cannot accept: {out}"

    code, out = update(t, pkg, "--accept-policy-change", operator=True)
    assert code == 0 and replaced(pkg) and "approves nothing" in out, out
    assert not staged_left(t)
    # Installed, not approved: the change waits and the approved rule still denies.
    assert pending(t) is not None and denies(t, "curl") and t.bash("ls")["decision"] == "allow"


def run(t):
    check(t, loosen=True)


def red(t):
    # Seeded failure: nothing loosens, so the update installs and the refusal never comes.
    check(t, loosen=False)
