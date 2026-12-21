<!-- Generated 2026-12-21 with rust-anything 6.3.0 (latest):
     rust-anything analyze <luqman-v1/9router-go @ 82f140b>
     Source: https://github.com/luqman-v1/9router-go
     Re-run on every upstream sync; do not edit by hand. -->

# Rust migration plan: 9router-go (Go)

1 package, 1367 source files (247554 lines), 1829 test files, 0 UI files, grouped into 97 units.

| Ready | Caution | Blocked | Keep in source language |
| ---: | ---: | ---: | ---: |
| 17 | 80 | 0 | 0 |

> 19 files had parse errors: units that hold one have partial results, and are marked caution unless they were already blocked or kept.

## Start here

Check runtime dependencies and side effects before porting. Priority combines readiness, loops, tests and size. Test counts show direct runtime imports.

| # | Unit | Status | Next step | Lines | Priority | Readiness | Tests | Bridge | Main risks |
| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | --- | --- |
| 1 | `internal/codexplan/` | ready | record | 70 | 79 | 87 | 1 | cgo | Pointers and manual memory (1); Null references (7); Dynamic typing (4) |
| 2 | `internal/proxy/kiroidentity/` | ready | record | 49 | 67 | 92 | 3 | cgo | String offsets and slicing (1); Dynamic typing (3); Integer width and overflow (1) |
| 3 | `internal/combos/smart/` | ready | record | 602 | 65 | 51 | 1 | cgo | Pointers and manual memory (11); Regex features the `regex` crate lacks (2); Null references (36) |
| 4 | `internal/jsonfence/` | ready | record | 181 | 64 | 62 | 1 | cgo | Pointers and manual memory (9); String offsets and slicing (4); Null references (16) |
| 5 | `internal/errclass/` | ready | record | 496 | 59 | 65 | 2 | cgo | Pointers and manual memory (7); Null references (8); Integer width and overflow (4) |
| 6 | `internal/shutdown/` | ready | review | 86 | 65 | 79 | 3 | cgo | Concurrency (8); Callback-shaped APIs (2); Null references (2) |
| 7 | `internal/tracing/` | ready | review | 112 | 61 | 73 | 0 | cgo | String offsets and slicing (2); Hash iteration order (1); Integer width and overflow (4) |
| 8 | `internal/proc/` | ready | review | 170 | 60 | 66 | 3 | cgo | Pointers and manual memory (4); String offsets and slicing (1); Null references (14) |
| 9 | `internal/connlimit/` | ready | review | 272 | 59 | 58 | 1 | cgo | Pointers and manual memory (16); Hash iteration order (1); Concurrency (5) |
| 10 | `internal/pricing/` | caution | review | 877 | 31 | 16 | 9 | cgo | Pointers and manual memory (19); String offsets and slicing (16); Hash iteration order (1) |

### `internal/codexplan/`

70 lines in 1 file, full import wave 0, priority 79, readiness 87, bridge **cgo**.

- Leaf: imports no other unit.
- 1 test file imports it directly.
- Pointers and manual memory x1: `internal/codexplan/plan.go:119`
- Null references x7: `internal/codexplan/plan.go:100`, `internal/codexplan/plan.go:112`, `internal/codexplan/plan.go:115`
- Dynamic typing x4: `internal/codexplan/plan.go:71`, `internal/codexplan/plan.go:86`, `internal/codexplan/plan.go:103`

### `internal/proxy/kiroidentity/`

49 lines in 1 file, full import wave 0, priority 67, readiness 92, bridge **cgo**.

- Leaf: imports no other unit.
- 3 test files import it directly.
- String offsets and slicing x1: `internal/proxy/kiroidentity/kiroidentity.go:45`
- Dynamic typing x3: `internal/proxy/kiroidentity/kiroidentity.go:52`, `internal/proxy/kiroidentity/kiroidentity.go:58`, `internal/proxy/kiroidentity/kiroidentity.go:61`
- Integer width and overflow x1: `internal/proxy/kiroidentity/kiroidentity.go:44`

### `internal/combos/smart/`

602 lines in 2 files, full import wave 0, priority 65, readiness 51, bridge **cgo**.

- Leaf: imports no other unit.
- 1 test file imports it directly.
- Pointers and manual memory x11: `internal/combos/smart/smart.go:115`, `internal/combos/smart/smart.go:116`, `internal/combos/smart/smart.go:234`
- Regex features the `regex` crate lacks x2: `internal/combos/smart/smart.go:6`, `internal/combos/smart/smart_plan.go:5`
- Null references x36: `internal/combos/smart/smart.go:136`, `internal/combos/smart/smart.go:137`, `internal/combos/smart/smart.go:185`
- Integer width and overflow x2: `internal/combos/smart/smart.go:260`, `internal/combos/smart/smart.go:263`
- Dynamic typing x1: `internal/combos/smart/smart.go:216`
- Callback-shaped APIs x1: `internal/combos/smart/smart_plan.go:246`

