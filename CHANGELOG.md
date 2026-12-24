# Changelog

## Unreleased

### Changed

- Small-decisions bundle (Jayden accepted all,
  2026-12-24): Responses terminal `response.output`
  keeping both message and tool items at reused
  `output_index` 0 is now an accepted divergence from
  Go (its index-keyed terminal map drops one; decolua
  JS keeps both) — fixture
  `responses_output_index_reuse_keeps_terminal_items`.
  Rust toolchain is exact-pinned: `rust-toolchain.toml`
  channel `1.100.1` instead of floating `stable` (the
  float caused the 2026-12-22 android E0463 missing-std
  failure); workflow toolchain inputs match and the
  interim `RUSTUP_TOOLCHAIN` env override is dropped
  (workflow files land via Jayden's commit). Bump the
  pin deliberately, locally verified, never by drift.

### Added

- Guardrails outbound enforcement (non-streaming):
  the same stored warn/mask/block policy now also
  enforces on buffered responses for
  chat/messages/responses (incl. `/responses`) and
  playground chat when `guardrailsEnabled` is on.
  Warn is audit-only (response byte-identical), mask
  rewrites matched string values to `[REDACTED]`
  (keep-label/custom replacements preserved; top-level
  response identity fields `id`/`object`/`model`/
  `status`/`type`/`role`/`stop_reason` etc. never
  masked, nested content/tool values masked), block
  answers Go's 451 envelope
  (`guardrail_error`, code 451) identically on every
  lane and is non-retryable — the scan runs once on
  the final reply after every combo/fusion attempt,
  so no failover leg sees refused content. Outbound
  resolution is global -> model -> API key on the
  requested model (model policies now resolve
  outbound; provider/chain stay
  `stored_not_resolved`). **Streaming responses are
  not scanned** (no audit either) — stated in the
  Security panel, `doctor`, and policy `scopeNote`.
  Blocked turns record an activity error row
  (`status_code` 451, `finish_reason`
  `guardrail_blocked`) retaining provider usage/cost;
  pricing unchanged. Plain-text buffered bodies scan
  as text (Go `ScanResponseBody` parity); oversize/
  store errors fail open audited; upstream error
  replies pass unscanned. Default remains off;
  matched text is never logged or persisted. Go
  recording executed against pin `82f140b` with Go
  1.27.5: 19 cases, 18 exact, 1 tagged divergence
  (structural top-level exclusion), closing the
  inbound slice's Pax should-fix.

- Guardrails inbound enforcement (slice 1): stored
  warn/mask/block policies now enforce inbound on
  chat/messages/responses (incl. `/responses`) and
  playground chat as soon as `guardrailsEnabled` is on —
  **if you stored a warn/mask/block policy during the
  log-only era and left the switch on, it starts
  enforcing on upgrade** (`doctor` flags this). Warn is
  audit-only (traffic byte-identical), mask rewrites
  matched string values to `[REDACTED]` (keep-label and
  custom replacements preserved; keys and top-level
  `model`/`stream`/id fields never masked), block rejects
  with Go's 400 envelope before the provider and writes
  no activity row, only the guardrail audit row.
  Resolution stays global + API key; provider/model/chain
  policies report `effectiveAction:
  "stored_not_resolved"` and outbound/streaming scanning
  remains deferred. Oversize/non-JSON/store-error bodies
  forward unscanned (fail-open, audited without matched
  text). Default remains off; matched text is never
  logged or persisted.
  Device PASS 2026-12-24 at `459b99c` (attested
  artifact, isolated data): fresh `guardrailsEnabled`
  false; block policy while disabled chat 200, 0 logs;
  enabled block exact 400 envelope on
  chat/messages/responses, activity total unchanged
  (1 -> 1), 3 `block`/`email` audit rows, marker absent
  from the data dir; warn/mask/log_only chats 200 with
  matching audit rows; allow and disabled-again chats 200
  with logs unchanged; real install restored health 200.
  Limits stated: the mask leg proves 200 + audit +
  marker-absent, not that upstream saw `[REDACTED]` (no
  mock upstream), and the recorded Go mask shapes were
  transcribed from pin source, not executed against Go —
  executing that recording is the next guardrails unit.

- RTK savings stats: chat requests RTK compresses now
  record counts-only `tokensSaved` (whole-body len/4
  estimator) and per-filter `rtkCategoryCounts` on the
  activity row (main/judge leg only, no fusion double
  count, no sample/content stored or logged). Compression
  analytics (`/api/analytics/compression`) aggregates
  totals, by-mode/provider/model, hourly trend, top savers
  and `byRtkCategory`; usage stats gains
  `totalTokensSaved` when nonzero; `doctor` appends the
  RTK total + per-filter breakdown when nonzero. RTK off
  or bypassed records nothing (defaults unchanged).
  Scope is RTK only: caveman input compression stays
  unmeasured, matching Go.
  Device PASS 2026-12-24 at `6e7801d`: fresh/off 0,
  on saved 1753 (`git-branch` count 1, category 1702),
  usage total matches, bypass unchanged, doctor suffix
  exact, marker absent, real restore health 200.

- Credential vault (keys/auth 1b): set
  `ROUTER_MASTER_KEY` (base64 32-byte, env only) to seal
  `kiloApiKey` and local-upstream API keys at rest with
  AES-256-GCM envelope encryption (per-secret data key,
  Go wire format); plaintext migrates on boot, blank
  writes preserve, wrong/absent/malformed master keys
  fail named in `doctor` without overwriting sealed
  material. Security panel vault status/rotate endpoints
  are live (counts only; rotation re-wraps data keys).
  Settings/export/import share one secret denylist
  (ciphertext and `mitmSudoEncrypted` strip too),
  nested secret-shaped fields sanitize recursively,
  pre-existing secret override headers strip on
  read/export/persist, and unused webhook/tunnel/
  tailscale secret writes refuse with a named 501.
  A sealed slot that cannot open with the current or
  previous master refuses any change by name (wrong-
  master overwrite, planted sealed pair, deletion);
  blank/identical writes preserve it byte-identical.
  Note: bansos legacy backups are not rewritten and may
  still hold pre-import plaintext (doctor counts them).
  Envelope parity is recorded against real Go vault:
  380/380 exact projection replay (385 generated,
  5 duplicates deduped; two fuzz seeds),
  Go-sealed material opens in Rust and Rust-sealed
  material opens in Go (120/120); base64 errors now
  name the input byte exactly as Go.
  Device PASS 2026-12-24 at `b5850eb`: doctor
  migration sealed 2 / plaintext 0, config mode 600;
  mitm/secrets absent from settings, export, and
  import with the sealed pair preserved; wrong-master
  PUT refused with config byte-identical; absent-master
  planted pair refused and not persisted; correct-master
  PUT sealed; rotate rewrapped 1, failures []; previous-
  only doctor wording exact; real install restored
  health 200, vault disabled with no credential slots
  (opt-in master key not set on the real install).

- Activity reads now come from SQLite (`usageHistory`)
  with the JSONL month files kept dual-written as
  fallback/rollback: `ROUTER_ACTIVITY_DB=off`, a corrupt
  database, or a failed database read serves JSONL
  instead (counted and logged, never silently empty),
  and a missed dual-write unions both stores until the
  next start backfills. Diagnostic detail rows are
  retained 30 days / newest 5,000 (Go bounds); the
  usage ledger itself is kept until the operator prune
  endpoints run, which bound both stores together.
  `doctor` reports the read source, row counts vs
  JSONL, reconciliation, and retention bounds.
  Device PASS 2026-12-24 at `f070abe`: seeded total
  2; locked-database prune `success: false` pruned 0
  with JSONL intact and total still 2; chat made 3;
  prune removed the 2 old rows (`success: true`),
  total 1, doctor reconciled rows 1 / JSONL 1;
  DB-ahead doctor wording exact after JSONL removal
  and total still 1 from SQLite; rollback
  (`ROUTER_ACTIVITY_DB=off`) total 0; corrupt
  database doctor ERROR with JSONL fallback; real
  install restored health 200, doctor rows 45 /
  JSONL 45 reconciled.

- Caps/meta and `/v1/models` now read the synced
  models.dev snapshot: synced modalities only turn
  vision/pdf/audio/video on, synced limits fill only
  unset context/output (own/provider caps and operator
  overrides win), combos fold narrowest-leaf, and
  `/v1/models` entries carry `capabilities` with
  `context_length`/`max_completion_tokens` mirrors.
  Kilo keying gap preserved; no cache, defaults
  unchanged. Device PASS 2026-12-24 at `d6bfff8`:
  seeded cache doctor modalities 1 limits 1 schema
  current; `/v1/models` 26 entries, capability fields
  on all; big-pickle vision/audio on with context
  200000 / output 32000 (own caps win over synced
  999000/9999), caps and meta views agree; real
  install 25 entries, capabilities on all 25, vision
  on 9, context populated on all 25, hy4-flash-free
  vision on context 1048576.

### Fixed

- Activity prune/clear ordering: the SQLite delete now
  runs first in one transaction and a locked database
  aborts before JSONL is touched, reporting
  `success: false` instead of silently succeeding while
  pruned rows resurrect from the unpruned database.
  Import-replace propagates the same failure, and
  `doctor` now distinguishes DB-ahead-of-JSONL (backfill
  will not remove DB rows) from JSONL-ahead.
  Device-verified 2026-12-24 at `f070abe` (locked
  prune above; no resurrection after unlock).

- Guardrails follow-ups: `doctor` now reports the
  guardrails state (on/off, log-only clamp, policy and
  audit-log counts, retention bound, scope note);
  audit rows are retained 90 days / newest 10,000
  (pruned best-effort on insert and serve-open,
  fail-open); policy views carry a `scopeNote`
  (inbound resolves global + API key only —
  provider/model/chain policies are stored, not
  resolved inbound); the Security panel no longer
  claims enforcing/masking/blocking (warn/mask/block
  are stored, effective action log only) and its
  toggle defaults off like the typed setting.
- RTK settings view: fresh installs showed RTK
  Active/`standard` while doctor/effective were off —
  the TokenSaver component defaulted on and read
  `!== false`; it now defaults off and reads
  `=== true`, matching the settings API
  (`rtkEnabled: false` fresh, fixture-proven).
  Device PASS 2026-12-24 at `4c68cdc` for the
  guardrails follow-ups: doctor line exact (off,
  log-only clamp, policies 0/0 → 1/1, retention
  90d/10,000, scope note), provider policy
  `effectiveAction: log_only` + `scopeNote`, RTK
  true/false PUT → restart read exact, real restore
  health 200. RTK anomaly then still open (fresh
  isolated device `rtkEnabled: true`, doctor
  `plugins: rtk/full` vs sandbox false); closed by
  the default-off fix below, device PASS at
  `4d741ce`.
- RTK default off: fresh installs could show RTK
  Active/`standard` — the TokenSaver component
  defaulted on (now off, reads `=== true`), and a
  fresh data dir under a HOME with a bansos config
  imported the bansos plugin seed (rtk on/full)
  verbatim via legacy import, turning RTK effectively
  on. The exact-seed fix still missed the real device
  shape (a `serena` plugin entry), so legacy import now
  forces every known plugin toggle off in any
  representation (nested/flat/case/level-only, incl.
  under `settings`) in the persisted migrated file, and
  drops unknown plugin entries entirely (`serena` is not
  bundled in 9router/9router-go; drop logged). Already-
  migrated installs heal the same way: unknown entries
  dropped, known toggles forced off only while nested
  plugins still match the bansos backup. Explicit
  canonical state is preserved: no-marker config keeps
  even unknown entries, post-migration enables stay on.
  Verified locally doctor-first + serve per variant:
  `rtkEnabled: false` + doctor `plugins: all off`.
  Root cause: the unknown `serena` entry bailed the
  exact-seed check and doctor persisted an RTK-on
  migrated marker. Device PASS 2026-12-24 at
  `4d741ce`: doctor fresh `plugins: all off`,
  migrated config known 5 plugins with rtk
  `enabled: false`, `serena` absent from config and
  settings, fresh `rtkEnabled: false`, explicit
  PUT true survived restart, real restore health
  200.

- Caveman level persistence: switching level (e.g.
  `wenyan-ultra` back to `full`) now persists across
  restart. The settings write landed in nested
  `plugins` while the stale flat `cavemanLevel` from
  the previous save stayed in raw config, and persist's
  canonical-wins flat expansion shadowed the new level;
  written toggle fields now drop their stale flat twins
  (all plugin toggles, wholesale `plugins` updates too).
  Fixture round-trips every caveman level
  PUT → persist → reload with `cavemanInputMode`
  flipping alongside.
  Device PASS 2026-12-23: `wenyan-ultra`, `full` and
  `lite` each survived restart exactly (level nit
  closed).
- Catalog cache-schema resync: installs whose
  models.dev cache predates modalities/limits (pricing
  rows only, empty `models`/`providers`) now heal on
  serve — a prompt unconditional resync (the persisted
  ETag is withheld, so a 304 cannot keep modalities/
  limits empty) stamps the cache schema and populates
  modalities/limits. A failed heal keeps the old
  pricing, retries on the normal cadence/next boot
  (never a loop), and `doctor` labels the schema state;
  with `ROUTER_CATALOG_SYNC=off` nothing syncs and
  doctor says the resync is pending but off. Foreign
  cache sections are never clobbered by the heal.
  Device PASS 2026-12-23: seeded pre-schema cache
  healed to `schema current` (rows 12980, modalities
  9688, limits 10035, `schemaVersion 2`); real cache
  healed the same.

### Added

- RTK tool-output compression (tokensaver T1b): the
  TokenSaver RTK toggle now runs the real engine —
  68 filters (git/build/test/package/docker/system
  lanes, coverage/hexdump/base64/lockfile/devserver/
  npm-ls special lanes, normalize + dedup stages)
  compress large tool results in chat/Responses/Claude
  shapes before the style savers, with protected
  (read/grep/edit/…) and error results left untouched
  and `X-9Router-Token-Saver` bypassing everything.
  `POST /api/tokensaver/rtk/test` and
  `GET /api/tokensaver/rtk/filters` answer for real
  (dashboard-gated, sample never logged or stored),
  replacing the T1a 501 named gaps. Default off;
  all-off traffic is byte-identical.
  Device PASS-with-anomaly 2026-12-23: filters 68
  incl. `git-status`, rtk/test saved 92.7% (357 → 26
  tokens), chats 200 off/on/bypass/disabled, sample
  marker absent from log, real restore health 200.
  Anomaly then: fresh settings read
  `rtkEnabled: true` / `standard` while `doctor`
  reported `plugins: all off`; root-caused to the
  legacy bansos import (see Fixed) and closed,
  device PASS 2026-12-24 at `4d741ce`.

- Guardrails (log-only): inbound PII / prompt-injection /
  secrets detectors with policy CRUD and audit logs/stats
  in the Security panel (`/api/guardrails/*`). Policies
  keep their configured warn/mask/block action, but this
  unit enforces log-only: requests are never mutated or
  blocked, policy views report `effectiveAction:
  "log_only"`, and audit rows name the clamp. The tap is
  opt-in (`guardrailsEnabled`, default off) and matched
  text is never logged — findings carry detector, span
  and severity only. Outbound scanning, masking and
  blocking are deferred.
  Device PASS 2026-12-23: default off, block policy
  reported `effectiveAction: "log_only"`, seeded chat
  still 200 with one clamp-reason log row, matched
  text absent from logs and the whole data dir, stats
  counted it, disabling stopped new rows.
- Synced-catalog modalities/limits (models.dev): the
  background catalog sync now also ports input modalities
  (vision/pdf/audio/video) and token limits, not just
  pricing. `/api/models` capabilities gain pdf/videoInput
  from the synced catalog (modalities only ever turn a
  capability on), and context/output fill from synced
  limits when the catalog row leaves them unset, before
  the 128k/4k defaults; combos fold the same per-leaf
  overlay. Cache `models`/`providers` sections are typed
  (Go shape); a foreign section that cannot parse typed
  is still preserved verbatim, never clobbered. Doctor
  reports modality/limit row counts. Keying honesty is
  unchanged: the Zen lane reads models.dev `opencode`
  rows, and the Kilo lane keeps Go's keying gap
  (kc/kilocode never reach models.dev `kilo` rows), so
  synced modalities/limits do not cover the Kilo lane.
  Caps/meta views and `/v1/models` do not read the synced
  snapshot yet.

  Device PASS 2026-12-23: `/api/models` 12 entries,
  capability fields present, context/output populated,
  hy4-flash-free vision on. Live synced modalities since
  device-proven by the cache-schema heal above
  (modalities 9688, limits 10035, real cache same).
- Token saver style prompts (unit T1a): the Caveman,
  Ponytail and ADHD dashboard toggles now actually inject
  their system prompts (lite/full/ultra, caveman wenyan and
  Indonesian variants included), in that order, once per
  request, with per-key/per-model caveman scopes, the
  auto-clarity bypass for security/destructive/detail
  requests, optional caveman input-prompt compression
  (English + Indonesian filler, preserve keywords), and the
  `X-9Router-Token-Saver: off` per-request opt-out.
  `POST /api/tokensaver/caveman/test` powers the dashboard
  preview/test (sample text is never logged). RTK
  compression is the next unit (T1b); until it lands, its
  dashboard test/filter endpoints answer an explicit
  dashboard-gated 501 naming RTK/T1b instead of 404. Caveman wenyan levels now persist
  instead of silently reverting to full. Device PASS
  2026-12-23: defaults off, caveman/test compress
  16→8 tokens (50% saved), RTK 501×2, wenyan persists,
  caveman/bypass/input-mode chats 200, sample absent
  from log. (The level-switch-back persistence nit
  found in that batch is fixed above.)

- Dashboard login + bind revisit (unit 1a-iii): a fresh
  install gets a loopback-only setup wizard (set a
  password or explicitly skip); existing installs upgrade
  with login off and are never locked out. There is no
  default password. Passwords are Argon2id (OWASP
  parameters) in a separate `auth.sqlite3`; sessions are
  opaque, server-side and revocable (logout, password
  change, require-login toggle and the new local-only
  `9router-rs auth reset-password` CLI all revoke
  immediately; there is no remote reset endpoint). Once
  login is on, the dashboard API requires the session
  cookie — a client API key never grants dashboard
  access, and a session never grants `/v1` — with CSRF
  checks on mutations and per-IP failed-login backoff
  (the correct password always works). Always-protected
  routes (shutdown, restart, lockouts, TOTP, database
  export/import) require a session even with login off,
  apart from Go's storage-maintenance exception. TOTP,
  SSO and CLI-token are named 501 gaps. Non-loopback
  binds are now possible only with requireLogin on, a
  password set and at least one active client key;
  otherwise the bind is refused naming each missing
  piece, with no escape hatch, and doctor/start warn
  that plain HTTP on a LAN is sniffable (use a tunnel or
  TLS reverse proxy). Settings report the real
  `requireApiKey`/`requireLogin`/`hasPassword` state.
  Device PASS 2026-12-23: bind refuse naming pieces,
  wizard setup, 401 separations, Argon2id login
  123/121/120ms, bind allow + plain-HTTP warning,
  CLI reset kills old password, existing install
  restored login-off (no lockout).

- Client API key enforcement (unit 1a-ii): once any key is
  stored, the engine lanes (`GET /v1/models`,
  `POST /v1/chat/completions`, `POST /v1/messages`,
  `POST /v1/responses`, `POST /responses`) require it — no
  loopback exemption — while `/health` stays public and the
  dashboard is unchanged until login lands (1a-iii). With
  zero stored keys auth stays off, so existing installs are
  never locked out, and deleting the last key reopens the
  lanes; a toggled-off key keeps enforcement on and answers
  inactive. Keys are accepted via `Authorization: Bearer`
  or `X-API-Key`, and via `?key=`/`?apiKey=` only on
  streaming turns (the secret is never logged — request
  traces carry the path without the query string). A
  corrupt or unreadable keys database fails closed with a
  named 503 instead of opening the lanes. Revocation is
  immediate (database lookup every request, no cache).
  Repeated failed attempts from one IP back off with
  429 + `Retry-After` after 10 failures in 60 seconds,
  while a correct key from that IP always works. Usage is
  attributed per key: activity events carry the key id and
  a name snapshot (deleted keys keep a labeled history
  bucket), the usage-by-key view is real, and
  `usedCount`/`lastUsedAt` update coalesced (one write per
  5 seconds per key, never through the credential backup).
  The two silent state changes warn explicitly: deleting
  the last key returns a `warning` that auth is now off
  (plus an audit log line), toggling off the last active
  key returns a `warning` that `/v1` will 401, and
  `doctor` mirrors the no-active-key state. The dashboard
  does not surface these warnings yet (1a-iii). Device
  PASS 2026-12-23 (Termux): CI run 51312287192, artifact
  sha256:881e7367… attestation verified on device; health
  ok, doctor bind loopback ok / keys none; no-keys models
  200, create 200, no-key 401 on all five lanes, health
  200, bad key 401, good-key models/chat 200, stream
  query-key 200, secret absent from responses and log,
  usage bucket `probe-1aii` active (2 requests);
  toggle-off-last warning + doctor WARNING (0 active) +
  401 inactive, toggle-on no warning, rotate old 401 /
  new 200, delete-last warning (auth off) + models 200
  with deleted history retained inactive; corrupt-DB leg
  (backup taken first) health 200 / models 503 / doctor
  ERROR, restored health/models 200, doctor keys none,
  final health ok.

- Client API keys, storage + dashboard CRUD (unit 1a-i;
  enforcement is 1a-ii): keys now live in their own
  `<data_dir>/keys.sqlite3` (0600, WAL), separate from the
  activity DB so an activity rollback can never take
  credentials with it, with a numbered 0600 snapshot before
  every mutation (retention 3; a failed backup fails the
  write). Secrets are minted server-side (`sk-` + 256-bit
  hex), shown exactly once at create/rotate, and stored
  only as a SHA-256 hash plus masked display — the list
  always answers `key: ""`, which the dashboard already
  handles (no reveal button, copy errors honestly instead
  of copying the mask). Create/list/delete/bulk-delete
  (per-key partial failure)/toggle/rotate/name+note edit
  match the dashboard contract; rotate replaces the hash
  in one statement so the old secret stops resolving on
  the next lookup (no auth cache). Per-key governance
  (quota/budget/rate limits/allowlists/plans/expiry) is
  deliberately not stored yet: writes carrying it, and the
  policy/models/budget/plans/import/reset-quota routes,
  answer an explicit 501 named gap instead of silently
  ignoring values nothing enforces. Caller-supplied
  secrets/ids are rejected. `doctor` reports
  `keys: N stored, M active` (counts only). Auth stays off
  until 1a-ii enforcement lands; creating a key does not
  yet gate `/v1/*`. Until dashboard login lands, the
  keys API itself is loopback-only: non-loopback peers,
  non-loopback `Host` headers (DNS rebinding) and
  cross-origin browser requests are refused with 403,
  while local tools (curl) keep working. Backup snapshots
  coalesce within 60 seconds so a burst of edits cannot
  rotate away every good backup, and `doctor` reports a
  corrupt keys database as an explicit error. Device PASS
  2026-12-23 ~16:55 WIB (Termux, port 20128): stale pid
  handled, start/health ok, empty list, bad-Host and
  cross-origin Origin refusals 403, create/rotate shown
  once, masked list (`key: ""`, `sk-a•••d5a4`), toggle
  false/true, governance `tokenQuota` create 501,
  `keys.sqlite3`/shm/wal/`bak.1` all `-rw-------`, doctor
  `keys: 1 stored, 1 active (enforcement in 1a-ii)`,
  delete ok, empty list, health ok. UI reveal/copy and
  attestation/headSha were not in the pasted output and
  are not claimed.

- Synced-catalog pricing from models.dev: the router now
  syncs list prices in the background (first pass 30s after
  serve, then every 24h, ETag-aware, 50MiB cap, plain
  non-lane client) into `<data_dir>/model-catalog.json`
  (0600, atomic), loads the cache at boot, and resolves
  overlay > provider table > free > synced > canonical >
  patterns — free ids (`big-pickle`, `cline-free/…`) stay
  zero even against a paid synced row, and a synced miss
  falls through to the static tables with no invented rate.
  Malformed/negative/incomplete rows drop and count instead
  of failing the sync; failures keep the previous snapshot.
  `doctor` labels the source: `pricing catalog: models.dev
  cache … synced … (age …, fresh/stale) rows N malformed M
  last error: …`, with absent/malformed/off explicit, plus
  the keying truth on every line: synced prices the Zen
  lane via models.dev `opencode` rows only — `kc`/
  `kilocode` never reaches `kilo` rows (Go keying gap
  preserved), so the Kilo lane is priced by the static
  tables/overlay, not the synced catalog.
  `ROUTER_CATALOG_SYNC=off` stops the refresh (a seeded
  cache still prices). Pricing only: modalities/limits are
  not synced, but a foreign cache's `models`/`providers`
  sections survive every rewrite verbatim. Parse memory is
  bounded (raw JSON slices, no whole-body DOM): 13.5MiB
  peak on the live 7.4MB catalog, 68.3MiB at the 50MiB cap
  scale. Device PASS 2026-12-23 at `79927f9` (run
  51286555769, attestation verified): seeded fresh,
  synced-only 1.5/2.5/0.15, free zero, malformed/absent
  fallback, live sync 12,984 rows cache 0600, stale +
  kill-switch legs.

- A1 activity SQLite dual-write: usage history now also
  lands in a bundled-SQLite store
  (`activity/activity.sqlite3`, Go-named
  `usageHistory`/`usageDaily`/`requestDetails` tables),
  backfilled idempotently from the existing JSONL with
  numbered backups and doctor reconciliation
  (`activity db: sqlite 3.55.0 … reconciled`). JSONL stays
  authoritative this stage; rollback is deleting the DB or
  `ROUTER_ACTIVITY_DB=off`. Database vacuum is real now and
  stats report reclaimable bytes; backup import reports
  activity sections as ignored instead of dropping them
  silently. Record-path SQLite lock wait is bounded
  (100ms, then counted+logged; JSONL stands) and
  `tokens`/`meta`/daily payloads carry a `_v` shape marker.
  Device-verified 2026-12-23 (attested CI artifact,
  doctor `reconciled`, restart persistence 42 -> 43 rows
  after one chat); JSONL remains authoritative until the
  read-switch unit after a device-verified release.

- Fusion/smart combo execution: `fusion` runs a capped
  panel (first 5 resolved members, beyond-cap skipped with a
  named log) in parallel and a judge model synthesizes one
  answer from anonymized panel responses; per-leg activity
  rows record alongside the judge row. `smart` routes by
  System One evaluation with session pinning (strict /
  smart-switch / per-turn), failing open to stored order on
  any evaluation failure — including when the default router
  model is absent from the catalog. Combo `customPrompt`
  prefix injection, per-combo `fallbackStatusCodes`, and
  sticky-head precedence land with it.

- Paid-model pricing: rate tables (162 canonical + 239
  provider + 54 pattern rows), `userModelPricing` settings
  overlay (live on write, no restart), Anthropic
  `cost`/`cost_details` stamp, activity/dashboard cost, and
  OpenRouter-shaped pricing on `/v1/models` + `/api/models`
  (combo inherits first leaf). Free/unpriced models omit
  cost exactly; no rate is invented.

### Fixed

- Split-JSON SSE chunks (one JSON object across multiple events)
  are rejoined instead of dropped on Anthropic/Responses/fold
  lanes, capped at 1 MiB with named drop reasons. Buffered tool
  arguments are capped (1 MiB/tool, 4 MiB total, DSML 1 MiB);
  overflow fails the stream with a named error instead of
  emitting truncated arguments.

- Anthropic streaming buffers tool arguments and emits one
  sanitized `input_json_delta` per tool at finish (no raw
  fragments), streams prose until a DSML marker then flushes
  cleaned text + `tool_use` blocks (no raw DSML leak), splits
  cache tokens in terminal usage, and falls back to a
  body-size prompt estimate when upstream reports no usage.
  Reasoning-only replies no longer duplicate thinking as text.

- Responses stream `output_index` matches Go/JS reuse
  (message choice index, tool tool-call index, both commonly
  0); terminal output still keeps every item in order.
  Blank-name history calls drop per item with no empty turn.
- Responses stream: Markdown openers split across chunks emit
  in one piece (hold-back), tool items announce only once id
  and name are both known, and unparseable tool arguments
  close as `response.incomplete` instead of completed.
- Responses requests with malformed input shapes (non-string
  typed fields, non-object items, scalar/object input) reject
  with a named 400 instead of being forwarded unconverted.
- Responses stream reasoning precedence + `<think>` split match Go (one source wins).
- Anthropic tool history repaired: missing results inserted, missing call ids minted.

- Responses stream: `response.created` is lazy (first choice
  chunk, Go shape/id), usage-only chunks emit nothing.
- Anthropic lowering drops argumentless tool calls (with
  their results) when the same tool elsewhere has arguments.

### Added

- Anthropic responses promote inline DSML tool calls to
  `tool_use` blocks and strip the markup from prose; model
  echo follows the upstream response name.
- Non-streaming Responses usage matches the streaming shape
  (cache/reasoning details), and length-truncated turns
  render as incomplete.

- Anthropic requests carry image/document media and
  tool-result images, replay inline tool additions/removals,
  and non-streaming tool arguments are sanitized per tool
  (Read limits/pages, search/fetch fallbacks, alias repair).

- Legacy bansos config import: a `~/.bansos/config.json` is
  imported into the data dir on first run (backup + marker
  left behind, legacy file untouched).

- Stub sweep: the remaining visible dashboard routes now answer
  Go-shaped instead of 404 — synthetic connection
  update/reorder/test, provider-node validate/availability
  (SSRF-guarded), provider header overrides (applied to Kilo
  only; Zen keeps its exact Bun identity), per-model caps
  overrides, model/combo test probes, catalog sync and
  live-refresh, notifications, jailbreak model catalog,
  proxy-pools empty shape, version check + changelog, database
  stats/prune/export/import/vacuum, currency refresh, logo
  upload/serve, and tunnel disabled status. Out-of-scope chains
  (custom/key providers, proxy pools, tunnel, self-update)
  refuse explicitly with a named gap instead of faking success.

### Fixed

- Non-loopback bind refused while dashboard auth is off (no
  escape hatch; `unsafeAllowNonLoopbackBind` dropped with a
  warning). Loopback only until keys/auth land.


- Responses stream terminal usage now carries the token details
  upstream reported: cached and reasoning tokens, cache-write
  counts (folded into the context total when the provider excluded
  them), and the 5m/1h cache split, in 9router-go's exact shape.

- Responses `additional_tools` input items now merge into the
  declared tools (body tools first), and reasoning
  `encrypted_content` rides on the following assistant message
  for continuity (stripped again on the Zen gate wire). Flat
  function tools are no longer dropped, and `functions.`-prefixed
  tool names are normalized like upstream.

- Responses custom tools now round-trip as custom tools on
  streaming replies: names declared `type:"custom"` (including
  via `additional_tools`/namespaces, or seen in history) thread
  from request lowering to the stream encoder, so their calls
  emit `custom_tool_call` items with `custom_tool_call_input`
  events carrying the unwrapped freeform input instead of
  function-call JSON arguments. The names never reach the
  provider body.

- Responses content parts now convert like 9router-go: text and
  image parts become chat parts (image `file_id` fallback,
  `detail` preserved), and file/refusal/other parts reach the
  chat wire verbatim instead of being dropped; all-text part
  arrays are no longer joined into one string.

- Responses requests with a roleless message item are now refused
  locally with the exact `input[i].role` parameter named, instead
  of forwarding an empty role upstream; typeless items without
  content are skipped instead of refused.

- Anthropic translation closer to 9router-go: thinking maps
  to `reasoning_effort`, billing header stripped from system
  (cache prefix stable), invalid `max_tokens` omitted instead
  of 400, usage cache tokens split out of `input_tokens`,
  reasoning blocks preserved, `content_filter` -> `refusal`.


- Legacy bansos import hardening: canonical config, backups
  and marker are mode 0600, backups are numbered and never
  overwritten, a deleted canonical config no longer
  resurrects from legacy, and `doctor` reports migrated
  state + backup count. Combo strategies that are stored
  but not honoured yet (fusion/smart/…) now log a warning
  once per combo+strategy (with fallback named) instead of
  silently executing stored order. Legacy-import backups are
  retention-bounded to the 3 newest.


- Kilo non-stream SSE fold keeps tool calls verbatim;
  sticky combo strategy honoured; plugin toggles migrate
  to flat canonical keys on save.

- Combos whose members use dashboard lane prefixes
  (`oc/big-pickle`, `kc/kilo-auto/free`) now execute instead
  of returning "no available models"; mismatched prefixes are
  dropped rather than misrouted, nested combos flatten, and
  round-robin strategy rotates the starting member.

- Kilo replies no longer pass through the Zen injected-tool
  filter/caller-tools bridging (bansos Zen-gate logic, now
  Zen-scoped): Kilo tool calls are preserved untouched.
  Dead translator helpers removed.

- `/health` now answers the 9router-go shape
  (`{"status":"ok","stall":{"count":N,"maxMs":M}}` with CORS
  headers and an OPTIONS preflight) instead of the leftover
  bansos-router-go payload; `/api/health` is the same handler
  and stall counters are measured by a drift recorder.
  Bansos audit: a Kilo error no longer points at
  `~/.bansos/config.json`, dead bansos state-dir helpers are
  gone, and retry/client/failover headers use `x-9router-*`
  names; legacy `x-bansos-*` inbound spellings and the own
  `/healthz` route are dropped (neither is in 9router-go;
  probes use `/health`).
- State now defaults to `~/.9router-rs` instead of a relative
  `./data`, so `start --bg` / `stop` / `status` agree on the pid
  file with no env setup. Before, `stop` without the
  `ROUTER_DATA_DIR` used at start missed the pid file, the old
  binary kept running, and copying a rebuild over it failed
  with `Text file busy`. `ROUTER_DATA_DIR` still overrides;
  Docker already pinned its own directory.
- Connection toggle from the dashboard now lands: the UI sends
  numeric `isActive: 1/0`, which the update handler ignored
  (bool-only parsing), answering `isActive: true` either way.
  Flag fields accept bool, number, and string spellings.
- Model test no longer reports a healthy Zen model as
  `HTTP 200: empty reply`: the probe judged the raw forced-SSE
  upstream body instead of the folded chat completion. It now
  folds first and applies the Go verdict (error envelope,
  provider status, no-choices, reasoning-only note).

- JSON string parser was O(n^2): it revalidated UTF-8 of the whole
  remaining input per character, wedging `/v1/models` for minutes
  on device while classifying the multi-MB models.dev index.
  ASCII fast path + bounded char decode; classify also moved to
  `spawn_blocking` so the catalog timeout can fire.

- Catalog fetch can no longer wedge `/v1/models`: hard 25s outer
  timeout (seed fallback), step logging, 10s connect timeout,
  chat send bounded at 120s. Device build recipe (NDK + libclang +
  NDK static libc++) documented in `docs/DEVICE-AB.md`; build +
  serve verified on Termux.

### Changed

- HTTP server migrated from axum to actix-web (all routes:
  `/v1/*`, `/api/*`, dashboard SPA, health), for actix-web's
  release cadence (axum 0.8.9 Apr 2026, still pre-1.0).
  Behavior parity kept: route shapes, trailing-slash variants,
  2MiB body cap, SSE streams, restart re-exec; two workers.
- `/bansos-go/*` read routes removed (dashboard uses `/api/*`
  only); they now 404. Activity recording stays for `/api`
  usage reads.
- Dashboard branding is 9router-rs throughout: crab-9 logo
  (`assets/logo.svg`) replaces the vendored 9router-go
  favicon/icons/logo, brand name/support/update text rebranded,
  service-worker cache renamed. Upstream MIT attribution stays.
- `porting/units/` rust-anything evidence removed after the
  migration passed (2026-12-22); counts and commits stay in
  `docs/PORTING.md`, see `porting/README.md`.

- Build warnings eliminated and optimization maximized: all 285
  Svelte compiler warnings, the >500kB chunk warning and lint
  warnings fixed at root; dashboard tab views are lazy-loaded
  chunks and hidden tabs no longer ship (entry JS 1864→303kB,
  dist 3616→3057kB); web tooling is full Vite+ (`vp lint/fmt/
  check/test`, type-aware lint, 1298 web tests passing); Rust
  release profile is fat LTO + panic=abort + full strip.

### Added

- Dashboard writes from 9router-go handlers: settings
  PUT/PATCH, combos CRUD + smart preview/load/reconcile,
  models custom/disabled/auto-disable/health/alias writes,
  cache deletes, model-breaker resets, console level/clear,
  playground chat, and system restart (real re-exec), all
  persisted over `config.json` and live-applied without a
  restart. Recorded 134/134 exact against the Go handlers.
  Keys CRUD/enforcement stays undecided and unimplemented.

- Dashboard usage/models `/api` reads from 9router-go handlers:
  usage stats/chart/dashboard/request-details/stream, models
  inventory/routable/meta/disabled/alias/health/caps/route-check,
  console logs (+stream), model breakers, cache/compression
  empty states. Recorded 2498 cases exact under rust-anything;
  cost stays 0 on the free lanes.
- `.gitattributes`: vendored `web/` no longer skews GitHub
  language stats.

- Dashboard UI vendored from 9router-go `web/` (Svelte 5, MIT,
  attribution in `web/README.md`), pruned to Zen/Kilo scope
  (unsupported tabs forced hidden, provider artwork pruned),
  built with Bun + Vite+ (`vp`) and embedded into the binary at
  compile time. `web/dist/` is never committed: CI/release build
  it on demand, a plain `cargo build` serves a placeholder at
  `/dashboard`. Serving mirrors upstream `web/embed.go` (SPA
  fallback, immutable hashed assets, precompressed variants);
  dashboard auth is off (`/api/settings/require-login`,
  `/api/auth/status`). The `/api/*` surface behind the pages
  lands in following units.

- Dashboard core `/api` reads from 9router-go handlers under
  rust-anything (2912/2912 exact, gate passed): settings
  (sanitized config passthrough, plugin toggles overlaid, no
  key material), synthetic OpenCode Free + Kilo Code
  connections, provider catalog, combos, empty
  keys/nodes/notifications, version/health, suggested-models
  behind an exact two-URL allowlist. Usage/models reads and
  writes land in following units.

- Dashboard READ APIs + activity recording, ported from
  bansos-router-go under rust-anything (3713/3713 exact, gate
  passed, fuzz 204/204 + 201/201 + 4054/4054 + 4057/4057),
  landed as `router-server::{dashboard,activity}`: `GET
  /health`, `/bansos-go/status|config|logs|doctor|relay|usage|
  events` under the bansos prefix (config/logs/doctor
  loopback-only; settings views never expose keys), doctor-lite
  (`update: null`, `harnesses: []`), and completed/error forward
  activity persisted as month JSONL + day rollups. Backup,
  adapters, autostart, write endpoints and the UI bundle remain
  unported.

- Combo failover execution + same-model retry enforcement:
  `combo/<name>` requests walk members in order (else
  closest-shape failover), 429/5xx retries with
  Retry-After/backoff inside the stored retry budget, cooldown
  parks, capability/envelope/stream-error failover and security
  gates, ported from bansos-router-go under rust-anything
  (3055/3055 exact, gate passed, fuzz 219/219 + 219/219 +
  2389/2389 + 2400/2400), landed as `router-server::failover`.
  Sandbox probe: Zen 429 failed over to Kilo 200.

- Storage/config foundation: `<data_dir>/config.json` load and
  normalization ported from bansos-router-go under rust-anything
  (2441/2441 exact, gate passed, fuzz 172/172 + 177/177 +
  3630/3630), landed as `router-core::config_store` (retry,
  combos, plugins config, security config, body-size cap,
  atomic JSON write, effective port/bind, start args, config
  warnings). Env/`--port` still win; the file's bind/port apply
  only when explicitly set, so zero-config defaults are
  unchanged. `doctor` prints the stored config and warnings,
  `/api/providers` carries a config summary (Kilo key never
  exposed), combos list as `combo/<name>` in `/v1/models`
  (failover execution is a later unit), and Kilo key/models
  fall back to the file when env is unset.

- `POST /v1/responses` (plus `/responses` alias): Responses turn
  lowered to chat (recorded 653/653 exact, gate passed), forwarded
  over Zen/Kilo lanes, reply raised via `RenderResponse` or the
  Responses stream encoder.

- Translator sub-unit B: stream + Anthropic ported from
  bansos-router-go under rust-anything (3223/3223 exact, gate
  passed, fuzz 170/170 + 158/158 + 4685/4685), landed as
  `router-translator::{anthropic, caller_tools, stream}` and wired
  into the server: responses-wire reply decode, injected-tool-call
  filter on streamed chat, forced-stream fold for non-stream chat,
  and `POST /v1/messages` (non-stream + streaming). Sandbox probe:
  messages/chat 200 both modes.

- Translator sub-unit A: responses encode/decode (non-stream)
  ported from bansos-router-go under rust-anything (1893/1893
  exact, gate passed, fuzz 1454/1454 + 1450/1450 + 2876/2876),
  landed as `router-translator::responses` and wired into the Zen
  executor's responses-wire outbound (zen-executor re-recorded
  912/912). Stream translation and Anthropic are next.

