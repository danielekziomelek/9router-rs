# combo-failover — combo execution + retry enforcement evidence

Rust port of [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
forward decision cores: `findCombo` + combo queue build (catalog
`Resolve` suffix fallback), `selectFailover`/`pickFailover`
(combo order exact, paid included; else closest-context same-shape
pick, paid never), the inline same-model retry decision
(429/5xx, Retry-After/backoff `min(1000<<retry, 8000)`, total wait
budget from `NormalizeRetry` config), transient classification
(refused/unavailable/capability/429/5xx) with cooldown marks,
capability sniffing (`declaredToolNames`/`hasImageInput`/
incapable), catalog cooldowns (clamp [1s, 15m], 60s default,
30m refused), the 200-error-envelope check, `peekStreamError`,
security failover gates, and the attempt budget
(`max(2, len(queue)-1)`). Landed as `router-server::failover`
with the async attempt driver in the server forward path (chat,
messages and responses all route through it).

## How it was recorded

Wrappers (`failover_record_export.go`) live in `internal/server`
in a **throwaway copy** (`make-original.sh`); the real repo was
never modified. Each wrapper injects catalog models, combos,
security config, headers and cooldown parks, then calls the real
cores; inline blocks (retry decision, transient classification,
envelope check) are copied in logic from `forward()`. Cooldown
remaining is wall-clock, so timing outputs are categorical
(ceil seconds). `--from-tests` captured 0.

`src/port.rs` mirrors the wrappers over the native
`router-server::failover` via path dependencies, so diff replays
the landed code.

## Results

- Record **3055** cases (300 valid-shape inputs + generated),
  diff **3055/3055 exact**, gate **passed**.
- Fuzz: valid-shape generator 219/219 (seed 42) + 219/219
  (seed 777); built-in 2389/2389 (seed 7) + 2400/2400 (seed 42).
- Fuzz catches: Go `json.Unmarshal` null-as-zero in wrapper
  state, float `cost` into Go int fields, `queueLen` int64
  wraparound, negative-shift panic in the retry backoff.

## Gaps

- Zen fingerprint-rotation budget is per `execute_zen` call, not
  shared across retry/failover attempts as in bansos.
- Buffered whole-body replies: `peekStreamError` scans the
  buffered body (64KiB cap kept), no 5s read-ahead deadline.
- Plugins `Apply`/RTK, security scan/redact and relay egress are
  not enforced in the forward path yet.
- Catalog carries zen/kilo only; llm7/ovh/local members are
  recorded-usable but have no lane wiring.
