# Changelog

## Unreleased

- Host named ACP backends over stdio, WebSocket and Streamable HTTPS. Select, start, stop and restart processes per connection.
- Add explicit reply handoff, opt-in conversation excerpts on backend switches, normalized configuration controls, initial backend selection for Agent Messaging and optional A2A v1 text tasks on loopback.
- Let opted-in network profiles reopen an idle native session using the public session ID issued by the same running service.

## 0.2.1

- Add a cached root `build.sh` for the default stdio SDK, with an explicitly selected network CLI build and optional local installation.
- Expand the client, transport and release guides, including a copyable Rust example and eight localized READMEs.
- Reuse reviewed, pinned Platform release helpers and verify their source snapshots; keep packaged source builds self-contained.
- Keep the existing runtime protocol, feature defaults and dependency versions unchanged.

## 0.2.0

[Published release and downloads](https://github.com/soulsteads/soulsteads-acp/releases/tag/v0.2.0) · [Native release guide](docs/RELEASES.md)

- Package the network-enabled CLI for native Linux and macOS on x86-64 and ARM64, with Debian packages for both Linux architectures.
- Include dependency notices for the default Rust library and network CLI builds.
- Verify authenticated local WebSocket and stdio traffic through the packaged CLI.
