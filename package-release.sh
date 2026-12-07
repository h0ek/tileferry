#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd "$repo"
if [[ $# != 0 ]]; then
    printf 'Usage: %s\n' "$0" >&2
    exit 2
fi
python3 -c 'import tomllib'
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$repo/target"}"
cargo build --release --locked --bins
exec python3 "$repo/packaging/tileferry-install.py" package "$repo" "$CARGO_TARGET_DIR/release" "$CARGO_TARGET_DIR/dist"