### `internal/jsonfence/`

181 lines in 1 file, full import wave 0, priority 64, readiness 62, bridge **cgo**.

- Leaf: imports no other unit.
- 1 test file imports it directly.
- Pointers and manual memory x9: `internal/jsonfence/jsonfence.go:72`, `internal/jsonfence/jsonfence.go:77`, `internal/jsonfence/jsonfence.go:84`
- String offsets and slicing x4: `internal/jsonfence/jsonfence.go:202`, `internal/jsonfence/jsonfence.go:204`, `internal/jsonfence/jsonfence.go:219`
- Null references x16: `internal/jsonfence/jsonfence.go:37`, `internal/jsonfence/jsonfence.go:77`, `internal/jsonfence/jsonfence.go:84`
- Integer width and overflow x3: `internal/jsonfence/jsonfence.go:97`, `internal/jsonfence/jsonfence.go:223`, `internal/jsonfence/jsonfence.go:226`
- Dynamic typing x1: `internal/jsonfence/jsonfence.go:40`
- JSON round-trips x1: `internal/jsonfence/jsonfence.go:24`

### `internal/errclass/`

496 lines in 4 files, full import wave 0, priority 59, readiness 65, bridge **cgo**.

- Leaf: imports no other unit.
- 2 test files import it directly.
- Pointers and manual memory x7: `internal/errclass/bodycode.go:32`, `internal/errclass/bodycode.go:37`, `internal/errclass/bodycode.go:199`
- Null references x8: `internal/errclass/bodycode.go:37`, `internal/errclass/bodycode.go:40`, `internal/errclass/bodycode.go:203`
- Integer width and overflow x4: `internal/errclass/bodycode.go:59`, `internal/errclass/bodycode.go:79`, `internal/errclass/bodycode.go:250`
- Dynamic typing x2: `internal/errclass/bodycode.go:56`, `internal/errclass/bodycode.go:210`
- JSON round-trips x2: `internal/errclass/bodycode.go:5`, `internal/errclass/classify.go:5`

## Why these picks, and what is left to decide

- `internal/codexplan/`: Pick 1 of 10: priority 79, readiness 87, 70 lines, status ready. Runtime wave 0. Record representative inputs and expected outputs before porting.
  - 3 of 5 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/codexplan/plan.go:119`.
- `internal/proxy/kiroidentity/`: Pick 2 of 10: priority 67, readiness 92, 49 lines, status ready. Runtime wave 0. Record representative inputs and expected outputs before porting.
  - Within 2 priority points of `internal/combos/smart/`: the scores do not tell them apart. Ask which the user needs first.
  - 1 of 3 exports cannot cross the bridge as declared: `bridge` keeps it in the original and says why.
  - Look at `internal/proxy/kiroidentity/kiroidentity.go:45`.
- `internal/combos/smart/`: Pick 3 of 10: priority 65, readiness 51, 602 lines, status ready. Runtime wave 0. Record representative inputs and expected outputs before porting.
  - Within 1 priority points of `internal/jsonfence/`: the scores do not tell them apart. Ask which the user needs first.
  - 2 of 10 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/combos/smart/smart.go:115`, `internal/combos/smart/smart.go:116`, `internal/combos/smart/smart.go:234`, `internal/combos/smart/smart.go:6`, `internal/combos/smart/smart_plan.go:5`.
- `internal/jsonfence/`: Pick 4 of 10: priority 64, readiness 62, 181 lines, status ready. Runtime wave 0. Record representative inputs and expected outputs before porting.
  - 4 of 6 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/jsonfence/jsonfence.go:72`, `internal/jsonfence/jsonfence.go:77`, `internal/jsonfence/jsonfence.go:84`, `internal/jsonfence/jsonfence.go:202`, `internal/jsonfence/jsonfence.go:204`.
- `internal/errclass/`: Pick 5 of 10: priority 59, readiness 65, 496 lines, status ready. Runtime wave 0. Record representative inputs and expected outputs before porting.
  - 3 of 11 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/errclass/bodycode.go:32`, `internal/errclass/bodycode.go:37`, `internal/errclass/bodycode.go:199`.
