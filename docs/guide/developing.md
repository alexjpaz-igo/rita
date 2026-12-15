# Developing

The aim is that an edit shows its effect in seconds, and that you only pay for the part you changed.

## The short version

```sh
rita dev          # run from your working tree; reloads on save
# edit something
rita test <name>  # test the plugin you touched
make quick        # lint and tests; add `make e2e E2E=<name>` for one scenario
make check        # everything CI runs
```

`make live` runs rita against a real model (`tests/live/run.py`): a real Claude Code session hooked
to a real daemon must be denied `git commit --no-verify`, and one review lens must review a real diff
and sign a receipt with a real engine. It needs `DEEPSEEK_API_KEY` with `RITA_LIVE_MODEL` (DeepSeek's
Anthropic-compatible endpoint; preferred, and what CI uses) or `ANTHROPIC_API_KEY`. It is never part
of `make check`. Run it locally. The `live` workflow can run it in CI by hand (never on a schedule
or a pull request; skipped when the repository has no key).

CI minutes are billed on this private repository, so CI spends them only where it must: a change
to docs alone (`docs/**`, `*.md`) runs no check, a new push cancels the older run on the same
branch, and the advisory perf-trend job runs on main only.

Local builds are fast: `make` lays a lighter profile over the release one (no LTO, opt-level 1,
incremental), so a change to the core rebuilds in seconds instead of half a minute. The binaries
stay in `target/release`. CI (where `CI=true`) and `FULL=1` build with the full release profile
from `Cargo.toml`. Build a release with `make build FULL=1`; the perf trend check compares with a
baseline measured on a full build, so `make perf-trend` and `make perf-baseline` need `FULL=1`.

![What each kind of change costs](../diagrams/develop-fast.svg)

## What each kind of change costs

| You change | Rebuild? | How to try it | Review needed |
| --- | --- | --- | --- |
| A rule, a policy file, a profile, a skill | No. It is data, reloaded on save | Save, then prompt again | Normal review. Loosening needs the operator token |
| A Python (or other non-Rust) plugin | No | `rita test <name>` | Normal review |
| A Rust plugin | Only that crate | `rita test <name>` | Normal review |
| A new plugin | No, unless it is Rust | `rita plugin new <kind> <name>` gives you one that already passes | Normal review |
| An agent definition | No | `rita agent test <id>` (planned) | Normal review |
| The core (`crates/core`) | Yes, the core | `make check`, which includes the core-loop scenarios (`make e2e`) | Maintainers. Its dependency count and the released binary's size have ceilings in `tools/ratchets.json` (`make size`, full builds only); it has no line ceiling |
| The wire protocol (`proto/`) | Yes, and every SDK | The conformance suite | Maintainers |

If you can do it as a plugin or a profile, do. Changes to the core and the protocol are slow on purpose.

## Adding a plugin

```sh
rita plugin new guard no-force-push
rita test no-force-push
```

The scaffold writes a manifest, a handler, one passing test and one test that is red on purpose. Every guard must be seen to fail once, so that a guard which cannot fail is caught.

Test a handler as a plain function call with the SDK's `simulate`: no agent and no daemon needed. SDKs exist for Rust and Python; Elixir is planned (phase 6). Add `--lang rust` for a built-in plugin; the default is Python. A language with no SDK can read JSON lines from standard input. The contract is in the [plugins reference](../plugins.md).

## Rules for contributions

- Tests need no network, no credentials and no real model. Use the fake model.
- One way to configure: the profile. A plugin reads settings through the core, not from its own environment variables.
- Error messages say what to do next: name the field and the fix.
- Nothing organisation-specific on `main`: no hostnames, people or company names, and no vendor model names (use the aliases `local`, `fast`, `balanced`, `deep`). `make lint` enforces it. That work goes on an organisation branch; see [profiles and branches](profiles-and-branches.md).
- A new behaviour gets one switch with three values: `off`, `shadow`, `enforce`.
- Each plugin directory has a short README: purpose, events, how to test.

## Speed targets

`make perf` measures the hook path and always enforces the absolute budgets (prompt to reply p95 at most 50 ms with the core only, at most 300 ms with a warm router); a budget miss fails it. The 15% regression check against `tests/perf/baseline.json` runs only when the machine is quiet (the 1-minute load average, read before and after measuring, below the number of cores); on a busy machine it prints why it was skipped. `RITA_PERF_TREND=1` (or `make perf-trend`) forces it, `RITA_PERF_TREND=0` skips it. CI checks the budgets on every pull request; its separate trend job is advisory (a regression is a warning on the run, not a failure), because shared runners are too noisy for it to block. Details: [`tests/perf/README.md`](../../tests/perf/README.md). The other targets below are from the design and are not checked yet.

| Step | Target |
| --- | --- |
| Fresh clone to first passing test | 5 minutes |
| Save a rule or profile to seeing it in a session | 1 second |
| One plugin's tests | 30 seconds |
| Rebuild the core after a one-line change | 10 seconds |
| Full CI on a typical pull request | 10 minutes |
| Time rita adds between a prompt and the reply | Budget 50 ms; measured about 3 ms at p95 |

## Where things live

| Path | Holds |
| --- | --- |
| `crates/` | The core, the store, the console and the `rita` CLI |
| `proto/` | The wire protocol as JSON Schema, and the conformance cases |
| `sdk/` | The Rust and Python SDKs |
| `plugins/` | One directory per plugin |
| `profiles/` | Profiles |
| `agents/` | Agent definitions |
| `deploy/` | Files for local, single machine and k3s (placeholders today) |
| `tests/e2e`, `tests/perf` | The core-loop scenarios and the performance budgets |
| `tools/` | The CI ratchets |
| `docs/` | This documentation |

More detail: [architecture](../architecture.md).
