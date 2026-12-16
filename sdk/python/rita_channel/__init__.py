"""Shared contract for rita channel plugins (slack, discord). Standard library only.

Modules:
  contract   message formats and argument validation for `channel.send` and `channel.poll`
  approval   the rule that decides whether a channel message answers an ask
  redact     redaction of secrets in outgoing text
  transport  the one place HTTP leaves the process, with rate-limit and backoff handling
  service    send and poll, written once over a small Provider interface
  shim       wire protocol v1 on stdio (the only file that knows the wire)
  testing    in-process fakes: transport, secrets, store, clock, loopback server
  conformance  the test suite every channel runs
"""

VERSION = "0.11.0"
