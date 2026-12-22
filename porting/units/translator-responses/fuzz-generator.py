#!/usr/bin/env python3
"""Valid-shape fuzz inputs for translator sub-unit A: synthetic
chat/responses bodies in the shapes the translators consume.
Seed from argv[1] or RUST_ANYTHING_SEED; count from argv[2] or
RUST_ANYTHING_CASES."""
import json
import os
import random
import sys

seed = int(sys.argv[1]) if len(sys.argv) > 1 else int(os.environ.get("RUST_ANYTHING_SEED", "20261222"))
count = int(sys.argv[2]) if len(sys.argv) > 2 else int(os.environ.get("RUST_ANYTHING_CASES", "60"))
rng = random.Random(seed)

TEXTS = ["hi", "", "multi\nline", "answer is 42", "think\n\nlast", "üñïçødé", "x" * 40, None, 5, True]
ROLES = ["system", "developer", "user", "assistant", "tool", "weird", None, 5]
NUMS = [0, 1, 100, 0.5, -1, 1e10, "5", None, True]


def content():
    kind = rng.random()
    if kind < 0.5:
        return rng.choice(TEXTS)
    parts = []
    for _ in range(rng.randint(0, 3)):
        parts.append(rng.choice([
            {"type": "text", "text": rng.choice(TEXTS)},
            {"type": "input_text", "text": rng.choice(TEXTS)},
            {"type": "output_text", "text": rng.choice(TEXTS)},
            {"type": "image_url", "image_url": rng.choice(["https://e/i.png", {"url": "https://e/j.png"}, {"url": 5}, None])},
            {"type": "input_image", "image_url": rng.choice(["https://e/i.png", {"url": "https://e/j.png"}])},
            {"type": "file", "file": {"file_id": "f1", "filename": "a.txt"}},
            {"type": "input_file", "file_data": "AA=="},
            {"type": "other", "text": rng.choice(TEXTS)},
            5, None, "raw",
        ]))
    return parts


def tool_call():
    tc = {"type": "function", "function": {"name": rng.choice(["read", "shell", None, 5]),
                                           "arguments": rng.choice(["{}", '{"a":1}', None, 5])}}
    if rng.random() < 0.7:
        tc["id"] = rng.choice(["call_abc", "", None, 5])
    return tc


def message():
    m = {"role": rng.choice(ROLES), "content": content()}
    if rng.random() < 0.3:
        m["tool_calls"] = [tool_call() for _ in range(rng.randint(0, 2))]
    if rng.random() < 0.2:
        m["tool_call_id"] = rng.choice(["call_abc", None, 5])
    if rng.random() < 0.2:
        m["thought"] = "t"
    return m


def chat_body():
    body = {"model": rng.choice(["m", "", None, 5]),
            "messages": [message() for _ in range(rng.randint(0, 4))]}
    for key in ["max_tokens", "max_completion_tokens", "temperature", "top_p"]:
        if rng.random() < 0.3:
            body[key] = rng.choice(NUMS)
    if rng.random() < 0.3:
        body["stream"] = rng.choice([True, False, "yes"])
    if rng.random() < 0.3:
        body["prompt_cache_key"] = rng.choice(["ses_1", "", None, 5])
    if rng.random() < 0.3:
        body["tools"] = [rng.choice([
            {"type": "function", "function": {"name": "read", "description": "r", "parameters": {"type": "object"}}},
            {"name": "bare"}, {"type": "function"}, 5, None,
        ]) for _ in range(rng.randint(0, 2))]
    if rng.random() < 0.3:
        body["tool_choice"] = rng.choice(["auto", {"type": "function", "function": {"name": "read"}},
                                          {"type": "function", "name": "bare"}, None, 5])
    for key in ["preserve_thinking", "enable_thinking", "chat_template_kwargs"]:
        if rng.random() < 0.15:
            body[key] = True
    return body


