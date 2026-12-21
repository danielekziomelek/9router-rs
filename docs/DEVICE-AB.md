# Device A/B — Zen live gate

The sandbox egress IP is quota-limited (`FreeUsageLimitError` 429
even for the device-verified bansos lane), so the gate verdict only
counts on device. This is the A/B: same prompt through
[bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
(known good) and 9router-rs, on the same network, back to back.

## Build on Termux (fish)

```fish
pkg install rust git
git clone https://github.com/jamesandrs/9router-rs
cd 9router-rs
cargo build --release -p router-cli
```

BoringSSL (`btls`) builds C++ — first build is slow and needs
storage headroom. A build failure here is itself the Termux bionic
verdict; capture the first error block.

## Probe (fish)

```fish
env ROUTER_PORT=20129 ROUTER_DATA_DIR=$HOME/.9router-rs ./target/release/9router-rs serve &
sleep 2
curl -s http://127.0.0.1:20129/v1/models | head -c 300; echo
curl -s -w '\nHTTP:%{http_code}\n' http://127.0.0.1:20129/v1/chat/completions -H 'content-type: application/json' -d '{"model":"big-pickle","messages":[{"role":"user","content":"Reply with exactly: pong"}]}'
```

Then the same chat call against bansos-go on its port. Record for
each: HTTP status, rotations in the log (`zen attempt finished`),
and whether content streamed back.

## Reading the result

- 200 + content: gate accepts the Rust lane (fingerprint, identity,
  transforms, ordered body all pass).
- 429 `FreeUsageLimitError` on both: IP/identity quota, not a lane
  verdict — retry on another network or after cooldown.
- 429 on 9router-rs only, 200 on bansos-go: a shaping divergence —
  diff the outbound body/headers against bansos for the same prompt.
- Build failure: bionic/BoringSSL linkage — capture and report.
