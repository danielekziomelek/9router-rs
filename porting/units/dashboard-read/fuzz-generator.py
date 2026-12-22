#!/usr/bin/env python3
"""Valid-shape input generator for dashboard-read recording/fuzz.

Usage: fuzz-generator.py <seed> <count> > inputs.jsonl
Each line: {"fn": ..., "args": [stateJSON]}
"""
import json
import os
import random
import sys

# 2026-12-22T10:00:00Z; activity states inject this as `now`
# (plus whole-hour shifts) in a fixed offset.
NOW = 1797933600000
HOUR = 3600000
DAY = 24 * HOUR
SOURCES = ["zen", "kilo", "llm7", "ovh", "local", "other"]


def security(rng):
    return {
        "mode": rng.choice(["normal", "strict", "other", ""]),
        "allowedUpstreams": rng.sample(["zen", "kilo", "llm7"], rng.randint(0, 3)),
        "allowCrossProviderFailover": rng.random() < 0.7,
        "unsafeAllowNonLoopbackBind": rng.random() < 0.2,
        "dlp": rng.choice(["redact", "block", "other"]),
    }


def plugin(rng):
    return {"enabled": rng.random() < 0.3,
            "level": rng.choice(["lite", "full", "ultra", "bogus", ""])}


def config(rng):
    combos = [{"name": rng.choice(["fast", "slow", "x-1"]),
               "models": rng.sample(["big-pickle", "kilo-auto/free", "a/x"],
                                    rng.randint(0, 3))}
              for _ in range(rng.randint(0, 2))]
    return {
        "port": rng.choice([17070, 20128, 8080, 0]),
        "bind": rng.choice(["127.0.0.1", "0.0.0.0", "localhost", "::1"]),
        "refreshIntervalMs": rng.choice([0, 60000, 1800000, 86400000]),
        "security": security(rng),
        "maxBodyBytes": rng.choice([0, -5, 1048576, 10485760, 268435456]),
        "localUpstreams": rng.choice([[], [{"name": "loc",
                                            "baseUrl": "http://127.0.0.1:11434",
                                            "apiKey": "local-secret"}]]),
        "kiloApiKey": rng.choice(["", "synthetic-kilo-key"]),
        "kiloModels": rng.choice([[], ["paid/model"]]),
        "retry": {"maxRetries": rng.randint(0, 10),
                  "maxTimeoutSeconds": rng.choice([0, 15, 300])},
        "combos": combos,
        "plugins": {k: plugin(rng) for k in
                    ["rtk", "caveman", "ponytail", "adhd", "antislop"]},
    }


def config_content(rng):
    return rng.choice([
        None,
        "{}",
        '{"port":20128,"bind":"127.0.0.1"}',
        '{"port":17070,"refreshIntervalMs":0,"maxBodyBytes":1048576}',
        '{"security":{"mode":"strict","allowedUpstreams":["zen"],"dlp":"block"}}',
        '{"security":{"mode":"bogus","dlp":"bogus"}}',
        '{"combos":[{"name":"fast","models":["big-pickle","kilo-auto/free"]}],'
        '"retry":{"maxRetries":5,"maxTimeoutSeconds":30},'
        '"kiloApiKey":"synthetic-kilo-key",'
        '"localUpstreams":[{"name":"loc","baseUrl":"http://127.0.0.1:9","apiKey":"local-secret"}]}',
        '{"plugins":{"rtk":{"enabled":true,"level":"lite"}}}',
        "not json",
        "[1,2,3]",
        "null",
        '{"port":"x"}',
        '{"unknownField":true,"port":9999}',
    ])


def model(rng, mid):
    return {
        "id": mid, "name": "M", "source": rng.choice(SOURCES),
        "reasoning": rng.random() < 0.5,
        "contextWindow": rng.choice([0, 128000, 200000]),
        "maxTokens": rng.choice([0, 8192, 16384]),
        "input": ["text"],
        "compat": {"supportsReasoningEffort": False,
                   "supportsDeveloperRole": True},
        "cost": {"input": 0, "output": 0},
        "paid": rng.random() < 0.2,
    }


