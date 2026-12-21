# ADR 0003: Always latest dependencies, plugins and tools

Status: accepted (2026-12-21)

## Decision

Every dependency, plugin, tool, Action and the Rust toolchain tracks its
latest release. Versions are resolved against crates.io / upstream at the
time of the change — never copied from memory or from the source repos.
Dependabot proposes weekly Cargo and Actions bumps; `cargo update` runs
before every release; pre-commit hook revs are bumped when upstream tags.

The single exact pin is `wreq =6.0.0-rc.31` because that **is** the latest
wreq release and its fingerprint is capture-verified. A successor replaces
it only after re-passing the local Bun `ClientHello` capture and the
affected parity gates.

## Consequences

- Breakage arrives in small, attributable bumps instead of one giant
  upgrade.
- A bump that breaks a gate is fixed forward or held with the reason in
  `docs/PORTING.md`; silent permanent pins are not allowed.
