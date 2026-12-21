# zen-identity — unit 4 evidence

Rust port of [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
Zen identity/headers (`internal/upstreams/clients.go` identity half:
UA env pin + rotation pool, session/request id layout, identity file,
load state machine, opencode header shaping, fingerprint rotation,
SQLite row selection), landed natively as
`router-providers::zen_identity`.

## How it was recorded

Identity is stateful (identity file, local OpenCode DB, 30s cache,
burned session, rotation count, env) and mints random values, so
recording went through wrappers in a **throwaway copy** of
bansos-router-go that inject the full state as JSON, call the real
original, and normalize freshly minted values (`ses_`/`msg_` ids,
project/trace/span hex) to deterministic placeholders. Header sets,
state transitions and identity-file contents are recorded byte-exact.
A panic from the original (negative rotation count indexing the UA
pool) is recovered as an error with the same text. The local DB
fixtures are the synthetic SQLite files from the original's tests.
The real bansos repo was never modified; `--from-tests` captured 0.

Recreate the recording source (the `root` in `rust-anything.json`):

```sh
bash make-original.sh  # copies bansos-router-go to /tmp/bansos-zenid-src
                       # and adds zen_identity_record_export.go
```

## Evidence (2026-12-22, rust-anything 6.3.0)

- Record: **1648 cases** (919 threw — mostly generated plain strings
  that are not JSON; 103 hand inputs and 379 inner-value mutations
  carry the state shapes).
- Diff: **1648/1648 exact**, error text compared.
- Gate: **passed** (held-out skipped for Go ports; fuzz covers it).
- Fuzz: **840/840** (seed 20261222) and **845/845** (seed 42) with
  the valid-state generator, **3530/3530** built-in (seed 7;
  first run caught Go duration-overflow cache freshness).

```sh
rust-anything record . --count 60 --inputs inputs.jsonl \
  --from-tests -- go test ./internal/upstreams/ -run 'TestZen|TestRotate|TestQuery' -count=1
rust-anything build . && rust-anything diff . && rust-anything gate .
rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
```

## Findings that shaped the landing

- **Authorization is `Bearer public`** — the free lane's fixed token,
  set only when the caller did not supply one.
- **Burned passthrough is discarded, not just overridden**: session,
  parent, affinity and project headers from a burned caller session
  are deleted before the rotated identity fills them, and the load
  happens before any passthrough-save so a burned session cannot
  resurrect itself into the identity file.
- **UA precedence**: env pin > rotated pool > caller passthrough
  (opencode UA only) > fallback.
- **Header lookup is canonical-key only** (`http.Header.Get`): a
  lowercase `x-opencode-session` caller key is invisible.
- **Negative rotation count panics** in the original (pool index);
  the native store returns it as an error with the recorded text.

## Named gaps

- Reading the local OpenCode SQLite DB itself is a later unit; the
  native store takes the newest local identity as injected input
  (`local_identity`), and row selection/candidate paths are ported.
- Env override names are this fork's own (`ROUTER_OPENCODE_UA`,
  `ROUTER_ZEN_ROTATION`); recorded behavior takes the env value.
- Randomness: OS `/dev/urandom` with a time/pid xorshift fallback;
  deterministic source exists for tests and this evidence port.
