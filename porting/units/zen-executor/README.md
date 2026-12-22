# zen-executor — unit 6 evidence

Rust port of [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
Zen executor cores (`internal/server/chat.go` forward pipeline Zen
parts: max-token clamp, retry-after parsing, client error mapping,
attempt build; `internal/upstreams/clients.go` catalog fetch
classification), landed natively as `router-providers::zen_executor`
with the async 429 fingerprint-rotation driver over the identity
store (decision cores recorded here; driver is native wiring).

## How it was recorded

Wrappers in a **throwaway copy** of bansos-router-go; catalog fetch
ran the real `FetchCatalog` against local test servers. The real
repo was never modified. `--from-tests` captured 0.

```sh
bash make-original.sh
```

## Evidence (2026-12-22, rust-anything 6.3.0)

- Record: **912 cases** (282 threw, generated non-JSON bodies;
  re-recorded 2026-12-22 when translator sub-unit A wired the real
  responses-wire outbound into the attempt plan — the wrapper now
  returns the encoded bytes, minted ids normalized to placeholders).
- Diff: **912/912 exact**. Gate: **passed**.
- Fuzz: **306/306** (seed 20261222) + **303/303** (seed 42)
  valid-body generator, **1566/1566** built-in (seed 7).

## Named gaps

- Responses-wire encode landed with translator sub-unit A
  (`porting/units/translator-responses`); stream translation and
  server-side responses decode land with the next sub-units.
- HTTP-date `Retry-After` needs a clock; seconds/message hints are
  ported.
- Live gate + device A/B still owed before the Zen lane ships.
