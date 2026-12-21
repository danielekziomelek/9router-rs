#!/usr/bin/env python3
"""rust-anything fuzz generator for the zen-catalog unit.

The built-in generator draws plain strings for the JSON-text
parameters, which mostly record as invalid JSON. This generator draws
valid synthetic catalogs instead: listing entries (free/paid/
deprecated/embedding, seed and unknown ids, price shapes), models.dev
index entries, and merged-model shapes. Synthetic only.

Usage: rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
"""

import json
import os
import random

SEED = int(os.environ.get("RUST_ANYTHING_SEED", "1"))
CASES = int(os.environ.get("RUST_ANYTHING_CASES", "200"))
rng = random.Random(SEED)

IDS = [
    "big-pickle", "deepseek-v4.1-flash-free", "iceman-free", "beam-free",
    "fresh-free", "paid-model", "old-free", "x", "muse-spark-free",
]
MODALITIES = ["text", "image", "image/png", "application/pdf", "audio", 5, None]


def maybe(value, p=0.7):
    return value if rng.random() < p else None


def rand_entry():
    entry = {"id": rng.choice(IDS)}
    if rng.random() < 0.8:
        entry["type"] = rng.choice(["chat", "chat", "embedding", None])
    if rng.random() < 0.7:
        entry["cost"] = {"text": {
            "input": {"price": rng.choice([0, 0, 1, "0", None])},
            "output": {"price": rng.choice([0, 2, None])},
        }}
    if rng.random() < 0.5:
        entry["name"] = rng.choice(["Fresh", "", 5, None])
    if rng.random() < 0.5:
        entry["limit"] = {
            "context": rng.choice([123, 200000, "200000", 45.5, None]),
            "output": rng.choice([45, 32000, None]),
        }
    if rng.random() < 0.5:
        entry["modalities"] = {"input": rng.sample(MODALITIES, rng.randrange(0, 4))}
    if rng.random() < 0.4:
        entry["capabilities"] = {"reasoning": {"supported": rng.choice([True, False, "yes"])}}
    return entry


def rand_indexed():
    indexed = {}
    if rng.random() < 0.7:
        indexed["name"] = rng.choice(["Indexed", None])
    if rng.random() < 0.6:
        indexed["reasoning"] = rng.choice([True, False, "yes", 0, None])
    if rng.random() < 0.6:
        indexed["cost"] = {"input": rng.choice([0, 0, 3, "0"]), "output": 0}
    if rng.random() < 0.6:
        indexed["limit"] = {
            "context": rng.choice([128000, 262144, None]),
            "output": rng.choice([16384, 32000, None]),
        }
    if rng.random() < 0.5:
        indexed["modalities"] = {"input": rng.sample(MODALITIES, rng.randrange(0, 4))}
    if rng.random() < 0.2:
        indexed["status"] = rng.choice(["deprecated", "active"])
    return indexed


def emit(fn, *args):
    print(json.dumps({"fn": fn, "args": list(args)}, ensure_ascii=False))


def dump(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


for _ in range(CASES):
    entry, indexed = rand_entry(), rand_indexed()
    emit("ZenEntryIsFreeJSON", dump(entry), dump(indexed) if rng.random() < 0.85 else "")
    emit("ZenModelFromIndexJSON", rng.choice(IDS), dump(indexed))
    emit("ZenEntryToIndexJSON", dump(entry), dump(indexed) if rng.random() < 0.85 else "")
    emit("ZenListingModalitiesJSON", dump(entry))
    listing = {"data": [rand_entry() for _ in range(rng.randrange(0, 6))]}
    index = {rng.choice(IDS): rand_indexed() for _ in range(rng.randrange(0, 4))}
    emit("ZenClassifyCatalogJSON", dump(listing), dump(index) if rng.random() < 0.85 else "")
