#!/usr/bin/env python3
"""The core-loop e2e suite. A scenario is a directory: add one by adding scenarios/<name>/scenario.py.

    tests/e2e/run.py                      every scenario, with zero plugins and with `minimal`
    tests/e2e/run.py --mode zero grant    one mode, scenarios whose name contains "grant"
    tests/e2e/run.py --deploy single      the daemon started the way deploy/single starts it

A scenario module defines `run(t)` and, to prove it can fail, `red(t)`: the same checks against a
setup with the guard taken away. `red` must raise AssertionError; if it passes, the scenario fails.
A scenario with `KNOWN_GAP = "<what is missing; when and how it gets fixed>"` asserts the secure
behaviour rita does not have yet: its failure is reported as `gap`, not as a failure, and once it
passes the suite fails until the marker is removed (so a fixed gap cannot stay marked).
Set `DAEMON = False` to start with no daemon. Needs a release build (`make build`). No network.
"""
import argparse
import importlib.util
import pathlib
import sys
import time
import traceback

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "lib"))
import harness  # noqa: E402

MODES = ("zero", "minimal")


def load(path):
    spec = importlib.util.spec_from_file_location(f"scenario_{path.parent.name.replace('-', '_')}", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def attempt(module, fn_name, mode):
    t = harness.T(mode, core=getattr(module, "CORE", False))
    try:
        if getattr(module, "DAEMON", True):
            t.up()
        getattr(module, fn_name)(t)
        return None
    except Exception:  # an assertion, or a reply that lacks what the scenario reads
        return traceback.format_exc()
    finally:
        t.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--mode", choices=MODES, action="append")
    ap.add_argument("--deploy", choices=("local", "single"), default=harness.DEPLOY,
                    help="how the daemon is started: `rita up` (local), or as deploy/single/rita.service runs it")
    ap.add_argument("filter", nargs="*", help="run scenarios whose name contains any of these")
    args = ap.parse_args()
    harness.DEPLOY = args.deploy
    if not harness.RITA.exists():
        sys.exit(f"{harness.RITA} not found: run `make build` first.")
    paths = sorted((HERE / "scenarios").glob("*/scenario.py"))
    if args.filter:
        paths = [p for p in paths if any(f in p.parent.name for f in args.filter)]
    failed, gaps, ran, reds = [], [], 0, 0
    started = time.time()
    for path in paths:
        module = load(path)
        name = path.parent.name
        for mode in args.mode or MODES:
            if mode not in getattr(module, "MODES", MODES):
                continue
            ran += 1
            t0 = time.time()
            problem = attempt(module, "run", mode)
            label = f"{name} [{mode}]"
            gap = getattr(module, "KNOWN_GAP", None)
            if gap:
                # The scenario asserts the secure behaviour rita does not have yet: failing is the
                # expected state and is reported, passing means the gap is closed and the marker goes.
                if problem:
                    gaps.append(label)
                    print(f"gap   {label}  ({time.time() - t0:.1f}s): {gap}")
                else:
                    failed.append(label)
                    print(f"FAIL  {label}: the known gap is closed. Fix: remove KNOWN_GAP from {path.relative_to(HERE)}.")
                continue
            if problem:
                failed.append(label)
                print(f"FAIL  {label}\n{problem}")
                continue
            note = ""
            if hasattr(module, "red"):
                reds += 1
                if attempt(module, "red", mode) is None:
                    failed.append(label)
                    print(f"FAIL  {label}: the seeded failure did not turn the scenario red")
                    continue
                note = ", seen red"
            print(f"ok    {label}  ({time.time() - t0:.1f}s{note})")
    print(f"\ne2e [{args.deploy}]: {ran - len(failed) - len(gaps)}/{ran} scenario runs pass ({len(paths)} scenarios x modes; {reds} seeded-red checks) "
          f"in {time.time() - started:.0f}s")
    if gaps:
        print(f"known gaps ({len(gaps)}, to close before v1.0.0): " + ", ".join(gaps))
    if failed:
        print("failed: " + ", ".join(failed))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
