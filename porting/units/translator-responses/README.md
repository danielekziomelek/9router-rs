# translator-responses — translator sub-unit A evidence

Rust port of [bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
`internal/protocols` non-stream responses encode/decode:
`ChatToResponsesBody`, `ResponsesToChatJson`, `RenderResponse`,
`ExtractReasoningText`, `SanitizeChatBody`, `ParseChatTurn`, plus
`ParseResponsesTurn` and `ToChatResponse` from `stream.go` (the
responses request/response conversion half; stream encoders/decoders
and Anthropic are the next sub-units). Landed natively as
`router-translator::responses` over the native `Value`, and wired
into `router-providers::zen_executor` attempt-plan / rotation
responses-wire outbound (ordered bytes -> parse ->
`chat_to_responses_body`, as the original's `encode` closure).

## How it was recorded

Originals take `jsonv.Value`, so recording went through exported
wrappers in a **throwaway copy** of bansos-router-go; the real repo
was never modified. Bodies cross as JSON text parsed with
`jsonv.Parse` (member order, duplicates and number literals
preserved; empty string = undefined). Nondeterminism is normalized
in the wrappers on both sides: freshly minted ids
(`call_`/`chatcmpl_`/`msg_`/`fc_`/`resp_` base36, not present in
the input) become per-kind placeholders preserving distinctness,
and `created`/`created_at` numbers within a day of now (the time
fallbacks) become `0`. `--from-tests` captured 0 (tests call the
unexported/original shapes, not the wrappers).

```sh
bash make-original.sh  # -> /tmp/bansos-translator-responses-src
rust-anything record . --count 100 --inputs inputs.jsonl \
  --from-tests -- go test ./internal/protocols/ -count=1
rust-anything build . && rust-anything diff . && rust-anything gate .
rust-anything fuzz . --generator "python3 ./fuzz-generator.py" --seed 20261222
rust-anything fuzz . --generator "python3 ./fuzz-generator.py" --seed 42
rust-anything fuzz . --seed 7
```

## Evidence (2026-12-22, rust-anything 6.3.0)

- Record: **1893 cases** (1106 threw — mostly generated non-JSON
  strings, plus recorded `TypeError`s; 122 hand inputs).
- Diff: **1893/1893 exact**, error text compared.
- Gate: **passed**.
- Fuzz: **1454/1454** (seed 20261222) + **1450/1450** (seed 42)
  valid-shape generator, **2876/2876** built-in (seed 7).

The zen-executor unit was re-recorded in the same change because
its attempt-plan wrapper now returns the real responses-wire
outbound instead of the transformed body: **912 cases**,
diff **912/912 exact**, gate passed, fuzz **306/306** +
**303/303** (valid-body generator) and **1566/1566** built-in.

## Named gaps

- Minted id shape: the original slices `Math.random().toString(36)`
  (occasionally shorter than 10/8 chars when the float terminates);
  the port always mints full length. Values are normalized in
  recording either way.
- `ExtractReasoningText` lowercases with Rust Unicode rules where
  Go uses `strings.ToLower`; a marker after a character whose
  lowercase form changes byte length (e.g. `İ`) can slice at a
  different byte offset. Recorded/fuzz cases did not diverge.
- Server-side responses-wire response decode and all stream
  translation stay with the next sub-units; the chat endpoint still
  passes upstream bodies through. No live catalog model currently
  carries `wireApi: "responses"` (seed/config only), so the wired
  outbound is verified by recording + unit test, not a live probe;
  sandbox probe 2026-12-22: 25 models live, `big-pickle` chat 200.
