# Contributing

## What a machine needs

| Need | Why | Debian / Ubuntu | macOS |
|---|---|---|---|
| Rust, stable (1.85 or newer), with `rustfmt` and `clippy` | the core and the Rust plugins | `curl --proto '=https' -sSf https://sh.rustup.rs \| sh -s -- --profile minimal` | the same |
| A C toolchain (`cc`, a linker) | build scripts and bundled C (`rusqlite`, `ring`) | `sudo apt install build-essential` | `xcode-select --install` |
| Python 3.11 or newer | the Python SDK, plugins and `tools/` | `sudo apt install python3` | `brew install python` |
| `bash`, `git`, `curl` | `make`, the installer, the tests | usually present | usually present |

Rust from rustup lives in `~/.rustup` and `~/.cargo` and is not on `PATH` until you add `~/.cargo/bin` (the
installer offers to; `--no-modify-path` declines). `make setup` checks all of the above and adds
`rustfmt` and `clippy`; it installs nothing system-wide and starts nothing.

```sh
make setup      # the toolchain
make build      # the release binary
make check      # everything CI runs
```

Without a C toolchain, `cargo` fails in the build scripts (`linker 'cc' not found`), and `cargo check`
fails too, since build scripts are linked even then.

## A change

- One branch per change, `make check` green before review.
- Tests come with the change, including one that fails without it (the scaffolds' seeded-red test shows the
  pattern).
- The shared tree names no organisation: `tools/ratchets.py` refuses an organisation identifier anywhere
  outside an organisation's own module. In CI the names it looks for come from secrets
  (`RITA_ORG_DENYLIST`, `RITA_PRIVATE_WORDS`); without them it checks only a neutral planted word.

## A fork

A fork's `release.yml` publishes to the fork itself. Install from it with
`curl -fsSL https://raw.githubusercontent.com/<owner>/rita/main/install.sh | REPO=<owner>/rita CHANNEL=beta bash`,
and `rita update` stays on it.

## Releases

There is no version-bump pull request. Every merge to main that passes `check` is released: the
`release` workflow works out the bump with `tools/release_version.py`, commits the new version on
top of the merged commit, tags it `vX.Y.Z` and publishes it (the beta is refreshed too). The tag
carries the release commit; main is never pushed to, so main's `Cargo.toml` can name an older
version. The tags are the version of record.

The bump is the highest any pull request merged since the last stable tag asks for:

| Asked by | major | minor | patch | no release |
|---|---|---|---|---|
| label | `release:major` | `release:minor` | `release:patch` | `release:none` |
| end of title | `[major]` | `[minor]` | `[patch]` | `[no release]` |
| title prefix | `feat!:`, or `BREAKING CHANGE` in the body | `feat:` | `fix:` or any other `type:` | |
| first word | | Add, New, Introduce, Support, Allow, Enable; `rita <cmd>: ...` | anything else | |

Before 1.0.0 a major change bumps the minor version. A suffix makes a release candidate: the label
`release:rc` or `[rc]` at the end of the title publishes `vX.Y.Z-rc.N` as a pre-release, and the
next merge without it releases the plain `vX.Y.Z`. To pick a version yourself, set it in
`Cargo.toml` in your pull request: a version above the last tag is released as it is.
`python3 tools/release_version.py next --sha HEAD` shows what the next release would be.
