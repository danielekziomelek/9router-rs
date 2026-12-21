# zen-catalog — unit 3 evidence

Rust port of [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
Zen catalog classification (`internal/upstreams`: `ZenEntryIsFree`,
`ZenModelFromIndex`, the `zenSeeds` table, `zenListingModalities`,
`zenEntryToIndex`, and `FetchCatalog`'s pure filter loop), landed
natively as `router-providers::zen_catalog` over
`router-translator::value` (the native `jsonv.Value` shape: ordered
members, duplicates, byte-exact literals, `undefined`, JS coercions).

## How it was recorded

The originals take `jsonv.Value`, whose unexported fields JSON cannot
carry, so recording went through thin exported wrappers in a
**throwaway copy** of bansos-router-go; the real repo was never
modified. `record --from-tests` captured 0 calls (the source tests
drive the HTTP fetch, not the wrappers). Each wrapper calls the real
original; JSON text parameters are how synthetic catalogs cross the
bridge, an empty parameter is `undefined`, and unparseable JSON is
the scaffolding error `invalid JSON input` — except classify, where
it mirrors `FetchCatalog`'s unreachable/malformed `null`.

Recreate the recording source (the `root` in `rust-anything.json`):

```sh
bash make-original.sh  # copies bansos-router-go to /tmp/bansos-zen-src
                       # and adds zen_catalog_record_export.go
```

## Evidence (2026-12-22, rust-anything 6.3.0)

- Record: **1022 cases** (531 threw — mostly generated plain strings
  that are not JSON, plus the recorded `TypeError`s; 74 hand inputs
  and 305 inner-value mutations carry the catalog shapes).
- Diff: **1022/1022 exact**, error text compared.
- Gate: **passed** (held-out skipped for Go ports; fuzz covers it).
- Fuzz: **990/990** (seed 20261222) and **991/991** (seed 42) with
  the valid-catalog generator, **1855/1855** (seed 7, built-in).

```sh
rust-anything record . --count 100 --inputs inputs.jsonl \
  --from-tests -- go test ./internal/upstreams/ -run 'TestZenCatalog|TestSeededAndSmartDefault' -count=1
rust-anything build . && rust-anything diff . && rust-anything gate .
rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
```

## Findings that shaped the landing

- **jsonv `AsString` returns number literals as text.** Call sites
  that ignore its bool see `"5"` for a numeric modality/id/name, not
  `""`. Diff caught this (35 cases); the native value model carries
  it as `text_or_empty`.
- **Float→int overflow follows the recorded amd64 semantics**
  (minimum integer), found by built-in fuzz mutating a limit to
  `9223372036854775807`. Go leaves the conversion platform-defined
  (arm64 saturates); real catalog limits are small positives.
- **Non-bool reasoning/limit values pass through verbatim** into the
  model object (`"reasoning":"yes"`, `"contextWindow":"200000"`,
  `{"$num":"Infinity"}` for a `1e999` limit) — the native
  `zen_model_from_index` returns the same `Value` shape, and only
  `ModelDef::from_value` coerces.

## Named gaps

- HTTP fetching (listing + models.dev index, headers, timeouts) is
  the executor unit; this unit is the pure classification loop.
- Parser depth 1000 vs Go 10000; invalid UTF-8 lossy conversion
  versus Go's per-byte U+FFFD inside strings.
- Kilo/LLM7 classification, smart-default picking and identity stay
  in Go for their units (see `rust-anything.json` keep reasons).
