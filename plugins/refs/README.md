# refs

Closes the loop on stale rules. When a session looks up a tool and it does not exist, and a loaded
rule, skill or agent names that tool, the agent is told which file is stale and how to fix it, and
the miss is recorded so `rita refs check` fails until the file is fixed (or a later session calls
the tool, which shows the miss was transient).

Python, standard library only. Warm tier, on `post_tool` only; it adds context only on a miss of a
cited tool, once per session and name.

## Events and actions

| Name | What it does |
| --- | --- |
| event `post_tool` | Reads the call for a miss: `ToolSearch` `select:` names the answer lacks, or "No such tool available: <name>". Appends each to `<state>/misses.jsonl`; when `<state>/index.json` says a file cites it, returns one line of context naming the file, where its plugin lives, and `rita refs check <plugin>` |
| action `misses` | The recorded misses, newest last (`{"limit": 50}`) |

The index is written by `rita claude-code sync` and `rita refs index`. A rule that names a server
only by pattern (`mcp__sentry__*`) is not blamed for a wrong guess at one of its tools.

```toml
[plugins]
enable = ["refs"]
[switches]
refs = "enforce"        # context is given only when enforcing; shadow records the misses alone
```

Example: `rita plugin invoke refs misses`.

## Test

```sh
target/release/rita test refs     # unit tests and 2 scenarios; seeded red: a cited miss names the rule
```
