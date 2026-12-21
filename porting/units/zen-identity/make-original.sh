#!/usr/bin/env bash
# Recreate the throwaway recording source for this unit: a copy of
# bansos-router-go (Go module files + internal/ + cmd/) with the
# exported recording wrappers added to internal/upstreams. The real
# bansos-router-go repo is never modified; identity/headers are
# stateful and mint random values, so the wrappers inject state and
# normalize minted values to placeholders.
#
# Usage: bash make-original.sh [path-to-bansos-router-go] [dest]
# Defaults: ~/workspace/projects/bansos-router-go -> /tmp/bansos-zenid-src
# (the dest is the `root` recorded in rust-anything.json).
set -euo pipefail

src="${1:-$HOME/workspace/projects/bansos-router-go}"
dest="${2:-/tmp/bansos-zenid-src}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

rm -rf "$dest"
mkdir -p "$dest"
cp -a "$src/go.mod" "$src/go.sum" "$src/internal" "$src/cmd" "$dest/"
cp "$here/zen_identity_record_export.go" "$dest/internal/upstreams/zen_identity_record_export.go"
echo "recording source ready at $dest (from $src)"
