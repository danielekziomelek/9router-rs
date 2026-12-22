#!/usr/bin/env python3
"""Valid-shape input generator for dashboard-usage recording/fuzz.

Usage: fuzz-generator.py <seed> <count> > inputs.jsonl
Each line: {"fn": ..., "args": [stateJSON]}

State is synthetic activity events plus query parameters at
an injected now (2026-12-22T10:00:00Z unless varied). Event
offsets avoid window-boundary zones (the handler-backed
wrappers shift rows by whole days or the exact now-delta, so
an event within hours of a cutoff could land on different
sides in the recording and the replay). Handler-backed
wrappers require tzOffsetSec 0 (the recording process runs
TZ=UTC); the period wrapper varies the offset.
"""
import json
import os
import random
import sys

NOW = 1797933600000  # 2026-12-22T10:00:00Z
HOUR = 3600000
DAY = 86400000

FNS = [
    "UsagePeriodJSON",
    "UsageStatsJSON",
    "UsageChartJSON",
    "UsageDashboardJSON",
    "UsageDetailsJSON",
    "UsageDetailJSON",
    "UsageStreamJSON",
    "UsageEmptyJSON",
]

MODELS = [
    "big-pickle",
    "gpt-5-codex",
    "kilo-auto/free",
    "qwen3.8-max",
    "claude-sonnet-4.5",
    "deepseek-v4.1-flash-free",
    "qfmodel",
    "stepaudio-2",
    "85d2a64e-custom",
    "gemini-3-pro",
]
UPSTREAMS = ["zen", "zen", "kilo", "kilo", "llm7"]
KINDS = ["chat", "chat", "chat", "responses", "anthropic"]
# Offsets back from now, clear of the 24h/6d/7d/14d/30d
# boundary zones.
OFFSETS = [
    5 * 60000,
    30 * 60000,
    90 * 60000,
    5 * HOUR,
    8 * HOUR,
    1 * DAY + 14 * HOUR,
    2 * DAY,
    3 * DAY + 5 * HOUR,
    10 * DAY,
    40 * DAY,
]
PERIODS = [
    "today", "24h", "7d", "month", "30d", "60d", "all",
    "14d", "12h", "90d", "1d", "1h", "", "bogus", "0d", "-7d",
]
VIEWS = [None, "", "none", "model", "account", "apiKey", "endpoint",
         "model,endpoint", "bogus", "none,model", " model "]


def event(rng, idx, now=NOW, recent_error=False):
    offset = 2000 if recent_error else rng.choice(OFFSETS)
    # Distinct timestamps keep detail ids unique.
    ts = now - offset - 90000 - idx * 37000
    model = rng.choice(MODELS)
    status = "error" if recent_error or rng.random() < 0.25 else "ok"
    out = {
        "id": idx + 1,
        "timestamp": ts,
        "kind": rng.choice(KINDS),
        "model": model,
        "requestedModel": model if rng.random() < 0.8 else "combo/fast",
        "upstream": rng.choice(UPSTREAMS),
        "inputTokens": rng.choice([0, 10, 100, 500, 2000]),
        "outputTokens": rng.choice([0, 5, 50, 200, 800]),
        "durationMs": rng.choice([0, 30, 250, 1000, 5000, 20000]),
        "status": status,
    }
    cached = rng.choice([None, 0, 10, 100])
    if cached is not None:
        out["cachedTokens"] = cached
    if status == "error" and rng.random() < 0.7:
        out["statusCode"] = rng.choice([429, 500, 502, 404])
    return out


def events(rng, count=None, now=NOW, recent_error=False):
    if count is None:
        count = rng.choice([0, 1, 3, 6, 10, 14])
    out = [event(rng, i, now) for i in range(count)]
    if recent_error:
        out.append(event(rng, count, now, recent_error=True))
    return out


def base_state(rng, now=NOW):
    return {"events": events(rng, now=now), "nowMs": now, "tzOffsetSec": 0}


