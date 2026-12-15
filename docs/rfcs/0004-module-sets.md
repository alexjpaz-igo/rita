# RFC 0004: modules as one locked set, changed in one step

- Status: proposed 2026-12-15 at the operator's request; open to review; built in the phases below
- Scope: config.toml `[modules]`, a lock file, rita-owned module checkouts, `rita module`, the
  engine's search paths and reload, `rita policy approve`, `module.toml`, `setup-rita` in module CI
- Not in scope: a module registry or index; signing modules; containers (RFC 0002 level 4)

## Summary

RFC 0002 says capabilities come from modules and that modules compose. In practice a machine today
composes them by hand: each module is a git clone the operator keeps somewhere, listed in
`profile_path` / `plugin_path`, and updated one `git pull` at a time. rita judges every state those
pulls pass through. A change that is safe as a whole (a plugin moves from one module to another, and
the profile that enables it moves with it) is not safe in any one of its steps, so rita holds it as a
loosening, and the operator has to work out the order and approve something they did not mean.

This RFC makes the **set of modules** the unit of change. The operator declares which modules a
machine runs and where they come from. rita fetches them into checkouts it owns, pins each to a
commit in a lock file, and switches the whole set at once. Before it switches, it loads the active
profile against the new set and judges that one load against the approved policy: one diff, one
decision, one approval if it loosens. The daemon never sees a half-updated machine.

Local development is not traded for this. A module can still come from a working tree that reloads
on save (`link`), an edit across several repositories can be judged as one (`link --hold`), and a
throwaway daemon can try a change away from the live policy (`rita dev --module`).

## What goes wrong today

A worked example, with neutral names. Module `core-pack` ships plugin `voice`. A merge moves `voice`
into a new module `voice-pack`, and module `operator-pack` (which holds the operator's profile)
switches its profile to take `voice` from there. Three repositories changed; the policy did not.

| Step the operator takes | What rita loads | What rita decides |
| --- | --- | --- |
| `git pull` in `core-pack` | `voice` is gone (nothing provides it) | the switch `voice = enforce` was dropped: **loosens**, held |
| add `voice-pack` to `plugin_path` | `voice` is back | the held change is withdrawn, if every step was done in the right order |
| `git pull` in `operator-pack` | same | nothing, or another held change if the order was different |

Four things make this painful, and each is a core gap, not a module bug:

1. **No unit of change.** Each clone is updated on its own and the daemon reloads on any file it
   watches, so intermediate states are judged as if they were intended.
2. **No ordering.** Nothing records that `core-pack`'s new commit needs `voice-pack`. The operator
   (or an agent) has to know.
3. **No "moved".** Policy facts are keyed by plugin name, so a move *is* neutral, but only when one
   load sees the plugin in its new home. Nothing tells the operator that a "removed" plugin went
   somewhere.
4. **Live clones are both the source and the running copy.** Editing or switching a branch in a
   clone on the search path changes the running policy (and, before 0.9.0, a held change could deny
   every tool call until approved).

Clean-machine setup is the same problem from zero: ten manual steps to clone, place and order
modules, which is why a one-command bootstrap was asked for.

## Decision

### Declare the set: `[modules]` in config.toml

```toml
[modules.core-pack]
source = "https://github.com/example/core-pack"   # any git URL, or a local path
ref = "main"                                      # branch, tag or commit to follow

[modules.voice-pack]
source = "https://github.com/example/voice-pack"
ref = "v1"

[modules.operator-pack]
source = "https://github.com/example/operator-pack"
ref = "main"
```

Order does not matter; rita works it out. `profile_path` and `plugin_path` keep working and are
searched after the module set, so nothing breaks on upgrade.

### Pin it: `modules.lock`

`~/.config/rita/modules.lock` (TOML, written only by rita) records, per module, the resolved commit,
the tree hash, what the module provides (profiles, plugins, rule ids) and what it requires. The lock
is what the machine runs; config.toml is what it follows. The lock can be committed to a dotfiles
repo, so two machines run the same set.

### Own the checkouts, switch by generation

- Each module at each commit is checked out once, read-only, under
  `~/.local/state/rita/modules/<name>/<commit>/`. rita never edits these, and neither should anyone
  else: they are not where work happens.
- A **generation** is one complete set: `state/modules/generations/<id>.json` names, per module, the
  checkout and the directories it provides. `state/modules/current` names the generation in force,
  written by an atomic rename.
- The engine's profile and plugin search reads the current generation first (then `profile_path`,
  `plugin_path`, the config directory and the root, as today). The watch list holds `current`, not
  the files of every checkout, because a checkout never changes. A reload happens when the
  generation switches, once.