- `internal/shutdown/`: Pick 6 of 10: priority 65, readiness 79, 86 lines, status ready. Runtime wave 0. Review the flagged boundaries before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - 8 of 9 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/shutdown/shutdown.go:5`.
- `internal/tracing/`: Pick 7 of 10: priority 61, readiness 73, 112 lines, status ready. Runtime wave 0. Review the flagged boundaries before recording.
  - Within 1 priority points of `internal/proc/`: the scores do not tell them apart. Ask which the user needs first.
  - Check for time or randomness on this path. Pin those inputs before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - 2 of 4 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/tracing/tracing.go:29`, `internal/tracing/tracing.go:11`, `internal/tracing/tracing.go:40`, `internal/tracing/tracing.go:55`, `internal/tracing/tracing.go:89`.
- `internal/proc/`: Pick 8 of 10: priority 60, readiness 66, 170 lines, status ready. Runtime wave 0. Review the flagged boundaries before recording.
  - Within 1 priority points of `internal/connlimit/`: the scores do not tell them apart. Ask which the user needs first.
  - Check for shared state on this path. Compare repeated calls and a fresh run.
  - Check for time or randomness on this path. Pin those inputs before recording.
  - 2 of 6 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/proc/executable.go:63`, `internal/proc/proc_unix.go:71`, `internal/proc/proc.go:66`, `internal/proc/proc_unix.go:21`, `internal/proc/proc_unix.go:65`.
- `internal/connlimit/`: Pick 9 of 10: priority 59, readiness 58, 272 lines, status ready. Runtime wave 0. Review the flagged boundaries before recording.
  - Check for time or randomness on this path. Pin those inputs before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - 7 of 8 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/connlimit/connlimit.go:256`, `internal/connlimit/connlimit.go:18`, `internal/connlimit/connlimit.go:81`, `internal/connlimit/connlimit.go:94`, `internal/connlimit/connlimit.go:101`.
- `internal/pricing/`: Pick 10 of 10: priority 31, readiness 16, 877 lines, status caution. Runtime wave 0. Review the flagged boundaries before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - 7 of 11 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/pricing/user_pricing.go:5`, `internal/pricing/cost.go:26`, `internal/pricing/format.go:15`, `internal/pricing/format.go:16`, `internal/pricing/cost.go:150`.
- `internal/app/`: Defer this unit until the checks below are resolved. Runtime wave 15. Check `internal/acp/agy/`, `internal/audit/`, `internal/config/`, `internal/db/` and 24 more first.
  - Runtime dependency `internal/handlers/media/`. Fix the parse errors and rerun analyze before relying on the export list.
  - Check for shared state on this path. Compare repeated calls and a fresh run.
  - Check for time or randomness on this path. Pin those inputs before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - No Rust crate is known for `go.uber.org/fx`, `go.uber.org/fx/fxevent`: find one, or port them first.
  - 14 of 15 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/handlers/media/hermes_yaml.go`, `internal/app/app.go:26`, `internal/app/audit_boot.go:103`, `internal/app/app.go:53`, `internal/app/app.go:28`.
- `internal/handlers/chat/`: Defer this unit until the checks below are resolved. Runtime wave 11. Check `internal/budget/`, `internal/changelogfrag/`, `internal/codexplan/`, `internal/codexquota/` and 39 more first.
  - Runtime dependency `internal/codexquota/`. Fix the parse errors and rerun analyze before relying on the export list.
  - Check for shared state on this path. Compare repeated calls and a fresh run.
  - Check for time or randomness on this path. Pin those inputs before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - No Rust crate is known for `github.com/samber/lo`, `golang.org/x/net/http/httpguts`: find one, or port them first.
  - 54 of 73 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/codexquota/quota.go`, `internal/handlers/chat/antigravity_project.go:108`, `internal/handlers/chat/antigravity_project.go:169`, `internal/handlers/chat/antigravity_connlimit.go:11`, `internal/handlers/chat/access.go:25`.
- `internal/handlers/dashboard/`: Defer this unit until the checks below are resolved. Runtime wave 13. Check `internal/analyticsrange/`, `internal/assessment/`, `internal/audit/`, `internal/auth/` and 51 more first.
  - Runtime dependency `internal/codexquota/`. Fix the parse errors and rerun analyze before relying on the export list.
  - Check for shared state on this path. Compare repeated calls and a fresh run.
  - Check for time or randomness on this path. Pin those inputs before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - No Rust crate is known for `github.com/samber/lo`, `golang.org/x/crypto/bcrypt`: find one, or port them first.
  - 15 of 17 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/codexquota/quota.go`, `internal/handlers/dashboard/autoclaw_credits.go:40`, `internal/handlers/dashboard/apikeys_budget.go:65`, `internal/handlers/dashboard/assess.go:12`, `internal/handlers/dashboard/agent_sessions.go:19`.
