#!/usr/bin/env bash
# Recreate the throwaway recording source for this unit: a copy of
# bansos-router-go (Go module files + internal/ + cmd/) with the
# exported recording wrappers added to internal/upstreams. The real
# bansos-router-go repo is never modified; the catalog functions take
# jsonv.Value, which cannot be bridged directly.
#
# Usage: bash make-original.sh [path-to-bansos-router-go] [dest]
# Defaults: ~/workspace/projects/bansos-router-go -> /tmp/bansos-zen-src
# (the dest is the `root` recorded in rust-anything.json).
set -euo pipefail

src="${1:-$HOME/workspace/projects/bansos-router-go}"
dest="${2:-/tmp/bansos-zen-src}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

rm -rf "$dest"
mkdir -p "$dest"
cp -a "$src/go.mod" "$src/go.sum" "$src/internal" "$src/cmd" "$dest/"
cp "$here/zen_catalog_record_export.go" "$dest/internal/upstreams/zen_catalog_record_export.go"
echo "recording source ready at $dest (from $src)"
