# Device A/B — Zen live gate

The sandbox egress IP is quota-limited (`FreeUsageLimitError` 429
even for the device-verified bansos lane), so the gate verdict only
counts on device. This is the A/B: same prompt through
[bansos-router-go](https://github.com/jamesandrs/bansos-router-go)
(known good) and 9router-rs, on the same network, back to back.

## Build on Termux (fish)

Prerequisites: an Android NDK with `ANDROID_NDK_HOME` set
(`btls-sys` needs it for the bindgen sysroot even on native Termux)
and Termux `clang` for `libclang`. BoringSSL compiles against the
NDK libc++ (`std::__ndk1`), so the final link needs the NDK's
static libc++ — scoped to the target via cargo config, because
`RUSTFLAGS` would also poison build scripts:

```fish
pkg install rust git clang
git clone https://github.com/jamesandrs/9router-rs
cd 9router-rs
mkdir -p ~/ndk-cxx .cargo
cp $ANDROID_NDK_TOOLCHAINS/sysroot/usr/lib/aarch64-linux-android/libc++_static.a $ANDROID_NDK_TOOLCHAINS/sysroot/usr/lib/aarch64-linux-android/libc++abi.a ~/ndk-cxx/
printf '[target.aarch64-linux-android]\nrustflags = ["-L", "%s/ndk-cxx", "-l", "static=c++_static", "-l", "static=c++abi"]\n' $HOME > .cargo/config.toml
env LIBCLANG_PATH=$PREFIX/lib cargo build --release -p router-cli
```

(`ANDROID_NDK_TOOLCHAINS` = `$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-arm64`
for the bionic NDK.) BoringSSL (`btls`) builds C++ — first build is
slow and needs storage headroom. Verified building + serving on
Termux 2026-12-22.

## Probe (fish)

```fish
env ROUTER_PORT=20129 ./target/release/9router-rs start --bg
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

Stop it with `./target/release/9router-rs stop`
(log: `$HOME/.9router-rs/9router-rs.log`). State defaults to
`~/.9router-rs`, so `start --bg` / `stop` / `status` agree on the pid
file with no env setup; `ROUTER_DATA_DIR` overrides when set, and then
every lifecycle command needs the same value or the pid file is missed,
the old binary keeps running, and copying a rebuilt binary over it
fails with `Text file busy` — stop first, then `cp`, then start.

## Cross-compile delivery (preferred — no device compile)

Entry-level device compile is slow; the binary is cross-compiled on
x86_64 instead and downloaded. Device-verified 2026-12-22 ~20:50 WIB
at `25adf47`: sandbox build with NDK r27c (API 21), web dist 20s,
cold cargo build 7m20s, one-crate incremental 2m01s; binary
10,313,360 bytes stripped, ELF64 AArch64 PIE, interpreter
`/system/bin/linker64`, NEEDED only `libdl.so`/`libm.so`/`libc.so`.
On device: SHA256 verified (`34be0075…6d6f`, published via chat,
separate from the download link), `doctor` clean (fingerprint ok,
JA4 `t13d1713h1`), env-free stop/start, `/healthz` ok, dashboard
200, model test `ok:true`.

Install a downloaded binary (fish; note `~/9router-rs` is the repo
directory — download under a different name):

```fish
cd $TMPDIR; and curl -L -o 9router-rs-bin <download-url>
echo '<sha256>  9router-rs-bin' | sha256sum -c -
chmod +x 9router-rs-bin; and ./9router-rs-bin doctor
9router-rs stop
cp 9router-rs-bin $PREFIX/bin/9router-rs
env ROUTER_PORT=20129 9router-rs start --bg
curl -s localhost:20129/healthz; echo
```

Keep the previous known-good binary for rollback. Provenance:
checksum via a separate channel is the minimum; the CI artifact
path adds GitHub attestation (Sigstore) tying the binary to
repo+commit+workflow. "Repeatable", not "reproducible", until two
clean builds hash-identical.

Cross-build gotchas (sandbox and CI alike):

- Do NOT set `CC`/`CXX`: `btls-sys` presets `CMAKE_C_COMPILER`
  from them and breaks its NDK toolchain-file configure
  (`FindThreads` failure). Unset, the toolchain picks its clang.
- `-L` must point at an isolated dir containing only
  `libc++_static.a`/`libc++abi.a`; pointing at the sysroot lib dir
  makes `-lc` resolve to static `libc.a` (undefined
  `pthread_atfork` at link). Same trick as `~/ndk-cxx` above.
