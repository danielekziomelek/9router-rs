//! Public health surface, ported from
//! [9router-go](https://github.com/luqman-v1/9router-go)
//! `internal/handlers/router.go` (`healthH`) +
//! `internal/healthz/stall.go` (`HealthBody`, stall recorder).
//! The decolua/9router JS original has no `/health` route; the
//! Go/UI contract wins (vendored `TunnelSection` probes `/health`
//! and `/api/health` cross-origin, hence the CORS headers).
//!
//! Recorded/diffed/gated with rust-anything against the real Go
//! router (see `docs/PORTING.md` ledger). The recorder thread
//! is the honest native equivalent of Go's ticker-drift
//! measurement: a thread that could not wake on time means the
//! process was starving, and a 200 served then is not healthy.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Go `EnvStallThresholdMs`.
pub const ENV_STALL_THRESHOLD_MS: &str = "9ROUTER_HEALTHZ_STALL_THRESHOLD_MS";
const DEFAULT_STALL_THRESHOLD_MS: i64 = 5000;
const TICK: Duration = Duration::from_secs(1);

static STALL_COUNT: AtomicU64 = AtomicU64::new(0);
static STALL_MAX_MS: AtomicI64 = AtomicI64::new(0);
static STALL_PEAK_MS: AtomicI64 = AtomicI64::new(0);
static RECORDER_STARTED: AtomicU64 = AtomicU64::new(0);

/// Go `parseStallThresholdMs`: unset/empty/unparseable/negative
/// reads as the default; a literal 0 disables the recorder.
#[must_use]
pub fn parse_stall_threshold_ms(raw: Option<&str>) -> i64 {
    let Some(raw) = raw else {
        return DEFAULT_STALL_THRESHOLD_MS;
    };
    if raw.is_empty() {
        return DEFAULT_STALL_THRESHOLD_MS;
    }
    match raw.trim().parse::<i64>() {
        Ok(ms) if ms >= 0 => ms,
        _ => DEFAULT_STALL_THRESHOLD_MS,
    }
}

/// Go `recordTick` fold, pure over (count, max, peak) so it is
/// fixture-testable: returns the new triple and whether the
/// drift counted as a stall.
#[must_use]
pub fn record_tick(
    count: u64,
    max_ms: i64,
    peak_ms: i64,
    drift_ms: i64,
    threshold_ms: i64,
) -> (u64, i64, i64, bool) {
    if drift_ms <= 0 {
        return (count, max_ms, peak_ms, false);
    }
    let peak_ms = peak_ms.max(drift_ms);
    if drift_ms < threshold_ms {
        return (count, max_ms, peak_ms, false);
    }
    (count + 1, max_ms.max(drift_ms), peak_ms, true)
}

fn apply_tick(drift_ms: i64, threshold_ms: i64) {
    // Single recorder thread writes; readers only load.
    let (count, max_ms, peak_ms, _) = record_tick(
        STALL_COUNT.load(Ordering::Relaxed),
        STALL_MAX_MS.load(Ordering::Relaxed),
        STALL_PEAK_MS.load(Ordering::Relaxed),
        drift_ms,
        threshold_ms,
    );
    STALL_COUNT.store(count, Ordering::Relaxed);
    STALL_MAX_MS.store(max_ms, Ordering::Relaxed);
    STALL_PEAK_MS.store(peak_ms, Ordering::Relaxed);
}

/// Start the drift recorder once per process (Go
/// `StartStallRecorder`, idempotent). Threshold 0 disables.
pub fn start_stall_recorder() {
    if RECORDER_STARTED.swap(1, Ordering::Relaxed) == 1 {
        return;
    }
    let threshold_ms =
        parse_stall_threshold_ms(std::env::var(ENV_STALL_THRESHOLD_MS).ok().as_deref());
    if threshold_ms == 0 {
        return;
    }
    std::thread::spawn(move || {
        let mut last = Instant::now();
        loop {
            std::thread::sleep(TICK);
            let now = Instant::now();
            let drift = now.duration_since(last).saturating_sub(TICK);
            last = now;
            apply_tick(
                i64::try_from(drift.as_millis()).unwrap_or(i64::MAX),
                threshold_ms,
            );
        }
    });
}

/// Go `StallSnapshot`: (count, maxMs).
#[must_use]
pub fn stall_snapshot() -> (u64, i64) {
    (
        STALL_COUNT.load(Ordering::Relaxed),
        STALL_MAX_MS.load(Ordering::Relaxed),
    )
}

/// Go `HealthBody`: `{"status":"ok","stall":{"count":N,"maxMs":M}}`.
#[must_use]
pub fn health_body() -> Value {
    let (count, max_ms) = stall_snapshot();
    json!({ "status": "ok", "stall": { "count": count, "maxMs": max_ms } })
}

/// Go `handlerutil.WriteCORSHeaders` for the health routes:
/// the dashboard's tunnel/Tailscale cards probe cross-origin,
/// so these headers are part of the contract.
pub const CORS_HEADERS: [(&str, &str); 3] = [
    ("Access-Control-Allow-Origin", "*"),
    ("Access-Control-Allow-Methods", "GET, OPTIONS"),
    ("Access-Control-Allow-Headers", "*"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_parse_matches_go() {
        assert_eq!(parse_stall_threshold_ms(None), 5000);
        assert_eq!(parse_stall_threshold_ms(Some("")), 5000);
        assert_eq!(parse_stall_threshold_ms(Some("0")), 0);
        assert_eq!(parse_stall_threshold_ms(Some(" 250 ")), 250);
        assert_eq!(parse_stall_threshold_ms(Some("-1")), 5000);
        assert_eq!(parse_stall_threshold_ms(Some("junk")), 5000);
    }

    #[test]
    fn record_tick_matches_go() {
        // No drift: nothing moves.
        assert_eq!(record_tick(2, 9000, 300, 0, 5000), (2, 9000, 300, false));
        assert_eq!(record_tick(2, 9000, 300, -5, 5000), (2, 9000, 300, false));
        // Under threshold: peak feeds, counters do not.
        assert_eq!(
            record_tick(2, 9000, 300, 4999, 5000),
            (2, 9000, 4999, false)
        );
        // At threshold: stall counted, max updated only if larger.
        assert_eq!(record_tick(2, 9000, 300, 5000, 5000), (3, 9000, 5000, true));
        assert_eq!(
            record_tick(2, 9000, 300, 12000, 5000),
            (3, 12000, 12000, true)
        );
    }

    #[test]
    fn health_body_shape() {
        let body = health_body();
        assert_eq!(body["status"], "ok");
        assert!(body["stall"]["count"].is_u64());
        assert!(body["stall"]["maxMs"].is_i64());
    }
}
