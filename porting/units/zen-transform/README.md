# zen-transform — unit 5 evidence

Rust port of [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
Zen request transforms (`internal/upstreams/clients.go` transform
half: fingerprint read+shell tools, `<env>` system prompt, edit to
`apply_edit`, read path-key normalization, gated-tool restriction
with `mcp__bansos__` aliasing, history/`tool_choice` retargeting,
responses sanitizing, retry shape) plus the tool-bridge pieces of
`internal/protocols` (`McpAlias`/`McpAliasOrigin`,
`RestoreBridgedCalls`), landed natively as
`router-providers::zen_transform`.

## How it was recorded

Bodies cross as JSON text parsed the way the server parses them
(`encoding/json` into `map[string]any`: duplicate keys last-wins,
numbers float64), through wrappers in a **throwaway copy** of
bansos-router-go; the real repo was never modified. Outputs are
`encoding/json` marshals (sorted keys, HTML escaping).
`--from-tests` captured 0.

```sh
bash make-original.sh  # copies bansos-router-go to /tmp/bansos-zen-tr-src
                       # and adds zen_transform_record_export.go
```

## Evidence (2026-12-22, rust-anything 6.3.0)

- Record: **891 cases** (347 threw — mostly generated plain strings
  that are not JSON; 58 hand inputs carry the body shapes).
- Diff: **891/891 exact**, error text compared.
- Gate: **passed** (held-out skipped for Go ports; fuzz covers it).
- Fuzz: **603/603** (seed 20261222) and **600/600** (seed 42) with
  the valid-body generator, **1660/1660** built-in (seed 7).

```sh
rust-anything record . --count 80 --inputs inputs.jsonl \
  --from-tests -- go test ./internal/upstreams/ -run 'TestZen|TestTransform|TestRetry' -count=1
rust-anything build . && rust-anything diff . && rust-anything gate .
rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
```

## Named gaps

- The executor (catalog fetch, attempt loop, 429 rotation wiring,
  ordered marshal on the wire, fingerprint client) is the next unit;
  this unit is the pure body shaping it calls.
- Stream translation of aliased tool calls back to caller names
  (`internal/protocols` stream encoders) lands with the executor.
