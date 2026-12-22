# Architecture

Our own layout, not a copy of
[9router-go](https://github.com/luqman-v1/9router-go)'s `internal/` tree or
[9Router](https://github.com/decolua/9router)'s Next.js structure. Behavior
is ported; structure is designed for Rust.

## Workspace

| Crate | Owns |
| --- | --- |
| `router-core` | Configuration, shared errors, ids. No IO beyond env. |
| `router-providers` | Provider lanes (Zen free, Kilo free first), upstream clients, the Bun TLS fingerprint. |
| `router-server` | actix-web HTTP surface: compatible API + management routes. |
| `router-cli` | The `9router-rs` binary: `serve`, `doctor`, later daemon/config commands. |

Crates are added when their first gated unit lands, not before — no stub
crates. Planned, in port order:

- `router-translator` — OpenAI chat / Responses / Anthropic message
  translation, ordered-JSON gate shaping.
- `router-store` — SQLite persistence (rusqlite, bundled).
- `router-dashboard` — embedded web UI assets and their routes.

## Rules

- **Latest everything.** Dependencies, plugins, tools and the toolchain
  track their latest release. Dependabot opens the bumps; `cargo update`
  runs before a release; a bump that breaks a parity gate is fixed or
  held with the reason recorded in `docs/PORTING.md`, never silently
  pinned forever. The one exact pin is `wreq =6.0.0-rc.31`: it is the
  latest wreq release (the 6.0 line is still release candidates) and its
  BoringSSL `ClientHello` matches Bun exactly — any successor must re-pass
  the local fingerprint capture before it replaces it.
- **No unsafe.** `unsafe_code = "forbid"` workspace-wide.
- **Clippy pedantic** on, with the few shape-fighting lints allowed in the
  workspace manifest and nowhere else.
- **Behavior parity over structure parity.** When the Go code's shape and
  idiomatic Rust disagree, Rust wins and the recording proves the behavior
  did not move.
- **Zero-config defaults.** `9router-rs serve` works with no config file,
  no API key and no setup step for the free lanes.