- `internal/handlers/media/`: Defer this unit until the checks below are resolved. Runtime wave 12. Check `internal/atomicfile/`, `internal/clientconfig/`, `internal/codexplan/`, `internal/config/` and 14 more first.
  - Fix the parse errors and rerun analyze before relying on the export list.
  - Check for shared state on this path. Compare repeated calls and a fresh run.
  - Check for time or randomness on this path. Pin those inputs before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - No Rust crate is known for `github.com/gorilla/websocket`, `github.com/samber/lo`: find one, or port them first.
  - 12 of 16 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Parse errors in `internal/handlers/media/hermes_yaml.go`: its export list may be incomplete.
  - Look at `internal/handlers/media/hermes_yaml.go`, `internal/handlers/media/clitools.go:194`, `internal/handlers/media/antigravity_image.go:269`, `internal/handlers/media/codex_stt.go:53`, `internal/handlers/media/antigravity_image.go:26`.
- `internal/schedule/`: Defer this unit until the checks below are resolved. Runtime wave 12. Check `internal/handlers/chat/`, `internal/log/` first.
  - Runtime dependency `internal/codexquota/`. Fix the parse errors and rerun analyze before relying on the export list.
  - Runtime dependency `internal/handlers/chat/`. Verify the external package boundary before choosing a Rust replacement.
  - Check for shared state on this path. Compare repeated calls and a fresh run.
  - Check for time or randomness on this path. Pin those inputs before recording.
  - Check concurrent access and verify ordering under repeated runs.
  - 15 of 24 exports cannot cross the bridge as declared: `bridge` keeps them in the original and says why.
  - Look at `internal/codexquota/quota.go`, `internal/schedule/jobregistry.go:113`, `internal/schedule/jobregistry.go:197`, `internal/schedule/autoping_reactive.go:5`, `internal/schedule/autoping.go:141`.

## Order by package

The full import wave includes type-only dependencies. Use the runtime plan under Start here for port order.

### 1. 9router/proxy (`.`, portable, 1829 test files)

