#!/usr/bin/env python3
"""rust-anything fuzz generator for the zen-identity unit.

Draws valid synthetic identity states (identity file, cache, burned
session, rotation count, env pins), caller/prev header sets, and the
pure id/UA/SQLite-cell shapes. Synthetic only.

Usage: rust-anything fuzz . --generator "python3 ./fuzz-generator.py"
"""

import json
import os
import random

SEED = int(os.environ.get("RUST_ANYTHING_SEED", "1"))
CASES = int(os.environ.get("RUST_ANYTHING_CASES", "200"))
rng = random.Random(SEED)

SESSIONS = ["ses_file", "ses_caller", "ses_burned", "ses_rot", "ses_new", "ses_b"]


def ident(session=None, project="proj_x", **kw):
    d = {"session": session or rng.choice(SESSIONS), "project": project}
    d.update(kw)
    return d


def state():
    file_ident = None
    if rng.random() < 0.7:
        file_ident = ident(
            rotated=rng.random() < 0.4,
            supersedes=rng.choice(["", "ses_burned", "ses_new"]),
        )
        if not file_ident["rotated"]:
            file_ident.pop("rotated")
        if not file_ident["supersedes"]:
            file_ident.pop("supersedes")
    return {
        "file": json.dumps(file_ident, indent=2) if file_ident else None,
        "localDB": rng.choice(["", "both", "legacy"]),
        "cached": ident() if rng.random() < 0.4 else None,
        "cacheAgeMs": rng.choice([0, 1000, 29999, 30000, 60000]),
        "burned": rng.choice(["", "ses_burned", "ses_file"]),
        "rotationCount": rng.randrange(0, 9),
        "uaEnv": rng.choice(["", "latest/9.9.9/cli", "opencode/local/1/cli"]),
        "rotationEnv": rng.choice(["", "off", "on"]),
    }


def headers():
    pool = {
        "User-Agent": ["opencode/latest/9.9.9/cli", "curl/8.0"],
        "X-Opencode-Session": SESSIONS,
        "X-Opencode-Project": ["proj_caller", "proj_burned"],
        "X-Opencode-Parent-Session-Id": ["ses_parent"],
        "X-Opencode-Client": ["desktop", "cli"],
        "Authorization": ["Bearer public"],
        "Content-Type": ["application/json"],
    }
    return {k: [rng.choice(v)] for k, v in pool.items() if rng.random() < 0.5}


def emit(fn, *args):
    print(json.dumps({"fn": fn, "args": list(args)}, ensure_ascii=False))


def dump(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))


for _ in range(CASES):
    emit("ZenUAJSON", rng.choice(["", "latest/2.6.4/cli", "opencode/x"]), rng.randrange(0, 9))
    emit("ZenRotationDisabledJSON", rng.choice(["off", "OFF", "on", "", " off "]))
    emit("ZenLoadIdentityJSON", dump(state()))
    emit("ZenOpencodeHeadersJSON", dump({
        "state": state(),
        "caller": headers() if rng.random() < 0.85 else None,
        "withRequestHeader": rng.random() < 0.5,
    }))
    emit("ZenRotateJSON", dump({"state": state(), "prev": headers()}))
    emit("ZenIdentityFileJSON", dump(ident(parent="ses_p", rotated=True, supersedes="ses_old")))
    emit("ZenLowerHeaderCloneJSON", dump(headers()))
    cell = rng.choice([
        {"kind": "int", "int": rng.randrange(0, 1000)},
        {"kind": "text", "text": rng.choice(["2026-01-01", "123.5", "x"])},
        {"kind": "float", "float": rng.choice([1.5, 0.0, 300.0])},
        {"kind": "null"},
    ])
    emit("ZenSQLiteOrderKeyJSON", dump(cell))
