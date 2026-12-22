# ADR 0001: Rust stack

Status: accepted (2026-12-21)

## Decision

Rust edition 2024 on latest stable, Cargo workspace of small crates
(`router-core`, `router-providers`, `router-server`, `router-cli`; more
only when a gated unit needs one). tokio + axum for the server (superseded 2026-12-22: actix-web,
for its release cadence; all routes migrated), clap for
the CLI, serde/serde_json (`preserve_order`) for payloads, thiserror in
libraries and anyhow in the binary, tracing for logs.

Upstream HTTP goes through wreq (BoringSSL), not reqwest/rustls: the Zen
free lane gates on a Bun-identical TLS `ClientHello`, BoringSSL is Bun's
own stack, and wreq is the client that can express the exact cipher,
extension, group and key-share order. Verified by local capture
(JA4 `t13d1713h1`).

## Consequences

- One static-ish binary, no runtime dependencies for users.
- BoringSSL builds via CMake: CI and Termux/Android builds must carry a
  C/C++ toolchain; that cost is accepted for fingerprint parity.
- Structure is ours; [9router-go](https://github.com/luqman-v1/9router-go)'s
  `internal/` layout is a behavior source, not a template.
