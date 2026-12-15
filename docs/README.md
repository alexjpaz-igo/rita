# rita documentation

Start with [concepts](guide/concepts.md) if you are new, or [getting started](guide/getting-started.md) if you want to run it.

rita is early. Phases 0 and 1 are built; pages say "planned" or "in progress" where a feature is specified but not on `main`. [status.md](status.md) is the record of what works today.

## Guide

| Page | In one line |
| --- | --- |
| [Concepts](guide/concepts.md) | The core, plugins, profiles, grants and the loop, with diagrams |
| [Getting started](guide/getting-started.md) | The five commands, from a fresh clone to a passing test |
| [Using rita from Claude Code](guide/claude-code.md) | Installing the plugin, what it does on each prompt and tool call, answering an ask |
| [Approvals](guide/approvals.md) | Grants versus standing policy changes; what you see and where |
| [Developing](guide/developing.md) | How to change or add things quickly, and what each kind of change costs |
| [Plugins](guide/plugins.md) | The plugin kinds in plain words, and the three ways a plugin runs |
| [Profiles and branches](guide/profiles-and-branches.md) | Profiles, tighten-only layering, and how organisation branches work |
| [Deploying](guide/deploying.md) | Local, single machine and k3s, and how the console is reached in each |
| [Agents](guide/agents.md) | On-call, improvement advisor, self-reviewer, and making a new one |
| [Review and gate](guide/review-and-gate.md) | The dev loop, signed review receipts and the merge gate |
| [Usage, budgets and dials](guide/usage-and-dials.md) | The ledger, budgets, `rita inspect`, switches and dials |
| [Learning and sharing](guide/learning-and-sharing.md) | Proposals from past sessions, the eval gate, `rita share` |
| [Rule references](guide/rule-references.md) | `rita refs`: the tools, links and names in rules, checked against their sources |
| [Diagrams](guide/diagrams.md) | All seventeen diagrams with a caption each |
| [Naming](guide/naming.md) | rita, the acronyms, plain names and name themes |
| [Glossary](guide/glossary.md) | Every term used in these pages, one line each |

## Reference

| Page | In one line |
| --- | --- |
| [Status](status.md) | What is built, what is in progress, phase by phase |
| [Architecture](architecture.md) | How the core is put together |
| [Plugins reference](plugins.md) | The plugin contract, the manifest and the wire protocol in detail |
| [RFC 0001](rfcs/0001-rita-control-plane.md) | The original design: a control plane above the harness (historical) |

## Diagrams

Seventeen animated SVGs live in [diagrams/](diagrams/). The [diagrams page](guide/diagrams.md) shows them all.