def resp_body():
    output = []
    for _ in range(rng.randint(0, 3)):
        output.append(rng.choice([
            {"type": "message", "content": content()},
            {"type": "function_call", "call_id": rng.choice(["call_abc", None]),
             "name": rng.choice(["read", None]), "arguments": rng.choice(["{}", None, 5])},
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": "t"}]},
            {"type": "other"}, 5, None,
        ]))
    body = {"output": output, "status": rng.choice(["completed", "incomplete", None])}
    if rng.random() < 0.7:
        body["usage"] = {"input_tokens": rng.choice(NUMS), "output_tokens": rng.choice(NUMS)}
        if rng.random() < 0.4:
            body["usage"]["input_tokens_details"] = {"cached_tokens": rng.choice(NUMS)}
        if rng.random() < 0.3:
            body["usage"]["total_tokens"] = rng.choice(NUMS)
    if rng.random() < 0.5:
        body["id"] = rng.choice(["resp_1", None, 5])
    if rng.random() < 0.5:
        body["created_at"] = rng.choice([123, None, "now"])
    return body


def chat_json():
    message = {"role": "assistant", "content": rng.choice(TEXTS)}
    if rng.random() < 0.4:
        message["tool_calls"] = [tool_call() for _ in range(rng.randint(0, 2))]
    if rng.random() < 0.4:
        message["reasoning"] = rng.choice(TEXTS)
    if rng.random() < 0.3:
        message["reasoning_details"] = [{"text": rng.choice(TEXTS)} for _ in range(rng.randint(0, 2))]
    body = {"choices": [{"message": message, "finish_reason": rng.choice(["stop", "length", None])}]}
    if rng.random() < 0.7:
        body["usage"] = {"prompt_tokens": rng.choice(NUMS), "completion_tokens": rng.choice(NUMS)}
    return body


def resp_turn():
    items = []
    for _ in range(rng.randint(0, 4)):
        items.append(rng.choice([
            {"role": rng.choice(ROLES), "content": content()},
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": rng.choice(TEXTS)}]},
            {"type": "function_call", "call_id": rng.choice(["call_abc", None]),
             "name": rng.choice(["read", None]), "arguments": rng.choice(["{}", {"a": 1}, None])},
            {"type": "function_call_output", "call_id": "call_abc",
             "output": rng.choice(["out", {"a": 1}, None, 5])},
            {"type": "web_search_call"},
            {"content": "no role"},
        ]))
    body = {"model": rng.choice(["m", "m", ""]), "input": rng.choice([items, "hello", items])}
    if rng.random() < 0.4:
        body["instructions"] = rng.choice(["sys", "", [{"type": "text", "text": "p"}], None])
    if rng.random() < 0.3:
        body["tools"] = [{"type": "function", "name": "read", "parameters": {}},
                         {"type": "web_search"}]
    if rng.random() < 0.3:
        body["reasoning"] = {"effort": rng.choice(["low", "high", "bogus", None])}
    if rng.random() < 0.3:
        body["max_output_tokens"] = rng.choice(NUMS)
    if rng.random() < 0.3:
        body["stream"] = rng.choice([True, False])
    return body


def dump(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


rows = []
for _ in range(count):
    body = dump(chat_body())
    rows.append({"fn": "RespChatToResponsesJSON", "args": [body, "m1"]})
    rows.append({"fn": "RespSanitizeChatJSON", "args": [body, rng.random() < 0.5]})
    rows.append({"fn": "RespParseChatTurnJSON", "args": [body]})
    resp = dump(resp_body())
    rows.append({"fn": "RespResponsesToChatJSON", "args": [resp, "m1"]})
    rows.append({"fn": "RespToChatResponseJSON", "args": [resp, "m1"]})
    rows.append({"fn": "RespRenderResponseJSON", "args": [dump(chat_json()), "m1"]})
    rows.append({"fn": "RespExtractReasoningJSON",
                 "args": [dump({"reasoning": rng.choice(TEXTS),
                                "reasoning_details": [{"text": rng.choice(TEXTS)}]})]})
    rows.append({"fn": "RespParseResponsesTurnJSON", "args": [dump(resp_turn())]})

for row in rows:
    print(json.dumps(row, ensure_ascii=False))
