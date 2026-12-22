#!/usr/bin/env python3
"""Valid-shape fuzz inputs for translator sub-unit B: synthetic
anthropic bodies, chat chunk sequences, responses SSE frames and
tool declarations in the shapes the translators consume.
Seed from argv[1] or RUST_ANYTHING_SEED; count from argv[2] or
RUST_ANYTHING_CASES."""
import json
import os
import random
import sys

seed = int(sys.argv[1]) if len(sys.argv) > 1 else int(os.environ.get("RUST_ANYTHING_SEED", "20261222"))
count = int(sys.argv[2]) if len(sys.argv) > 2 else int(os.environ.get("RUST_ANYTHING_CASES", "60"))
rng = random.Random(seed)

TEXTS = ["hi", "", "multi\nline", "answer is 42", "think\n\nlast", "üñïçødé", "x" * 70, "a<b>&c", "it's"]
TOOL_NAMES = ["bash", "shell", "read", "read_file", "view", "edit", "apply_edit",
              "mcp__bansos__my_x2e_tool", "my.tool", "mystery", "exec", "cat"]
PARAMS = [
    {"type": "object", "properties": {"command": {"type": "string"}, "cwd": {"type": "string"},
     "timeoutMs": {"type": "number"}, "background": {"type": "boolean"}, "i": {"type": "string"}},
     "required": ["command", "i"]},
    {"type": "object", "properties": {"file_path": {"type": "string"}, "start_line": {"type": "number"},
     "max_lines": {"type": "number"}, "description": {"type": "string"}},
     "required": ["file_path", "description"]},
    {"type": "object", "properties": {"filename": {"type": "string"}}},
    {"type": "object", "properties": {"cmd": {"type": "array"}}},
    {"type": "object", "properties": {"path": {"type": "string"}}},
    {"type": "object", "properties": {}},
]


def J(x):
    return json.dumps(x, separators=(",", ":"))


def tools_body():
    tools = []
    for _ in range(rng.randint(0, 3)):
        name = rng.choice(TOOL_NAMES)
        params = rng.choice(PARAMS)
        shape = rng.random()
        if shape < 0.4:
            tools.append({"type": "function", "function": {"name": name, "parameters": params}})
        elif shape < 0.7:
            tools.append({"name": name, "parameters": params})
        else:
            tools.append({"name": name, "input_schema": params})
    return {"tools": tools} if tools or rng.random() < 0.5 else {}


def args_json():
    return rng.choice([
        J({"command": rng.choice(TEXTS) or "ls", "workdir": "/tmp", "timeout": rng.choice([0, 5, -1]),
           "background": rng.choice([True, False])}),
        J({"path": rng.choice(["a.txt", "a b.txt", "it's.txt", ""]), "offset": rng.choice([0, 1, 5]),
           "limit": rng.choice([0, 10, 2000])}),
        J({"filePath": "a.txt", "offset": 1}),
        J({"filename": "a.txt"}), "{}", "", "not json", J({"a": 1}),
    ])


