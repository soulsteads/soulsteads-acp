# ACP harnesses

Pick the executable you already trust and use the launch arguments it
supports for ACP. The table is a starting point, not an assertion that your
particular agent has a working login or every optional ACP feature.

Soulsteads ACP is the host, not a model runtime. It accepts a trusted local
executable and its argument list over ACP v1 stdio. Reuse the harness you
already run. Nothing is downloaded or installed by the library, and consumers
do not need to depend on any other Soulsteads product.

| Harness | Example launch command | Where ACP comes from |
| --- | --- | --- |
| Pi | `soulsteads-messaging --acp-adapter pi` | Soulsteads adapter translates [Pi RPC](https://docs.pi.dev/latest/cli-integration) to ACP. The standalone adapter binary is `pi-acp-rust`. |
| OpenCode | `opencode acp` or `soulsteads-acp opencode --config /path/to/adapter.json` | [OpenCode ACP mode](https://opencode.ai/docs/cli/acp) or the [Soulsteads native REST adapter](NETWORK.md#opencode-native-api). |
| Codex | `soulsteads-messaging --acp-adapter codex` | Soulsteads `codex-acp-rust` adapter or the [ACP project Codex adapter](https://github.com/agentclientprotocol/codex-acp). |
| Claude Code | `soulsteads-messaging --acp-adapter claude` | Soulsteads `claude-acp-rust` adapter or the [ACP project Claude adapter](https://github.com/agentclientprotocol/claude-agent-acp) in v1-compatible mode. |
| GitHub Copilot CLI | `copilot --acp --stdio` | [Native ACP mode](https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server). |
| Soulsteads Harness | `soulsteads-harness --config /path/to/agent.toml acp` | Native ACP mode; see the [Harness repository](https://github.com/soulsteads/soulsteads-agent-harness) for setup. |

Use an installed adapter that is compatible with your harness version. The
Soulsteads adapter commands are alternatives to native modes, not dependencies.
Install and sign in through the harness or adapter's own documented process.
The library clears the child environment by default. Supply only the profile
variables the child needs in `Launch.env`, or explicitly opt into inheritance
for a trusted local process. Do not put keys on the command line.

For a service with multiple installed agents, copy the
[example registry](../examples/service.json) and follow the
[service guide](SERVICE.md). The SDK also supports direct launches.

## Check your exact version

From a disposable workspace, run the built example with an absolute executable
path and its usual ACP arguments. Build with
`cargo build --locked --example probe --example ask` from the crate checkout
first. Below, `/path/to/repo` means that checkout.

```sh
/path/to/repo/target/debug/examples/probe --inherit-env --new-session \
  /absolute/path/to/opencode acp
/path/to/repo/target/debug/examples/ask --capture \
  'Reply with exactly ACP_OK. Do not use tools.' /absolute/path/to/opencode acp
```

Without `--new-session`, the probe only negotiates ACP v1 and does not send a
model prompt. Session creation can write into your selected harness profile.
The second command checks a real turn and may use model quota. The example
does not approve ACP permission requests, but the harness can still run with
its own OS permissions. Use a trusted executable and a disposable workspace.

Treat these as three different checks:

| Check | What success tells you |
| --- | --- |
| Probe without `--new-session` | Your installed executable negotiated ACP v1. |
| Probe with `--new-session` | The agent also created a session in the selected workspace. |
| One captured harmless turn | The agent completed this particular model request. |

A failure in one step should not be treated as proof that the earlier step
failed. A provider listed here is not a claim that its current login, model,
or optional methods were verified in your environment.

## Add another harness

1. Find or write a local ACP v1 stdio entry point. Its stdout must carry only
   newline-delimited ACP messages; diagnostics belong on stderr.
2. Supply its executable, arguments, workspace and minimal environment using
   the same `Launch` used above. Run the probe, then test one harmless turn
   and check the streamed text and final stop reason. No crate change or
   provider enum is necessary.
3. Read `Client::initialized()` and the session response for actual optional
   capability and configuration support. Use only offered mode/config IDs.
   If the agent offers in-protocol login, the caller can explicitly select
   an advertised method with `Client::authenticate`. This does not start an
   interactive terminal login or automatically log in on connection.

Optional features such as session resume, MCP transports, and harness-specific
UI differ by adapter. The client does not advertise host file, terminal, or
vendor-specific UI callbacks; use a separate host integration if you need them.
