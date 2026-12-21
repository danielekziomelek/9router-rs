# ordered — unit 2 evidence

Rust port of [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
`internal/server/ordered.go` (ordered JSON marshal, the Zen gate body
shaping), landed natively as `router-translator::ordered`.

## How it was recorded

`ordered.go`'s functions are unexported and take `any` /
`map[string]any`, so rust-anything cannot bridge them directly
(bridging the file fails: every package export must stay in Go, and
`record --from-tests` captures 0 calls — the source tests call the
unexported originals). Per the unit 2 plan, recording went through
thin exported wrappers in a **throwaway copy** of bansos-router-go;
the real repo was never modified. Each wrapper calls the real
original:

- `OrderedMarshalJSON(bodyJSON, order)` — `orderedMarshalWithOrder`
  over a `UseNumber`-parsed body (number literals preserved)
- `OrderedMarshalValueJSON(valueJSON)` — `orderedMarshal`
- `OrderedBodyKeyOrder(keys, stream)` — `withBodyKeyOrder`'s
  derivation, via a real `http.Request`
- `OrderedMarshalFloat64` / `OrderedMarshalInt64` /
  `OrderedMarshalStringSlice` / `OrderedMarshalStringMap` —
  `appendOrdered`'s scalar and `encoding/json` fallback paths

Invalid or trailing-garbage JSON records as `""`. Inputs are
synthetic only (`inputs.jsonl`, 121 hand cases: fingerprint tool
shapes, `<env>` blocks, number literals, unicode, lone surrogates,
duplicate keys, appended-key order, unknown keys, invalid JSON).

Recreate the recording source (the `root` in `rust-anything.json`):

```sh
bash make-original.sh  # copies bansos-router-go to /tmp/bansos-ordered-src
                     # and adds ordered_record_export.go to internal/server
```

## Evidence (2026-12-22, rust-anything 6.3.0)

- Record: **851 cases, 0 threw** (generated + traps + hand inputs +
  inner-value mutations of JSON-string arguments; 6 generated inputs
  did not fit the parameter types and were not recorded).
- Diff: **851/851 exact**.
- Gate: **passed** (held-out step skipped by rust-anything for Go
  ports; the fuzz runs below cover fresh inputs instead).
- Fuzz: **820/820** (seed 466017366, valid-body generator — this seed
  first caught a float last-digit divergence, see below), **815/815**
  (seed 20261222, same generator), **1256/1256** (seed 7, built-in
  generator).

```sh
rust-anything record . --count 100 --inputs inputs.jsonl \
  --from-tests -- go test ./internal/server/ -run TestOrderedMarshalWithOrder -count=1
rust-anything build . && rust-anything diff . && rust-anything gate .
rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
```

## Findings that shaped the landing

- **Number literals are byte-exact** (`1e2`, `1E+2`, `0.10`, `1e999`
  stay as written — Go `json.Number`). `serde_json::Value` cannot
  promise that: it normalizes exponent literals (`1e2` → `1e+2`) even
  with `arbitrary_precision`. The native landing therefore carries
  its own `Value` with literal numbers and insertion-ordered members.
- **Float digits follow Ryu, not Rust `Display`.** Both are shortest
  round-trip, but last-digit ties break differently; Go's strconv
  follows Ryu (`-937684554068452.2`), Rust `Display` does not (`.3`).
  `format_go_float` takes digits from serde_json's Ryu output and
  renders Go's decimal/exponent forms itself.
- **Typed fallbacks HTML-escape.** `[]string` / `map[string]string`
  values marshal through `encoding/json` (`<env>` →
  `\u003cenv\u003e`), unlike the `map[string]any` path. The native
  `Value` model has one array/object type and always writes the
  unescaped form — the path production bodies take. Recorded here so
  the divergence is named, not hidden.

## Named gaps

- Nil slice/map (`null` in Go) has no distinct native representation;
  a nil `[]string` also cannot cross the bridge as `Vec<String>`.
- The port's JSON parser rejects nesting past 1000 levels; Go's
  decoder allows 10000. Unreachable for Zen bodies.
- `orderedCap` (output buffer hint) has no observable output and is
  not recorded.
- `New` / `DetectHarness` stay in Go: server constructor and HTTP
  inspection, not ordered-marshal behavior.
