# AGENTS.md

9router-rs: Rust rewrite of [9Router](https://github.com/decolua/9router),
ported from [9router-go](https://github.com/luqman-v1/9router-go), with Zen/Kilo free lanes from [bansos-router-go](https://github.com/jamesandrs/bansos-router-go) (device-verified; 9router-go Zen free does not work). Credits
and links stay in the README; structure and config are our own.

## Non-negotiables

- **rust-anything for every ported behavior.** Record the original, replay
  against Rust, `gate` must pass before a unit is done. No hand-copied
  behavior without a recording. See `docs/PORTING.md` and keep its unit
  ledger current in the same change.
- **Latest everything.** Dependencies, plugins, tools, toolchain: latest
  release, always. Resolve against crates.io / upstream at the time of
  the change; do not copy a version from memory or from the source repos.
  `wreq` is exact-pinned only because `6.0.0-rc.31` is its latest release
  and fingerprint-verified; re-verify the Bun `ClientHello` (local
  capture, never a public echo service behind a proxy) on any bump.
- **Scope:** Zen free first, Kilo free second. Do not start other
  providers, the dashboard or storage ahead of the ledger order without
  being asked.
- **Verify locally before CI.** `cargo fmt --check`, clippy pedantic with
  `-D warnings`, `cargo test` (nextest where available), and run the
  binary (`doctor`, `serve` + `/healthz`) before pushing. CI confirms; it
  does not debug.
- **No CI cache storage, no per-commit builds.** Workflows are manual
  dispatch / tag only, failures report in the run summary, never as
  auto-opened issues.
- **Zero-config defaults** for the free lanes; no manual API-key or env
  setup steps where the software can configure itself.
- Mentions of the original or sister repositories are linked, first
  prominent mention per file; code spans and commands stay unlinked.
