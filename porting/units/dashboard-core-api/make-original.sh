#!/usr/bin/env bash
# Recreate the throwaway recording source: copy of 9router-go
# (go.mod/go.sum/internal/cmd) + dashboard-core-api recording
# shims in the packages that own the unexported originals
# (handlers/dashboard, db) + the XJSON wrapper file in
# internal/handlers (the suggested-model filters' package).
# The reference repo is never modified.
# Usage: bash make-original.sh [path-to-9router-go] [dest]
set -euo pipefail
src="${1:-$HOME/workspace/projects/9router-rs-refs/9router-go}"
dest="${2:-/tmp/9router-dashboard-core-api-src}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
rm -rf "$dest"
mkdir -p "$dest"
cp -a "$src/go.mod" "$src/go.sum" "$src/internal" "$src/cmd" "$src/web" "$dest/"
cp "$here/shims/dashboard_shim.go" \
  "$dest/internal/handlers/dashboard/core_record_shim.go"
cp "$here/shims/db_shim.go" \
  "$dest/internal/db/core_record_shim.go"
cp "$here/core_record_export.go" \
  "$dest/internal/handlers/core_record_export.go"
# web/embed.go embeds dist/*, a build artifact absent from the
# reference checkout; a placeholder satisfies the embed in the
# throwaway copy only.
mkdir -p "$dest/web/dist"
printf '<!doctype html><title>recording placeholder</title>\n' \
  > "$dest/web/dist/index.html"
echo "recording source ready at $dest (from $src)"
