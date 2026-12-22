# Dashboard models/misc /api reads (recording evidence)

Read behaviors behind the dashboard models, console-log and
model-breaker `/api/*` surface, recorded from
[9router-go](https://github.com/luqman-v1/9router-go) (the
reference checkout; never modified) for the 9router-rs
dashboard port. This unit is evidence plus a Rust port of the
recorded shaping in `src/port.rs`; it does not wire any
server routes — `crates/router-server/src/dashboard_models.rs`
is the server mapping, wired by the parent change.

## Recorded

State-JSON-string wrappers `ModelsXJSON(state string) string`
(`models_record_export.go`, installed into the throwaway
copy's `internal/handlers` by `make-original.sh`). The reads
wrapper seeds a temp SQLite DB (kv scopes, settings row,
combos, connections, request-detail latency rows) and calls
the real handlers via httptest; synthetic data only,
timestamps normalized.

1. `ModelsReadsJSON` — one state, eleven reads:
   `GET /api/models/inventory` (combos group first, then
   provider groups sorted active/connected/label; entries
   sorted, deduped, disabled ids kept, `custom:false`
   retained by json/v2 omitempty; pinned `enabledModels`
   replaces the catalog), `/routable` (connected-mode ids,
   disabled excluded, customs and alias targets published),
   `/api/models` all-mode list (field subset
   `id/object/owned_by/context_length/max_completion_tokens/
   thinking_levels`; combo limits are the narrowest seat,
   empty combo omits limits; catalog dump vs narrowed
   no-auth listing), `/meta` (latency aggregates, custom
   rows, registry enrichment; kind `""` for static lane
   models, `jev-1.13-free` is `systemone`), `/disabled`
   (bare bucket map, not a wrapper), `/alias`
   (`{aliases}`, JSON-quoted values unquoted), `/custom`
   (raw kv rows), `/deprecations` (provider filter, bad
   rows dropped), `/health` (config defaults/clamps,
   audit, lenient failures), `/caps?provider=` (static
   catalog + custom merge; custom alias must match the
   queried spelling or canonical; 400 missing / 404
   unknown / compatible-prefix empty 200), and
   `/route-check?id=` (400 blank; combo/alias/prefix/bare
   resolution, passthrough-provider bare ids,
   `no_active_connection` vs `unresolved`).
   Inventory/routable/models are filtered wrapper-side to
   the two lanes + combos and group order normalized
   (Go catalog-dump map iteration is nondeterministic);
   custom rows sort by canonical JSON (kv map order).
2. `ModelsBreakersJSON` — `GET /api/model-breakers` after
   driving the real registry (threshold 5 failures/cycle,
   disable after 3 cycles, success resets unless disabled;
   registry keys lowercase both halves and status rows
   split at the first slash). Output filtered to the
   state's pairs and sorted rank/provider/model;
   `retryAfterMs` normalized to 0/1. A never-failed pair
   is idle-evicted by the next create, so the wrapper
   drives failure+success to leave the same closed zero
   status deterministically.
3. `ModelsConsoleJSON` — `GET /api/translator/console-logs`
   (`{success,logs}`, rendered `INF [tag] msg` lines,
   200-entry buffer), `/level` read, the SSE `/stream`
   init frame (pre-cancelled context; only when the
   buffer is nonempty), `TailFileLines` over a seeded
   temp file (missing-file form, empty lines skipped),
   and `ParseLevel`. Entry times normalized to `<time>`;
   stream frames re-emitted canonical (Go map marshal
   order is random).

Static catalogs embedded in the port from recorded probes:
opencode (5 published models + `big-pickle` caps),
kilocode (8), deepseek caps (9, so `caps?provider=deepseek`
records the real shape).

## Results

- Record: 813 cases (Reads 273, Breakers 270, Console 270;
  270 are JSON-string mutation cases), none threw.
  `inputs.jsonl` from `fuzz-generator.py` seed 1 (240 lines:
  8 hand cases + valid-shape generated states).
- Diff **813/813 exact**, gate **passed**.
- Fuzz valid-shape generator: **142/142** (seed 42),
  **141/141** (seed 777).
- Fuzz built-in: **748/775** (seed 7), **761/782**
  (seed 42). The remaining mismatches are deep mutations
  outside the valid-shape vocabulary: mutated inner kv
  JSON and combo member ids reaching Go's substring caps
  pattern table (limits/thinking levels for ids the
  embedded catalogs do not carry), mutated route ids
  resolving through foreign registry providers beyond
  the recorded claude/deepseek set, and latency extremes.
  Valid-shape behavior is exact; these are documented
  gaps, not hidden.

## Recording

```sh
bash make-original.sh   # throwaway copy under /tmp
rust-anything record . --inputs inputs.jsonl --count 90
rust-anything build . && rust-anything diff . && rust-anything gate .
rust-anything fuzz . --generator 'python3 fuzz-generator.py' --seed 42 --cases 50
rust-anything fuzz . --seed 7 --cases 150
```

## Mapping notes for the server port

`dashboard_models.rs` maps the recorded shapes onto this
router: both lanes are synthetic always-on connections
(inventory always carries `oc`/`kc` connected/active;
Go lists kilocode only with a stored connection);
published ids match `/v1/models` (bare catalog ids,
`combo/<name>`) instead of Go's `oc/` prefixes and bare
combo names; disabled/alias/custom/deprecation/health
state reads from raw top-level config fields named after
the Go kv scopes (writes are the next unit); meta latency
is zero and meta covers the whole catalog; breakers come
from failover cooldowns (`cooling` only, no failure
counters); route-check judges lane-prefixed ids against
the catalog (Go resolves by prefix alone); console logs
tail `<data_dir>/9router-rs.log` and parse tracing-fmt
lines into the recorded entry shape. The
`?provider=` disabled ids form is not implemented: the
UI never calls it and the Go handler ignores the query.

## Deferred / gaps

- Writes: custom POST/DELETE, disabled PUT, auto-disable,
  health PUT, alias PUT/DELETE, model sync, live-catalog
  refresh, model test, caps override, breaker resets,
  console level PUT / clear DELETE / export / tail
  endpoint. The UI calls some of these; they belong to
  the writes unit.
- `/api/models` capabilities/pricing blocks were not
  recorded (field subset only); the server publishes a
  `CapabilitiesDetail`-shaped block from catalog data
  and no pricing.
- Foreign registry catalogs beyond deepseek caps are not
  embedded; route-check's known-foreign set is the
  recorded `claude`/`deepseek`.
- Console stream line/clear frames and the 25s ping are
  shaped in the server module but only the init frame
  was recorded.
- Breaker `retryAfterMs` magnitude and console entry
  times are normalized in recording, not exact.
