#!/usr/bin/env python3
"""Valid-shape input generator for combo-failover recording/fuzz.

Usage: fuzz-generator.py <seed> <count> > inputs.jsonl
Each line: {"fn": ..., "args": [stateJSON]}
"""
import json
import os
import random
import sys

SOURCES = ["zen", "kilo", "llm7", "ovh", "local", "other"]
MSGS = [
    "rate limited", "retry after 30s", "retry in 2 minutes",
    "model does not support tools", "doesn't support tool use",
    "not support function calling", "support tool use required",
    "does not support vision", "image input is not supported",
    "not supports images", "upstream exploded", "", "free usage limit",
    "DOES NOT SUPPORT TOOL CALLS", "model does not support multimodal input",
]


def model(rng, mid=None):
    m = {
        "id": mid or rng.choice(["a/x", "b", "c/y", "big-pickle", "kilo-auto/free", "d/z"]),
        "name": "M",
        "source": rng.choice(SOURCES),
        "reasoning": rng.random() < 0.5,
        "contextWindow": rng.choice([0, 100, 900, 1000, 1100, 2000, 128000, 200000]),
        "maxTokens": rng.choice([0, 100, 1000, 8192, 16384]),
        "input": rng.choice([[], ["text"], ["text", "image"], ["image"]]),
        "compat": {
            "supportsReasoningEffort": rng.random() < 0.5,
            "supportsDeveloperRole": rng.random() < 0.5,
        },
        "cost": {"input": 0, "output": 0},
        "paid": rng.random() < 0.25,
    }
    if rng.random() < 0.6:
        m["supportsTools"] = rng.random() < 0.5
    return m


def security(rng):
    return {
        "mode": rng.choice(["normal", "strict", "other", ""]),
        "allowedUpstreams": rng.sample(["zen", "kilo", "llm7"], rng.randint(0, 3)),
        "allowCrossProviderFailover": rng.random() < 0.7,
        "unsafeAllowNonLoopbackBind": False,
        "dlp": "redact",
    }


