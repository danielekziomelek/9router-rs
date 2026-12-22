#!/usr/bin/env python3
"""Valid-shape fuzz inputs for the /v1/responses endpoint unit:
parsed responses turns (ParseResponsesTurn output shape, with
edge values in the fields the lowering reads), upstream SSE
frames for sseErrorMessage, and errBody messages. Seed from
argv[1] or RUST_ANYTHING_SEED; count from argv[2] or
RUST_ANYTHING_CASES."""
import json
import os
import random
import sys

seed = int(sys.argv[1]) if len(sys.argv) > 1 else int(os.environ.get("RUST_ANYTHING_SEED", "20261222"))
count = int(sys.argv[2]) if len(sys.argv) > 2 else int(os.environ.get("RUST_ANYTHING_CASES", "60"))
rng = random.Random(seed)

TEXTS = ["hi", "", "multi\nline", "answer is 42", "<env> & stuff", "üñïçødé", "x" * 40, None, 5, True]
ROLES = ["system", "developer", "user", "assistant", "tool", "weird", None, 5]
NUMS = [0, 1, 100, 0.5, -1, 8192, 1e10, 1e21, 1e-7, 1234567.5, "5", None, True]


def content():
    kind = rng.random()
    if kind < 0.45:
        return rng.choice(TEXTS)
    if kind < 0.55:
        return rng.choice([None, 5, True, {"type": "text", "text": "obj"}])
    parts = []
    for _ in range(rng.randint(0, 3)):
        parts.append(rng.choice([
            {"type": "text", "text": rng.choice(TEXTS)},
            {"type": "text", "text": rng.choice(TEXTS), "extra": rng.choice(NUMS)},
            {"type": "image", "url": rng.choice(["https://e/i.png", None, 5])},
            {"type": "input_image", "url": "https://e/j.png"},
            {"type": "image_url", "image_url": {"url": "https://e/k.png"}},
            {"type": "other", "url": rng.choice(TEXTS)},
            {"url": "no-type"},
            5, None, "raw", [],
        ]))
    return parts


def message():
    m = {"role": rng.choice(ROLES), "content": content()}
    if rng.random() < 0.25:
        m["toolCallId"] = rng.choice(["call_abc", None, 5])
    if rng.random() < 0.3:
        m["thinking"] = rng.choice(TEXTS)
    if rng.random() < 0.3:
        calls = []
        for _ in range(rng.randint(0, 2)):
            calls.append(rng.choice([
                {"id": rng.choice(["call_abc", "", None, 5]),
                 "name": rng.choice(["read", "shell", None, 5]),
                 "arguments": rng.choice(["{}", '{"a":1}', None, 5, {"a": 1}])},
                {}, None, 5,
            ]))
        m["toolCalls"] = calls
    if rng.random() < 0.1:
        m["thought"] = "t"
    return m


def parsed_turn():
    body = {"model": rng.choice(["m", "big-pickle", "", None, 5]),
            "messages": [rng.choice([message(), message(), None, 5])
                         for _ in range(rng.randint(0, 4))],
            "stream": rng.choice([True, False, True, "yes", None])}
    if rng.random() < 0.4:
        body["system"] = rng.choice(["sys", "", None, 5])
    if rng.random() < 0.4:
        tools = []
        for _ in range(rng.randint(0, 2)):
            tools.append(rng.choice([
                {"name": rng.choice(["read", None, 5]),
                 "description": rng.choice(["r", None, 5]),
                 "parameters": rng.choice([{"type": "object"}, None, {"a": rng.choice(NUMS)}])},
                {}, None, 5,
            ]))
        body["tools"] = tools
    if rng.random() < 0.4:
        body["maxTokens"] = rng.choice(NUMS)
    if rng.random() < 0.3:
        body["reasoningEffort"] = rng.choice(["low", "high", "", None, 5])
    if rng.random() < 0.15:
        body["messages"] = rng.choice([None, "hi", {}])
    return body


def any_value(depth=0):
    choices = ["text", "num", "bool", "null"]
    if depth < 2:
        choices += ["arr", "obj"]
    kind = rng.choice(choices)
    if kind == "text":
        return rng.choice(["boom", "a b", "", "<>&", "üñï"])
    if kind == "num":
        return rng.choice([0, 1, 429, 2.5, 100000, 1234567.5, 1e21, 0.00001, -0.0])
    if kind == "bool":
        return rng.choice([True, False])
    if kind == "null":
        return None
    if kind == "arr":
        return [any_value(depth + 1) for _ in range(rng.randint(0, 3))]
    return {rng.choice(["a", "b", "code", "z", "message", "detail"]): any_value(depth + 1)
            for _ in range(rng.randint(0, 3))}


def sse_frame():
    kind = rng.random()
    if kind < 0.35:
        return {"error": rng.choice([
            {"message": rng.choice(TEXTS)},
            {"message": "boom", "code": 429},
            any_value(),
        ])}
    if kind < 0.5:
        return {"choices": [{"delta": {"content": rng.choice(TEXTS)}}],
                **({"error": any_value()} if rng.random() < 0.3 else {})}
    if kind < 0.65:
        return {"type": "error", "message": rng.choice(TEXTS)}
    if kind < 0.8:
        return {"type": "response.failed",
                "response": rng.choice([
                    {"error": {"message": rng.choice(TEXTS)}},
                    {"error": any_value()}, {}, None])}
    return rng.choice([{}, {"type": "response.created"}, None, "str", 5, []])


def dump(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


rows = []
for _ in range(count):
    rows.append({"fn": "EndpointTurnToChatJSON",
                 "args": [dump(parsed_turn()), rng.random() < 0.5]})
    rows.append({"fn": "EndpointSSEErrorJSON", "args": [dump(sse_frame())]})
    rows.append({"fn": "EndpointErrBodyJSON",
                 "args": [rng.choice(["boom", "", "<b>&</b>", "üñï\nline", "x" * 80])]})

for row in rows:
    print(json.dumps(row, ensure_ascii=False))