def anthropic_body():
    def block():
        return rng.choice([
            {"type": "text", "text": rng.choice(TEXTS)},
            {"type": "thinking", "thinking": rng.choice(TEXTS)},
            {"type": "tool_use", "id": rng.choice(["tu_1", None]), "name": rng.choice(TOOL_NAMES),
             "input": {"command": "ls"}},
            {"type": "tool_result", "tool_use_id": "tu_1",
             "content": rng.choice(["ok", [{"type": "text", "text": "e"}], None]),
             "is_error": rng.choice([True, False])},
            {"type": "image", "source": rng.choice([
                {"type": "base64", "media_type": "image/png", "data": "AA=="},
                {"type": "url", "url": "https://e/i.png"}, {"type": "file"}])},
            5, None,
        ])

    messages = []
    for _ in range(rng.randint(0, 3)):
        role = rng.choice(["user", "assistant", "system", "developer", "tool", "weird"])
        content = rng.choice(TEXTS) if rng.random() < 0.5 else [block() for _ in range(rng.randint(0, 3))]
        messages.append({"role": role, "content": content})
    body = {"model": rng.choice(["m", "model-x", ""]), "max_tokens": rng.choice([100, 0, 1.5]),
            "messages": messages}
    if rng.random() < 0.4:
        body["system"] = rng.choice([rng.choice(TEXTS), [{"type": "text", "text": "sys"}]])
    if rng.random() < 0.3:
        body["stream"] = rng.choice([True, False])
    if rng.random() < 0.3:
        body["tools"] = [{"name": rng.choice(TOOL_NAMES), "input_schema": rng.choice(PARAMS)}]
    if rng.random() < 0.2:
        body["tool_choice"] = {"type": rng.choice(["auto", "any", "none", "tool", "bogus"]),
                               "name": rng.choice(TOOL_NAMES)}
    return body


def chat_chunk():
    delta = {}
    if rng.random() < 0.5:
        delta["content"] = rng.choice(TEXTS)
    if rng.random() < 0.3:
        delta[rng.choice(["reasoning", "reasoning_content"])] = rng.choice(TEXTS)
    if rng.random() < 0.4:
        calls = []
        for _ in range(rng.randint(1, 2)):
            tc = {"index": rng.choice([0, 1, 2]), "function": {
                "name": rng.choice(TOOL_NAMES), "arguments": args_json()}}
            if rng.random() < 0.6:
                tc["id"] = rng.choice(["call_1", "tu_9", ""])
            calls.append(tc)
        delta["tool_calls"] = calls
    chunk = {"id": rng.choice(["chatcmpl-xyz", "abc", ""]),
             "choices": [{"index": 0, "delta": delta,
                          "finish_reason": rng.choice([None, "stop", "tool_calls", "length"])}]}
    if rng.random() < 0.3:
        chunk["usage"] = {"prompt_tokens": rng.choice([0, 3, 1.9]),
                          "completion_tokens": rng.choice([0, 2])}
    return chunk


def ops():
    out = []
    if rng.random() < 0.3:
        out.append({"op": "start"})
    for _ in range(rng.randint(0, 4)):
        out.append({"op": "push", "chunk": chat_chunk()})
        if rng.random() < 0.15:
            out.append({"op": "probe"})
    out.append({"op": rng.choice(["finish", "finish", "fail"]),
                "message": rng.choice(["boom", "overloaded", "busy now", "capacity"])})
    if rng.random() < 0.2:
        out.append({"op": "finish"})
    return out


def responses_frames():
    frames = []
    for _ in range(rng.randint(0, 4)):
        kind = rng.random()
        if kind < 0.35:
            event = {"type": "response.output_text.delta", "delta": rng.choice(TEXTS)}
        elif kind < 0.55:
            event = {"type": "response.output_item.added", "output_index": rng.choice([0, 1]),
                     "item": {"type": "function_call", "call_id": "call_9",
                              "name": rng.choice(TOOL_NAMES), "arguments": rng.choice(["", "{}"])}}
        elif kind < 0.75:
            event = {"type": rng.choice(["response.function_call_arguments.delta",
                                         "response.function_call_arguments.done",
                                         "response.output_item.done"]),
                     "output_index": rng.choice([0, 1]), "delta": args_json(),
                     "arguments": args_json(), "item": {"arguments": args_json()}}
        elif kind < 0.9:
            event = {"type": rng.choice(["response.completed", "response.incomplete"]),
                     "response": {"usage": {"input_tokens": rng.choice([0, 3, 1.5]),
                                             "output_tokens": rng.choice([0, 2, 2.25])}}}
        else:
            event = {"type": rng.choice(["response.created", "response.in_progress", "ping"])}
        frames.append("event: %s\ndata: %s\n\n" % (event["type"], J(event)))
    if rng.random() < 0.3:
        frames.append("data: [DONE]\n\n")
    return frames


