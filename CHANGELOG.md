# Changelog

## Unreleased

### Added

- First ported unit: jsonv string core (`AppendString`, `Units`,
  `SliceText`) from
  [bansos-router-go](https://github.com/jamesandrs/bansos-router-go),
  recorded/diffed/gated with rust-anything (208/208 exact, fuzz
  316/316), landed as `router-translator::json_string`. Zen/Kilo lanes
  record from bansos-router-go (device-verified); the original
  9router-go Zen free lane does not work.

- Workspace foundation: `router-core` (zero-config env configuration),
  `router-providers` (Zen free + Kilo free registry, Bun-exact TLS
  fingerprint client via wreq/BoringSSL), `router-server` (axum
  `/healthz`, `/api/providers`), `router-cli` (`serve`, `doctor`).
- Logo (`assets/logo.svg`, `assets/logo.png`).
- Porting rules and unit ledger (`docs/PORTING.md`): every behavior is
  ported from [9router-go](https://github.com/luqman-v1/9router-go) under
  [rust-anything](https://github.com/erkamyaman/rust-anything) record /
  replay / gate, Zen free first, Kilo free second.
- Latest-dependency policy with Dependabot for Cargo and GitHub Actions.
- Repo ecosystem: issue/PR templates with parity-evidence checklist,
  CODEOWNERS, SECURITY / SUPPORT / CODE_OF_CONDUCT, ADRs, roadmap,
  `justfile` task runner, pre-commit hooks (latest revs), cargo-deny,
  Dockerfile + compose, manual-dispatch CI and tag-driven release
  workflow with checksums and changelog-sourced categorized notes.
