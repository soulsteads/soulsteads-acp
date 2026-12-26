# Soulsteads ACP

**Build agent-powered tools around existing coding agents, not a new runtime.**

Build an editor integration, a terminal tool, or a workflow that hands an agent a task and follows its progress. The crate starts the agent, opens a session, sends prompts, and streams updates back to your app. You choose which executable to trust and how to handle permission requests.

Bring an ACP-capable agent or adapter and your own model sign-in. No chat platform, Soulsteads service, or model runtime is required.

Soulsteads ACP is a Rust client library for the Agent Client Protocol. Use it to build a team-specific editor action or workflow with supported installed agents; your application retains control of permission handling and the user interface. It is not a general backend adapter for every assistant.

*Part of [Soulsteads team agent infrastructure](https://github.com/soulsteads/soulsteads), usable in an independent application.*

## What you can build

**An “Explain this project” action in an editor.** Start an installed coding agent in the open project and show its progress beside the files the user is reading. The editor doesn’t have to build its own model picker or manage the agent’s sign-in.

**A release-prep step that drafts, but doesn’t publish.** Send a one-off request to summarize a change, collect the text, and put the draft in front of a human. Your workflow decides what to do with the result and whether to allow any permission request.

**A tool that works with more than one agent.** Start with your team’s preferred agent, then let someone point the same app at a different compatible executable. You keep the app’s interface; individual agent capabilities can still differ.

## Try it

Use the [terminal example](docs/CLIENT-GUIDE.md#try-it) to ask an installed agent to explain your current workspace. See the [agent launch commands](docs/HARNESSES.md) for supported harnesses and adapters.

## Use it from Rust

- [Open a session, send a prompt, and collect updates](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [Use an agent for a one-shot workflow](docs/WORKFLOW-HOSTS.md)
- [Share a configured agent over an authenticated network connection](docs/NETWORK.md), an optional feature
- [Run an installed OpenCode executable](docs/NETWORK.md#opencode-native-api) through the optional native adapter

<a name="what-it-owns"></a>
Permission prompts are declined by default. The crate is a protocol client, not a sandbox; only start a trusted executable. [Read the library’s scope and test commands](docs/CLIENT-GUIDE.md#what-it-owns).

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
