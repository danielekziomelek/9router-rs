# Roadmap

Order is a commitment, dates are not. Each step lands only through the
rust-anything gate ([PORTING.md](PORTING.md)).

1. **Foundation** — workspace, CLI, server shell, provider registry, Bun
   fingerprint client, repo ecosystem. ✅
2. **Zen free lane** — catalog, request shaping (ordered JSON, identity,
   builtin tools, tool aliasing), streaming, 429 rotation, error
   reshaping. Device A/B against the Go lane before it is called shipped.
3. **Kilo free lane** — catalog, auth-free gateway requests, streaming.
4. **Translator crate** — OpenAI chat / Responses / Anthropic formats as
   gated units, shared by both lanes.
5. **Store crate** — SQLite persistence for keys, combos, usage.
6. **Dashboard** — embedded UI over the management API.
7. **Distribution** — release binaries (Linux/macOS/Windows, Android
   Termux arm64), install script, checksums, categorized release notes.
8. **More providers** — by demand, each a gated unit, never a bulk copy.