- Old generations are kept (default: the last five) so `rita module rollback` is a rename.

### Change it in one step: `plan`, then `apply`

`rita module plan` fetches every module to its `ref`, builds the candidate generation without
switching to it, loads the active profile against it in-process, and calls the engine's existing
`judge` against the approved policy. It prints:

- per module: old commit → new commit, with the merged pull request titles when the host offers them
- plugins **added**, **removed** and **moved** (same name, now provided by another module; a move is
  not a policy change and says so)
- the one policy diff, and whether it tightens, is neutral or loosens
- problems that stop the plan: a plugin the profile enables that no module provides, a name two
  modules provide, a module whose `requires` is not met, a profile that does not load

`rita module apply` runs the same plan and then:

| The plan | What `apply` does |
| --- | --- |
| has a problem | changes nothing and names the fix ("`voice` was removed from `core-pack` and nothing provides it; `core-pack` says it moved to `voice-pack`: add `[modules.voice-pack]`") |
| is neutral or tightens | switches the generation; the daemon reloads once; audited `module_applied` |
| loosens | opens **one** pending policy change for the candidate generation (its diff is the plan's diff) and does not switch. `rita policy approve <id>` (terminal, console or chat code, as today) switches the generation; reject drops the candidate. The running generation stays in force throughout, so nothing is blocked while it waits |

An agent may run `plan` and `apply`. It can never approve; that stays the operator's, through the
existing paths. `rita module update [<name>]` is `apply` with fresh fetches; `rita module add
<source>` and `remove <name>` edit `[modules]` and then plan the result, so adding a module is
judged like any other change (RFC 0002's "starts off" still applies: a new module's plugins are
enabled only by a profile).

### Modules say what they need: `module.toml`

RFC 0002's `module.toml` gains three tables that `plan` reads:

```toml
[module]
name = "core-pack"

[provides]                      # defaults: profiles = "profiles", plugins = ["plugins", "skills"]
profiles = "profiles"
plugins = ["skills"]

[requires]                      # another module in the set, at or after a commit or version
operator-pack = ">= 2b4c9e1"

[moved]                         # a plugin this module used to ship, and where it went
voice = "voice-pack"
```

`[moved]` is what turns today's "removed, loosens, held" into a plan error with the fix in it, or,
when the target module is in the set, into a "moved" line and no change at all.

### Check it where it changes: `rita module check`

`rita module check` loads a module together with the modules it names in `[requires]` (at their
current `ref`) and fails on the same problems `plan` stops on. `setup-rita` runs it in a module's CI,
so a pull request that drops a plugin without a `[moved]` entry, or without the companion change,
fails before it merges instead of on the operator's machine afterwards.

### Local development stays first-class

Pinning is for running a machine, not for working on a module. Every way of working on a module
today keeps working, and gets safer:

**Link a working tree into the live machine.** `rita module link <name> [<path>]` makes that module
come from a git working tree (default: the clone it was adopted from) instead of a checkout, on this
machine, until `rita module unlink <name>`. A linked module is watched file by file, as clones are
today: edit, save, and the next event uses it. Several modules can be linked at once, and `plan`
reads linked modules from their working trees, so `rita module plan` shows what the current edits
would do to the policy before anything is committed. `unlink` goes back to the locked commit in one
switch. Linked modules are named in `rita module status`, `rita status`, `rita init --check` and the
console, so a linked module is a deliberate, visible state.

**Hold a change that spans repositories.** `rita module link --hold` stops a linked module reloading
on save; `rita module reload` reads every held link in one load, judged once. Moving a plugin from
one module to another while working on both is one judgement, not one per save.

**Try it away from the live policy.** `rita dev --module <path>...` (today `rita dev` runs a
throwaway daemon on a rita checkout) runs a throwaway daemon with its own home: the machine's module
set, with the given working trees linked over it. It prints the environment to point a Claude Code
session at it, as `rita dev` does. Nothing it loads touches the live machine's approved policy, so a
loosening can be tried there without an approval; making it real still goes through the live
machine's `plan` and `apply`.

**Check before pushing.** `rita module check` run inside a module's working tree checks it with the
rest of the machine's set (linked trees where linked, the lock elsewhere): the same check its CI
runs, so a missing `[moved]` or companion change is found before the pull request.

**Agents work in worktrees.** A linked path is one directory. Branch work in another worktree of the
same repository does not touch the running policy until it is linked or merged and applied, so an
agent experimenting in a branch cannot hold the profile by accident.

### Adopt what is there: `rita module adopt`

For a machine that already lists clones in `profile_path` / `plugin_path`: `rita module adopt` reads
each listed directory's repository, writes `[modules.<name>]` with its remote and branch, locks it
at the clone's current commit, and builds the first generation from those commits. Because the files
are byte-identical, the load has the same facts and sources as the approved policy: adopting is not a
policy change. The paths are then removed from `profile_path` / `plugin_path` (kept in a backup), and
the clones stay where they are, free to be worked in, or linked. `rita module adopt --linked` adopts
and links every module at once, so a development machine keeps today's behaviour (edits apply on
save) while gaining the lock, `plan` and `check`.