def make_case(rng, fn):
    if fn == "UsagePeriodJSON":
        now = rng.choice([
            NOW,
            NOW - 21 * DAY,          # 2026-12-01
            NOW + 9 * DAY,           # 2026-12-31
            1767225600000,           # 2026-01-01T00:00:00Z
        ])
        state = {
            "events": [],
            "period": rng.choice(PERIODS + ["TODAY", " 7d ", "7D", "24H", "+7d", "07d", "99999h", "99999d"]),
            "nowMs": now,
            "tzOffsetSec": rng.choice([0, 25200, -18000, 19800, 28800]),
        }
        views = rng.choice(VIEWS)
        if views is not None:
            state["views"] = views
        return state
    if fn == "UsageStatsJSON":
        state = base_state(rng)
        state["period"] = rng.choice(PERIODS)
        views = rng.choice(VIEWS)
        if views is not None:
            state["views"] = views
        return state
    if fn == "UsageChartJSON":
        state = base_state(rng)
        state["period"] = rng.choice(PERIODS + ["168h", "200h", "4000d"])
        return state
    if fn == "UsageDashboardJSON":
        if rng.random() < 0.3:
            # Enough same-model traffic to clear the node floors.
            evts = []
            for i in range(rng.choice([55, 65])):
                e = event(rng, i)
                e["model"] = "big-pickle"
                e["upstream"] = "zen"
                e["status"] = "ok"
                e["timestamp"] = NOW - (i + 1) * 60000
                evts.append(e)
            return {"events": evts, "nowMs": NOW, "tzOffsetSec": 0}
        return base_state(rng)
    if fn == "UsageDetailsJSON":
        state = base_state(rng)
        state["period"] = rng.choice(PERIODS)
        if rng.random() < 0.8:
            state["limit"] = rng.choice(["1", "2", "50", "100", "101", "0", "-1", "abc"])
        if rng.random() < 0.8:
            state["offset"] = rng.choice(["0", "1", "3", "100", "-1", "abc"])
        return state
    if fn == "UsageDetailJSON":
        state = base_state(rng)
        if state["events"] and rng.random() < 0.7:
            e = rng.choice(state["events"])
            state["id"] = "%d-%s" % (e["timestamp"], e["model"])
        else:
            state["id"] = rng.choice(["123-nope", "", "0-big-pickle"])
        return state
    if fn == "UsageStreamJSON":
        state = {
            "events": events(rng, recent_error=rng.random() < 0.4),
            "nowMs": NOW,
            "tzOffsetSec": 0,
        }
        flights = []
        for i in range(rng.choice([0, 1, 2, 4])):
            model = rng.choice(MODELS)
            flights.append({
                "id": i + 1,
                "timestamp": NOW - 5000,
                "client": "curl",
                "model": model,
                "requestedModel": model if rng.random() < 0.7 else "combo/fast",
                "upstream": rng.choice(UPSTREAMS),
            })
        state["inFlight"] = flights
        return state
    # UsageEmptyJSON
    state = {
        "events": [],
        "period": rng.choice(PERIODS + ["24h"]),
        "nowMs": NOW,
        "tzOffsetSec": rng.choice([0, 25200]),
        "connectionId": rng.choice(["opencode", "kilocode", "", "codex-1", "unknown"]),
    }
    if rng.random() < 0.5:
        state["since"] = rng.choice(["7d", "all", "", "bogus"])
    if rng.random() < 0.4:
        state["trendHours"] = rng.choice(["12", "24", "720", "9999", "0", "abc"])
    if rng.random() < 0.6:
        state["page"] = rng.choice(["1", "2", "0", "-1", "abc"])
    if rng.random() < 0.6:
        state["cacheLimit"] = rng.choice(["20", "5", "0", "-1", "abc"])
    return state


