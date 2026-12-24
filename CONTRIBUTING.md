# Contributing

## Setup

Rust via [rustup](https://rustup.rs) — `rust-toolchain.toml` pins the exact
toolchain (1.100.1; bump deliberately with the workflow inputs), then:

```bash
cargo install rust-anything cargo-nextest cargo-deny just   # latest, always
cargo run -- doctor
pre-commit install   # optional; hooks mirror the checks below
```

## Dev loop

```bash
just check     # fmt + clippy pedantic + nextest + cargo-deny
just update    # cargo update (latest everything), then just check
scripts/check.sh   # same gate plus release build + doctor smoke
```

Verify locally first; CI is manual-dispatch confirmation, not the debug
loop, and it stores no caches.

## Porting a unit

Behavior comes from [9router-go](https://github.com/luqman-v1/9router-go)
through [rust-anything](https://github.com/erkamyaman/rust-anything) —
record, replay, gate — as described in [docs/PORTING.md](docs/PORTING.md).
Update the unit ledger in the same change, including what the recording
did not cover. New crates are added when their first gated unit lands.

## Dependencies

Latest release of everything, always. Bump in the workspace manifest,
run the full check suite plus the affected parity gates, and record any
held bump with its reason in `docs/PORTING.md`.
