# Deploying

The same program and the same plugins run in three modes. What changes is where data is stored, what keeps rita running, and how you reach the console.

![Local, single machine, k3s](../diagrams/deploy-modes.svg)

| | Local | Single machine | k3s |
| --- | --- | --- | --- |
| Typical host | Your laptop | One always-on box or VM | A k3s cluster (a small Kubernetes) |
| rita runs as | The CLI plus a daemon started on demand, or a user service (`rita service`) | A systemd unit | A Deployment with one replica |
| Plugins run as | Child processes | Child processes or containers | Sidecars, or Jobs for batch work |
| Store | A SQLite file | SQLite or Postgres | Postgres |
| Console reach | Loopback, or the tailnet (`[console]`) | Loopback and the tailnet | Loopback in the pod, exposed on the tailnet |
| Secrets | `pass` or the OS keychain | `pass` or systemd credentials | Kubernetes Secrets, mounted read-only |
| Starts from | `rita up` | `deploy/single/` | `deploy/k3s/` |
| State | Built, with SQLite | Planned (phase 5) | Planned (phase 5) |

## Local

```sh
rita up       # start the daemon; returns once it answers
rita down     # stop it
```

With the daemon stopped, the hooks still enforce the core rules themselves. The daemon listens on a Unix socket, never a TCP port. Secrets come from environment variables today; the `pass` backend is written but untested.

### Keep it running: `rita service`

```sh
rita service install --dry-run   # print the service file; write and load nothing
rita service install             # write it and load it (operator terminal only)
rita service status              # is the file there, is it loaded, is the daemon up
rita service uninstall           # unload it and remove the file
```

`install` writes a user service that runs `<this rita> up --foreground`, so the daemon, and the console it serves with `[console] enabled`, survive logout and crashes:

- macOS: a LaunchAgent, `~/Library/LaunchAgents/dev.rita.daemon.plist`, loaded with `launchctl bootstrap gui/<uid>`. It starts at login and again when the daemon exits with a failure. `rita down` is a clean exit, so it stays down until the next login or `rita service install`.
- Linux: a systemd user unit, `~/.config/systemd/user/rita.service`, `Restart=on-failure`, enabled with `systemctl --user enable --now`.

The service carries the installing shell's `PATH` and `RITA_*` variables (for example `RITA_PROFILE_PATH` and `RITA_PLUGIN_PATH`, or set `profile_path` and `plugin_path` in config.toml instead), never an agent marker or a variable named like a secret. `install` prints the file it wrote, the variables it carried and the load command it ran. The daemon logs to `daemon.log` in the state directory. Installing needs the operator's terminal, because the service's environment chooses the daemon's profile.

## Single machine

Planned (phase 5): an install script in `deploy/single/` sets rita up as a service with a locked-down unit (no root, read-only system). Agents on other devices can report to this one instance, which then shows the whole fleet.

## k3s

Planned (phase 5): manifests in `deploy/k3s/` run rita in a restricted namespace with network access denied by default. No image registry is needed. Deploying to a cluster needs an explicit confirmation, and rita will be able to deploy itself with `rita deploy k3s --target <name>`.

## The console is never public

This rule is enforced in code, in every mode:

- The console binds to `127.0.0.1` by default. The only other address it accepts is the machine's tailnet address (its address on your private Tailscale network), confirmed by `tailscale ip`.
- `0.0.0.0`, a LAN address or a public address is a startup error. There is no flag or setting to override it.
- On the tailnet, each caller is identified with `tailscale whois` and checked against the allowed users and tags.
- In k3s there is no Ingress and no LoadBalancer.
- Channels such as Slack and Discord make outbound connections only. They never open a listening port.

### Always on: `[console]` in config.toml

```toml
[console]
enabled = true                  # the daemon serves the console while it runs
bind = "loopback"               # "loopback" (default), "tailnet" (this node's tailnet address), or "IP:PORT"
port = 7482
allow_users = ["you@example.com"]   # tailnet logins allowed from other nodes (required for tailnet)
allow_tags = []
hosts = ["this-node.example.ts.net"]   # extra Host names, for example the MagicDNS name
session_hours = 12              # operator sign-in lifetime, 1 to 24
```

With `enabled = true`, `rita up` (and `rita up --foreground`, which `rita service` runs) starts the console in the daemon and `rita down` stops it. `rita status` shows its URL, or why it is not running. `"tailnet"` is the first IPv4 address `tailscale ip` lists (else the first IPv6 one). An address the bind rule refuses, a tailnet bind with nobody allowed, or a bad value (`session_hours = 48`) keeps the console down; the daemon keeps running and `rita status` names the reason and the fix. config.toml is the operator's file; the console never edits it.

`rita console` still runs a console in the foreground. It reads the same table; `--bind`, `--allow-user`, `--allow-tag` and `--host` override their keys for that run.

### Signing in

Reading is open to this machine and to allowed tailnet callers. Every write needs the operator session:

- **A one-time link.** Run `rita console link` in your own terminal. It checks the operator token, as `rita grant approve` does, and prints `http://<console>/login/<code>`. The link works once, for five minutes. Opening it shows one button; pressing it signs that browser in for `session_hours` (`HttpOnly; SameSite=Strict`, and `Secure` when the request came over https, as through `tailscale serve`). On the tailnet, the session belongs to the login that opened the link: a request from another login does not carry it. Under every shipped profile an agent's shell cannot run `rita console link` or open a `/login/<code>` URL (`no-console-write`).
- **The token.** Paste the operator token at `/login`.

See [status.md](../status.md).

## Without a control plane

A device that cannot reach a shared instance still enforces core and profile rules locally. The session keeps working; only the shared view is missing.
