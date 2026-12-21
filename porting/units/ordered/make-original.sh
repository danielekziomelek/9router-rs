#!/usr/bin/env bash
# Recreate the throwaway recording source for this unit: a copy of
# bansos-router-go (Go module files + internal/ + cmd/) with the
# exported recording wrappers added to internal/server. The real
# bansos-router-go repo is never modified; ordered.go's functions are
# unexported and take any/map[string]any, so they cannot be bridged
# directly.
#
# Usage: ./make-original.sh [path-to-bansos-router-go] [dest]
# Defaults: ~/workspace/projects/bansos-router-go -> /tmp/bansos-ordered-src
# (the dest is the `root` recorded in rust-anything.json).
set -euo pipefail

src="${1:-$HOME/workspace/projects/bansos-router-go}"
dest="${2:-/tmp/bansos-ordered-src}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

rm -rf "$dest"
mkdir -p "$dest"
cp -a "$src/go.mod" "$src/go.sum" "$src/internal" "$src/cmd" "$dest/"
cp "$here/ordered_record_export.go" "$dest/internal/server/ordered_record_export.go"
echo "recording source ready at $dest (from $src)"
