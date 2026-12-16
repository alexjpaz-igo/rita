#!/usr/bin/env bash
# Package a built rita for release: one tarball that runs where it is unpacked.
#
#   tools/package.sh <binary> <name> <outdir>
#   e.g. tools/package.sh target/release/rita rita-0.12.0-x86_64-unknown-linux-gnu dist
#
# Layout (rita finds its root as <prefix>/share/rita, beside <prefix>/bin/rita):
#   <name>/bin/rita
#   <name>/share/rita/{proto,profiles,plugins,sdk/python,themes,orgs,agents,install.sh}
#   <name>/{README.md,LICENSE*}
# Built-in plugins are compiled into the binary; their Rust sources are left out. Python plugins,
# profiles and policy files are read from share/rita at run time.
set -euo pipefail
bin="$1"; name="$2"; out="$3"
here="$(cd "$(dirname "$0")/.." && pwd)"
stage="$(mktemp -d)"; trap 'rm -rf "$stage"' EXIT
dest="$stage/$name"; share="$dest/share/rita"
mkdir -p "$dest/bin" "$share/sdk"
install -m 0755 "$bin" "$dest/bin/rita"
cd "$here"
tar -c --exclude='__pycache__' --exclude='*.pyc' --exclude='target' --exclude='plugins/*/rust' \
    proto profiles plugins themes orgs agents | tar -x -C "$share"
cp -R sdk/python "$share/sdk/python"
find "$share/sdk/python" -name '__pycache__' -prune -exec rm -rf {} +
cp README.md "$dest/"
# `rita update` runs the installer that came with the installed copy.
install -m 0755 install.sh "$share/install.sh"
for f in LICENSE*; do [ -e "$f" ] && cp "$f" "$dest/"; done
mkdir -p "$out"
tar -C "$stage" -czf "$out/$name.tar.gz" "$name"
(cd "$out" && { command -v sha256sum >/dev/null && sha256sum "$name.tar.gz" || shasum -a 256 "$name.tar.gz"; } > "$name.tar.gz.sha256")
echo "$out/$name.tar.gz"
