# ADR 0002: rust-anything is mandatory

Status: accepted (2026-12-21)

## Decision

Every ported behavior goes through
[rust-anything](https://github.com/erkamyaman/rust-anything): record the
original ([9router-go](https://github.com/luqman-v1/9router-go), reference
[9Router](https://github.com/decolua/9router)), replay the same inputs
against Rust, pass `gate`. The unit ledger in `docs/PORTING.md` records
status and evidence, including what each recording did not cover.

Scope is lane by lane — Zen free, then Kilo free — not a bulk port of the
~246k-line Go tree, which was assessed and rejected: IO-bound gains do not
justify owning that divergence unverified.

## Consequences

- Slower per unit, but "done" means proven against the original, not
  plausible.
- Recordings are synthetic-input only; real credentials in a fixture are
  a security issue (see SECURITY.md).