def relay_content(rng):
    return rng.choice([
        None,
        "{}",
        '{"enabled":true,"url":"https://relay.example"}',
        '{"enabled":false,"url":"","relays":[]}',
        '{"enabled":true,"url":"https://a.example","relays":'
        '[{"url":"https://a.example","label":"main","addedAt":"2026-01-01T00:00:00Z"},'
        '{"url":"https://b.example"}]}',
        '{"enabled":"yes","url":"https://a.example","relays":"nope"}',
        '{"relays":[{"url":5,"label":"x"},null,{"label":"only"}]}',
        "not json",
        "[1]",
        '{"enabled":true,',
    ])


def health_state(rng):
    ids = rng.sample(["big-pickle", "kilo-auto/free", "a/x", "b", "c/y", "d/z"],
                     rng.randint(0, 6))
    return {
        "version": rng.choice(["0.1.0", "1.2.3", ""]),
        "uptimeSeconds": rng.choice([0, 5, 3600, 86400]),
        "port": rng.choice([20128, 17070, 8080]),
        "models": [model(rng, mid) for mid in ids],
        "upstreams": rng.sample(["zen", "kilo", "llm7", "ovh", "local"],
                                rng.randint(0, 5)),
        "security": security(rng),
        "relayContent": relay_content(rng),
        "ready": rng.random() < 0.5,
        "refreshing": rng.random() < 0.25,
    }


def activity_state(rng, with_flight):
    now = NOW + rng.choice([0, -9 * HOUR, 13 * HOUR, 2 * DAY])
    events = []
    for i in range(rng.randint(0, 12)):
        age = rng.choice([0, HOUR, 5 * HOUR, 23 * HOUR, 25 * HOUR,
                          6 * DAY, 8 * DAY, 29 * DAY, 31 * DAY,
                          59 * DAY, 61 * DAY, 90 * DAY])
        event = {
            "id": rng.choice([i + 1, i + 1, i + 1, 0, 1]),
            "timestamp": now - age - rng.choice([0, 60000, 1800000]),
            "kind": rng.choice(["chat", "responses", "anthropic"]),
            "model": rng.choice(["big-pickle", "kilo-auto/free", "a/x"]),
            "requestedModel": rng.choice(["big-pickle", "combo/fast",
                                          "kilo-auto/free"]),
            "upstream": rng.choice(["zen", "kilo", "unknown"]),
            "inputTokens": rng.choice([0, 10, 1000]),
            "outputTokens": rng.choice([0, 5, 500]),
            "durationMs": rng.choice([0, 100, 2500, 60000]),
            "status": rng.choice(["ok", "ok", "ok", "error", "bogus"]),
            "client": rng.choice(["curl", "omp", "gateway", ""]),
        }
        if rng.random() < 0.6:
            event["cachedTokens"] = rng.choice([0, 2, 100])
        if event["status"] == "error" and rng.random() < 0.8:
            event["statusCode"] = rng.choice([400, 429, 502])
        if rng.random() < 0.25:
            event["failoverFrom"] = "combo/fast"
        if rng.random() < 0.2:
            event["finishReason"] = rng.choice(["stop", "length"])
        events.append(event)
    flights = []
    if with_flight:
        for _ in range(rng.randint(0, 3)):
            flights.append({
                "id": 0,
                "timestamp": now - rng.choice([0, 30000, 119000, 121000, 300000]),
                "client": rng.choice(["curl", "omp"]),
                "model": rng.choice(["big-pickle", "kilo-auto/free"]),
                "requestedModel": "big-pickle",
                "upstream": rng.choice(["zen", "kilo"]),
            })
    return {
        "events": events,
        "inFlight": flights,
        "query": "",
        "now": now,
        "offsetSeconds": rng.choice([0, 7 * 3600, 8 * 3600, -5 * 3600,
                                     5 * 3600 + 1800, -3 * 3600 - 1800]),
    }


