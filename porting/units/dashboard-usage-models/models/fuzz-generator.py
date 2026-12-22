#!/usr/bin/env python3
"""Valid-shape input generator for dashboard-usage-models/models.

Usage: fuzz-generator.py <seed> <count> > inputs.jsonl
Each line: {"fn": ..., "args": [stateJSON]}

States seed the wrapper's temp DB (kv scopes, settings, combos,
connections, latency rows) or drive the breaker registry / console
buffer. Vocabulary is restricted to this port's two lanes
(opencode/oc, kilocode/kc), a couple of foreign providers for
route-check/connections-count shapes, and synthetic custom models:
the rest of the registry is out of scope (see README).
"""
import json
import os
import random
import sys

FNS = ["ModelsReadsJSON", "ModelsBreakersJSON", "ModelsConsoleJSON"]

OC_MODELS = ["muse-spark-1.2-contributor-free", "muse-spark-1.3-contributor-free",
             "muse-ember-1.1-free", "union-alpha", "jev-1.13-free", "big-pickle"]
KC_MODELS = ["anthropic/claude-sonnet-4-20250514", "anthropic/claude-opus-4-20250514",
             "google/gemini-2.5-pro", "google/gemini-2.5-flash", "openai/gpt-4.1",
             "openai/o3", "deepseek/deepseek-chat", "deepseek/deepseek-reasoner",
             "kilo-auto/free"]
CUSTOMS = [("oc", "house-model"), ("kc", "house-k"), ("oc", "house-x"),
           ("opencode", "house-oc")]
ROUTE_IDS = ["", "oc/big-pickle", "big-pickle", "kc/kilo-auto/free", "kilocode/x",
             "opencode/union-alpha", "unknown/model", "claude/sonnet", "combo/fast",
             "fast", "slow", "bp", " oc/big-pickle ", "deepseek/deepseek-chat"]
CAPS_PROVIDERS = ["opencode", "oc", "kilocode", "kc", "", "unknown-zz",
                  "openai-compatible-zz", "anthropic-compatible-zz", "deepseek"]


def maybe(rng, p=0.5):
    return rng.random() < p


def pick(rng, items, p=0.5):
    return [x for x in items if maybe(rng, p)]


def disabled_kv(rng):
    kv = {}
    # One spelling per provider: the Go disabled index aliases a
    # bucket to its canonical/alias key only when absent, so two
    # spellings of one provider would be map-order dependent.
    for bucket, models in [(rng.choice(["oc", "opencode"]), OC_MODELS),
                           (rng.choice(["kc", "kilocode"]), KC_MODELS),
                           ("combos", ["fast", "slow", "empty"]),
                           ("deepseek", ["deepseek-chat"])]:
        if maybe(rng, 0.35):
            ids = pick(rng, models, 0.3)
            if maybe(rng, 0.3):
                ids.append(bucket + "/" + rng.choice(models))
            if maybe(rng, 0.2):
                ids.append("gone-model-zz")
            kv[bucket] = json.dumps(ids)
    if maybe(rng, 0.1):
        kv["oc"] = "not-json"
    return kv


def custom_kv(rng):
    kv = {}
    for alias, model in CUSTOMS:
        if maybe(rng, 0.4):
            row = {"providerAlias": alias, "id": model, "type": "llm",
                   "name": "House " + model}
            if maybe(rng, 0.5):
                row["caps"] = {"vision": maybe(rng), "reasoning": maybe(rng),
                               "audio": maybe(rng, 0.3), "search": maybe(rng, 0.3)}
            if maybe(rng, 0.4):
                row["contextWindow"] = rng.choice([0, 12345, 200000])
                row["maxOutput"] = rng.choice([0, 999, 8192])
            if maybe(rng, 0.15):
                row["type"] = rng.choice(["image", "embedding", ""])
            kv[f"{alias}|{model}|llm"] = json.dumps(row)
    if maybe(rng, 0.15):
        kv["oc|bare-model|llm"] = "{}"
    if maybe(rng, 0.1):
        kv["junk"] = "not-json"
    return kv


