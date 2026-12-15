# rita

A control plane for agents: a small Rust core and plugins over one wire protocol.
Status and what is a stub: `docs/status.md`. Design: `docs/architecture.md`.

## Layout

| Path | What |
| --- | --- |
| `proto/` | Wire protocol v1: spec, JSON Schemas, conformance cases. The contract. |
| `crates/core` | Event loop, policy, grants, audit, receipts, meter, secrets, plugin host, profiles |
| `crates/store` | The `Store` trait; SQLite (working), Postgres and remote (stubs); backend suite |
| `crates/builtins` | Generated registry of built-in plugins (scans `plugins/*/plugin.toml`) |
| `crates/cli` | The `rita` binary. One file per subcommand in `src/commands/` |
| `crates/console` | HTTP console (loopback or this node's tailnet address). One file per route in `src/routes/` |
| `sdk/rust`, `sdk/python` | Plugin SDKs (Python: standard library only) |
| `plugins/<name>/` | One directory per plugin: `plugin.toml`, `README.md`, code, `scenarios/` |
| `profiles/<name>/` | `profile.toml` and policy files. `minimal`, `default`, `secure` (core rules are opt-in until v1.0.0; `secure` enforces them) |
| `orgs/<org>/` | Organisation modules. Only `example` lives on `main` |
| `tests/e2e`, `tests/perf` | Scenario suite against the real binary; performance budgets and baseline |
| `tools/` | CI ratchets and the scaffold check |

## Build and test

```sh
make build      # release binary: target/release/rita
make test       # cargo tests, Python SDK tests, conformance (both SDKs), plugin scenarios
make e2e        # tests/e2e: real binary and daemon, fake agent, zero plugins and `minimal`
make perf       # tests/perf: budgets and regression against tests/perf/baseline.json
make lint       # rustfmt, clippy -D warnings, Python compile check, ratchets
make check      # all of the above; this is exactly what CI runs
make quick      # the inner loop: lint and test only
make live       # opt-in, costs money: a real model through rita (tests/live)
```

Locally, `make` builds fast (no LTO, opt-level 1, incremental; still in `target/release`) and
`make perf` checks only the budgets. CI and `FULL=1` build with the full release profile: use
`FULL=1` for a release, before landing, and for `make perf-trend` / `make perf-baseline`.

One plugin: `target/release/rita test <name>`. One e2e scenario: `make e2e E2E=<name>`.

## Rules every part follows

1. **Deny-only.** Policy layers and plugins add denials. Nothing below the core can allow what a
   layer above denies. A profile or policy file that does not load, or a reload that loosens,
   is never applied: the daemon keeps the last good policy, a process with none in memory puts
   the approved policy back from the store, and only when there is none on record (or it cannot
   be put back) does it deny everything; it never falls back to less.
2. **Fail closed where it blocks, open where it hints.** A required plugin that crashes or times
   out denies. An optional plugin or a router that fails has no opinion.
3. **Audit before reply.** One row per event, inputs as hashes, written before the answer leaves.
   If it cannot be written, blocking events are denied.
4. **Only the operator loosens.** A saved edit that loosens the standing policy waits for
   `rita policy approve`. Grants and any write that loosens need a terminal, no agent
   marker in the environment and the operator token. Never add a path around `operator::verify`.
5. **One switch per feature:** `off`, `shadow`, `enforce`. Missing means off, with an alert.
6. **No shared-file edits to add a thing.** Plugins, CLI subcommands, console routes, store
   migrations, e2e scenarios and conformance cases are discovered by directory. If adding one
   makes you edit a list, fix the discovery instead.
7. **The core stays small and generic.** `crates/core` does not name or import a plugin, and has
   dependency ceilings and a ceiling on the released binary's size (`tools/ratchets.json`); there is
   no line ceiling: keep its responsibilities few, not its lines few. No organisation identifiers and no vendor
   model names on `main`: models are aliases (`local`, `fast`, `balanced`, `deep`).
8. **Every guard has a red test:** one input it stops, next to one it lets through.
9. **Local only.** Nothing binds beyond 127.0.0.1 or a Unix socket. Tests use no network.
10. **Messages name the fix.** A denial says what was blocked, by which rule, and what to do instead.

## Add a plugin

```sh
target/release/rita plugin new guard my-guard            # Python, warm process
target/release/rita plugin new guard my-guard --lang rust  # built into the binary
target/release/rita test my-guard                         # its unit tests and scenarios
```

The scaffold has a passing test and a seeded-red scenario. Enable it in a profile
(`[plugins] enable`, `[switches] my-guard = "shadow"`). Step by step: `docs/plugins.md`.

Other extension points (each is "add one file"): CLI subcommand `crates/cli/src/commands/<name>.rs`;
console route `crates/console/src/routes/<name>.rs`; store migration
`crates/store/migrations/NNNN_<name>.sql`; e2e scenario `tests/e2e/scenarios/<name>/scenario.py`;
conformance case `proto/conformance/cases/NN-<name>.json`.