def hand_cases():
    seeded = [
        {"id": 1, "timestamp": NOW - 3 * DAY, "kind": "chat",
         "model": "kilo-auto/free", "requestedModel": "kilo-auto/free",
         "upstream": "kilo", "inputTokens": 100, "outputTokens": 50,
         "cachedTokens": 10, "durationMs": 1000, "status": "error",
         "statusCode": 429},
        {"id": 2, "timestamp": NOW - DAY, "kind": "chat",
         "model": "big-pickle", "requestedModel": "big-pickle",
         "upstream": "zen", "inputTokens": 100, "outputTokens": 50,
         "cachedTokens": 10, "durationMs": 1000, "status": "ok"},
        {"id": 3, "timestamp": NOW - 2 * HOUR, "kind": "chat",
         "model": "big-pickle", "requestedModel": "big-pickle",
         "upstream": "zen", "inputTokens": 100, "outputTokens": 50,
         "cachedTokens": 10, "durationMs": 1000, "status": "ok"},
        {"id": 4, "timestamp": NOW - HOUR, "kind": "responses",
         "model": "gpt-5-codex", "requestedModel": "gpt-5-codex",
         "upstream": "zen", "inputTokens": 100, "outputTokens": 50,
         "cachedTokens": 10, "durationMs": 1000, "status": "ok"},
        {"id": 5, "timestamp": NOW - 30 * 60000, "kind": "anthropic",
         "model": "kilo-auto/free", "requestedModel": "kilo-auto/free",
         "upstream": "kilo", "inputTokens": 100, "outputTokens": 50,
         "cachedTokens": 10, "durationMs": 1000, "status": "ok"},
        {"id": 6, "timestamp": NOW - 10 * 60000, "kind": "chat",
         "model": "big-pickle", "requestedModel": "big-pickle",
         "upstream": "zen", "inputTokens": 100, "outputTokens": 50,
         "cachedTokens": 10, "durationMs": 1000, "status": "error"},
    ]
    cases = []
    for fn in FNS:
        cases.append((fn, {"events": [], "nowMs": NOW, "tzOffsetSec": 0,
                           "period": "today", "connectionId": "opencode"}))
    cases += [
        ("UsageStatsJSON", {"events": seeded, "period": "today", "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageStatsJSON", {"events": seeded, "period": "7d", "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageStatsJSON", {"events": seeded, "period": "all", "views": "none", "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageChartJSON", {"events": seeded, "period": "7d", "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageChartJSON", {"events": seeded, "period": "today", "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageDashboardJSON", {"events": seeded, "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageDetailsJSON", {"events": seeded, "period": "", "limit": "2", "offset": "1", "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageDetailJSON", {"events": seeded, "id": "%d-kilo-auto/free" % (NOW - 30 * 60000), "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageStreamJSON", {"events": seeded, "inFlight": [], "nowMs": NOW, "tzOffsetSec": 0}),
        ("UsageEmptyJSON", {"events": [], "period": "24h", "connectionId": "kilocode", "nowMs": NOW, "tzOffsetSec": 0}),
    ]
    return cases


def main():
    seed = int(sys.argv[1]) if len(sys.argv) > 1 else int(
        os.environ.get("RUST_ANYTHING_SEED", "1"))
    count = int(sys.argv[2]) if len(sys.argv) > 2 else int(
        os.environ.get("RUST_ANYTHING_CASES", "100"))
    rng = random.Random(seed)
    cases = hand_cases() if seed == 1 else []
    # UsageEmptyJSON paces through the quota gate (250ms per
    # connection read), so it gets a smaller share.
    weights = [3, 4, 3, 2, 3, 2, 3, 1]
    while len(cases) < count:
        fn = rng.choices(FNS, weights=weights)[0]
        cases.append((fn, make_case(rng, fn)))
    for fn, state in cases[:count]:
        print(json.dumps({"fn": fn, "args": [json.dumps(state)]}))


if __name__ == "__main__":
    main()
