# Dashboard READ APIs

Ported from [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
`internal/server` (`server.go` routing + `admin.go`) and
`internal/activity`. Landed as `router-server::dashboard` +
`router-server::activity`, wired into `router-server` routes.
The `/bansos-go/*` prefix is kept for parity with the dashboard
client; existing `/healthz` and `/api/providers` are untouched.

## Ported (read-only)

- `GET /health` (also POST/PUT + trailing slash, as bansos)
- `GET /bansos-go/status` (also POST/PUT + trailing slash)
- `GET /bansos-go/config` — `configView` (path/exists/invalid/
  warnings/saved/running `settingsView`/upstreams/flags/
  restartRequired/canRestart), loopback-only
- `GET /bansos-go/logs?lines=` — `tailLines`, loopback-only
- `GET /bansos-go/doctor` — doctor-lite (below), loopback-only
- `GET /bansos-go/relay` — `relayView`/`visibleRelay` over
  `<data_dir>/relay-state.json`
- `GET /bansos-go/usage?window=` — activity `Stats`
- `GET /bansos-go/events?limit=&window=` — activity
  `GetEvents` + `GetInFlight`

Admin reads (config/logs/doctor) are loopback-only with the exact
bansos 403 message; a missing peer address fails closed.
`settingsView` carries no key material at all (no `kiloApiKey`,
no local-upstream `apiKey`), matching bansos field-for-field.

Activity recording is wired into completed/error forwards
(chat/messages/responses): in-flight registration, completion
events (usage extracted from JSON/SSE, cachedTokens always set,
failoverFrom when the served model differs) and error events
(statusCode set), persisted like bansos `internal/activity`
(month JSONL + day rollups under `<data_dir>/activity`, 0600,
legacy `activity.json` migration, local-time windows via TZif/
POSIX `TZ` parsing, no new dependencies).

## Deferred (explicit)

- `GET /bansos-go/backup` — deliberately not ported: it exports
  the saved config, which may contain keys.
- `GET /bansos-go/adapters`, `/bansos-go/adapters/render`,
  `/bansos-go/autostart` — setup/autostart backing unported.
- Doctor is lite: real `version`/`configWarnings`/`security`,
  `update: null`, `harnesses: []` (update-check + harness setup
  unported). Status likewise has no `update` field.
- All write/mutation endpoints (config save, restart, relay
  mutation/probe, activity clear, restore, adapters apply) and
  the UI bundle. `canRestart` is therefore `false`, the
  unsafe-non-loopback flag always `false`.
- Relay enforcement in the forward path remains unported.

## Recording

State-injecting wrappers (`dashboard_record_export.go`) in a
throwaway bansos copy (`make-original.sh`; the real repo is never
modified): config/catalog/models/uptime/relay-state/log content/
activity events injected, temp paths normalized to placeholders,
activity timestamps day-shifted to preserve local windows,
catalog refresh held in flight on a blocking upstream.
`--from-tests` captured 0 (tests call the unexported originals).

- Recorded **3713 cases** (21 threw: malformed query panics from
  `httptest.NewRequest`), 360 valid-shape inputs + generated.
- Diff **3713/3713 exact**, gate passed.
- Fuzz valid-shape generator: **204/204** (seed 42),
  **201/201** (seed 777).
- Fuzz built-in: **4054/4054** (seed 7), **4057/4057** (seed 42).

Fuzz catches fixed in native code: Go `strings.ToLower` simple
mapping (U+0130 -> i, final sigma) in harness detection; null
string elements unmarshal as `""`; Go `time.Duration` wrapping
for huge uptimes.

## Sandbox probe (2026-12-22)

`start --bg` on port 20199, temp data dir, config with a combo
and a synthetic Kilo key: `/healthz`, `/health`,
`/bansos-go/status|config|logs|doctor|relay|usage|events`,
`/api/providers` all 200 with the recorded shapes; saved combo
visible in config, `restartRequired: ["port"]` (saved default
17070 vs running 20199). One chat hit the Zen free limit (429
after rotations); usage/events then showed the recorded error
event and `activity/events-2026-12.jsonl` +
`activity/usage-2026-12.json` persisted. The synthetic key
appeared in no endpoint output. Daemon stopped, temp removed.

## Gaps / divergences

- Logs tail `<data_dir>/9router-rs.log`, not bansos
  `<dir>/logs/bansosd.log` — that is this daemon's actual log.
- Activity rollups save synchronously on record (bansos debounces
  5s); month-file reads load whole files (bansos reads reverse
  chunks). Same on-disk formats.
- TZif DST wiring is native-only; recording used fixed offsets.
- Catalog snapshot before the first fetch is the Zen seed only
  (no Kilo seed), so status providers show zen/10 until a fetch;
  health/status never trigger a fetch. Duplicate catalog model
  IDs after refresh: snapshot dedupes first occurrence.
- Combo `models: null` in a saved config renders `[]` in
  settingsView (Go nil slice renders `null`); the recorded
  state-injection path always supplies a list.
- Method mismatch on GET-only reads is axum 405; bansos falls
  through to its 404 for some. HTTP JSON is JSON-equivalent but
  not byte-identical to Go marshal HTML escaping.
- `toolCalls` is not recorded; `finishReason` is extracted only
  from buffered JSON/SSE replies.
- Running config substitutes the effective bind/port, so a saved
  default port vs the 20128 zero-config default can surface
  `restartRequired: ["port"]` (see probe).
