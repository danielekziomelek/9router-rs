#!/usr/bin/env python3
"""Valid-shape fuzz inputs for the config-store unit: raw config
fragments (retry/combos/plugins/security), whole config files,
body-byte values, atomic-write payloads, dir paths, state files,
start-args flags and warnings arguments, with edge values in the
fields the cores read. Seed from argv[1] or RUST_ANYTHING_SEED;
count from argv[2] or RUST_ANYTHING_CASES."""
import json
import os
import random
import sys

seed = int(sys.argv[1]) if len(sys.argv) > 1 else int(os.environ.get("RUST_ANYTHING_SEED", "20261222"))
count = int(sys.argv[2]) if len(sys.argv) > 2 else int(os.environ.get("RUST_ANYTHING_CASES", "60"))
rng = random.Random(seed)

NUMS = [0, 1, -1, 2.5, 10, 300, 17070, 65536, 1e30, -1e30, 0.5, 1048576, 5e6]
STRS = ["", "x", "strict", "normal", "block", "lite", "full", "ultra", "5", "0x10p0",
        "inf", "NaN", " fast ", "a/b", "é", "127.0.0.1", "0.0.0.0"]
SCALARS = NUMS + STRS + [True, False, None]


def scalar():
    return rng.choice(SCALARS)


def maybe_obj(fields):
    if rng.random() < 0.15:
        return rng.choice([None, 5, "x", [], True])
    return {k: v() for k, v in fields.items() if rng.random() < 0.8}


def retry():
    return maybe_obj({"maxRetries": scalar, "maxTimeoutSeconds": scalar})


def combos():
    if rng.random() < 0.15:
        return rng.choice([None, {}, "x", 5])
    out = []
    for _ in range(rng.randint(0, 4)):
        if rng.random() < 0.1:
            out.append(rng.choice([None, "x", 5]))
            continue
        entry = {}
        if rng.random() < 0.9:
            entry["name"] = rng.choice(["fast", "Fast", "slow-1", "bad name", "", 5, None, " ok "])
        if rng.random() < 0.9:
            entry["models"] = rng.choice([
                [rng.choice(["a", "b", " a ", "", 5, None]) for _ in range(rng.randint(0, 4))],
                None, "m", 5,
            ])
        out.append(entry)
    return out


def plugins():
    def style():
        return maybe_obj({"enabled": scalar, "level": scalar})
    return maybe_obj({k: style for k in ["rtk", "caveman", "ponytail", "adhd", "antislop", "serena"]})


def security():
    return maybe_obj({
        "mode": scalar, "dlp": scalar,
        "allowedUpstreams": lambda: rng.choice([
            [rng.choice(["zen", " kilo ", "", 5, None]) for _ in range(rng.randint(0, 3))],
            "zen", None,
        ]),
        "allowCrossProviderFailover": scalar,
        "unsafeAllowNonLoopbackBind": scalar,
    })


def config():
    if rng.random() < 0.1:
        return rng.choice([None, [], "x", 5])
    fields = {
        "port": scalar, "bind": scalar, "refreshIntervalMs": scalar,
        "maxBodyBytes": scalar, "kiloApiKey": scalar,
        "kiloModels": lambda: rng.choice([
            [rng.choice(["m1", " m2 ", "", 5]) for _ in range(rng.randint(0, 3))], None, "x",
        ]),
        "localUpstreams": lambda: rng.choice([
            [{"name": rng.choice(["a", 5, None]), "baseUrl": "http://x",
              "apiKey": rng.choice(["k", "", None])} for _ in range(rng.randint(0, 2))],
            None, "x", [5],
        ]),
        "retry": retry, "combos": combos, "plugins": plugins, "security": security,
        "unknown": scalar,
    }
    return {k: v() for k, v in fields.items() if rng.random() < 0.55}


def dump(value):
    return json.dumps(value)


cases = []
for _ in range(count):
    kind = rng.random()
    if kind < 0.10:
        cases.append({"fn": "StoreNormalizeRetryJSON", "args": [dump(retry())]})
    elif kind < 0.20:
        cases.append({"fn": "StoreNormalizeCombosJSON", "args": [dump(combos())]})
    elif kind < 0.28:
        cases.append({"fn": "StoreNormalizePluginsJSON", "args": [dump(plugins())]})
    elif kind < 0.36:
        cases.append({"fn": "StoreNormalizeSecurityJSON", "args": [dump(security())]})
    elif kind < 0.56:
        cases.append({"fn": "StoreLoadJSON", "args": [dump(config()), rng.random() < 0.9]})
    elif kind < 0.62:
        cases.append({"fn": "StoreNormalizeBodyBytesJSON", "args": [dump(scalar())]})
    elif kind < 0.72:
        data = rng.choice([config(), [scalar() for _ in range(3)], scalar(),
                           {"a": scalar(), "b": [scalar(), {"c": scalar()}]}])
        cases.append({"fn": "StoreWriteJSONAtomicJSON", "args": [
            rng.choice(["config.json", "sub/config.json", "a/b/c.json", "./x.json"]),
            dump(data), rng.choice(["", "", "existing"]),
        ]})
    elif kind < 0.78:
        cases.append({"fn": "StoreDirPathsJSON", "args": [
            rng.choice(["", "/tmp/x", "rel/dir", "/tmp/x/", "."]),
            rng.random() < 0.7,
            rng.choice(["", "/home/u", "/", "/home/u/"]),
            rng.random() < 0.7,
        ]})
    elif kind < 0.90:
        cases.append({"fn": "StoreStateJSON", "args": [
            dump(config()), rng.random() < 0.85,
            dump(maybe_obj({"port": scalar, "bind": scalar})), rng.random() < 0.6,
        ]})
    elif kind < 0.96:
        flags = maybe_obj({"port": scalar, "bind": scalar, "unsafeAllowNonLoopback": scalar})
        cases.append({"fn": "StoreStartArgsJSON", "args": [dump(flags), rng.random() < 0.1]})
    else:
        cases.append({"fn": "StoreLoadConfigWarningsJSON", "args": [
            dump(rng.choice(["$CONFIG", 5, "x", None, True, []])),
            rng.random() < 0.2, dump(config()), rng.random() < 0.85,
        ]})

for case in cases:
    print(json.dumps(case))
