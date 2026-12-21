# Native ACP releases

The native packages contain the network-enabled `soulsteads-acp` CLI. Use
`--version` and `--help` after installation. The CLI provides `serve`,
`connect`, and `opencode` with a private configuration file. See the
[network guide](NETWORK.md) for the client and listener settings.

Select the Linux x86-64, Linux ARM64, macOS Intel, or macOS Apple Silicon archive
from the [GitHub release](https://github.com/soulsteads/soulsteads-acp/releases).
Linux archives require the corresponding GNU/Linux ABI. The Debian packages
derive the minimum glibc version and library dependencies from the actual
executables. Run `dpkg-deb -f FILE.deb Depends` before installing. These packages
contain a CLI and license material. They do not create configuration, install
a service, or launch a listener.

Download the matching asset and `SHA256SUMS`. On Linux, verify the selected file
with `sha256sum --ignore-missing -c SHA256SUMS` from the download directory,
then extract the archive or install the Debian package through
`sudo apt install ./FILE.deb` using its actual filename. On macOS, compare
`shasum -a 256 FILE.tar.gz` with the manifest row for that file, then extract it.
The macOS archives are portable builds without Developer ID signing or
notarization. The assets include the exact dependency license inventory for the
default library and network-enabled builds.

For a Rust caller, use the library from a reviewed source revision. Its default
feature set remains the stdio client. To build or install the CLI from that same
checkout, explicitly enable `network`:

```sh
cargo build --locked --release --features network --bin soulsteads-acp
cargo install --locked --path . --features network
```

## Qualify and publish a release

Dispatch the **Native release packages** workflow on `main` with
`expected_sha` set to the exact commit to tag. Wait for all four native jobs
and the collector to succeed. The collector accepts one complete attempt.
After a failed lane, choose **Re-run all jobs** so the collector receives four
platform artifacts from the same attempt.

Download the `acp-verified-<commit>-attempt-<attempt>` aggregate from the
successful current attempt. Upload its four archives, two Debian packages
and `SHA256SUMS` without modifying any of them. Include one plain line in
the GitHub release notes with the selected qualification run ID and attempt:

```text
ACP qualification: run 123456789 attempt 1
```

Use the numeric run ID from the workflow run URL and the number shown for
the successful attempt. The published-release check verifies the tag commit,
the trusted main workflow run and attempt, and the official aggregate's
checksums. It compares all seven public downloads with that aggregate and
does not rebuild or upload assets. Publish while the aggregate is available.
