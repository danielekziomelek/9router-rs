#!/usr/bin/env bash
# Recreate the throwaway recording source: copy of bansos-router-go
# (go.mod/go.sum/internal/cmd) + dashboard-read recording wrappers
# in internal/server. The real repo is never modified.
# Usage: bash make-original.sh [path-to-bansos-router-go] [dest]
set -euo pipefail
src="${1:-$HOME/workspace/projects/bansos-router-go}"
dest="${2:-/tmp/bansos-dashboard-read-src}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
rm -rf "$dest"
mkdir -p "$dest"
cp -a "$src/go.mod" "$src/go.sum" "$src/internal" "$src/cmd" "$dest/"
cp "$here/dashboard_record_export.go" \
  "$dest/internal/server/dashboard_record_export.go"
echo "recording source ready at $dest (from $src)"
