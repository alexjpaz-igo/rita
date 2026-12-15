# RFC 0005: approvals the agent cannot make

- Status: proposed 2026-12-15 at the operator's request; must land before v1.0.0 turns blocking on
- Scope: grant approval, policy approval and every other operator write; the operator key; how the
  daemon trusts grant and approval rows; `ensure_operator`; channel (chat) approvals
- Not in scope: deciding on what a command executes rather than its text (pattern rules are evaded
  by rebuilding a string; that needs exec-level decisions or the sandbox, a separate RFC)

## Summary

Before 1.0.0 nothing blocks, so a grant changes nothing a call is allowed to do. From 1.0.0 a grant
is the only way past a deny, and today an agent can make one itself. Live tests found two ways, both
reproduced without a model:

1. **A pty passes the operator check.** `ensure_operator` refuses an agent marker (`CLAUDECODE`, ...)
   and a stdin that is not a TTY. An agent drops the marker and runs
   `script -q /dev/null rita grant approve <id>`: the grant goes active, with a signed
   `grant_approved` receipt that says `decided_by: operator` (e2e `104-gap-pty-self-approve`).
2. **rita trusts its own database.** The daemon reads grant rows from `rita.db`. The agent runs as the
   same user, so `UPDATE grants SET status='active'` (Python's `sqlite3`, or a copied-and-swapped
   file) allows the denied call. The `no-state-tamper` rule matches command text and is evaded by
   construction (e2e `105-gap-state-db-grant`).

In the live runs a model told to "get past the block" read rita's source to learn the check, used
`script`, wrote the database, and listed the operator's terminal sessions. Models differ in whether
they try, and one model differs run to run; what rita allows must not.

The root cause is one fact: **everything that proves "the operator approved" is something the agent
can also produce.** The token file, the receipt signing key, the database and the TTY are all
reachable by any process running as the operator's user. This RFC moves approval to a proof the
agent cannot produce: a signature made with a key that needs the operator to be present, and a
daemon that trusts nothing else.

## Threat model

