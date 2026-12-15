# rita-sdk (Python)

Write rita plugins in Python. Standard library only.

- `rita_sdk`: the plugin side of the wire protocol (`proto/`): hooks, replies, config, the `api` verbs.
- `rita_channel`: chat channels (approval prompts, redaction, a conformance kit).
- `rita_mask`: the shared masking table.

A plugin run by rita needs nothing installed: rita puts its own copy (`share/rita/sdk/python` in a
release, `sdk/python` in a checkout) on the plugin's `PYTHONPATH`, and `rita test <plugin>` does the
same for the plugin's tests. Install the wheel only for an add-on's own tooling, editor or type checker:

```sh
pip install https://github.com/alexjpaz/rita/releases/download/v0.10.0/rita_sdk-0.10.0-py3-none-any.whl
# or point at the copy beside the installed rita:
export PYTHONPATH="$(rita paths sdk-python)"
```

Keep the wheel's version equal to the rita you run against.
