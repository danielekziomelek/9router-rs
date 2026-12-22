#!/usr/bin/env python3
"""Valid-shape fuzz inputs for the Kilo unit: synthetic Kilo listing
entries/catalogs/configs. Reads seed from argv[1] if given."""
import json
import random
import sys

seed = int(sys.argv[1]) if len(sys.argv) > 1 else 20261222
rng = random.Random(seed)

IDS = ["a/model:free", "a/model", "b/paid", "c/x/free", "d/y:free", "e/z", ""]
PRICES = ["0", "0.0", "0.1", "", "abc", None, 0, 1, "1e999", "-0"]
MODS = [["text"], ["text", "image"], ["embedding"], [], "text", None, [5]]


def model():
    m = {"id": rng.choice(IDS)}
    if rng.random() < 0.8:
        m["pricing"] = {"prompt": rng.choice(PRICES), "completion": rng.choice(PRICES)}
    if rng.random() < 0.8:
        m["architecture"] = {
            "input_modalities": rng.choice(MODS),
            "output_modalities": rng.choice(MODS),
        }
    if rng.random() < 0.5:
        m["context_length"] = rng.choice([0, 1000, -5, "2000", None, 1e20])
    if rng.random() < 0.5:
        m["top_provider"] = {
            "context_length": rng.choice([0, 3000, None]),
            "max_completion_tokens": rng.choice([0, 99, 1.5, None]),
        }
    if rng.random() < 0.5:
        m["supported_parameters"] = rng.choice(
            [["reasoning", "tools"], ["tools"], [], "tools", None, 5]
        )
    if rng.random() < 0.3:
        m["name"] = rng.choice(["Name", "", None, 5])
    return m


rows = []
for _ in range(60):
    m = json.dumps(model())
    rows.append({"fn": "KiloIsFreeJSON", "args": [m]})
    rows.append({"fn": "KiloIsChatJSON", "args": [m]})
    rows.append({"fn": "KiloModelJSON", "args": [m, rng.choice(["", "true", "false"])]})
for _ in range(30):
    body = json.dumps({"data": [model() for _ in range(rng.randint(0, 6))]})
    extra = json.dumps(rng.sample(IDS + ["promo:free", "gone"], rng.randint(0, 4)))
    rows.append(
        {"fn": "KiloCatalogJSON", "args": [rng.choice([200, 201, 404, 500]), body, extra]}
    )
for _ in range(20):
    env = {}
    if rng.random() < 0.5:
        env["KILO_API_KEY"] = rng.choice(["k", "  padded  ", ""])
    if rng.random() < 0.5:
        env["KILO_MODELS"] = rng.choice(["a:free,b", "", " x ,x"])
    if rng.random() < 0.5:
        env["KILO_FREE_PACE_MS"] = rng.choice(["0", "abc", "1500", "-1", ""])
    rows.append(
        {
            "fn": "KiloConfigJSON",
            "args": [rng.choice(["", "key", "  k  "]), "", json.dumps(env)],
        }
    )
for _ in range(10):
    rows.append(
        {
            "fn": "KiloPaceJSON",
            "args": [
                rng.choice(["3000", "0", "NaN", "abc"]),
                rng.choice([True, False]),
                rng.choice(IDS),
                rng.choice([0, 1000, 10000]),
                False,
            ],
        }
    )

for row in rows:
    print(json.dumps(row))
