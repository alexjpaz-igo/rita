# Getting started

You need a Unix-like machine, `git`, `make`, stable Rust and Python 3.11 or newer. You do not need an API key, a cluster or a network service: tests use fakes.

Phases 0 and 1 are built on `main`. [status.md](../status.md) lists what is done and what is a stub.

## From a clone to a passing check

```sh
git clone <repository-url> rita && cd rita    # the URL is on the repository page

make setup                  # 1. check the toolchain
make build                  # 2. build target/release/rita
export PATH="$PWD/target/release:$PATH"
rita dev                    # 3. run rita on this checkout
rita plugin new guard foo   # 4. scaffold a plugin
rita test foo               # 5. test it
make check                  # 6. run what CI runs
```

| Step | What it does |
| --- | --- |
| `make setup` | Checks that Rust and Python are present and fetches dependencies. Nothing is installed system-wide and no service is started |
| `make build` | Builds the `rita` binary in `target/release/` |
| `rita dev` | Runs the daemon (the long-running background process) on this checkout. Profiles, policy and plugins reload when you save a file |
| `rita plugin new guard foo` | Writes `plugins/foo/` with a manifest, a handler, a passing test and a test that fails on purpose, to prove the guard can fail. Python by default; `--lang rust` for a built-in |
| `rita test foo` | Runs that plugin's unit tests and scenarios. `rita test --all` runs every plugin |
| `make check` | Lint, tests, conformance, end-to-end scenarios, performance budgets and the ratchets. Exactly what CI runs |

## Choose how you approve

Some rules ask instead of deny: a deploy, `sudo`. Tell rita how you want to answer, in your own terminal:

```sh
rita setup              # explains each choice and saves yours
rita approvals show     # what answers an ask, in each situation
```

| Choice | In one line | Good for |
| --- | --- | --- |
| `chat` | Claude Code's own permission prompt asks you, in the conversation | A personal laptop with Claude Code |
| `token` | You run `rita grant approve <id>` (or use the console) | Shared or production machines. The default |
| `channel` | A coded reply in Slack or Discord | Approving while away |
| `auto` | Allowed and recorded, nobody asked | A throwaway sandbox only |
| `deny` | Nothing can be approved | Locked-down machines |

With `chat`, anyone at the keyboard in that session can approve. That is fine on your own machine.
Production targets, headless agents and policy changes keep needing the token. Change it any time
with `rita setup` or `rita approvals set default token`. Details: [approvals](approvals.md).

## See it block something

```sh
rita up
echo '{"session":"s1","input":{"tool_name":"Bash","tool_input":{"command":"rm -rf /"}}}' \
  | rita hook pre_tool --adapter raw      # a deny, with a reason and a fix
rita audit                                # the record
rita inspect                              # what is loaded, what it blocks, what it costs
```

## Other commands

| Command | What it does |
| --- | --- |
| `rita up`, `rita down` | Start and stop the daemon. It listens on a Unix socket, never a TCP port |
| `rita inspect` | Show what is loaded, what it blocks and what it costs; `--explain` adds advice |
| `rita profile list`, `rita profile show` | List profiles; show the resolved one |
| `rita plugin list` | List plugins and whether the active profile enables them |
| `rita grant list` | Show pending and active grants |
| `rita setup` | Choose how asks are answered on this machine (your terminal only) |
| `rita approvals show`, `rita approvals set` | The approval mode for each context; change one |
| `rita audit` | Show the audit record; `rita audit verify` checks it has not been altered |
| `rita gate <command>` | Ask whether a shell command may run (exit 0 allow, 2 deny, 3 ask) |
| `rita console` | Serve the console on `127.0.0.1:7482`. No pages yet (phase 2) |
| `--profile <name>` | On any command: use this profile; `none` means no profile: zero plugins, core rules off |

Other make targets: `make test`, `make e2e`, `make perf`, `make lint`, `make fmt`.

## Next

- [Try it for a day](a-day-with-rita.md): a morning setup, a working day and an end-of-day review.

- Use it with Claude Code: [claude-code.md](claude-code.md)
- Understand what you are running: [concepts.md](concepts.md)
- Change something: [developing.md](developing.md)