| Full import wave | Unit | Status | Lines | Readiness | Bridge | Main risks |
| ---: | --- | --- | ---: | ---: | --- | --- |
| 0 | `internal/fastjson/` | caution | 15 | 100 | cgo | - |
| 0 | `internal/integration/` | ready | 1 | 100 | cgo | - |
| 0 | `internal/integration/bootfx/` | ready | 1 | 100 | cgo | - |
| 0 | `internal/analyticsrange/` | caution | 73 | 95 | cgo | String offsets and slicing (1); Integer width and overflow (1) |
| 0 | `internal/testnet/` | caution | 28 | 94 | cgo | Pointers and manual memory (2); Null references (3) |
| 0 | `internal/proxy/kiroidentity/` | ready | 49 | 92 | cgo | String offsets and slicing (1); Dynamic typing (3) |
| 0 | `internal/codexplan/` | ready | 70 | 87 | cgo | Pointers and manual memory (1); Null references (7) |
| 0 | `internal/fetchgate/` | caution | 47 | 87 | cgo | Pointers and manual memory (5); Concurrency (2) |
| 0 | `internal/netguard/` | caution | 52 | 83 | cgo | Pointers and manual memory (2); String offsets and slicing (1) |
| 0 | `internal/shutdown/` | ready | 86 | 79 | cgo | Concurrency (8); Callback-shaped APIs (2) |
| 0 | `internal/quota/` | caution | 113 | 75 | cgo | Pointers and manual memory (3); String offsets and slicing (2) |
| 0 | `internal/tracing/` | ready | 112 | 73 | cgo | String offsets and slicing (2); Hash iteration order (1) |
| 0 | `web/` | caution | 200 | 73 | cgo | Pointers and manual memory (4); String offsets and slicing (2) |
| 0 | `internal/changelogfrag/` | caution | 225 | 68 | cgo | String offsets and slicing (14); Null references (10) |
| 0 | `internal/proc/` | ready | 170 | 66 | cgo | Pointers and manual memory (4); String offsets and slicing (1) |
| 0 | `internal/errclass/` | ready | 496 | 65 | cgo | Pointers and manual memory (7); Null references (8) |
| 0 | `internal/observ/` | caution | 260 | 64 | cgo | Pointers and manual memory (30); String offsets and slicing (2) |
| 0 | `internal/jsonfence/` | ready | 181 | 62 | cgo | Pointers and manual memory (9); String offsets and slicing (4) |
| 0 | `internal/promptcache/` | caution | 236 | 60 | cgo | Pointers and manual memory (27); Integer width and overflow (9) |
| 0 | `internal/constants/` | caution | 210 | 59 | cgo | Pointers and manual memory (5); Null references (8) |
| 0 | `internal/connlimit/` | ready | 272 | 58 | cgo | Pointers and manual memory (16); Hash iteration order (1) |
| 0 | `internal/bench/` | caution | 169 | 52 | cgo | Pointers and manual memory (10); Hash iteration order (2) |
| 0 | `internal/combos/smart/` | ready | 602 | 51 | cgo | Pointers and manual memory (11); Regex features the `regex` crate lacks (2) |
| 0 | `internal/models/` | caution | 309 | 46 | cgo | Pointers and manual memory (55); Null references (17) |
| 0 | `internal/mitm/handlers/` | caution | 387 | 45 | cgo | Pointers and manual memory (14); String offsets and slicing (3) |
| 0 | `internal/customjson/` | caution | 447 | 31 | cgo | Pointers and manual memory (19); Regex features the `regex` crate lacks (2) |
| 0 | `internal/proxy/cursorsession/` | caution | 405 | 31 | cgo | Pointers and manual memory (9); String offsets and slicing (8) |
| 0 | `internal/browserlogin/` | caution | 505 | 29 | cgo | Pointers and manual memory (17); Null references (70) |
| 0 | `internal/proxy/executor/mcodelease/` | caution | 484 | 26 | cgo | Pointers and manual memory (23); String offsets and slicing (4) |
| 0 | `internal/proxy/aws/` | caution | 439 | 22 | cgo | Pointers and manual memory (21); Hash iteration order (3) |
| 0 | `internal/pricing/` | caution | 877 | 16 | cgo | Pointers and manual memory (19); String offsets and slicing (16) |
| 0 | `internal/acp/` | caution | 801 | 9 | cgo | Pointers and manual memory (56); String offsets and slicing (4) |
| 0 | `internal/audit/` | caution | 1145 | 0 | cgo | Pointers and manual memory (49); String offsets and slicing (7) |
| 0 | `internal/browsercookies/` | caution | 1032 | 0 | cgo | String offsets and slicing (23); Pointers and manual memory (21) |
| 0 | `internal/resilience/` | caution | 862 | 0 | cgo | Pointers and manual memory (55); Hash iteration order (5) |
| 0 | `internal/tokensaver/` | caution | 4659 | 0 | cgo | Pointers and manual memory (68); String offsets and slicing (52) |
| 0 | `tools/sitegen/` | caution | 1947 | 0 | cgo | Pointers and manual memory (33); String offsets and slicing (19) |
| 1 | `cmd/changelog-merge/` | ready | 36 | 99 | cgo | Null references (2); Clock and random numbers (1) |
| 1 | `internal/autoclawcheckin/` | caution | 153 | 64 | cgo | Pointers and manual memory (9); Hash iteration order (1) |
| 1 | `internal/modelbreaker/` | caution | 341 | 43 | cgo | Pointers and manual memory (20); Hash iteration order (4) |
| 1 | `internal/service/` | caution | 1054 | 37 | cgo | Pointers and manual memory (3); Null references (87) |
| 1 | `internal/handlerutil/` | caution | 806 | 0 | cgo | Pointers and manual memory (14); String offsets and slicing (7) |
| 1 | `internal/log/` | caution | 631 | 0 | cgo | String offsets and slicing (8); Pointers and manual memory (8) |
| 2 | `internal/atomicfile/` | caution | 86 | 69 | cgo | Pointers and manual memory (1); Null references (14) |
| 2 | `internal/vault/` | ready | 220 | 61 | cgo | Pointers and manual memory (12); String offsets and slicing (2) |
| 2 | `internal/uptime/` | caution | 137 | 56 | cgo | Pointers and manual memory (10); String offsets and slicing (2) |
| 2 | `internal/keikey/` | caution | 196 | 43 | cgo | Pointers and manual memory (13); String offsets and slicing (5) |
| 2 | `internal/budget/` | caution | 534 | 42 | cgo | Pointers and manual memory (5); Hash iteration order (1) |
| 2 | `internal/assessment/` | caution | 540 | 35 | cgo | Pointers and manual memory (28); String offsets and slicing (1) |
| 3 | `internal/config/` | caution | 236 | 55 | cgo | Pointers and manual memory (12); Null references (16) |
| 3 | `internal/acp/opencode/` | caution | 852 | 12 | cgo | Pointers and manual memory (13); Hash iteration order (4) |
| 3 | `internal/mitm/` | caution | 640 | 9 | cgo | Pointers and manual memory (53); String offsets and slicing (2) |
| 3 | `internal/acp/agy/` | caution | 1136 | 0 | cgo | Pointers and manual memory (58); Hash iteration order (4) |
| 3 | `internal/providers/` | caution | 12147 | 0 | cgo | Pointers and manual memory (385); String offsets and slicing (66) |
| 4 | `scripts/count-catalog/` | ready | 23 | 100 | cgo | - |
| 4 | `internal/combopresets/` | ready | 100 | 90 | cgo | Regex features the `regex` crate lacks (1); Null references (5) |
| 4 | `internal/headerquota/` | caution | 242 | 65 | cgo | Pointers and manual memory (3); Hash iteration order (1) |
| 4 | `internal/clientconfig/` | caution | 4793 | 0 | cgo | Pointers and manual memory (153); String offsets and slicing (55) |
| 4 | `internal/thinking/` | caution | 1517 | 0 | cgo | Pointers and manual memory (62); String offsets and slicing (10) |
| 4 | `internal/tunnel/` | caution | 2233 | 0 | cgo | Pointers and manual memory (70); String offsets and slicing (10) |
| 5 | `internal/db/` | caution | 20075 | 0 | cgo | Pointers and manual memory (2082); String offsets and slicing (47) |
| 6 | `internal/dbtest/` | ready | 101 | 98 | cgo | Pointers and manual memory (1); Null references (4) |
| 6 | `internal/policy/` | caution | 106 | 82 | cgo | Pointers and manual memory (8); Null references (5) |
| 6 | `internal/webhook/` | caution | 184 | 57 | cgo | Pointers and manual memory (6); Hash iteration order (2) |
| 6 | `internal/handlers/batches/` | caution | 332 | 56 | cgo | Pointers and manual memory (29); Null references (20) |
| 6 | `internal/minimaxcheckin/` | caution | 255 | 47 | cgo | Pointers and manual memory (17); Hash iteration order (1) |
| 6 | `internal/healthz/` | caution | 430 | 38 | cgo | Pointers and manual memory (5); Hash iteration order (3) |
| 6 | `internal/dbmigrate/` | caution | 400 | 35 | cgo | Pointers and manual memory (17); Hash iteration order (2) |
| 6 | `internal/qodercheckin/` | caution | 435 | 30 | cgo | Pointers and manual memory (34); Hash iteration order (1) |
| 6 | `internal/modelhealth/` | caution | 582 | 26 | cgo | Pointers and manual memory (20); String offsets and slicing (2) |
| 6 | `internal/modelintel/` | caution | 482 | 23 | cgo | Pointers and manual memory (20); String offsets and slicing (5) |
| 6 | `internal/auth/` | caution | 1093 | 0 | cgo | Pointers and manual memory (49); String offsets and slicing (9) |
| 6 | `internal/translator/` | caution | 15855 | 0 | cgo | Pointers and manual memory (542); String offsets and slicing (141) |
| 7 | `internal/detection/` | caution | 265 | 72 | cgo | String offsets and slicing (2); Hash iteration order (1) |
| 7 | `internal/daemon/` | caution | 513 | 45 | cgo | String offsets and slicing (5); Pointers and manual memory (2) |
| 7 | `internal/handlers/sso/` | caution | 1317 | 0 | cgo | Pointers and manual memory (70); String offsets and slicing (5) |
| 7 | `internal/middleware/` | caution | 2134 | 0 | cgo | Pointers and manual memory (144); String offsets and slicing (5) |
| 7 | `internal/proxy/` | caution | 6983 | 0 | cgo | Pointers and manual memory (388); String offsets and slicing (95) |
| 7 | `internal/semanticcache/` | caution | 1016 | 0 | cgo | Pointers and manual memory (94); Hash iteration order (5) |
| 7 | `internal/usagetracker/` | caution | 673 | 0 | cgo | Pointers and manual memory (38); String offsets and slicing (7) |
| 8 | `internal/tray/` | caution | 282 | 73 | cgo | String offsets and slicing (1); Null references (9) |
| 8 | `internal/codexquota/` | caution | 963 | 12 | cgo | Pointers and manual memory (76); Hash iteration order (1) |
| 8 | `internal/updater/` | caution | 905 | 2 | cgo | Pointers and manual memory (23); String offsets and slicing (7) |
| 8 | `internal/guardrails/` | caution | 2375 | 0 | cgo | Pointers and manual memory (155); String offsets and slicing (34) |
| 8 | `internal/headroom/` | caution | 2405 | 0 | cgo | Pointers and manual memory (116); String offsets and slicing (9) |
| 9 | `cmd/9router-tray/` | ready | 146 | 69 | cgo | Pointers and manual memory (4); String offsets and slicing (3) |
| 9 | `internal/handlers/shared/` | caution | 752 | 19 | cgo | Pointers and manual memory (69); Hash iteration order (3) |
| 9 | `internal/proxy/oauth/` | caution | 2273 | 0 | cgo | Pointers and manual memory (168); String offsets and slicing (14) |
| 10 | `internal/proxy/executor/` | caution | 39746 | 0 | cgo | Pointers and manual memory (1631); String offsets and slicing (297) |
| 11 | `internal/handlers/chat/` | caution | 29412 | 0 | cgo | Pointers and manual memory (1721); String offsets and slicing (107) |
| 11 | `internal/handlers/oauth/` | caution | 10318 | 0 | cgo | Pointers and manual memory (456); String offsets and slicing (44) |
| 12 | `internal/handlers/media/` | caution | 16941 | 0 | cgo | Pointers and manual memory (945); String offsets and slicing (137) |
| 12 | `internal/schedule/` | caution | 1376 | 0 | cgo | Pointers and manual memory (69); Hash iteration order (9) |
| 13 | `internal/handlers/dashboard/` | caution | 33762 | 0 | cgo | Pointers and manual memory (1485); Hash iteration order (76) |
| 14 | `internal/handlers/` | caution | 4062 | 0 | cgo | Pointers and manual memory (206); String offsets and slicing (8) |
| 15 | `internal/app/` | caution | 780 | 12 | cgo | Pointers and manual memory (47); Null references (89) |
| 16 | `cmd/9router-go/` | caution | 1205 | 10 | cgo | Pointers and manual memory (74); Null references (73) |

