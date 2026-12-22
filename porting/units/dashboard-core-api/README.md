# Dashboard core /api reads (recording evidence)

Pure read behaviors behind the dashboard core `/api/*` surface,
recorded from [9router-go](https://github.com/luqman-v1/9router-go)
(the reference checkout; never modified) for the 9router-rs
dashboard port. This unit is evidence plus a Rust port of the
pure functions over `serde_json::Value` in `src/port.rs`
(catalog constants in `src/catalog_data.rs`); it does not wire
any server routes — that is the parent change.

## Recorded

State-JSON-string wrappers `XJSON(state string) string`
(`core_record_export.go`, installed into the throwaway copy's
`internal/handlers` by `make-original.sh`, with same-package
shims in `internal/handlers/dashboard` and `internal/db` for
the unexported originals):

1. `CoreSettingsJSON` — `sanitizeSettings`
   (`handlers/dashboard/settings.go`) with the navVisibility,
   displayCurrency and whitelabel sub-sanitizers: secret keys
   (`password`, `oidcClientSecret`, `webhookSecret`,
   `ssoLastTestOk`) stripped, `hasPassword` derived, invalid
   sub-values deleted or normalized (nav id pattern/caps/
   always-visible `settings`, currency code/rate table cap 24,
   whitelabel text caps and https-or-local-path logo rule).
2. `CoreConnectionJSON` — `sanitizeProviderConnection`
   (`connections_sanitize.go`) with the name/secret masks:
   allowlisted data fields, `apiKeyMasked` (accessToken before
   apiKey, length-preserving bullet mask), `lastError` object
   flattening (+ `lastErrorModel`/`lastErrorSource`),
   `modelLock_*` passthrough, `providerSpecificData` allowlist,
   expiry registry fields + `expiryStatus`, media gate, and
   `effectiveStatus`/`isEffectivelyActive`/`statusVariant`
   (cooldown + error-pattern classification). Empty/invalid
   `data` returns the base row only. Time-dependent fields use
   far-past (2000) / far-future (2999) dates.
3. `CoreCatalogJSON` / `CoreCatalogConstantsJSON` — catalog
   constants from `internal/providers`: `ProviderMeta` JSON for
   `opencode` and `kilocode` exactly as stored in the registry
   (no catalog `modelPrefix` backfill; the published alias is
   recorded separately via `GetProviderAlias`), category
   label/section, `GetCategoryLabel` for every category (plus
   folded `free`, empty, unknown), `ServiceKindLabels`,
   `CategoryOrder`, the full `ReservedProviderPrefixes` list
   (324 entries), and `NoAuthProviders` filtered wrapper-side
   to this port's two ids (only `opencode` qualifies;
   unfiltered total 4).
4. `CoreComboJSON` — `resolveComboStrategy` (`internal/db/
   combos.go`: per-combo override, then global, then
   `fallback`; nil settings row) plus the `models.Combo` JSON
   marshal shape.
5. `CoreClientJSON` — providers/client helpers from
   `connections.go`: `isUsageEligibleConnection` (usage lists,
   alias resolution, quota-header preset/override),
   `uniqueSortedProviders`, `sortProviderConnections`
   (provider group order, priority, name; `sortMode` recorded
   because the original ignores it), `parsePositiveIntQuery`.
6. `CoreSuggestedJSON` — suggested-models filters
   `filterOpencodeFree` (`-free` suffix + `big-pickle`, dead
   list) and `filterOpenRouterFree` (context >= 200000, zero
   pricing strings, longest context first).
7. `CoreShapesJSON` — empty/read shapes: `/api/keys` empty
   list plus one synthetic entry built with the handler's exact
   map literal and helpers (`access`, masked `keyDisplay`,
   governance fields), `/api/provider-nodes` `{nodes: []}`,
   `/api/notifications` `{events: [], unread: 0}` plus one
   synthetic `TrustEvent` marshal, the version `UpdateInfo`
   shape (synthetic from state, and `GetCachedInfo` with
   volatile `checkedAt`/`goVersion`/`os`/`arch` normalized to
   placeholders), and the `/health` body `{status, stall}`
   exactly as `healthz.HealthBody` renders it.