### A machine from one command

With the set declared, a clean machine is: install rita, put config.toml (and optionally
modules.lock) in place, `rita module apply`, `rita claude-code sync --register`. The first apply on
a machine with nothing approved records the result as approved, as the engine does today. This
covers the bootstrap that was asked for; a fuller machine manifest (secrets, services) can build on
it later.

## Alternatives considered

- **Pull in the right order (documentation or a script).** What is done today; it needs the
  operator to know the order, and a script per machine. Rejected: the knowledge belongs in the
  modules (`[requires]`, `[moved]`), and the switch in rita.
- **Pause the daemon's reload while pulling.** Fixes intermediate states, not ordering or "moved",
  and leaves a window where the files on disk and the policy in force differ silently. Rejected.
- **One repository for every module.** Makes the set atomic by making it one thing, but loses
  separate ownership, access and release cadence, which is why the modules were split. Rejected.
- **Git submodules or a meta-repository.** Pins a set, but rita still sees the clones change file by
  file, and knows nothing about moves or requirements. Rejected as the mechanism; a lock file
  committed to a dotfiles repository gives the same pinning.
- **Let the policy judge plugin moves by content hash.** Facts are keyed by name already; the gap is
  the intermediate state, not the comparison. Not needed.

## Phases

1. **Lock, checkouts, generations, adopt, link.** `[modules]`, `modules.lock`, rita-owned
   checkouts, generations and `current`, the engine searching the current generation,
   `rita module status`, `adopt` (and `--linked`), `link` / `unlink`, `rollback`. Local development
   ships with the lock, never after it. Exit: a machine adopted from its clones runs unchanged (same
   approved facts, no pending change); an unlinked clone can be edited without touching the running
   policy; a linked clone reloads on save as today.
2. **Plan and apply.** `plan` with the added / removed / moved report and the one judged diff;
   `apply` switching on neutral or tightening; a loosening plan as one pending change that
   `rita policy approve` switches; console Policy page shows the module diff. Exit: the worked
   example above (three repositories, one move) is one `apply`, with no change held, in an e2e
   scenario.
3. **`module.toml` requires and moved; `rita module check`; `setup-rita`.** Exit: a module pull
   request that drops a plugin without `[moved]` fails its own CI.
4. **Hold, dev, add, remove, bootstrap.** `link --hold` and `rita module reload`,
   `rita dev --module`, `add` / `remove`, the clean-machine path, and a Modules page in the console
   (status, linked modules, plan). Exit: a clean machine reaches a
   working profile with `rita module apply` and no hand-placed paths.

## Open questions

- Should `apply` run on a schedule (follow `ref` automatically), or only when asked? Proposed: only
  when asked, with `rita module plan --quiet` usable from a timer that alerts when an update waits.
- How long are old checkouts and generations kept? Proposed: the last five generations and every
  checkout they name.
- Should the lock record the rita version the set was planned with, so `rita update` and `rita
  module apply` are planned together? Proposed: yes, as `requires_rita` per module, checked by plan.
