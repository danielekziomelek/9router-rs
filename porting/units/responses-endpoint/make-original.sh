#!/usr/bin/env bash
# Recreate the throwaway recording source: copy of bansos-router-go
# (go.mod/go.sum/internal/cmd) + responses-endpoint recording
# wrappers, with the handleResponses lowering mechanically
# extracted into responsesTurnToChatBody (identical code; the
# handler calls it) so the wrapper can record it. The real repo is
# never modified.
# Usage: bash make-original.sh [path-to-bansos-router-go] [dest]
set -euo pipefail
src="${1:-$HOME/workspace/projects/bansos-router-go}"
dest="${2:-/tmp/bansos-responses-endpoint-src}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
rm -rf "$dest"
mkdir -p "$dest"
cp -a "$src/go.mod" "$src/go.sum" "$src/internal" "$src/cmd" "$dest/"
cp "$here/responses_endpoint_record_export.go" \
  "$dest/internal/server/responses_endpoint_record_export.go"
python3 - "$dest/internal/server/chat.go" <<'PY'
import pathlib
import sys

path = pathlib.Path(sys.argv[1])
text = path.read_text()
handler = text.index("func (s *Server) handleResponses(")
start = text.index("\tmessages := []any{}\n", handler)
end = text.index("\twithBodyKeyOrder(r, sanitizedV, stream)\n", start)
block = text[start:end]
# The extracted block must be the whole lowering: system message
# through sanitize + stream_options, nothing else.
for marker in ('"system"', "tool_call_id", "reasoning_content",
               "tool_calls", "max_tokens", "reasoning_effort",
               "SanitizeChatBody", "stream_options"):
    assert marker in block, marker
extracted = (
    "// responsesTurnToChatBody is the handleResponses lowering\n"
    "// extracted verbatim for recording (throwaway copy only):\n"
    "// parsed responses turn -> sanitized chat body, plus its\n"
    "// jsonv form for the handler's key-order pass.\n"
    "func responsesTurnToChatBody(parsed map[string]any, supportsDev bool) (map[string]any, jsonv.Value) {\n"
    '\tmodel := strField(parsed, "model")\n'
    '\tstream := boolField(parsed, "stream")\n'
    + block
    + "\treturn sanitized, sanitizedV\n}\n\n"
)
text = (
    text[:handler]
    + extracted
    + text[handler:start]
    + "\tsanitized, sanitizedV := responsesTurnToChatBody(parsed, supportsDev)\n"
    + text[end:]
)
path.write_text(text)
print("extracted responsesTurnToChatBody from handleResponses")
PY
echo "recording source ready at $dest (from $src)"
