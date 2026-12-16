# mask

A built-in `guard` over rita's one deterministic masking scheme. The scheme (token, key, scopes,
pattern table, leak audit) is described under "Masking" in `proto/README.md`; this plugin is its
Rust side, and `sdk/python/rita_mask` is its Python side. Both read one pattern table
(`sdk/python/rita_mask/table.json`) and pass one set of vectors (`proto/mask/vectors.json`), so a
token from the guard and a token from a Python plugin are the same under the same key.

| Event | What it does |
| --- | --- |
| `session_start` | Compiles the pattern table (about 30 ms, once per process), so the first prompt does not wait |
| `pre_tool` | A tool input that carries a secret is denied (`secret-in-tool-input`). With `pii = "deny"`, personal data too (`pii-in-tool-input`) |
| `prompt` | One context line naming the sensitive values by token, asking the agent not to copy them |
| `post_tool` | The same line when a tool's output carries a secret (and personal data with `pii = "deny"`) |

Actions, for the CLI and the console; every invoke is audited with its arguments hashed:

```sh
rita plugin invoke mask text  --args '{"text": "...", "scope": "session:s1"}'   # {"masked", "findings"}
rita plugin invoke mask leaks --args '{"text": "...", "strict": true}'          # {"kinds"}
```

Tokens look like `<AWS_KEY:1a2b3c4d>` and `<EMAIL:7f0f7592>`; the value never appears in a reason,
a context line or the audit record.

Found: private keys, model-provider and other `sk-`/`pk-`/`rk-` keys, forge and chat tokens, cloud
keys and secrets, JWTs, connection strings, passwords in URLs, `NAME=value` assignments and
`Bearer` values, long hex; as personal data, e-mail addresses, phone numbers, US social security
numbers, card numbers (Luhn-checked), street addresses and zips, public IP addresses, a name after
a cue word ("Hi Dana") and the profile's known people.

```toml
[config.mask]
pii = "deny"            # default "ignore"
salt = "per-org"        # the key while no `mask-key` secret is set; default "rita"
scope = "session"       # tokens differ per session; default "key": stable under the key
emails = false          # rita_mask settings: secrets, emails, phones, street_addresses,
ips = "keep"            #   ips ("keep" turns it off), person_names ("off"),
people = ["Dana Q"]     #   allow_names, allow_emails, name_cues, people
allow_emails = ["bot@example.com", "@example.org"]
```

`allow_emails` lists addresses that are never personal data, such as a bot's commit trailer: an exact
address (any case), or `@domain` for every address at exactly that domain (not its subdomains). A listed
address is no finding: no token, no `pii-in-tool-input`, no context line. The leak audit still counts it.

The key: set the secret `mask-key` (for example `RITA_SECRET_MASK_KEY`, or a file under the secrets
directory). The guard never reveals it: it finds the values and the core makes their tokens (the
`mask.tokens` api verb, audited by name as `secret_masked`), so the key can be marked sign-only
(`[dials] sign_only_secrets = ["mask-key"]`). While it is missing, the core keys tokens with this
guard's `salt`. Outside the core (`simulate`, unit tests) the guard keys them with `salt` itself. A `salt` in a
profile is not secret: anyone who has it can test a guessed value against a token, so set
`mask-key` wherever tokens leave the machine.

What it does not do: rewrite the agent's model output, or a tool's output, in place. A hook reply
can deny, add context or route; it carries no replacement text, and the agent runtime does not let
a hook replace its model's answer or a built-in tool's output. So the guard stops a secret on the
way into a tool and names what it saw by token on the way out. Plugins that call a model
themselves mask both directions with `rita_mask` (the scout rig does).

Source: `src/lib.rs` (the guard) and `src/engine.rs` (the scheme), compiled into the binary by
`crates/builtins`. Test: `rita test mask`.