def chat_frames():
    frames = []
    for _ in range(rng.randint(0, 4)):
        chunk = chat_chunk()
        chunk["object"] = "chat.completion.chunk"
        chunk["created"] = 1700000000
        chunk["model"] = "m"
        frames.append("data: %s\n\n" % J(chunk))
    if rng.random() < 0.4:
        frames.append("data: [DONE]\n\n")
    return frames


def make_case():
    fn = rng.choice([
        "StreamParseAnthropicJSON", "StreamAnthropicMessageJSON", "StreamImageToOpenAiJSON",
        "StreamRestoreBridgedJSON", "StreamMcpJSON", "StreamSseHelpersJSON",
        "StreamFrameDataJSON", "StreamSseSplitJSON", "StreamCallerToolsJSON",
        "StreamAnthropicEncoderJSON", "StreamResponsesEncoderJSON",
        "StreamChatDecoderJSON", "StreamChatFilterJSON",
    ])
    if fn == "StreamParseAnthropicJSON":
        args = [J(anthropic_body())]
    elif fn == "StreamAnthropicMessageJSON":
        resp = {"id": rng.choice(["abc", None, 5]),
                "choices": [{"message": {"content": rng.choice(TEXTS),
                                         "reasoning": rng.choice(TEXTS),
                                         "tool_calls": [{"id": "c1", "function": {
                                             "name": rng.choice(TOOL_NAMES),
                                             "arguments": args_json()}}]},
                             "finish_reason": rng.choice(["stop", "length", "tool_calls"])}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 2}}
        args = [J(resp), "m"]
    elif fn == "StreamImageToOpenAiJSON":
        args = [J(rng.choice([
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}},
            {"type": "image", "source": {"type": "url", "url": "https://e/i.png"}},
            {"type": "text", "text": "x"}, None]))]
    elif fn == "StreamRestoreBridgedJSON":
        messages = [{"role": "assistant", "tool_calls": [
            {"id": "1", "function": {"name": rng.choice(TOOL_NAMES), "arguments": args_json()}}]}]
        args = [J(messages), J(tools_body())]
    elif fn == "StreamMcpJSON":
        args = [rng.choice(TOOL_NAMES + ["a b", "ü"]), rng.choice(
            ["mcp__bansos__bash", "mcp__bansos__my_x2e_tool", "other", "mcp__bansos__"])]
    elif fn == "StreamSseHelpersJSON":
        data = rng.choice([{"type": "x", "1": "a", "z": rng.choice(TEXTS)},
                           [1, "two"], "hello", 5, None])
        args = [J(data), rng.choice(["response.created", "ping", ""])]
    elif fn == "StreamFrameDataJSON":
        args = [J(rng.choice([["data: x\n\n"], ["event: e\ndata: a\ndata: b\n\n", "bare"],
                              [": c\ndata:  s\n\n", "event: only\n\n"]]))]
    elif fn == "StreamSseSplitJSON":
        whole = "".join(chat_frames())
        cuts = sorted(rng.randint(0, len(whole)) for _ in range(rng.randint(0, 3)))
        chunks, prev = [], 0
        for cut in cuts:
            chunks.append(whole[prev:cut])
            prev = cut
        chunks.append(whole[prev:])
        args = [J(chunks)]
    elif fn == "StreamCallerToolsJSON":
        args = [J(tools_body()), rng.choice(TOOL_NAMES), args_json()]
    elif fn in ("StreamAnthropicEncoderJSON", "StreamResponsesEncoderJSON"):
        args = [rng.choice(["m", ""]), J(tools_body()), J(ops())]
    elif fn == "StreamChatDecoderJSON":
        args = ["m", J(responses_frames()), rng.choice([True, False])]
    else:
        args = [J(tools_body()), J(chat_frames())]
    return {"fn": fn, "args": args}


for _ in range(count):
    print(json.dumps(make_case()))