def reads_state(rng):
    kv = {}
    if maybe(rng, 0.8):
        kv["disabledModels"] = disabled_kv(rng)
    if maybe(rng, 0.6):
        kv["customModels"] = custom_kv(rng)
    if maybe(rng, 0.5):
        kv["modelAliases"] = {
            "bp": json.dumps("oc/big-pickle"),
            "raw-alias": "oc/union-alpha",
        } if maybe(rng, 0.7) else {"bp": json.dumps("kc/deepseek/deepseek-chat")}
    if maybe(rng, 0.5):
        deps = {}
        for provider, model, status in [
                ("opencode", "gone-model", "gone"), ("kilocode", "old-model", "retired"),
                ("opencode", "cool-model", "cooldown")]:
            if maybe(rng, 0.6):
                dep = {"provider": provider, "model": model, "status": status}
                if maybe(rng, 0.5):
                    dep["message"] = "upstream 410"
                if status == "cooldown":
                    dep["cooldownUntil"] = "2999-01-01T00:00:00Z"
                deps[f"{provider}/{model}"] = json.dumps(dep)
        if maybe(rng, 0.3):
            deps["bad"] = "{}"
            deps["broken"] = "nope"
        kv["modelDeprecations"] = deps
    if maybe(rng, 0.5):
        kv["modelHealth.audit"] = {"log": json.dumps([
            {"provider": "oc", "model": "m1", "action": "disabled",
             "reason": "3 failures", "actor": "scheduler",
             "at": "2026-01-01T00:00:00Z"},
            {"provider": "kc", "model": "m2", "action": "enabled",
             "actor": "operator", "at": "2026-01-02T00:00:00Z"},
        ][:rng.choice([0, 1, 2])])}
        kv["modelHealth.failures"] = {
            "oc/m1": json.dumps({"count": rng.choice([0, 2, 5]),
                                 "lastError": "boom", "everProbed": True,
                                 "disabledByScheduler": maybe(rng)}),
            "bad": "not-json",
        }
    state = {"kv": kv,
             "capsProvider": rng.choice(CAPS_PROVIDERS),
             "deprecationsProvider": rng.choice(["", "opencode", "kilocode", "oc"]),
             "routeId": rng.choice(ROUTE_IDS)}
    if maybe(rng, 0.6):
        state["settings"] = {"modelHealth": {
            "enabled": maybe(rng),
            "intervalMin": rng.choice([0, 30, 60, 9999, -5]),
            "threshold": rng.choice([0, 1, 2, 3, 500]),
            "scope": rng.choice(["history", "failed", "bogus", " failed "]),
            "autoEnable": maybe(rng)}}
    elif maybe(rng, 0.3):
        state["settings"] = {"modelHealth": "junk"}
    combos = []
    for name in ["fast", "slow", "empty"]:
        if maybe(rng, 0.5):
            members = pick(rng, ["oc/big-pickle", "oc/union-alpha",
                                 "kc/deepseek/deepseek-chat", "kc/openai/o3",
                                 "unknown/x"], 0.4)
            combos.append({"name": name, "models": members})
    if combos:
        state["combos"] = combos
    conns = []
    for provider in ["opencode", "kilocode", "deepseek", "claude"]:
        if maybe(rng, 0.55):
            conn = {"provider": provider}
            if maybe(rng, 0.25):
                conn["isActive"] = 0
            if provider in ("opencode", "kilocode") and maybe(rng, 0.25):
                models = OC_MODELS if provider == "opencode" else KC_MODELS
                pin = pick(rng, models, 0.4) or ["big-pickle"]
                if maybe(rng, 0.5):
                    conn["data"] = {"providerSpecificData": {"enabledModels": pin}}
                else:
                    conn["data"] = {"enabledModels": pin}
            conns.append(conn)
    rng.shuffle(conns)
    if conns:
        state["connections"] = conns
    if maybe(rng, 0.5):
        state["latency"] = [
            {"provider": rng.choice(["opencode", "oc", "kilocode"]),
             "model": rng.choice(OC_MODELS + ["house-model"]),
             "ttft": rng.choice([0, 50, 100, 333]),
             "total": rng.choice([0, 300, 500, 1000])}
            for _ in range(rng.choice([1, 2, 3]))]
    return state


