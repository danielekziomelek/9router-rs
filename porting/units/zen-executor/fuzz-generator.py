#!/usr/bin/env python3
"""rust-anything fuzz generator for the zen-executor unit.

Synthetic bodies/statuses only.
Usage: rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
"""

import json
import os
import random

SEED = int(os.environ.get("RUST_ANYTHING_SEED", "1"))
CASES = int(os.environ.get("RUST_ANYTHING_CASES", "200"))
rng = random.Random(SEED)


def emit(fn, *args):
    print(json.dumps({"fn": fn, "args": list(args)}, ensure_ascii=False))


def dump(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


for _ in range(CASES):
    body = {"model": "m", "messages": [{"role": "user", "content": "hi"}]}
    if rng.random() < 0.7:
        body[rng.choice(["max_tokens", "max_completion_tokens"])] = rng.choice(
            [100, 8192, 100000, 0, -1])
    emit("ZenClampJSON", dump(body), rng.choice([0, 8192, 100000]), rng.random() < 0.5)
    emit("ZenAttemptPlanJSON", dump(body), "big-pickle",
         rng.choice(["chat", "responses"]), rng.choice([0, 8192]), rng.random() < 0.5,
         rng.choice(["", "ses_1"]))
    emit("ZenRetryAfterJSON", rng.choice(["", "60", "1.5", "abc"]),
         rng.choice(["", "2500"]), rng.choice(["", "retry after 30s", "Retry in 2 minutes"]))
    emit("ZenClientErrorJSON", rng.choice([200, 400, 401, 403, 404, 429, 500, 502]),
         rng.choice(["", "security_policy_error", "authentication_error"]),
         rng.choice(["boom", "unknown model: x"]), rng.choice([0, 3000, 1800000]))
    listing = dump({"data": [{"id": "big-pickle", "type": "chat"},
                             {"id": "paid", "type": "chat"}]})
    index = dump({"opencode": {"models": {
        "big-pickle": {"cost": {"input": 0, "output": 0}},
        "paid": {"cost": {"input": 1, "output": 2}}}}})
    emit("ZenCatalogFetchJSON", rng.choice([200, 500]), listing,
         rng.choice([200, 500]), rng.choice([index, "not json", "{}"]))
