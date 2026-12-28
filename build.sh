#!/usr/bin/env bash
set -e
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
source "$root/vendor/soulsteads-build/build-common.sh"

# Keep the network CLI explicit; forward common arguments without reinterpreting
# the value of --install-dir as an adapter option.
network=0
args=()
while (( $# )); do
    case "$1" in
        --network)
            if [[ "$network" == 1 ]]; then
                printf '%s
' 'Duplicate --network' >&2
                exit 2
            fi
            network=1
            shift
            ;;
        --install-dir)
            args+=("$1")
            shift
            if (( $# )); then
                args+=("$1")
                shift
            fi
            ;;
        *)
            args+=("$1")
            shift
            ;;
    esac
done
platform_build_parse "${args[@]}"
if [[ "$PLATFORM_BUILD_HELP" == 1 ]]; then
    cat <<'HELP'
Usage: ./build.sh [--network] [--install-dir PATH]

Default: build the local ACP Rust SDK without network support.
--network builds the optional soulsteads-acp network CLI instead.
Locked release build; reuse Cargo's build cache. No installation by default.
--install-dir PATH packages and copies the versioned SDK .crate archive,
or copies just the soulsteads-acp executable in --network mode.
An existing different file is not replaced. No listener or publication.
HELP
    exit 0
fi
cd "$root"
if [[ "$network" == 1 ]]; then
    platform_build_cargo_binary soulsteads-acp --features network
else
    platform_build_cargo_library soulsteads-acp
fi
