# Porting with rust-anything

Behavior is ported using
[rust-anything](https://github.com/erkamyaman/rust-anything), from the
source that actually works per lane:

- **Zen free + Kilo free:** [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
  — device-verified against the gates. The original
  [9router-go](https://github.com/luqman-v1/9router-go) Zen free lane
  does not work, so it is a secondary reference for these lanes, never
  the recording source.
- **Everything else:** [9router-go](https://github.com/luqman-v1/9router-go),
  with [9Router](https://github.com/decolua/9router) as reference where
  they differ.
This is mandatory, not a preference: hand-written behavior without a
recorded parity check does not land.

## The loop, per unit

```bash
cargo install rust-anything        # latest, always
rust-anything analyze <9router-go> # ranked units, readiness, risks
rust-anything bridge <9router-go> <unit>
rust-anything record <crate>       # what the original returns/throws/prints
# write the Rust unit
rust-anything diff <crate>         # replay the recording against Rust
rust-anything gate <crate>         # behavior + build + tests + review checks
```

A unit is done when `gate` passes. The gate report's first line names what
the recording did not cover; that gap is recorded in the ledger below, not
waved away. Recordings use synthetic inputs only — no real keys, sessions
or user traffic.

For whole-server behavior (streaming frames, error reshaping, header
order) the `app` commands (`app capture`, `app replay`, `app shadow`) are
the equivalent loop against the running Go server.

## Scope order

1. OpenCode Zen (free) lane end to end.
2. Kilo Code (free) lane.
3. Translator formats, storage, dashboard, remaining providers — ordered
   by `rust-anything analyze`, not by enthusiasm.

The full Go tree is ~246k lines; porting all of it up front was assessed
and rejected. Lanes land one at a time, each gated, each usable.

## Unit ledger

| Unit | Source | Status | Gate evidence |
| --- | --- | --- | --- |
| Bun TLS fingerprint client | spike vs Bun capture | done (pre-repo) | Local `ClientHello` capture: JA4 `t13d1713h1`, JA3 `1523504b38f0fae0d881d4b6554aac1b`, 17 ciphers / 13 extensions exact. Device-verified 2026-12-22 (see live gate row). |
| Workspace foundation (config, provider registry, health) | new code, no original behavior | done | `cargo test`, clippy pedantic, `doctor` + `serve`/`/healthz` smoke. |
| Source analysis | [9router-go](https://github.com/luqman-v1/9router-go) @ `82f140b` | done | `rust-anything analyze` 6.3.0: 247,554 lines, 97 units, 17 ready / 80 caution / 0 blocked. Full plan: `porting/analyze-9router-go-2026-12-21.md`. |
| jsonv string core (`AppendString`, `Units`, `SliceText`) | bansos-router-go `internal/jsonv` | **done** | Recorded 208 cases, diff 208/208 exact, gate passed, fuzz 316/316. Landed as `router-translator::json_string`. Rest of jsonv (`Value`/`Parse`) is unbridgeable (unexported fields) and lands as native types with its consumers. |
| Ordered JSON marshal | bansos-router-go `internal/server/ordered.go` | **done** | Recorded 851 cases via exported wrappers in a throwaway bansos copy (`--from-tests` captured 0 — tests call the unexported originals), diff 851/851 exact, gate passed, fuzz 820/820 + 815/815 (valid-body generator) and 1256/1256 (built-in). Landed as `router-translator::ordered` with a native `Value` (byte-exact number literals; `serde_json` normalizes exponents). Evidence: `porting/units/ordered`. Typed-fallback HTML escaping and nil slice/map are named gaps there. |
| Zen catalog classification | bansos-router-go `internal/upstreams` | **done** | Recorded 1022 cases via exported wrappers in a throwaway bansos copy (`--from-tests` captured 0), diff 1022/1022 exact, gate passed, fuzz 990/990 + 991/991 (valid-catalog generator) and 1855/1855 (built-in). Landed as `router-providers::zen_catalog` over the native `router-translator::value` (jsonv shape: `undefined`, JS coercions, byte-exact literals). Evidence: `porting/units/zen-catalog`. HTTP fetch is the executor unit. |
| Zen identity/headers | bansos-router-go `internal/upstreams` | **done** | Recorded 1648 cases via state-injecting wrappers in a throwaway bansos copy (`--from-tests` captured 0; minted values normalized to placeholders), diff 1648/1648 exact, gate passed, fuzz 840/840 + 845/845 (valid-state generator) and 3530/3530 (built-in). Landed as `router-providers::zen_identity`. Evidence: `porting/units/zen-identity`. Local OpenCode SQLite reader is a later unit (identity injected). |
| Zen transforms | bansos-router-go `internal/upstreams` + `internal/protocols` bridge | **done** | Recorded 891 cases via wrappers in a throwaway bansos copy (`--from-tests` captured 0), diff 891/891 exact, gate passed, fuzz 603/603 + 600/600 (valid-body generator) and 1660/1660 (built-in). Landed as `router-providers::zen_transform`. Evidence: `porting/units/zen-transform`. |
| Zen executor | bansos-router-go `internal/server` + `internal/upstreams` | **done** | Recorded 912 cases via wrappers in a throwaway bansos copy (catalog fetch against local test servers; `--from-tests` captured 0; re-recorded 2026-12-22 with the real responses-wire outbound), diff 912/912 exact, gate passed, fuzz 306/306 + 303/303 (valid-body generator) and 1566/1566 (built-in). Landed as `router-providers::zen_executor` with async 429 rotation driver. Evidence: `porting/units/zen-executor`. |
| Live gate + device A/B | — | **done — device PASS 2026-12-22** | Zen lane wired into `router-server` (`/v1/models`, `/v1/chat/completions`, `start --bg`/`stop`/`status`). Termux build (NDK + libclang + NDK static libc++, `docs/DEVICE-AB.md`) and probe on device: catalog live, chat `big-pickle` 200 streaming, rotations=0 — gate accepts the Rust lane. |
| Kilo free lane | bansos-router-go `internal/upstreams` | **done** | Recorded 1581 cases via wrappers in a throwaway bansos copy (catalog fetch against local test server, pace categorical; `--from-tests` captured 0), diff 1581/1581 exact, gate passed, fuzz 236/236 + 236/236 (valid-shape generator) and 2395/2395 (built-in). Landed as `router-providers::kilo`, wired into `router-server` (merged catalog, paced chat). Sandbox + device probe 2026-12-22: 15 Kilo models live merged with Zen (25 total), `kilo-auto/free` chat 200 on both. Evidence: `porting/units/kilo`. |
| Translator A: responses encode/decode (non-stream) | bansos-router-go `internal/protocols` | **done** | Recorded 1893 cases via wrappers in a throwaway bansos copy (`--from-tests` captured 0; minted ids/timestamps normalized to placeholders), diff 1893/1893 exact, gate passed, fuzz 1454/1454 + 1450/1450 (valid-shape generator) and 2876/2876 (built-in). Landed as `router-translator::responses` (`ChatToResponsesBody`, `ResponsesToChatJson`, `RenderResponse`, `ExtractReasoningText`, `SanitizeChatBody`, `ParseChatTurn`, `ParseResponsesTurn`, `ToChatResponse`), wired into zen-executor responses-wire outbound. Evidence: `porting/units/translator-responses`. No live model carries `wireApi: "responses"` today, so wiring is recording-verified, not live-probed. |
| Translator B: stream + Anthropic | bansos-router-go `internal/protocols` | **done** | Recorded 3223 cases via wrappers in a throwaway bansos copy (`--from-tests` captured 0; stateful encoders driven by op/frame sequences, minted ids/timestamps normalized to placeholders preserving distinctness), diff 3223/3223 exact, gate passed, fuzz 170/170 + 158/158 (valid-shape generator) and 4685/4685 (built-in). Landed as `router-translator::{anthropic, caller_tools, stream}` (`AnthropicEncoder`, `ResponsesEncoder`, `ChatStreamDecoder`, `ChatToolCallFilter`, `CallerTools` bridging, Anthropic conversion, SSE helpers), wired into `router-server`: responses-wire reply decode (JSON + SSE), injected-tool-call filter on streamed chat, forced-stream fold for non-stream chat, and `POST /v1/messages` (message JSON + encoder SSE). Evidence: `porting/units/translator-stream`. Sandbox + device probe 2026-12-22: `/v1/messages` non-stream 200 `pong` + streaming `message_start`/`thinking_delta`, chat non-stream folded 200, chat stream `[DONE]`. No live model carries `wireApi: "responses"`, so responses-wire decode is recording-verified, not live-probed; wiring is buffered-whole-body, not incremental. |
| `/v1/responses` endpoint | bansos-router-go `internal/server` | **done** | Recorded 653 cases via wrappers in a throwaway bansos copy (inline lowering mechanically extracted, byte-identical block; `--from-tests` captured 0), diff 653/653 exact, gate passed, fuzz 253/253 + 253/253 (valid-shape generator) and 842/842 (built-in). Landed as `router-translator::responses_endpoint` (turn lowering, `sseErrorMessage`, `errBody`), wired into `router-server` (`POST /v1/responses` + `/responses`, Zen/Kilo resolution, `RenderResponse` non-stream, Responses-encoder SSE stream, forward-error shape). Sandbox + device probe 2026-12-22: `big-pickle` + `kilo-auto/free` non-stream 200 `pong`, Kilo stream `response.created` events; Zen stream hit sandbox quota 429 (error shape verified). Evidence: `porting/units/responses-endpoint`. Buffered whole-body, not incremental. |
| Storage/config foundation | bansos-router-go `internal/config` + `internal/routing` + `internal/plugins` (normalize) + `internal/security` (`NormalizeConfig`) + `internal/state` | **done** | Recorded 2441 cases via state-injecting wrappers in a throwaway bansos copy (file contents/env injected, temp paths/pids normalized; `--from-tests` captured 0), diff 2441/2441 exact, gate passed, fuzz 172/172 + 177/177 (valid-shape generator) and 3630/3630 (built-in). Landed as `router-core::config_store`, wired: `<data_dir>/config.json` load (env/`--port` win, file bind/port only when explicitly set, zero-config 127.0.0.1:20128 unchanged), doctor summary + warnings, `/api/providers` config summary (Kilo key never exposed), combos listed as `combo/<name>` in `/v1/models`, Kilo key/models env-then-file. Sandbox probe 2026-12-22: config with combo+retry, `start --bg` alt port, doctor/models/providers reflect it, chat 200. Evidence: `porting/units/config-store`. Gaps at landing: combo failover execution + retry enforcement (done next unit), security/plugin enforcement, `RunningDaemonUrl`, plugins `Apply`/RTK. |
| Combo failover + retry enforcement | bansos-router-go `internal/server` + `internal/catalog` | **done** | Recorded 3055 cases via state-injecting wrappers in a throwaway bansos copy (inline retry/transient/envelope blocks copied in logic, cooldown timing categorical ceil-seconds; `--from-tests` captured 0), diff 3055/3055 exact, gate passed, fuzz 219/219 + 219/219 (valid-shape generator) and 2389/2389 + 2400/2400 (built-in). Landed as `router-server::failover` + attempt driver in the forward path (combo order, closest-shape pick, same-model backoff within stored retry budget, cooldown parks, capability pre-check, envelope/stream-error failover, security gates), wired for chat/messages/responses. Sandbox probe 2026-12-22: `combo/fast` Zen 429 after 3 rotations failed over to Kilo 200, `combo/kilo-first` messages 200, broken combo 400 with bansos message. Device probe same day: `combo/fast` listed + chat 200 via big-pickle. Evidence: `porting/units/combo-failover`. Gaps: Zen rotation budget per attempt not shared, buffered peek, plugins/security-scan/relay enforcement. |
| Dashboard READ APIs + activity | bansos-router-go `internal/server` + `internal/activity` | **done** | Recorded 3713 cases via state-injecting wrappers in a throwaway bansos copy (config/catalog/relay/log/activity injected, paths normalized; `--from-tests` captured 0), diff 3713/3713 exact, gate passed, fuzz 204/204 + 201/201 (valid-shape generator) and 4054/4054 + 4057/4057 (built-in). Landed as `router-server::{dashboard,activity}`, wired: `GET /health`, `/bansos-go/status|config|logs|doctor|relay|usage|events` (config/logs/doctor loopback-only, exact 403 message; `settingsView` carries no key material), activity recording on completed/error forwards persisted as month JSONL + day rollups. Sandbox probe 2026-12-22: all endpoints 200, combo config visible, chat 429 recorded in usage/events, synthetic key in no output. Device probe same day: all 8 read endpoints 200 on Termux, `big-pickle` chat 200 `pong` recorded in usage (1 ok, 465 in / 28 out) and events. Evidence: `porting/units/dashboard-read`. Deferred: backup (exports saved config incl. possible keys — not ported), adapters/autostart, doctor update/harnesses (lite: `update: null`, `harnesses: []`), all write endpoints + UI bundle. |
| Dashboard UI vendor + embed (unit 1) | 9router-go `web/` + `web/embed.go` | **done** | Svelte dashboard vendored at upstream `82f140b`, pruned to Zen/Kilo scope (forced-hidden tabs: quota/cli-tools/chaos/jailbreak/plans/media×7/proxy-pools/skills; provider artwork 202→6 files), built with Bun + Vite+ (`vp` 1.11.1, deps re-resolved latest 2026-12-22, `tsc -b` clean, precompress kept). `web/dist` never committed: CI/release build it before `cargo build`; `router-server/build.rs` embeds it when present, placeholder page otherwise (fresh-clone/device builds unaffected). Serving mirrors `embed.go`: SPA fallback, immutable `assets/`, no-cache entry/`sw.js`, `.br`/`.gz` negotiation, provider png→svg fallback, range support. Auth off (`requireLogin: false` boot endpoints). Gaps: core `/api/*` reads/writes behind the pages are the next units; `/bansos-go/*` reads stay until `/api` parity + device PASS, then removed. |
| Next: dashboard core `/api` reads | 9router-go `internal/handlers` dashboard routes | next | Settings/connections/catalog/combos/keys-empty/version/monitoring shapes recorded from 9router-go handlers (rust-anything, temp-DB state injection), then usage/models reads, then writes. Remaining providers stay out of scope (Zen/Kilo only). |