def state(rng, fn):
    if fn == "DashViewsJSON":
        return {"config": config(rng)}
    if fn == "DashConfigJSON":
        return {"savedContent": config_content(rng), "running": config(rng),
                "upstreams": rng.sample(["zen", "kilo", "llm7"], rng.randint(0, 3)),
                "portFlag": rng.random() < 0.5, "bindFlag": rng.random() < 0.5,
                "unsafe": rng.random() < 0.3, "canRestart": rng.random() < 0.5}
    if fn == "DashDoctorJSON":
        return {"version": rng.choice(["0.1.0", ""]), 
                "configContent": config_content(rng),
                "security": security(rng)}
    if fn == "DashRelayJSON":
        return {"content": relay_content(rng), "security": security(rng)}
    if fn in ("DashHealthJSON", "DashStatusJSON"):
        return health_state(rng)
    if fn == "DashLogsJSON":
        repeat = rng.choice([0, 0, 0, 0, 5, 300, 60000])
        content = rng.choice([
            None, "", "one\n", "one\ntwo\nthree\n", "no trailing",
            "a\r\nb\r\n", "\n\n\n", "héllo\nwörld\n", "x" * 500 + "\nend\n",
            "line",
        ])
        if repeat:
            content = rng.choice(["line", "log-entry", "x"])
        return {"content": content, "repeat": repeat,
                "query": rng.choice(["", "lines=1", "lines=2", "lines=0",
                                     "lines=-3", "lines=abc", "lines=99999",
                                     "lines=%32", "other=1&lines=3",
                                     "lines=3&lines=1"])}
    if fn == "DashUsageJSON":
        out = activity_state(rng, False)
        out["query"] = rng.choice(["", "window=all", "window=today",
                                   "window=7d", "window=30d", "window=60d",
                                   "window=bogus", "window=", "window=7D"])
        return out
    if fn == "DashEventsJSON":
        out = activity_state(rng, True)
        out["query"] = rng.choice(["", "limit=1", "limit=3", "limit=0",
                                   "limit=-1", "limit=abc", "limit=9999",
                                   "window=today", "window=7d&limit=2",
                                   "limit=%32&window=30d"])
        return out
    if fn == "DashAdminJSON":
        return {"peer": rng.choice([
            "127.0.0.1:5000", "127.5.0.9:80", "[::1]:5000", "192.168.1.9:5000",
            "10.0.0.5:80", "127.0.0.1", "localhost:5000", "::1",
            "[::ffff:127.0.0.1]:5000", "0.0.0.0:5000", "", "example.com:80",
            "256.0.0.1:80",
        ])}
    if fn == "DashHarnessJSON":
        return {"claimed": rng.choice(["", "my-client", "OMP", "bad claim!",
                                       "a" * 33, "x/y.z_1-2", "  spaced  "]),
                "userAgent": rng.choice([
                    "", "curl/8.0", "oh-my-pi/19.0", "omp/1.0", "pi/0.5",
                    "claude-code/2.0", "opencode/1.0", "aider/0.1",
                    "codex-cli", "goose/1", "cline", "roo-code", "continue",
                    "hermes", "jcode", "openclaw", "deepseek-tui", "dsh/1",
                    "9router/1", "litellm", "Mozilla/5.0", "anthropic-sdk",
                ])}
    # DashExtractUsageJSON
    return {"body": rng.choice([
        {"usage": {"prompt_tokens": 10, "completion_tokens": 3}},
        {"usage": {"input_tokens": 7, "output_tokens": 2,
                   "input_tokens_details": {"cached_tokens": 4}}},
        {"usage": {"prompt_tokens": 10}},
        {"usage": {"prompt_tokens": "10", "completion_tokens": 3}},
        {"usage": {"prompt_tokens": 10.9, "completion_tokens": 3.2,
                   "prompt_tokens_details": {"cached_tokens": 1},
                   "cache_read_input_tokens": 9}},
        {"usage": {"input_tokens": 5, "output_tokens": 5,
                   "cache_read_input_tokens": 3}},
        {"usage": None},
        {},
        [1, 2],
        "text",
        None,
        {"usage": {"prompt_tokens": 0, "completion_tokens": 0}},
    ])}


FNS = ["DashViewsJSON", "DashConfigJSON", "DashDoctorJSON", "DashRelayJSON",
       "DashHealthJSON", "DashStatusJSON", "DashLogsJSON", "DashUsageJSON",
       "DashEventsJSON", "DashAdminJSON", "DashHarnessJSON",
       "DashExtractUsageJSON"]


def main():
    seed = int(sys.argv[1]) if len(sys.argv) > 1 else int(os.environ.get("RUST_ANYTHING_SEED", "1"))
    count = int(sys.argv[2]) if len(sys.argv) > 2 else int(os.environ.get("RUST_ANYTHING_CASES", "100")) * 10
    rng = random.Random(seed)
    for i in range(count):
        fn = FNS[i % len(FNS)]
        print(json.dumps({"fn": fn, "args": [json.dumps(state(rng, fn))]}))


if __name__ == "__main__":
    main()
