#!/usr/bin/env python3
"""rust-anything fuzz generator for the zen-transform unit.

Draws valid synthetic chat/responses bodies with mixed tool
vocabularies, history calls and tool_choice. Synthetic only.

Usage: rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
"""

import json
import os
import random

SEED = int(os.environ.get("RUST_ANYTHING_SEED", "1"))
CASES = int(os.environ.get("RUST_ANYTHING_CASES", "200"))
rng = random.Random(SEED)

NAMES = ["read", "shell", "edit", "bash", "custom_tool", "read_file", "grep", "apply_edit", "mcp__x"]
PROP_KEYS = ["path", "file_path", "filePath", "command", "cwd", "x"]


def tool(name):
    props = {k: {"type": "string"} for k in rng.sample(PROP_KEYS, rng.randrange(0, 3))}
    fn = {"name": name, "parameters": {"type": "object", "properties": props}}
    if rng.random() < 0.5:
        return {"type": "function", "function": fn}
    return {"type": "function", **fn}


def body():
    messages = []
    if rng.random() < 0.6:
        messages.append({"role": "system", "content": rng.choice(["sys", "sys </env>", [{"type": "text", "text": "sys"}]])})
    messages.append({"role": "user", "content": "hi"})
    if rng.random() < 0.6:
        calls = []
        for i in range(rng.randrange(1, 4)):
            calls.append({
                "id": str(i), "type": "function",
                "function": {"name": rng.choice(NAMES),
                             "arguments": json.dumps({rng.choice(PROP_KEYS): "v"})},
            })
        messages.append({"role": "assistant", "tool_calls": calls})
    b = {"model": "m", "messages": messages,
         "tools": [tool(n) for n in rng.sample(NAMES, rng.randrange(0, 5))]}
    if rng.random() < 0.4:
        b["tool_choice"] = {"type": "function", "function": {"name": rng.choice(NAMES)}}
    if rng.random() < 0.3:
        b["input"] = [{"type": "reasoning", "encrypted_content": "x"},
                      {"type": "message", "role": "user", "content": "hi"}]
        b["max_tokens"] = rng.choice([100, 8192])
    return b


def emit(fn, *args):
    print(json.dumps({"fn": fn, "args": list(args)}, ensure_ascii=False))


def dump(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


for _ in range(CASES):
    b = dump(body())
    emit("ZenTransformJSON", b, rng.choice(["chat", "responses"]))
    emit("ZenRetryShapeJSON", b, rng.choice(["chat", "responses"]))
    emit("ZenMcpAliasJSON", rng.choice(NAMES + ["a b", "tool.name"]))
    msgs = dump([{"role": "assistant", "tool_calls": [
        {"id": "1", "type": "function",
         "function": {"name": rng.choice(NAMES), "arguments": dump({rng.choice(PROP_KEYS): "v"})}}]}])
    emit("ZenRestoreBridgedCallsJSON", msgs, dump([tool(n) for n in rng.sample(NAMES, 3)]))
