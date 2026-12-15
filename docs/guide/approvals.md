# Approvals

rita asks a person in two situations. They look similar and are deliberately kept apart.

| | A grant | A standing change |
| --- | --- | --- |
| What it is | A temporary exception to one rule | A lasting change that loosens something |
| Example | Let this session run a deploy command for 2 hours | Remove a rule, raise a budget, turn a guard from enforce to off |
| Lasts | One session, or a set time, 8 hours at most | Until someone changes it back |
| Who can do it | The operator: with the token, or as the approval mode allows (chat, channel, auto) | The operator, with the operator token |
| Can an agent do it | No | No |
| Where it is recorded | Audit record, as a grant | Audit record, and the profile file's history |

Tightening needs no approval: anyone, including an agent, may propose a stricter rule.

## Grants

![Blocked, pending, approved, expired](../diagrams/grant-flow.svg)

1. An agent's tool call matches a rule that names a grant.
2. With no active grant, rita pauses the call and opens a pending request.
3. You approve or deny. You choose the scope: this session, or a duration up to 8 hours.
4. The call goes ahead and the record says `granted`. When the time is up the grant expires by itself.

You can also revoke a grant early, or approve one by name ahead of time.

```sh
rita grant list
rita grant approve <id> --for 30m
rita grant deny <id>
rita grant revoke <id>      # or: rita grant revoke all
```

A rule that names no grant is a plain deny. There is nothing to approve; the message says what to do instead.

## Standing changes

A standing change edits what rita enforces from now on: a policy file, a profile, a budget cap, a dial. Loosening any of these needs the operator token. Three limits apply even to the operator:

- A profile or a device can never loosen a rule from the layer above it. See [profiles and branches](profiles-and-branches.md).
- Nothing automated may raise a budget.
- The learn plugin (planned) never changes policy, guardrails, masking or budget caps. It can only propose those as a pull request for a person to merge.

## Approval modes: how you answer

When a rule asks, you choose how it can be answered. You can pick one way for everything, or a
different way per rule, per target and per kind of agent.

| Mode | Who answers | Use it when |
| --- | --- | --- |
| `token` | You, with `rita grant approve` or the console. Needs the operator token | Shared machines, production, anything you would not approve at a glance. The default |
| `chat` | You, in Claude Code's own permission prompt, in the conversation | A personal laptop where you work in Claude Code |
| `channel` | You, with a coded reply in Slack or Discord (the channel plugin must be on) | You are away from the machine |
| `auto` | Nobody. The call goes through and is recorded | A throwaway sandbox only |
| `deny` | Nobody. There is no way to approve | Things that should never happen here |

The operator token always works as well, unless the mode is `deny`.

**The trade-off of `chat`.** Claude Code's prompt is answered by whoever is at the keyboard of that
session. On your own laptop that is you, which is fine. On a shared machine, or a session someone
else can type into, use `token`. The model itself cannot answer the prompt.

### How chat answers are recorded

Claude Code does not tell hooks what you clicked, so rita reads it from what happens next:

- The call runs (Claude Code sends the tool result): the grant is recorded `approved` by `chat`.
- The same call is asked again without having run, the next prompt arrives, or the session ends:
  it is recorded `denied` by `chat`.

Both are inferred, and the record says so (`"inferred": ...` in the audit detail). By default a chat
approval covers that one call; `chat_scope = "session"` makes it cover the rest of the session.

### Choosing

Run `rita setup` in your own terminal. It explains each mode, recommends `chat` for a personal
laptop with Claude Code and `token` for shared or production machines, and saves your choice in the
operator directory (`~/.config/rita-operator/approvals.toml`). See the result with
`rita approvals show`; change it with `rita setup` again or `rita approvals set`:

```sh
rita approvals show
rita approvals set default chat token
rita approvals set tag:prod token          # production targets: the token only
rita approvals set rule:no-sudo deny       # never approve sudo here
rita approvals set agent:headless token    # agents with nobody at the keyboard
rita approvals set chat_scope session
```

A profile can carry the same settings, so a team can share them:

```toml
[targets.shop-prod]
tags = ["prod"]            # a call that names shop-prod is a prod call
match = ["db.internal"]    # ... and so is one that names this

[approvals]
default = ["chat", "token"]
production_tags = ["prod", "production"]   # the default

[approvals.rules]
no-sudo = "token"

[approvals.tags]
prod = "token"

[approvals.agents]
headless = "token"

[approvals.devices.build-box]   # this machine only (by hostname)
default = "token"
```