def breakers_state(rng):
    pairs = []
    for provider, model in [("opencode", "a"), ("kilocode", "b"),
                            ("opencode", "c"), ("kilocode", "d"),
                            ("opencode", "a")]:
        if maybe(rng, 0.7):
            pair = {"provider": provider, "model": model,
                    "failures": rng.choice([0, 1, 4, 5, 9, 10, 14, 15, 20])}
            if maybe(rng, 0.25):
                pair["success"] = True
            pairs.append(pair)
    return {"pairs": pairs}


def console_state(rng):
    lines = [{"level": rng.choice(["debug", "info", "warn", "error", "junk"]),
              "msg": rng.choice(["hello", "boom happened", "model oc/big-pickle ok",
                                 "retry 2/3", ""])}
             for _ in range(rng.choice([0, 1, 2, 4]))]
    tail = [f"line-{i}" for i in range(rng.choice([0, 1, 3, 6]))]
    return {"lines": lines,
            "level": rng.choice(["debug", "info", "warn", "error", "junk", " WARN "]),
            "tailLines": tail,
            "tailLimit": rng.choice([0, 1, 2, 500, -2]),
            "parseLevel": rng.choice(["debug", "INFO", " warn ", "error", "junk", ""])}


BUILDERS = {"ModelsReadsJSON": reads_state,
            "ModelsBreakersJSON": breakers_state,
            "ModelsConsoleJSON": console_state}

HAND = [
    ("ModelsReadsJSON", {}),
    ("ModelsReadsJSON", {"connections": [{"provider": "opencode"},
                                         {"provider": "kilocode"}],
                         "combos": [{"name": "fast",
                                     "models": ["oc/big-pickle"]}],
                         "routeId": "fast"}),
    ("ModelsReadsJSON", {"capsProvider": "", "routeId": ""}),
    ("ModelsReadsJSON", {"capsProvider": "unknown-zz", "routeId": "unknown/model"}),
    ("ModelsBreakersJSON", {"pairs": []}),
    ("ModelsBreakersJSON", {"pairs": [{"provider": "opencode", "model": "a",
                                       "failures": 15}]}),
    ("ModelsConsoleJSON", {"lines": [], "level": "info", "tailLines": [],
                           "tailLimit": 500, "parseLevel": "info"}),
    ("ModelsConsoleJSON", {"lines": [{"level": "error", "msg": "boom"}],
                           "level": "warn", "tailLines": ["a", "b"],
                           "tailLimit": -2, "parseLevel": "junk"}),
]


def main():
    seed = int(sys.argv[1]) if len(sys.argv) > 1 else int(
        os.environ.get("RUST_ANYTHING_SEED", "1"))
    count = int(sys.argv[2]) if len(sys.argv) > 2 else int(
        os.environ.get("RUST_ANYTHING_CASES", "100")) * len(FNS)
    rng = random.Random(seed)
    emitted = 0
    for fn, state in HAND:
        if emitted >= count:
            return
        print(json.dumps({"fn": fn, "args": [json.dumps(state)]}))
        emitted += 1
    i = 0
    while emitted < count:
        fn = FNS[i % len(FNS)]
        i += 1
        print(json.dumps({"fn": fn,
                          "args": [json.dumps(BUILDERS[fn](rng))]}))
        emitted += 1


if __name__ == "__main__":
    main()
