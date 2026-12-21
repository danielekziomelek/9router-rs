#!/usr/bin/env python3
"""rust-anything fuzz generator for the ordered unit.

The built-in generator draws plain strings for the JSON-text
parameters, which mostly record as invalid JSON. This generator draws
valid synthetic bodies instead: priority and unknown keys scrambled,
fingerprint tool/message shapes, number literals, `<env>` strings,
unicode and escapes. Synthetic only — no real keys or traffic.

Usage: rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
"""

import json
import os
import random

SEED = int(os.environ.get("RUST_ANYTHING_SEED", "1"))
CASES = int(os.environ.get("RUST_ANYTHING_CASES", "200"))
rng = random.Random(SEED)

PRIORITY_KEYS = [
    "model", "messages", "input", "instructions", "tools", "tool_choice",
    "stream", "store", "max_tokens", "max_completion_tokens",
    "max_output_tokens", "temperature", "top_p", "reasoning_effort",
    "reasoning", "type", "function", "name", "description", "parameters",
    "input_schema", "properties", "required", "role", "content",
    "tool_calls", "tool_call_id", "id", "path", "offset", "limit",
    "command", "workdir", "timeout", "background",
]
UNKNOWN_KEYS = ["alpha", "zeta", "é", "😀", "", "Model", "<k>&", "a.b", "10", "2"]
STRINGS = [
    "m", "read", "function", "user", "assistant", "system", "<env>\n</env>",
    "a&b<c>d", "é😀", "quote\"back\\slash", "line1\nline2\ttab",
    "  ", "call_1", "/tmp/x.go", "ls -la", "", "straße",
]
NUMBERS = [
    "0", "-0", "1", "-123", "8192", "0.7", "1e2", "1E+2", "0.10",
    "1e999", "5e-324", "0.30000000000000004", "-0.0",
    "123456789012345678901234567890", "1.5e-7",
]


class Raw:
    """A raw JSON token emitted verbatim (number literals)."""

    def __init__(self, text):
        self.text = text


def dump(value):
    if isinstance(value, Raw):
        return value.text
    if isinstance(value, dict):
        inner = ",".join(
            json.dumps(k, ensure_ascii=False) + ":" + dump(v)
            for k, v in value.items()
        )
        return "{" + inner + "}"
    if isinstance(value, list):
        return "[" + ",".join(dump(v) for v in value) + "]"
    return json.dumps(value, ensure_ascii=False)


def rand_value(depth=0):
    choices = ["str", "num", "bool", "null"]
    if depth < 4:
        choices += ["obj", "arr", "obj", "arr"]
    kind = rng.choice(choices)
    if kind == "str":
        return rng.choice(STRINGS)
    if kind == "num":
        return Raw(rng.choice(NUMBERS))
    if kind == "bool":
        return rng.choice([True, False])
    if kind == "null":
        return None
    if kind == "arr":
        return [rand_value(depth + 1) for _ in range(rng.randrange(0, 4))]
    keys = rng.sample(PRIORITY_KEYS, rng.randrange(0, 5)) + rng.sample(
        UNKNOWN_KEYS, rng.randrange(0, 3)
    )
    rng.shuffle(keys)
    return {k: rand_value(depth + 1) for k in keys}


def rand_body():
    if rng.random() < 0.3:
        # Fingerprint-ish chat body, keys scrambled.
        body = {
            "stream": True,
            "tools": [{
                "function": {
                    "parameters": {
                        "required": ["filePath"],
                        "properties": {"filePath": {"type": "string"}},
                        "type": "object",
                    },
                    "description": rng.choice(STRINGS),
                    "name": "read",
                },
                "type": "function",
            }],
            "messages": [{
                "content": rng.choice(STRINGS),
                "role": rng.choice(["system", "user", "assistant", "tool"]),
            }],
            "model": "m",
            "temperature": Raw(rng.choice(NUMBERS)),
            "stream_options": {"include_usage": True},
            "max_output_tokens": Raw(rng.choice(NUMBERS)),
            "store": False,
        }
        keys = list(body)
        rng.shuffle(keys)
        return {k: body[k] for k in keys}
    keys = rng.sample(PRIORITY_KEYS, rng.randrange(0, 8)) + rng.sample(
        UNKNOWN_KEYS, rng.randrange(0, 3)
    )
    rng.shuffle(keys)
    return {k: rand_value(1) for k in keys}


def rand_order():
    pool = PRIORITY_KEYS + UNKNOWN_KEYS + ["stream_options", "absent"]
    order = [rng.choice(pool) for _ in range(rng.randrange(0, 7))]
    return order


def emit(fn, *args):
    print(json.dumps({"fn": fn, "args": list(args)}, ensure_ascii=False))


for _ in range(CASES):
    body = dump(rand_body())
    if rng.random() < 0.05:
        body = body[:-1] + ',"lone":"\\ud800"}' if body != "{}" else '{"lone":"\\ud800"}'
    emit("OrderedMarshalJSON", body, rand_order())
    emit("OrderedMarshalValueJSON", dump(rand_value()))
    emit(
        "OrderedBodyKeyOrder",
        [rng.choice(PRIORITY_KEYS + ["stream_options"]) for _ in range(rng.randrange(0, 6))],
        rng.choice([True, False]),
    )
    emit(
        "OrderedMarshalFloat64",
        rng.choice([
            0.0, -0.0, 0.7, 8192.0, 1e21, 1e-7, 5e-324,
            rng.uniform(-1e6, 1e6),
            rng.uniform(-1, 1) * 10 ** rng.randrange(-10, 25),
            {"$num": rng.choice(["NaN", "Infinity", "-Infinity", "-0"])},
        ]),
    )
    emit(
        "OrderedMarshalInt64",
        rng.choice([0, 1, -1, 2**63 - 1, -(2**63), rng.randrange(-(2**62), 2**62)]),
    )
    emit(
        "OrderedMarshalStringSlice",
        [rng.choice(STRINGS) for _ in range(rng.randrange(0, 5))],
    )
    emit(
        "OrderedMarshalStringMap",
        {rng.choice(UNKNOWN_KEYS + PRIORITY_KEYS): rng.choice(STRINGS)
         for _ in range(rng.randrange(0, 5))},
    )
