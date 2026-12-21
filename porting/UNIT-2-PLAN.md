# Unit 2 plan — ordered JSON marshal (Zen gate shaping)

Status: **done 2026-12-22**. Recorded 851 cases through exported
wrappers in a throwaway bansos copy (`--from-tests` captured 0),
diff 851/851 exact, gate passed, fuzz 820/820 + 815/815 + 1256/1256.
Landed as `router-translator::ordered` over a native `Value` — not
`serde_json::Value`, which normalizes exponent literals (`1e2` →
`1e+2`) where Go `json.Number` preserves them byte-exact. Evidence
and named gaps: `porting/units/ordered/README.md`. The plan below is
kept as written.

## Why this unit

The Zen free gate fingerprints request-body shape. Go maps marshal
alphabetically, which reorders fingerprint tool definitions
(`type/function/name/description/parameters`) and top-level body keys
versus the official client — the gate answers that with 429
`FreeUsageLimitError`. bansos-router-go solved it with
`internal/server/ordered.go`; that file is the recording source.
[9router-go](https://github.com/luqman-v1/9router-go) is **not** a
source for Zen/Kilo lanes (its Zen free lane does not work);
[bansos-router-go](https://github.com/jamesandrs/bansos-router-go) is
device-verified and is the only recording source for these lanes.

## Source surface (bansos-router-go `internal/server/ordered.go`, 196 lines)

- `keyPriority` table: top-level (`model`, `messages`/`input`,
  `instructions`, `tools`, `tool_choice`, `stream`, `store`,
  `max_tokens`/`max_completion_tokens`/`max_output_tokens`,
  `temperature`, `top_p`, `reasoning_effort`/`reasoning`), tool
  (`type`, `function`, `name`, `description`, `parameters`,
  `input_schema`, `properties`, `required`), message (`role`,
  `content`, `tool_calls`, `tool_call_id`), and tool-arg keys (`id`,
  `path`, `offset`, `limit`, `command`, `workdir`, `timeout`,
  `background`) — one flat priority map, ties broken alphabetically.
- `appendOrdered(dst, v)`: recursive writer over `map[string]any`,
  `[]any`, `string` (via unit 1 `AppendString`), `bool`, `nil`,
  `json.Number` (literal preserved), `int`/`int64`; anything else
  falls back to `encoding/json.Marshal`, error → `null`.
- `orderedMarshalWithOrder(b, order, hint)`: top-level keys in caller
  order, then transform-appended keys (`max_output_tokens`, `store`,
  `stream`, `tools`, `stream_options`), then the rest alphabetically.
  Empty `order` → plain `orderedMarshal` (priority sort everywhere).
- `withBodyKeyOrder` / `bodyKeyOrder`: caller order capture from the
  sanitized body, `stream_options` appended last when streaming and
  absent. (HTTP-context plumbing; the order-derivation rule is the
  behavior, the context storage is ours to design.)

Existing source tests: `internal/server/ordered_test.go`,
`ordered_bench_test.go` (180KB chat body benchmark shape).

## Recording problem and chosen approach

The functions are unexported and take `any` / `map[string]any`, so
rust-anything `bridge` cannot export them (same wall as jsonv
`Value`). Do **not** hand-copy without a recording. In order:

1. Try `rust-anything record --from-tests` against bansos
   `internal/server` ordered tests first; check what it captures.
2. If that is insufficient, bridge a thin exported wrapper **in a
   throwaway copy** of bansos-router-go (never modify the real repo):
   `OrderedMarshalJSON(bodyJSON string, order []string) string` that
   parses with `json.Decoder.UseNumber()` into `map[string]any` and
   calls `orderedMarshalWithOrder`. Record that wrapper with
   generated + hand-written synthetic cases (fingerprint tool shapes,
   `<env>` blocks, nested tools/messages, number literals, unicode,
   duplicate-ish keys, empty order, appended-key order, unknown keys).
   The wrapper is recording scaffolding only; it does not ship.
3. Synthetic inputs only — no real keys, sessions, or traffic.

## Rust landing

- `crates/router-translator/src/ordered.rs`: native ordered writer
  over `serde_json::Value` (workspace already uses `preserve_order`)
  plus the priority table and caller-order rule. Number literals must
  survive byte-exact (`json.Number` parity — check serde_json
  arbitrary-precision needs before adding any dependency; latest
  versions only, resolved at change time).
- Reuse unit 1 `append_json_string` for every key/string.
- Tests mirror the recorded cases' behavior classes, including the
  fingerprint tool-definition order and `<env>` unescaped.
- Evidence in `porting/units/ordered/` (bridge crate, `cases.jsonl`,
  port), same shape as `porting/units/jsonv`.
- Update `docs/PORTING.md` ledger + `CHANGELOG.md` in the same push;
  verify fmt/clippy pedantic/tests locally before pushing; CI is
  manual-dispatch only and is not dispatched for this.

## Done criteria

Record → diff exact → gate pass → fuzz where supported → native
landing + tests → ledger/changelog → push → verify remote head.
Report case counts honestly; name anything unbridgeable as a gap.

## After unit 2 (ledger order, do not reorder without Jayden)

3. Zen catalog classification (bansos `internal/upstreams`:
   `ZenEntryIsFree`, `ZenModelFromIndex`, seed models) — needs native
   jsonv `Value` types first, since `jsonv.Value` is unbridgeable.
4. Zen identity/headers (bansos `internal/upstreams/clients.go`:
   session minting descending layout, identity file/rotation,
   passthrough headers, UA rotation) + Bun-exact TLS client already
   in `router-providers`.
5. Zen transforms + executor (chat/responses shaping, retry shape,
   429 rotation), then live gate + device A/B before claiming the
   lane works.
6. Kilo free lane (bansos `internal/upstreams`: `IsFreeKiloModel`,
   `IsChatKiloModel`, `KiloModel`, kilo headers/transform/pace).