A call's tags are those of the targets it names, plus those of the repository it runs in (the
`owner/repo` of its checkout's git `origin`; see
[policy rule fields](profiles-and-branches.md#policy-rule-fields)). So `[approvals.tags]
havensandbox = ...` covers a `git push` in a HavenSandbox checkout even when the command names no
repository. `rita inspect --explain <seq>` shows the tags and the repo an ask carried.

The most specific setting wins: a rule, then a target tag, then the kind of agent, then the
default. For the same setting the operator's own file beats the profile. If several tagged targets
are named, only the modes they all accept count. Nothing set means `token` (and `channel`, if a
channel plugin is on).

### Limits no setting lifts

- Modes choose how an ask is answered, never whether a rule applies. They cannot remove a rule.
- A headless agent (one with nobody at the keyboard) never gets `chat` or `auto` on a target with a
  production tag. rita treats an agent as interactive only when its runtime says so: Claude Code's
  terminal (`CLAUDE_CODE_ENTRYPOINT=cli`) or `RITA_AGENT_KIND=interactive`.
- When Claude Code runs with permissions bypassed (or in any mode with no permission prompt), `chat`
  is answered by a reply instead of the prompt. rita shows you a one-time code as a Claude Code
  `systemMessage`, which you see and the model does not, and you approve by sending exactly
  `approve <code>` as your next message (several codes: `approve K7Q2XM A1B2C3`). The call is a
  deny until then. The model's reason says a code was shown, never what it is.
  - The code is an HMAC of the request id under `<state>/keys/reply.key`, made by the hook when it
    prints the notice. It is not in the audit record, the outcome or `rita grant list`.
  - Only a prompt that is exactly `approve <code>...` counts, and only in the session that asked.
    A subagent's report, another session's message, a scheduled prompt or pasted text that quotes
    the code approves nothing, because each one arrives with other text around it.
  - A one-call approval closes once that call has run; the next ask gets a new code. With
    `chat_scope = "session"` it lasts the session.
  - What it does not protect against: Claude Code writes the notice into the session transcript
    under `~/.claude/projects/`, and no rita rule stops an agent from reading that yet. Claude
    Code also runs UserPromptSubmit for messages other sessions send, with no field saying who
    typed them. A subagent's report arrives wrapped and never matches, but a peer session's
    message that is exactly `approve <code>` would count. So an agent set on approving itself
    could read the code from the transcript and have a peer send it. For a rule where that matters,
    set its mode to `token`.
- An ask that `chat` cannot answer is shown in Claude Code as a deny that says how to approve. Its
  own prompt is never offered then, so nobody can click it through.
- Loosening policy (a standing change) needs the token. Only the operator's file can say otherwise,
  with `[approvals.policy_change] modes = [...]`, and only `rita approvals set policy_change ...`
  writes that: on your terminal, with the token. A profile that sets it is ignored, with a warning.
- A profile edit that changes `[approvals]` or a target's tags is itself a standing change: it is
  not applied until you approve it (`rita policy approve`), whichever way it moves the mode.
- Agents cannot change any of this: `rita setup` and `rita approvals set` refuse inside an agent
  session, core rules deny them to agents' tool calls, and the file sits in the operator directory,
  which agents' tools cannot read or write.

`rita inspect --explain <seq>` shows which modes could answer a recorded ask and which one did.

## The operator token

The operator token is a secret file in the operator's own directory (by default `~/.config/rita-operator/operator.token`). It is created the first time you run `rita grant list` in your own terminal.

- Every write that loosens something must present it. The daemon checks it.
- Core rules deny agents any read of that file, the grant command and the grant store, under a profile that switches them on (`secure` does; they are opt-in until v1.0.0).
- The console's write API (deciding a grant or a policy change, moving a dial, sending the token) is denied to an agent's shell by `no-console-write`, a rule of the `minimal` profile. Every profile that ships with rita extends `minimal`, so it is on by default. With no profile (core rules only), or a profile of your own that does not extend `minimal`, the rule is absent: copy it from `profiles/minimal/policy/minimal.json` into your profile's policy to keep it. The console still refuses any write without the operator token.
- The grant command also requires a real terminal and refuses to run inside an agent session.

One honest limit: the token is a file only its owner can read, and the agent usually runs as that same user. What keeps the agent out is rita's rules and the terminal check, not the operating system. [Architecture](../architecture.md) explains the boundary.

Treat it like a password. Do not put it in a repository, a profile or a chat.

## What you see and where

| Place | What it shows | Built? |
| --- | --- | --- |
| Claude Code | The paused call and the reason; in `chat` mode, its own permission prompt | Built |
| `rita grant list` | Pending and active grants; approve, deny, revoke | Built |
| Console, Grants page | The same, with rule, reason, scope and requested duration | Planned (phase 2) |
| A channel (Slack, Discord) | A summary and an ask. An approval counts only if the channel proves the sender is an allowed operator | Built, off by default |
| `rita audit` | Every request, approval, denial, revoke and expiry | Built |

## Approving from a channel

![Approving a grant from a chat channel](../diagrams/channel-approval.svg)

A channel plugin can carry the ask to Slack or Discord. It only makes outbound connections and finds replies by polling. A reply counts only if all of these hold:

- the sender is on the profile's list of operators;
- it is a reply to the ask itself;
- it carries the ask's one-time code, for example `approve 7K3F-9QXD`;
- the ask has not expired or been answered already.

Anything else is refused and reported. The grant is recorded with the channel, the sender and the message. Channels are off by default; an ask whose modes leave out `channel` is not sent to one.

## If you are unsure

Deny. A denied request costs the agent a retry; the deny message tells it another way. You can approve later.
