# Soulsteads ACP

🌐 [English](README.md) · [简体中文](README.zh-CN.md) · [Español](README.es.md) · [Português (Brasil)](README.pt-BR.md) · [日本語](README.ja.md) · [Deutsch](README.de.md) · [Bahasa Indonesia](README.id.md) · [Русский](README.ru.md) · [Français](README.fr.md)

**Integrate existing coding agents into your Rust app.**

Soulsteads ACP is a Rust client library for the Agent Client Protocol (ACP). Build an editor, terminal tool or workflow around a supported installed coding agent instead of writing your own protocol client. Start sessions, send prompts and stream progress into your app. Bring your own ACP-capable agent or adapter and model sign-in; no additional Soulsteads service, model runtime or chat platform is required.

[Add the released SDK](#add-acp-to-your-app) · [Connect from Rust](#use-it-from-rust) · [Supported agents](docs/HARNESSES.md) · [Optional developer example](#try-it)

## Add ACP to your app

[Add the released SDK to your Cargo project](docs/CLIENT-GUIDE.md#install-the-sdk), then configure the ACP-capable agent your app will actually use. No terminal example or other service needs to run first. For the separate network CLI, [install a native ACP release](docs/RELEASES.md) and [configure your client and listener](docs/NETWORK.md).

**Linux compatibility:** Ubuntu x86-64 and ARM64 passed the v0.2.1 native package smoke tests. Arch x86-64 passed the v0.2.0 suite installer; the v0.2.1 Linux executables also reported their versions on Arch. Omarchy is expected to work with the same prerequisites (glibc 2.39+, Bash, curl, tar, coreutils and CA certificates), but was not tested separately. The suite command installs the optional ACP CLI only, using its stable pinned release; it does not start services or publish a crate.

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads/main/install.sh | bash -s -- acp
```

## What you can build

**An “Explain this project” action in an editor.** Start an installed coding agent in the open project and show its progress beside the files the user is reading. The editor doesn’t have to build its own model picker or manage the agent’s sign-in.

**A release-prep step that drafts, but doesn’t publish.** Send a one-off request to summarize a change, collect the text, and put the draft in front of a human. Your workflow decides what to do with the result and whether to allow any permission request.

**A tool that works with more than one agent.** Start with your team’s preferred agent, then let someone point the same app at a different compatible executable. You keep the app’s interface; individual agent capabilities can still differ.

## Use it from Rust

- [Open a session, send a prompt, and collect updates](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [Use an agent for a one-shot workflow](docs/WORKFLOW-HOSTS.md)
- [Share a configured agent over an authenticated network connection](docs/NETWORK.md), an optional feature
- [Run an installed OpenCode executable](docs/NETWORK.md#opencode-native-api) through the optional native adapter

<a name="try-it"></a>

## Optional developer example

From the repository checkout, ask an installed agent to explain your current workspace:

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

Replace the executable path and optional arguments with your agent's supported ACP launch command. The example uses your existing shell login and declines permission prompts. See the [terminal example guide](docs/CLIENT-GUIDE.md#try-it) and [agent launch commands](docs/HARNESSES.md).

<a name="what-it-owns"></a>
Permission prompts are declined by default. The crate is a protocol client, not a sandbox; only start a trusted executable. [Read the library’s scope and test commands](docs/CLIENT-GUIDE.md#what-it-owns).

*Part of [Soulsteads team agent infrastructure](https://github.com/soulsteads/soulsteads); usable in an independent application.*

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