def state(rng, fn):
    if fn == "FailFindComboJSON":
        catalog = [model(rng, mid) for mid in rng.sample(
            ["a/x", "b", "c/y", "big-pickle", "kilo-auto/free"], rng.randint(0, 5))]
        combos = [{"name": rng.choice(["fast", "Fast", "slow", "x"]),
                   "models": rng.sample(["a/x", "x", "b", "nope", "big-pickle", "y"],
                                        rng.randint(0, 4))}
                  for _ in range(rng.randint(0, 3))]
        return {"combos": combos,
                "requested": rng.choice(["combo/fast", "combo/FAST", "fast", "b",
                                         "big-pickle", "nope", "combo/nope", "x"]),
                "catalog": catalog}
    if fn == "FailSelectJSON":
        catalog = [model(rng) for _ in range(rng.randint(0, 6))]
        ids = [m["id"] for m in catalog]
        return {"current": model(rng), "catalog": catalog,
                "tried": rng.sample(ids, rng.randint(0, len(ids))) if ids else [],
                "cooling": rng.sample(ids, rng.randint(0, len(ids))) if ids else [],
                "security": security(rng), "allowed": rng.random() < 0.8,
                "queue": [model(rng) for _ in range(rng.randint(0, 3))]}
    if fn == "FailRetryJSON":
        return {"allowed": rng.random() < 0.8,
                "status": rng.choice([200, 400, 401, 429, 500, 502, 503]),
                "xShouldRetry": rng.choice(["", "true", "false", "FALSE"]),
                "retryAfter": rng.choice(["", "1", "30", "0", "-5", "abc", "1.5"]),
                "retryAfterMs": rng.choice(["", "250", "0", "-1", "abc", "1500.9"]),
                "retry": rng.randint(0, 5), "waitedMs": rng.choice([0, 1000, 7000, 14000]),
                "maxTimeoutSeconds": rng.choice([0, 1, 15, 300])}
    if fn == "FailTransientJSON":
        return {"status": rng.choice([200, 400, 401, 403, 404, 422, 429, 500, 502]),
                "code": rng.choice(["", "unavailable_model", "PAID_MODEL_AUTH_REQUIRED", "x"]),
                "msg": rng.choice(MSGS), "needsTools": rng.random() < 0.5,
                "needsVision": rng.random() < 0.5,
                "retryAfter": rng.choice(["", "2", "90", "abc"]),
                "retryAfterMs": rng.choice(["", "500", "0"])}
    if fn == "FailCapabilityJSON":
        tools = rng.choice([None, [], [{"type": "function", "function": {"name": "read"}}],
                            [{"name": "shell"}], [{"function": {"name": 5}}, {"name": "x"}],
                            [{"function": "nope", "name": "y"}], ["junk", {"name": ""}]])
        content = rng.choice(["hi", [{"type": "text", "text": "hi"}],
                              [{"type": "image_url", "image_url": {"url": "u"}}],
                              [{"type": "input_image"}], [{"type": "image"}],
                              [{"type": "audio"}]])
        body = {"messages": [{"role": "user", "content": content}]}
        if tools is not None:
            body["tools"] = tools
        return {"body": body, "model": model(rng)}
    if fn == "FailCooldownJSON":
        return {"ops": [{"op": rng.choice(["rate", "refused", "check"]),
                         "id": rng.choice(["a", "b"]),
                         "ms": rng.choice([-5, 0, 10, 999, 1000, 60000, 900000, 9999999])}
                        for _ in range(rng.randint(1, 4))]}
    if fn == "FailEnvelopeJSON":
        body = rng.choice(['{"error":{"message":"boom"}}', '{"error":"x"}', '{"error":null}',
                           '{"error":{"message":"m"},"choices":[]}', '{"choices":[]}',
                           '{"error":{}}', 'not json', '{"error":{"message":5}}', '[]'])
        return {"body": body, "contentType": rng.choice(
            ["application/json", "text/event-stream", "application/json; charset=utf-8", ""])}
    if fn == "FailPeekJSON":
        frame = rng.choice([
            'data: {"error":{"message":"stream boom"}}\n\n',
            'data: {"choices":[{"delta":{"content":"hi"}}]}\n\n',
            'data: {"type":"response.failed","response":{"error":{"message":"rf"}}}\n\n',
            'data: {"type":"message_start"}\n\n',
            'data: [DONE]\n\n', ': ping\n\ndata: {"error":"e"}\n\n',
            'data: notjson\n\n', 'event: error\ndata: {"type":"error","message":"ev"}\n\n',
            '', 'data: {"id":"1"}\n\ndata: {"error":{"message":"late"}}\n\n',
        ])
        return {"body": frame, "contentType": rng.choice(
            ["text/event-stream", "application/json", ""])}
    if fn == "FailAllowedJSON":
        return {"header": rng.choice(["", "1", "0", "true"]),
                "security": security(rng),
                "upstream": rng.choice(["zen", "kilo", "llm7", ""])}
    return {"queueLen": rng.randint(0, 6)}


FNS = ["FailFindComboJSON", "FailSelectJSON", "FailRetryJSON", "FailTransientJSON",
       "FailCapabilityJSON", "FailCooldownJSON", "FailEnvelopeJSON", "FailPeekJSON",
       "FailAllowedJSON", "FailMaxAttemptsJSON"]


def main():
    seed = int(sys.argv[1]) if len(sys.argv) > 1 else int(os.environ.get("RUST_ANYTHING_SEED", "1"))
    count = int(sys.argv[2]) if len(sys.argv) > 2 else int(os.environ.get("RUST_ANYTHING_CASES", "100")) * 10
    rng = random.Random(seed)
    for i in range(count):
        fn = FNS[i % len(FNS)]
        print(json.dumps({"fn": fn, "args": [json.dumps(state(rng, fn))]}))


if __name__ == "__main__":
    main()
