# Writing a plugin

A plugin is a directory with a manifest. It subscribes to events, and answers each with nothing
(no opinion), a denial, context for the model, or a route. It can also offer named actions. The
contract is `proto/README.md`; this page is the short path.

## Tiers

| Tier | Runs as | Use it for | Language |
| --- | --- | --- | --- |
| `builtin` | Code in the `rita` binary | Guards on the hot path that must work with no daemon | Rust |
| `warm` | A resident process, JSON lines on stdio | Routers and guards that need state or libraries | Any (Python SDK provided) |
| `on_demand` | One process per call | Rare, slow work: infra, review, channels | Any |

## Python, step by step

```sh
make build
target/release/rita plugin new guard no-fridays       # creates plugins/no-fridays/
target/release/rita test no-fridays                   # unit tests and scenarios: green
```

You get:

```
plugins/no-fridays/
  plugin.toml          the manifest: kinds, tier, events, capabilities, declared cost, actions
  README.md            what it is for, its events, one example (required)
  main.py              the handlers
  tests/test_plugin.py unit tests using rita.simulate (no rita process needed)
  scenarios/*.json     cases `rita test` runs through the real plugin host; one is seeded red
```

1. Write the handler in `main.py`:

   ```python
   import rita_sdk as rita

   @rita.on("pre_tool")
   def check(event):
       if "deploy" in event.command and rita.api.config("freeze"):
           return rita.deny("Deploys are frozen.", rule="freeze", fix="Wait for the freeze to end.")
       return None            # no opinion

   if __name__ == "__main__":
       rita.run()
   ```

   Also available: `rita.context("text")`, `rita.route("fast", kind=..., reason=...)` (routers only),
   `@rita.action("name")`, and `rita.api` (`config`, `path`, `secret`, `meter`, `store_get`,
   `store_put`). The SDK is one file, standard library only.
2. Declare what it uses in `plugin.toml`: the events under `[capabilities] events`, and `store`,
   `meter`, `secrets` if it calls those. An undeclared call is refused.
3. Test it. A unit test: `rita.simulate("pre_tool", {...}, config={"freeze": True})`. A scenario
   (`scenarios/denies-deploy.json`):

   ```json
   {"name": "denies a deploy during a freeze", "event": "pre_tool",
    "input": {"tool_name": "Bash", "tool_input": {"command": "./deploy.sh"}},
    "config": {"freeze": true}, "expect": {"decision": "deny", "rule": "freeze"}}
   ```

   Keep the red test: one input the guard stops, next to one it lets through.
4. Turn it on in a profile, in shadow first:

   ```toml
   [plugins]
   enable = ["no-fridays"]

   [switches]
   no-fridays = "shadow"      # recorded, not applied; `enforce` when the record looks right

   [config.no-fridays]
   freeze = true
   ```

   `rita inspect` then shows its switch, declared cost and measured time; `rita audit` shows
   `shadow_deny` rows for what it would have stopped.

A plugin outside the checkout lives in `~/.config/rita/plugins/<name>/` or any directory on
`RITA_PLUGIN_PATH`.

## Rust, step by step

```sh
target/release/rita plugin new guard no-fridays --lang rust
make build && target/release/rita test no-fridays
```

A built-in plugin is `plugins/<name>/src/lib.rs` with `tier = "builtin"` in its manifest. It is
compiled into the binary by `crates/builtins/build.rs`; you do not register it anywhere.

```rust
use rita_sdk::{EventKind, Handlers, Plugin, Reply};

pub fn plugin() -> impl Plugin {
    let mut p = Handlers::new("no-fridays");
    p.on(EventKind::PreTool, |req, api| {
        if req.command().contains("deploy") && api.config("freeze").as_bool() == Some(true) {
            return Reply::deny("Deploys are frozen.").rule("freeze").fix("Wait for the freeze to end.");
        }
        Reply::none()
    });
    p
}
```

Use `rita_sdk::shell::simple_commands` to look at the programs a command line really runs, so that
`bash -c '...'` does not hide one and a quoted mention does not trip the guard. Unit tests use
`rita_sdk::simulate`. A built-in may only depend on `rita-sdk`, `serde_json` and `regex`.

A standalone Rust plugin (warm or on-demand) is a crate at `plugins/<name>/rust/` that calls
`rita_sdk::stdio::run_stdio`; see `plugins/echo-rs`.

## Actions

Declare `[actions.<name>]` in the manifest (with `grant = "..."` if the operator must approve it,
and a `deadline_ms`), handle it with `@rita.action` or `Plugin::invoke`, and call it with
`rita plugin invoke <plugin> <action> --args '{...}'`. Calls are capability-checked and audited.

A plugin of kind `app` may also declare `[console]` (`nav = [{path, label, order}]`, `links = [{url,
label}]`) and mark actions `operator = true` (with an optional `confirm = "<question>"`): its
`page` action returns a view the console renders at `/x/<plugin>/<path>`, and operator actions are
posted from those pages by the operator only. See "Console pages" in `docs/guide/plugins.md` and
"Views" in `proto/README.md`; build views with `rita.view` (Python) or `rita_sdk::view` (Rust).

## Rules for plugins

- Deny-only: a plugin can add a denial, never lift one.
- Meet your deadline. Late is the same as silent; if the plugin is required, silent denies.
- Never print secrets. Ask for a handle (`rita.api.secret`) and reveal it only where it is used.
- Declare the context tokens you add under `[cost]`; `rita inspect` reports them.
- No organisation identifiers and no vendor model names in shared plugins (CI checks).
