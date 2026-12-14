# Architecture

rita sits between an agent and the things it can do. Every event the agent raises (a session
starting, a prompt, a tool call) goes through one small core, which decides, records and answers.

```
  ways in                         the core (crates/core)                    plugins
 ---------                 --------------------------------------        -------------
 Claude Code --hooks--+    |  1. preflight   (session_start)     |
 (plugins/claude-code)|    |  2. policy      core > profile >    |---> built-in  (in-process)
                      |    |                 plugin > control    |---> warm      (resident
 rita CLI ------------+--> |  3. grants      ask / operator only |      process, JSON lines)
 `rita hook <event>`  |    |  4. plugin host deadlines, parallel |---> on-demand (one process
  thin client         |    |  5. decide      strictest wins      |      per call)
                      |    |  6. audit       hashed, chained,    |
 console (127.0.0.1) -+    |                 BEFORE the reply    |      api callbacks:
                           |  7. reply       allow / deny / ask  |<---  config, paths, secrets,
 other agents --raw---+    |  8. meter       after the reply     |      meter, store
                           --------------------------------------
                                  |                    |
                           Unix socket          store trait (crates/store)
                        (daemon, mode 0600)     SQLite | Postgres* | remote*      * stub
```

## The loop

1. An adapter turns the agent's hook payload into a protocol **request** (`proto/README.md`).
   `rita hook` is a thin client: it sends the request to the daemon over a Unix socket. If the
   daemon is down it evaluates the core, the profile's policy and the built-in plugins in its own
   process, then starts the daemon for next time.
2. **Policy** is deny-only JSON rules in four layers (core, profile, plugin, control plane). Every
   layer is evaluated and the strictest answer wins. A layer can add a rule; it cannot remove or
   redefine one from above. A rule with a `grant` asks instead of denying.
3. **Grants** lift exactly the rule that names them, for one session or for a time (eight hours
   at most). Only the operator can approve: at a terminal, with no agent marker in the
   environment, and with the operator token, which the daemon checks.
4. The **plugin host** calls every plugin subscribed to the event, in parallel, each with a
   deadline. Only guards and gates may deny; only routers may route. A crash or a timeout is "no
   opinion", unless the plugin is required, in which case it is a denial. Routers are the one
   exception to "in parallel": on a prompt they run as a chain, in the order the profile enables
   them, and each is handed the decision of the one before it, so the last enforced router has
   the last word and two routers never give the agent two answers.
5. One **audit** row is written before the reply leaves. It holds a hash of the input, never the
   input. Rows are hash-chained and the table refuses updates and deletes. `rita audit receipt`
   signs a row with the instance's ed25519 key.
6. The **reply** carries the decision, the rule, the reason with a fix, any context, and the
   router's `decision/v1` record for this prompt.

## Profiles and switches

A profile (`profiles/<name>/profile.toml`) says which plugins load, which policy files apply, and
each feature's switch: `off`, `shadow` (runs and is recorded, not applied) or `enforce`. A profile
can extend another and can only tighten it. A profile that does not validate is not partly
applied: tool calls are denied until it is fixed. Changes are picked up without a restart.

## What is where

- `crates/core` knows no plugin by name. Built-in plugins are compiled in by
  `crates/builtins/build.rs`, which scans `plugins/*/plugin.toml`.
- CLI subcommands, console routes and store migrations are likewise one file each, found by a
  build script. Adding a feature does not edit a shared file.
- `proto/` is the contract: the spec, JSON Schemas and conformance cases that both SDKs pass.

## Trust boundaries, honestly

The agent usually runs as the same OS user as the operator. So file permissions alone do not
protect the audit store or the operator token. What stands in the way is: core policy denies tool
calls that name those files or directories (under a profile that switches the core rules on: they
are opt-in until v1.0.0, and the `secure` profile enforces all of them), the grant commands refuse
without a terminal or with an agent marker, and every grant write needs the token. Running agents as a separate OS user turns
the 0600 modes into a hard boundary; that is the recommended setup for unattended agents.
Plugin capabilities (`network`, `writes`) are declared and shown by `rita inspect`, but plugin
processes are not sandboxed yet (see `status.md`).