- Kilo free lane: catalog classification (`:free` twin dedupe,
  extra-id gating), config/headers/pace ported from
  bansos-router-go under rust-anything (1581/1581 exact, gate
  passed, fuzz 236/236 + 236/236 + 2395/2395), landed as
  `router-providers::kilo` and wired into the server (merged
  `/v1/models`, paced Kilo chat). Sandbox probe: 15 Kilo models
  live, chat 200.

- Zen live gate device-verified on Termux 2026-12-22: catalog live,
  chat 200 streaming with zero rotations.

- `9router-rs start --bg` / `stop` / `status`: background daemon
  with pid + log files in the data dir; `start --bg` verifies the
  child stayed up and the port answers before claiming success.

- Zen lane wired into the server: `GET /v1/models` (live catalog
  fetch, seed fallback) and `POST /v1/chat/completions` (attempt
  build + 429 rotation executor over the Bun-fingerprint client).
  Device A/B steps in `docs/DEVICE-AB.md`.


- Sixth ported unit: Zen executor cores (max-token clamp,
  retry-after parsing, client error mapping, attempt build, catalog
  fetch classification) from bansos-router-go, recorded/diffed/gated
  with rust-anything (768/768 exact, fuzz 306/306 + 303/303 +
  1566/1566), landed as `router-providers::zen_executor` with the
  async 429 fingerprint-rotation driver.