Canonical form: `encoding/json/v2` marshals Go maps in
randomized key order, so wrapper results are canonicalized
(object keys sorted recursively, numbers float64-rounded via
the `map[string]any` round-trip). Struct-shaped results also
carry their exact raw marshal in a `raw` field (declaration
field order; json/v2 omitempty omits empty strings, nil
pointers, pointers to empty strings and empty slices/maps,
but keeps false/0 scalars). The `lastError` embedded
`json.Marshal(map)` string is canonicalized the same way.

## Mapping notes for the server port

| 9router-go | 9router-rs |
| --- | --- |
| SQLite settings row (`settings.data` JSON) | `config.json` settings object fed to the same sanitizer; secrets never stored there read as absent, `hasPassword` false unless a password hash is kept |
| SQLite `providerConnections` rows | Synthetic connections for the two free lanes (opencode no-auth, kilocode) built as `ProviderConnection`-shaped values; `data` blob carries testStatus/lastError/locks the same way |
| Registry `kilocode`: category `oauth`, `noAuth` unset, alias `kc` | Recorded exact above; the server adapts the served catalog entry to category `free` / `noAuth: true` (parent decision — Kilo free lane needs no credential here), everything else as recorded |
| Registry `opencode`: category `free`, `noAuth: true`, alias `oc` | Served as recorded |
| SQLite `combos` + settings `comboStrategy(s)` | config.json combos + strategy settings, same resolution order |
| SQLite `apiKeys` / `providerNodes` / trust events | Empty shapes as recorded until those stores exist |
| Updater `GetCachedInfo` | Version shape as recorded; volatile fields are the server's own |

## Recording

`make-original.sh` recreates the throwaway source at
`/tmp/9router-dashboard-core-api-src` (go.mod/go.sum/internal/
cmd/web copy + shims + wrapper; a placeholder `web/dist/
index.html` satisfies the dashboard embed). Inputs:
`inputs.jsonl` from `fuzz-generator.py` seed 1 (720 lines: 10
hand cases + combinatorial valid shapes), plus rust-anything
generated/mutated cases.

- Recorded **2912 cases** (0 threw; 1299 are `bad state`
  rejections of generated/mutated non-state strings), per
  function: settings 402, connection 401, catalog 254,
  catalog-constants 253, combo 401, client 401, suggested 400,
  shapes 400.
- Diff **2912/2912 exact**, gate **passed**.
- Fuzz valid-shape generator: **283/283** (seed 42),
  **285/285** (seed 777), `--cases 50`.
- Fuzz built-in: **1924/1924** (seed 7), **1929/1929**
  (seed 42), `--cases 150`.

Reproduce:

```bash
bash make-original.sh
export PATH="$HOME/workspace/tools/cargo/bin:$HOME/workspace/tools/go/bin:$PATH"
rust-anything record . --inputs inputs.jsonl --count 150
rust-anything build . && rust-anything diff . && rust-anything gate .
rust-anything fuzz . --generator 'python3 fuzz-generator.py' --seed 42 --cases 50
rust-anything fuzz . --seed 7 --cases 150
```

## Deferred

- `/api/monitoring` — not called by the visible UI; not
  recorded.
- Suggested-models server side: the `?url=&type=` fetch and
  its public-target allowlist/SSRF guard
  (`HandleSuggestedModels`) are not recorded; only the two
  pure filters are.
- All write/mutation endpoints, auth/session, usage/quota
  reads, provider-node/key CRUD shapes beyond the empty/read
  forms above.

## Gaps / divergences

- Catalog meta is recorded exact only for `opencode` and
  `kilocode`. Other registry ids resolve `found: false` in
  the Rust port (their meta is out of scope); the
  `isNoAuth`/`isChat` classification still covers every
  registry id and alias through the recorded sets in
  `src/catalog_data.rs`, and custom-compatible prefixes
  classify as in `GetProviderMeta`.
- Duplicate display-currency codes that normalize to the same
  code (`idr` + `IDR`) are nondeterministic in the original
  (Go map iteration picks the survivor); excluded from inputs.
- `filterOpenRouterFree` sorts with unstable `sort.Slice`;
  equal context lengths have unspecified order in Go. The
  port uses a stable sort; recorded inputs keep lengths
  distinct where order matters.
- Expiry/cooldown classification reads the wall clock in both
  implementations; recorded dates are far past/future so
  replay is stable. A date near "now" is inherently
  time-dependent evidence.
- JSON nesting deeper than 2000 is rejected as bad state by
  the port's parser (Go json/v2 allows more); no recorded
  case approaches it.
- The `/health` stall counters record as 0/0 in a fresh
  recording process; a live server reports its own.