## Go modules dependencies

| Package | Units | Rust | Fit | Note |
| --- | ---: | --- | --- | --- |
| `github.com/samber/lo` | 8 | ? | unknown |  |
| `modernc.org/sqlite` | 4 | ? | unknown |  |
| `github.com/gorilla/websocket` | 2 | ? | unknown |  |
| `github.com/santhosh-tekuri/jsonschema/v5` | 2 | ? | unknown |  |
| `go.uber.org/fx` | 2 | ? | unknown |  |
| `golang.org/x/crypto/pbkdf2` | 2 | ? | unknown |  |
| `golang.org/x/sys/unix` | 2 | ? | unknown |  |
| `github.com/aws/aws-sdk-go-v2/config` | 1 | ? | unknown |  |
| `github.com/beevik/etree` | 1 | ? | unknown |  |
| `github.com/bogdanfinn/fhttp` | 1 | ? | unknown |  |
| `github.com/bogdanfinn/fhttp/http2` | 1 | ? | unknown |  |
| `github.com/bogdanfinn/tls-client` | 1 | ? | unknown |  |
| `github.com/bogdanfinn/tls-client/profiles` | 1 | ? | unknown |  |
| `github.com/bogdanfinn/utls` | 1 | ? | unknown |  |
| `github.com/godbus/dbus/v5` | 1 | ? | unknown |  |
| `github.com/russellhaering/goxmldsig` | 1 | ? | unknown |  |
| `github.com/yuin/goldmark` | 1 | ? | unknown |  |
| `github.com/yuin/goldmark/ast` | 1 | ? | unknown |  |
| `github.com/yuin/goldmark/extension` | 1 | ? | unknown |  |
| `github.com/yuin/goldmark/parser` | 1 | ? | unknown |  |
| `github.com/yuin/goldmark/renderer/html` | 1 | ? | unknown |  |
| `github.com/yuin/goldmark/text` | 1 | ? | unknown |  |
| `go.uber.org/fx/fxevent` | 1 | ? | unknown |  |
| `go.yaml.in/yaml/v3` | 1 | ? | unknown |  |
| `golang.org/x/crypto/argon2` | 1 | ? | unknown |  |
| `golang.org/x/crypto/bcrypt` | 1 | ? | unknown |  |
| `golang.org/x/net/http/httpguts` | 1 | ? | unknown |  |
| `github.com/go-chi/chi/v5` | 5 | axum | partial | routing and middleware differ |
| `golang.org/x/sync/singleflight` | 5 | tokio, rayon | partial |  |
| `github.com/go-chi/chi/v5/middleware` | 2 | axum | partial | routing and middleware differ |
| `golang.org/x/text/unicode/norm` | 2 | unicode-normalization, icu | partial |  |
| `github.com/spf13/viper` | 1 | config, figment | partial |  |
| `github.com/google/uuid` | 6 | uuid | good |  |
| `github.com/urfave/cli/v2` | 3 | clap | good |  |
| `github.com/jackc/pgx/v5/stdlib` | 2 | sqlx, tokio-postgres | good |  |
| `github.com/jackc/pgx/v5` | 1 | sqlx, tokio-postgres | good |  |
| `github.com/pelletier/go-toml/v2` | 1 | toml | good |  |
| `github.com/pelletier/go-toml/v2/unstable` | 1 | toml | good |  |
| `github.com/prometheus/client_golang/prometheus` | 1 | prometheus | good |  |
| `github.com/prometheus/client_golang/prometheus/promhttp` | 1 | prometheus | good |  |