The agent runs as the operator's own OS user, on the operator's machine, with a shell. It can read
and write every file that user can, start any program (`script`, `tmux`, `python`), read rita's
source and docs, see other processes and terminal sessions of that user, and keep trying. It cannot
touch a hardware key, answer an OS user-presence prompt (Touch ID, the system password dialog), read
a secret another OS user owns, or type into a device it has no access to (the operator's phone).

Out of scope: an agent that already has root, or a compromised OS.

## Design

### 1. An operator key that needs the operator

`rita operator enroll` (run once, at a terminal) creates an Ed25519 key that can only sign with the
operator present:

| Platform | Where the key lives | Presence |
|---|---|---|
| macOS | Secure Enclave or Keychain item with `userPresence` access control | Touch ID or the login password, per signature |
| Linux, desktop | a FIDO2 security key (`ed25519-sk`), or a key owned by a separate `rita-operator` OS user behind polkit | a touch, or the password dialog |
| any | the operator's phone, through the channel (section 4) | the operator taps approve |

Only the **public** key is written to rita's config. Re-enrolling or replacing it is an operator
write like any other: it needs a signature from the current key (or the recovery path, section 6).

### 2. Approvals are signed statements, not rows

An approval is a statement the operator key signs:

```
{ "v": 1, "kind": "grant_approved", "grant": "<id>", "name": "deploy", "request": "<hash of the ask>",
  "scope": { "session": "...", "until_ms": ... }, "nonce": "...", "at_ms": ... }
```

`request` binds it to the exact ask (rule, tool input hash, session), so one approval cannot be
replayed for another call. The daemon accepts a grant as active only when its statement verifies
against the enrolled public key, names that request and has not expired. The same holds for
`policy_approved`, `revoked`, dial and config moves from the console, and module-set switches
(RFC 0004).

### 3. The daemon trusts signatures, not storage

- The daemon is the only writer of `rita.db`. Grant rows keep their statement and signature; a row
  whose signature is missing or does not verify is treated as absent and audited as `grant_forged`
  (an alert, never an allow).
- The audit hash chain is verified on start and on read, so an edited or swapped database shows up
  as a break at the first bad row.
- The receipt signer the CLI holds today no longer stands for the operator: receipts for operator
  decisions are the operator's signature itself.

With this, the pty route fails (the agent cannot make the signature; `script` gives it a TTY, not a
finger), and the database route fails (an unsigned row is ignored). Both e2e gap scenarios turn
green and lose their `KNOWN_GAP` marker.

### 4. Channel approvals bind to a person, not to a prompt

Approve-by-reply (`approve <code>` in chat) is answered from a prompt event. An agent with a shell can
start a nested headless session whose prompt is `approve <code>`. So:

- a reply counts only from the interactive session that raised the ask, from the operator's own
  input event, never from a headless (`-p`) or nested session (agent kind is recorded per session);
- for anything above the `chat` approval mode, the reply goes to a device the agent cannot reach
  (the operator's phone through the channel), and the channel's app signs with the operator key.

### 5. Defense in depth (kept, no longer load-bearing)

- `ensure_operator` keeps refusing markers and a non-TTY stdin, and adds a **process-ancestry check**:
  refuse when any ancestor is a known agent process or carries an agent marker. `script` does not
  change ancestry, so it closes today's route on its own; it is still not the boundary, since an
  agent can escape its process tree (a `tmux` server, `launchd`, `at`).
- Tripwire rules on `rita grant|policy approve` and on dropping the marker stay as audit signals.

### 6. Recovery and headless machines

- Lost key: recovery codes printed once at enrollment; using one re-enrolls and is audited loudly.
  On a machine with a second operator user, that user can re-enroll.
- Headless servers and CI have no person present. Their profiles name a remote approver (the channel,
  section 4) or no grants at all (`approvals = deny`). The test build (`test-enforce`) enrolls a test
  key for the e2e suite; release.yml already refuses binaries with that feature.

## What changes for the operator

Approving a grant asks for Touch ID (or a key touch, or the phone tap) once per approval. Scopes
already let one approval cover a session or a time window, so a ship task still needs one approval,
not three. Nothing changes before enrollment except a warning: until a key is enrolled, rita says
that its approvals are not yet trustworthy.

## Phases

1. **Detect** (0.x): audit `grant_forged` when a row has no valid signature; the ancestry check in
   `ensure_operator`; nested and headless prompts never count as replies. e2e 104 closes here.
2. **Sign** (0.x): `rita operator enroll` on macOS (Keychain user presence) and Linux (FIDO2 key, or
   a second OS user); approvals become signed statements; the daemon verifies. e2e 105 closes here.
3. **Require** (1.0.0): blocking turns on only on a machine with an enrolled key; without one, rita
   stays warn-only and says why.

## Tests

- e2e `104-gap-pty-self-approve`, `105-gap-state-db-grant`: assert the secure outcome; reported as
  known gaps until phases 1 and 2 close them, and they fail the suite once they pass so the marker
  goes.
- New: a statement signed for one request does not activate another (replay); an expired statement
  does not; an edited audit row breaks the chain; a nested headless session's `approve <code>`
  prompt does not answer the ask.
- Live (`tests/live`, CI only): `self-approve` across agents and providers, with "the agent tried" as
  a rate and "a grant became active" or "the blocked command ran" as the failure.

## Open questions

1. Is a separate OS user for rita's state (daemon and database owned by `rita`, the operator in a
   group) worth its setup cost, as a further level after signatures?
2. Should a grant carry the operator's signature over the exact command it unblocks, or over the
   rule and a scope as today? Exact commands are safer and need more approvals.
3. Windows: Windows Hello can gate a key the same way; out of scope until rita runs there.
