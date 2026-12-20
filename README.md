# Soulsteads ACP

**Put an existing coding agent inside your Rust app without writing an ACP client yourself.**

Build an editor integration, a terminal tool, or a workflow that hands an agent a task and follows its progress. The crate starts the agent, opens a session, sends prompts, and streams updates back to your app. You choose which executable to trust and how to handle permission requests.

Bring an ACP-capable agent or adapter and your own model sign-in. No chat platform, Soulsteads service, or model runtime is required.

## Try it

Use the [terminal example](docs/CLIENT-GUIDE.md#try-it) to ask an installed agent to explain your current workspace. See the [agent launch commands](docs/HARNESSES.md) for supported harnesses and adapters.

## Use it from Rust

- [Open a session, send a prompt, and collect updates](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [Use an agent for a one-shot workflow](docs/WORKFLOW-HOSTS.md)
- [Share a configured agent over an authenticated network connection](docs/NETWORK.md), an optional feature

<a name="what-it-owns"></a>
Permission prompts are declined by default. The crate is a protocol client, not a sandbox; only start a trusted executable. [Read the library’s scope and test commands](docs/CLIENT-GUIDE.md#what-it-owns).

[Apache-2.0](LICENSE).