## Risk guide

- **String offsets and slicing** (High): Rust slices strings at UTF-8 byte offsets that fall on character boundaries. Convert offsets from the source's indexing units as needed and test with non-ASCII text.
- **Regex features the `regex` crate lacks** (High): Lookaround, backreferences and the `y` flag are not in the `regex` crate. Use `fancy-regex` for those patterns, or rewrite them, and test them on non-ASCII text: `\w`, `\b` and case-insensitive matching differ between engines even where a pattern compiles. JS `/i` without `u` never matches a non-ASCII letter to an ASCII one, Rust `(?i)` does (`ſ` matches `s`, the Kelvin sign `K` matches `k`): write `(?i-u)` or compare with `eq_ignore_ascii_case`.
- **Dynamic typing** (Medium): Values whose shape is checked at runtime need an explicit Rust enum or `serde_json::Value`.
- **Exceptions** (Low): Represent source exceptions with `Result`. Preserve the original exception type and message when errors cross the bridge.
- **Reflection and prototypes** (Medium): Proxy, Reflect, Symbol and prototype tricks need a redesign, not a translation.
- **Callback-shaped APIs** (Medium): Function-typed parameters and methods cross the bridge on every call. Keep boundaries coarse: pass data in, get data out.
- **JSON round-trips** (Low): JSON.stringify key order and number formatting must match `serde_json` output if the result is user-visible.
- **Integer width and overflow** (Medium): Python ints never overflow; C, Go and Java ints wrap or are undefined on overflow. Pick i64, i128 or a bignum crate deliberately, and use wrapping_* where the source wraps.
- **Division and modulo** (Medium): Go integer `/` and `%` truncate toward zero and the remainder takes the sign of the dividend, like Rust: do not add a floor correction or switch to `div_euclid`, each changes some results when an operand is negative. An integer zero divisor panics in Go: return `Err`, since `wrapping_div` panics on it too. The most negative value divided by -1 wraps to itself and its remainder is 0, where Rust panics: use `wrapping_div` and `wrapping_rem` at the source's width (`i8` for `int8`, `i32` for `int32`, and `i64` for `int`, or `i32` on a 32-bit target). Float division by zero gives an infinity or NaN, as in Rust.
- **Hash iteration order** (High): Set and map iteration order comes from the source language's hash function. A port cannot reproduce it: sort before output, or make the order part of the contract.
- **Pointers and manual memory** (High): Pointer arithmetic and manual memory become slices, indices and owned types. Code that exposes pointers across the boundary needs `unsafe`, isolated and explained.
- **Concurrency** (Medium): Threads, goroutines and locks need a design in Rust (channels, Send/Sync), not a line-by-line translation; keep concurrency in the caller where possible.
- **Null references** (Medium): Any reference may be null in the source: decide per parameter whether it is `Option` and what null means, instead of mapping every value to `Option`.
- **Clock and random numbers** (Low): Results that depend on the time or on random numbers differ on every run, so a recording cannot pin them down, and `record` cannot fix the clock or the seed of a Go original. `bridge` keeps a function that takes nothing and reads the clock or randomness in Go, since its one recorded case is one moment. For the others, pass the time and the seed in as parameters, so the same arguments give the same result in the original and in the port.
- **State outside the arguments (globals, environment)** (Medium): A function that reads or changes a module, package or global variable, or reads the environment, does not depend on its arguments alone: a port owns a second copy of the variable (other code of the source module no longer sees its changes) and a recording holds this machine's value. `bridge` keeps such an export in the source language; port it together with the state, or pass the state in as a parameter.
