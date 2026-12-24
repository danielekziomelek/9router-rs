<p align="center">
  <img src="assets/logo.svg" width="160" height="160" alt="9router-rs logo">
</p>

<h1 align="center">9router-rs</h1>

<p align="center"><b>9Router, rewritten in Rust — checked against the original at every step.</b></p>

9router-rs is a Rust rewrite of [9Router](https://github.com/decolua/9router),
the LLM routing gateway that connects coding tools to free and paid model
providers behind one OpenAI/Anthropic-compatible endpoint. It is ported from
[9router-go](https://github.com/luqman-v1/9router-go), the Go implementation,
with the original [9Router](https://github.com/decolua/9router) as the
behavior reference where the two differ. The Zen free and Kilo free lanes
are ported from [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
instead: it is device-verified against those gates, and the original
9router-go Zen free lane does not work.

This is not a line-by-line copy and it does not reuse either project's
repository layout or configuration. The crate structure, tooling and
conventions here are our own (see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md));
what is preserved exactly is behavior, proven unit by unit with
[rust-anything](https://github.com/erkamyaman/rust-anything): record what the
original does, replay the same inputs against the Rust port, and gate the
result before a unit is called done (see [docs/PORTING.md](docs/PORTING.md)).

## Status

Foundation stage. The workspace, CLI, HTTP server shell, provider registry
and the Bun-exact TLS fingerprint client are in place and tested. Provider
lanes are being ported in this order:

1. **OpenCode Zen (free)** — first, including the Bun `ClientHello`
   fingerprint the free lane gates on (JA4 `t13d1713h1`, verified by local
   capture).
2. **Kilo Code (free)** — second.
3. Further providers, translator formats, storage and dashboard, unit by
   unit under the same gate.

Nothing is claimed working until its rust-anything gate passes; the unit
ledger in [docs/PORTING.md](docs/PORTING.md) is the source of truth.

## Stack

Always the latest release of every dependency, plugin and tool — resolved
against crates.io at scaffold time, kept current by Dependabot, and
`cargo update` before every release.

| Piece | Choice |
| --- | --- |
| Language | Rust, edition 2024, toolchain pinned in `rust-toolchain.toml` (1.100.1; bump deliberately) |
| Async runtime | [tokio](https://crates.io/crates/tokio) |
| HTTP server | [actix-web](https://crates.io/crates/actix-web) |
| Upstream client | [wreq](https://crates.io/crates/wreq) (BoringSSL) — Bun-exact TLS fingerprint |
| CLI | [clap](https://crates.io/crates/clap) (derive) |
| Serialization | [serde](https://crates.io/crates/serde) + [serde_json](https://crates.io/crates/serde_json) (`preserve_order`) |
| Errors | [thiserror](https://crates.io/crates/thiserror) in libraries, [anyhow](https://crates.io/crates/anyhow) in the binary |
| Logging | [tracing](https://crates.io/crates/tracing) |
| Port verification | [rust-anything](https://github.com/erkamyaman/rust-anything) (`analyze` → `record` → `diff` → `gate`) |
| Checks | rustfmt, clippy (pedantic), cargo-nextest, cargo-deny |

## Quick start

```bash
cargo run --release -- doctor   # resolved config + provider lanes
cargo run --release -- serve    # HTTP router on 127.0.0.1:20128
```

Configuration is environment-only and optional: `ROUTER_HOST`,
`ROUTER_PORT`, `ROUTER_DATA_DIR` (state defaults to `~/.9router-rs`,
so `start --bg` / `stop` / `status` need no env setup).

Or with Docker: `docker compose up --build` (port 20128, named volume for
data).

## Dashboard

The dashboard is the [9router-go](https://github.com/luqman-v1/9router-go)
Svelte UI vendored under [`web/`](web/README.md), served at `/dashboard`
by the same binary. `web/dist/` is never committed: CI and release
builds compile it with Bun + Vite+ (`vp`) before `cargo build`.

### CI / release build

Automatic — workflows run `bun install --frozen-lockfile && bun run
build` in `web/` before building Rust, so release binaries always
bundle the real dashboard.

### Local build (Bun + vite-plus)

```bash
cd web
bun install --frozen-lockfile
bun run build
cd ..
cargo build --release
./target/release/9router-rs serve   # http://127.0.0.1:20128/dashboard
```

Release builds use fat LTO + `panic = "abort"` + full strip. For a
device-local build tuned to the exact CPU (never committed, CI stays
portable):

```bash
RUSTFLAGS="-C target-cpu=native" cargo build --release
```

Web checks use the full Vite+ toolchain: `bun run check` (vp
lint + typecheck, warnings denied), `bun run test` (vp test),
`bun run lint`, `bun run fmt`.

### No dashboard build (placeholder)

```bash
cargo build --release
./target/release/9router-rs serve   # /dashboard serves a placeholder
```

A plain Rust build embeds no bundle and `/dashboard` explains how to
build it; the API is unaffected. See [`web/README.md`](web/README.md)
for dev mode, the pruned/hidden tabs (Zen/Kilo-only scope) and how to
re-sync the UI from upstream.

## Development

```bash
cargo install just cargo-nextest cargo-deny rust-anything  # latest tools
just check        # fmt + clippy pedantic + tests + cargo-deny
just update       # cargo update (latest everything) + full check
```

Architecture, porting rules, roadmap and decision records live in
[docs/](docs/README.md). Contributing rules are in
[CONTRIBUTING.md](CONTRIBUTING.md); security reports go through
[SECURITY.md](SECURITY.md), never a public issue.

## Credits

- [9Router](https://github.com/decolua/9router) by
  [decolua](https://github.com/decolua) and contributors — the original
  project this rewrites.
- [9router-go](https://github.com/luqman-v1/9router-go) by
  [Luqmanul Hakim](https://github.com/luqman-v1) — the Go implementation
  this port records behavior from; its Svelte dashboard (`web/`) is
  vendored here under MIT with attribution in
  [`web/README.md`](web/README.md).
- [bansos-router-go](https://github.com/jamesandrs/bansos-router-go) —
  the device-verified Zen/Kilo free-lane implementation this port records
  those lanes from.
- [rust-anything](https://github.com/erkamyaman/rust-anything) by
  [erkamyaman](https://github.com/erkamyaman) — the record/replay/gate
  tooling every ported unit must pass.

## License

[MIT](LICENSE), with the original projects' copyright notices preserved.
