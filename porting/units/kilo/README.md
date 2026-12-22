# kilo — Kilo free lane evidence

Rust port of [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
Kilo free lane (`internal/upstreams`: `IsFreeKiloModel`,
`IsChatKiloModel`, `KiloModel`, `kiloUpstream.FetchCatalog` /
`headers` / `Pace` / identity transform, `newKiloUpstream` config
resolution), landed natively as `router-providers::kilo` and wired
into `router-server` (`/v1/models` merges Zen+Kilo, Kilo chat with
pacing). Sandbox probe 2026-12-22: 15 Kilo models live, chat
`kilo-auto/free` 200. Device probe still owed.

## How it was recorded

Originals take `jsonv.Value` / unexported upstream state, so
recording went through exported wrappers in a **throwaway copy** of
bansos-router-go; the real repo was never modified. Catalog fetch
recorded against a local test server (status+body+extra ids).
Pace recorded categorically (`immediate`/`waited`/`ctx-error`) —
timing itself is not byte-recordable. `--from-tests` captured 0.

```sh
bash make-original.sh  # -> /tmp/bansos-kilo-src
rust-anything record . --count 100 --inputs inputs.jsonl \
  --from-tests -- go test ./internal/upstreams/ -run 'TestKiloCatalogAndPace' -count=1
rust-anything build . && rust-anything diff . && rust-anything gate .
rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
```

## Evidence (2026-12-22, rust-anything 6.3.0)

- Record: **1581 cases** (387 threw — mostly generated non-JSON
  strings, plus recorded `TypeError`s; 224 hand inputs).
- Diff: **1581/1581 exact**, error text compared.
- Gate: **passed**.
- Fuzz: **236/236** (valid-shape generator, two seeds),
  **2395/2395** built-in (seed 7).

## Findings

- API key is **trimmed** (explicit and env) before the empty check —
  diff caught it (2 cases); the source line was hidden by secret
  redaction in tool output, recorded bytes decided.
- Signed-out header is `Bearer anonymous` with
  `User-Agent: bansos-router` (kept verbatim for gate parity).
- Go `json.Unmarshal` scaffolding semantics in wrappers: `null`
  array elements become `""`, non-string env values land
  present-but-empty (pace `NaN`), non-string extra-id elements fail
  the catalog wrapper — fuzz caught all three.

## Named gaps

- Env names are our own (`ROUTER_KILO_API_KEY` / `ROUTER_KILO_MODELS`
  / `ROUTER_KILO_FREE_PACE_MS`); resolution semantics recorded.
- Pace queue is a mutex held across the wait in the server, not the
  original token channel; cancelled-context race in the original
  (token vs Done both ready) is not reproduced.
- Failover/combos/smart-default and stream translation stay with
  their units; upstream bodies pass through.