- Fifth ported unit: Zen request transforms (fingerprint read+shell
  tools, `<env>` system prompt, edit to `apply_edit`, read path-key
  normalization, gated-tool restriction with `mcp__bansos__`
  aliasing, history/`tool_choice` retargeting, responses sanitizing,
  retry shape, bridged-call restoration) from bansos-router-go,
  recorded/diffed/gated with rust-anything (891/891 exact, fuzz
  603/603 + 600/600 + 1660/1660), landed as
  `router-providers::zen_transform`.


- Fourth ported unit: Zen identity/headers (UA pin/pool, session and
  request id layout, identity file + load state machine, opencode
  header shaping, fingerprint rotation, SQLite row selection) from
  bansos-router-go `internal/upstreams`, recorded/diffed/gated with
  rust-anything (1648/1648 exact, fuzz 840/840 + 845/845 +
  3530/3530), landed as `router-providers::zen_identity`. Recording
  injected the full identity state and normalized minted values;
  burned-session passthrough is discarded before the rotated identity
  fills headers, UA precedence is env pin > rotated pool > caller >
  fallback, and authorization defaults to `Bearer public`.


- Third ported unit: Zen catalog classification (`ZenEntryIsFree`,
  `ZenModelFromIndex`, seed catalog, listing/index merge, catalog
  filter loop) from bansos-router-go `internal/upstreams`,
  recorded/diffed/gated with rust-anything (1022/1022 exact, fuzz
  990/990 + 991/991 + 1855/1855), landed as
  `router-providers::zen_catalog` over the new native
  `router-translator::value` (jsonv shape with `undefined` and JS
  coercions). Diff caught jsonv `AsString` returning number literals
  as text; fuzz caught Go amd64 float→int overflow semantics.


- Second ported unit: ordered JSON marshal (Zen gate body shaping)
  from [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
  `internal/server/ordered.go`, recorded/diffed/gated with
  rust-anything (851/851 exact, fuzz 820/820 + 815/815 + 1256/1256),
  landed as `router-translator::ordered`. Recording went through
  exported wrappers in a throwaway bansos copy (the originals are
  unexported); the native `Value` keeps number literals byte-exact,
  which `serde_json` cannot promise.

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
