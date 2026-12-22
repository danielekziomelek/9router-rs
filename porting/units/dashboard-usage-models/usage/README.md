# dashboard-usage-models / usage — recording evidence

Usage-half dashboard `/api` reads for 9router-rs, ported from
9router-go with rust-anything 6.3.0. The shipped code is
`crates/router-server/src/dashboard_usage.rs` (pure views over
activity events); `src/dashboard_usage.rs` and `src/activity.rs`
here are verbatim copies (refresh with `cp` from the shipped
files before re-running) because the gate rejects modules
included from outside the crate.

## What was recorded

`usage_record_export.go` is installed by `make-original.sh`
into a throwaway copy of the reference
(`/tmp/9router-dashboard-usage-src`; the reference is never
modified). Each export takes one state JSON string — synthetic
activity events plus query parameters at an injected `nowMs` —
and returns canonical JSON (object keys sorted at every depth,
numbers float64-rounded by the Go marshal/unmarshal round-trip).
Bad states return `{"error":"bad state"}` identically on both
sides.

The adapter seeds a temp SQLite DB the way the Go writers
would have: `usageDaily` day rows (UTC keys; success increments
every breakdown, error increments provider/model requests and
errors), `usageHistory` success rows, `requestDetails`
success+error rows, and the synthetic `opencode` / `kilocode`
connections. Seeded timestamps are shifted so the handler's
wall clock sees the state's relative layout (whole-day shift
for calendar windows, exact now-delta for sliding windows) and
normalized back in responses. Handler-backed exports require
`tzOffsetSec == 0` and a recording process under `TZ=UTC`.

| Export | Original recorded |
| --- | --- |
| `UsagePeriodJSON` | Pure resolvers: `resolveUsagePeriod`, `parseChartPeriod`, `detailsSince`, `parseUsageStatsViews`, `analyticsrange.Resolve/Label/Hours/Unbounded/Cutoff`, tz varied via `time.FixedZone` |
| `UsageStatsJSON` | Daily windows: real `HandleUsageStats` over the seeded DB. Raw windows: original `foldRow` + `applyRawAggregate` + `applyUsageStatsTotals` at injected now (active/recent/pending zeroed; those are recorded by the daily handler case and the stream wrapper) |
| `UsageChartJSON` | Real `HandleUsageChart`; labels normalized to `bucket-<i>`. `month` is parse-only (`{chartKind, chartCount}`): its bucket count is the wall-clock day-of-month and cannot be pinned by recording; month bucketing is covered by unit tests |
| `UsageDashboardJSON` | Real `HandleUsageDashboard` over the seeded DB |
| `UsageDetailsJSON` | Real `HandleRequestDetails` |
| `UsageDetailJSON` | Real `HandleRequestDetail` (proves wrapping, cached-token normalization, 404/500 envelopes; the payload body is adapter-seeded, not the original writer) |
| `UsageStreamJSON` | Fresh `usagetracker.Tracker`: `TrackPendingRequested`, `PushRecent`, `GetActiveState`; active rows sorted in the wrapper (Go map order) |
| `UsageEmptyJSON` | Real dashboard handlers on an empty DB: cache stats/entries, compression analytics, usage api-keys, connection usage (each `{status, body}`) |

## Mapping (activity events → Go ledger)

| Activity event | Go equivalent |
| --- | --- |
| `status: "ok"` | `usageHistory` success row + daily success increment + `requestDetails` success row |
| `status: "error"` | daily error increment + `requestDetails` error row; no history row, no tokens in usage buckets |
| `upstream: "zen"` | provider/connection `opencode`, account `OpenCode Free` |
| `upstream: "kilo"` | provider/connection `kilocode`, account `Kilo Code` |
| other upstream | provider passes through, no connection/account bucket |
| `kind: "chat"` / `"responses"` / `"anthropic"` | endpoint `/v1/chat/completions` / `/v1/responses` / `/v1/messages`; protocol `OpenAI-Chat` / `OpenAI-Chat` / `Claude-Messages` |
| no client keys | stats `byApiKey` single `local-no-key` bucket (`Local (No Key)`) |
| no bodies | detail `request.messages: []`, success `response.content: ""` |
| free lanes | every `cost` is numeric `0` |

Go quirks kept deliberately (all confirmed by the recording):
daily stats windows read the most recent N UTC day-rows that
have data; daily `totalRequests` double-counts errors (writer
increments requests, handler adds `totalErrors` again);
daily `byAccount` splits per (day, connection) first-model
label; `encoding/json/v2` `omitempty` does not drop zero
ints/floats (`errors: 0`, detail-list `cost: 0`,
`latencyMs: 0` present); nil slices render `[]` through
`WriteJSON`; empty compression summary reports
`avgDurationMs: 25` (backfill heuristic); empty detail id is a
500 `get request detail: empty id`.

## Reproduce

```bash
bash make-original.sh
export PATH="$HOME/workspace/tools/cargo/bin:$HOME/workspace/tools/go/bin:$PATH"
python3 fuzz-generator.py 1 640 > inputs.jsonl
TZ=UTC rust-anything record . --inputs inputs.jsonl --count 60
rust-anything build . && rust-anything diff . && rust-anything gate .
TZ=UTC rust-anything fuzz . --generator 'python3 fuzz-generator.py' --seed 42 --cases 240
TZ=UTC rust-anything fuzz . --seed 7 --cases 60
```

## Results (2026-12-22)

- Record: 1685 cases (640 given inputs + 60 generated per
  export), 0 threw.
- Diff: exact, 1685/1685 match.
- Gate: passed (behavior 1685/1685; held-out fuzz skipped by
  rust-anything for Go ports).
- Valid-shape fuzz: seed 42 → 231/231 fresh match;
  seed 7 → 230/230 fresh match.
- Built-in fuzz: seed 7 → 710/710 fresh match;
  seed 42 → 703/703 fresh match.

## Gaps / divergences

- Chart `month` handler bucketing is parse-only in the
  recording (wall-clock day-of-month); the view implements the
  same UTC-calendar bucketing and unit tests cover it.
- Raw stats active/recent/pending are composed from the daily
  handler recording plus the stream wrapper, not recorded in
  the raw branch itself.
- Detail payload bodies are adapter-seeded; the original
  payload writer is not recorded. Activity has no bodies,
  combo, loop warning, or TTFT, so those fields are
  empty/zero/null honestly.
- `/api/usage/api-keys` returns empty by design (no client
  keys); Go over a keyless ledger would bucket `No client key`.
- Chart family top-7 ties and dashboard node score ties are
  deterministic in Rust (name/score-stable); Go's unstable
  sort can differ on exact ties.
- Detail ids are `<timestamp_ms>-<model>`; same-ms same-model
  collisions resolve to the newest event (Go primary-key
  overwrite parity).
- Cache/compression are empty shapes only: no semantic-cache
  or compression store exists in 9router-rs.
- Stream transport (SSE framing, ping, headers) is the
  parent's wiring; only the payload is ported here.

Note: `cases.jsonl` (4.6MB) exceeds the snapshot-push request
limit, so it is committed as `cases.jsonl.part1..3`; reassemble
with `cat cases.jsonl.part1 cases.jsonl.part2 cases.jsonl.part3 > cases.jsonl`
before re-running diff/gate.
