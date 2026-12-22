#!/usr/bin/env python3
"""Valid-shape input generator for dashboard-core-api recording/fuzz.

Usage: fuzz-generator.py <seed> <count> > inputs.jsonl
Each line: {"fn": ..., "args": [stateJSON]}

Time-dependent fields use far-past (2000) / far-future (2999)
dates so expiryStatus and cooldown classification are stable
whenever the recording is replayed. Catalog ids are restricted
to this port's two providers, their aliases, custom-endpoint
prefixes and unknowns: the registry meta of other providers is
out of scope for this unit (see README).
"""
import json
import os
import random
import sys

PAST = "2000-01-01T00:00:00Z"
FUTURE = "2999-01-01T00:00:00Z"
PAST_NANO = "2000-01-01T00:00:00.123456789Z"
FUTURE_OFFSET = "2999-01-01T00:00:00+07:00"

FNS = ["CoreSettingsJSON", "CoreConnectionJSON", "CoreCatalogJSON",
       "CoreCatalogConstantsJSON", "CoreComboJSON", "CoreClientJSON",
       "CoreSuggestedJSON", "CoreShapesJSON"]


def maybe(rng, p=0.5):
    return rng.random() < p


def settings(rng):
    out = {}
    if maybe(rng, 0.7):
        out["password"] = rng.choice(["", "synthetic-hash", None, 42, True])
    if maybe(rng, 0.4):
        out["oidcClientSecret"] = rng.choice(["synthetic-secret", "", None])
    if maybe(rng, 0.3):
        out["webhookSecret"] = rng.choice(["synthetic-hook", ""])
    if maybe(rng, 0.3):
        out["ssoLastTestOk"] = rng.choice([{"fingerprint": "x"}, True, "yes"])
    if maybe(rng, 0.3):
        out["hasPassword"] = rng.choice([True, False, "stale"])
    if maybe(rng, 0.6):
        out["theme"] = rng.choice(["dark", "light", ""])
    if maybe(rng, 0.4):
        out["requireLogin"] = rng.choice([True, False])
    if maybe(rng, 0.4):
        out["defaultRpm"] = rng.choice([0, 60, 1.5, 1e21, 0.0000001, -0.0])
    if maybe(rng, 0.3):
        out["nested"] = rng.choice([
            {"b": 1, "a": [1, 2.5, "x<y>&z", None, True]},
            [3, {"z": None, "y": "é"}],
            "plain", 7, None,
        ])
    if maybe(rng, 0.7):
        out["navVisibility"] = rng.choice([
            {"hidden": ["quota", "usage"]},
            {"hidden": ["Quota", "SETTINGS", "quota", "bad id!", "",
                        "a" * 33, "media-tts", 42, None, " usage "]},
            {"hidden": [], "order": ["settings", "quota", "Quota", "bad!"]},
            {"hidden": ["h%02d" % i for i in range(40)]},
            {"order": ["quota"]},
            {"hidden": "quota"},
            {"hidden": ["quota"], "order": "usage"},
            {"hidden": None},
            "quota", [], None, 42,
            {"hidden": ["o%02d" % i for i in range(70)],
             "order": ["o%02d" % i for i in range(70)]},
        ])
    if maybe(rng, 0.7):
        out["displayCurrency"] = rng.choice([
            {"code": "IDR", "rates": {"IDR": 16400, "USD": 1},
             "showBoth": True, "updatedAt": "2026-01-01T00:00:00Z"},
            {"code": " idr ", "rates": {"eur": 0.92, "BAD!": 2, "JPY": -1,
                                        "GBP": 0, "AUD": 1e10, "CHF": "1.1"}},
            {"rates": {"IDR": 16400.5}},
            {"code": "US", "rates": {}},
            {"code": 42, "rates": "nope"},
            {"code": "USD", "showBoth": "yes", "updatedAt": "not-a-date"},
            {"code": "USD", "updatedAt": "2026-13-01T00:00:00Z"},
            {"code": "USD", "rates": {chr(65 + i // 26) + chr(65 + i % 26) + "Z": i + 1
                                       for i in range(30)}},
            {"code": "USD", "rates": {"idr": 16400, "eur": 0.92}},
            "IDR", [], None, {},
        ])
    for key, values in [
        ("appName", ["My App", "  padded  ", "", "   ", "x" * 61, "é" * 61,
                     42, None, ["a"]]),
        ("appLogoUrl", ["https://x.example/logo.png", "/logo.png", "",
                        "http://x.example/logo.png", "//x.example/logo.png",
                        "data:image/png;base64,xx", "https://x.example/" + "a" * 500,
                        " /local.png ", 42, None]),
        ("appDescription", ["desc", "d" * 201, "", 42]),
        ("appTagline", ["tag", "t" * 81, ""]),
        ("loginLogo", ["https://x.example/l.png", "/l.png", "ftp://x/l.png"]),
        ("trayAppName", ["Tray", "t" * 61, ""]),
        ("trayIcon", ["https://x.example/i.png", "relative.png", ""]),
    ]:
        if maybe(rng, 0.45):
            out[key] = rng.choice(values)
    return out


ERRORS = [
    "", "boom", "quota exceeded", "Monthly limit reached",
    "insufficient balance", "rate limit exceeded, retry per minute",
    "429 too many requests", "invalid api key", "unauthorized",
    "token expired", "not found", "resource_exhausted",
    "quota exceeded per minute", "payment required",
    "QUOTA EXCEEDED", "frequency limit, reset at later",
    "account suspended", "permission denied", "hard limit",
    "requests per minute limit", "some generic failure",
]


def connection_data(rng):
    data = {}
    if maybe(rng, 0.7):
        data[rng.choice(["apiKey", "accessToken"])] = rng.choice([
            "sk-synthetic-1234567890", "short", "123456789012",
            "1234567890123", "é" * 20, "", 42, None,
        ])
    if maybe(rng, 0.3):
        data["refreshToken"] = "synthetic-refresh"
        data["authToken"] = "synthetic-auth"
    if maybe(rng, 0.6):
        data["testStatus"] = rng.choice([
            "active", "unavailable", "error", "expired", "unknown",
            "success", "quota_exhausted", "rate_limited", "reauth_required",
            " Active ", "UNKNOWN", "", "weird", None, 42,
        ])
    if maybe(rng, 0.6):
        data["lastError"] = rng.choice([
            rng.choice(ERRORS),
            {"message": rng.choice(ERRORS), "model": "big-pickle",
             "source": "probe"},
            {"error": rng.choice(ERRORS)},
            {"message": "", "error": rng.choice(ERRORS)},
            {"code": 429, "detail": "x"},
            {"message": 42},
            42, 1.5, True, ["a", 1], None,
        ])
    if maybe(rng, 0.4):
        data["modelLock_big-pickle"] = rng.choice(
            [FUTURE, PAST, None, "not-a-date", 42, ""])
    if maybe(rng, 0.3):
        data["modelLock_kilo-auto/free"] = rng.choice([FUTURE_NANO := FUTURE, PAST_NANO])
    if maybe(rng, 0.3):
        data["rateLimitedUntil"] = rng.choice([FUTURE, PAST, FUTURE_OFFSET, None])
    for field, values in [
        ("displayName", ["Main", "", None]),
        ("defaultModel", ["big-pickle", None]),
        ("lastErrorAt", [PAST, None]),
        ("errorCode", [429, "quota", None]),
        ("expiresAt", [FUTURE, PAST, None]),
        ("lastUsedAt", [PAST, None]),
        ("consecutiveUseCount", [0, 3, 1.5]),
        ("globalPriority", [1, None]),
        ("plan", ["free", None]),
        ("message", ["hi", None]),
        ("backoffLevel", [0, 2]),
        ("rateLimit", [{"limit": 10}, None]),
        ("rateLimitsByModel", [{"big-pickle": {"until": FUTURE}}]),
        ("ignoreRateLimit", [True, False]),
        ("assignedModel", ["big-pickle"]),
        ("allowPrivateNetworking", [True, False]),
        ("unknownField", ["dropped", 42]),
    ]:
        if maybe(rng, 0.25):
            data[field] = rng.choice(values)
    if maybe(rng, 0.5):
        data["providerSpecificData"] = rng.choice([
            {"baseUrl": "https://x.example", "secret": "no",
             "enabledModels": ["big-pickle"], "chatgptPlanType": "plus"},
            {"region": "us", "proxyPoolId": "p1",
             "connectionProxyEnabled": True, "disabledKinds": ["tts"],
             "mediaEnabled": False},
            {"mediaEnabled": "false", "isMediaActive": 0},
            {"disabledKinds": ["media"]},
            {"unknown": 1},
            {}, "nope", None, [],
        ])
    if maybe(rng, 0.3):
        data["mediaEnabled"] = rng.choice([True, False, "false", "0", 0, 1, "yes"])
    if maybe(rng, 0.2):
        data["isMediaActive"] = rng.choice([True, False, "true"])
    if maybe(rng, 0.2):
        data["disabledKinds"] = rng.choice([["media"], ["tts"], [], "media"])
    return data


def connection(rng, cid=None):
    out = {
        "id": cid or rng.choice(["c1", "c2", "conn-9"]),
        "provider": rng.choice(["opencode", "kilocode", "oc", "kc", "claude",
                                "megaseek", "unknown-provider"]),
        "authType": rng.choice(["none", "oauth", "apikey", "mcode-lease", ""]),
        "isActive": rng.choice([0, 1, 1, 2, -1]),
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": "2026-01-02T00:00:00Z",
    }
    if maybe(rng, 0.7):
        out["name"] = rng.choice([
            "main", "", "a" * 40, "token_like_name_0123456789abcdef",
            "short-token-0123456789", "é" * 40, "has space in a long name here ok",
            None,
        ])
    if maybe(rng, 0.4):
        out["email"] = rng.choice(["a@x.example", "", None])
    if maybe(rng, 0.5):
        out["priority"] = rng.choice([0, 1, 5, -1, None])
    style = rng.random()
    if style < 0.75:
        out["data"] = json.dumps(connection_data(rng))
    elif style < 0.85:
        out["data"] = rng.choice(["", "   ", "not json", "null", "[]", "42",
                                  '"text"', "{bad"])
    if maybe(rng, 0.4):
        out["expiresAt"] = rng.choice([FUTURE, PAST, "", None,
                                       "2999-01-08T00:00:00Z", "bad-date"])
    if maybe(rng, 0.3):
        out["expiryType"] = rng.choice(["oauth_token", "subscription", ""])
    if maybe(rng, 0.3):
        out["alertDays"] = rng.choice([0, 7, 365, -1, 100000, None])
    if maybe(rng, 0.25):
        out["lastChecked"] = rng.choice([PAST, "", None])
    if maybe(rng, 0.25):
        out["note"] = rng.choice(["operator note", "", None])
    return out


def catalog(rng):
    return {"id": rng.choice([
        "opencode", "kilocode", "oc", "kc", "OpenCode", " opencode ",
        "openai-compatible-x", "anthropic-compatible-y",
        "custom-embedding-z", "unknown-provider", "", "local-unknown",
    ])}


def catalog_constants(rng):
    return {"category": rng.choice([
        "custom", "oauth", "freeTier", "free", "apikey", "webCookie",
        "", "bogus", "FREE", " free ",
    ])}


def combo(rng):
    name = rng.choice(["fast", "slow", "combo-1", ""])
    out = {"combo": {
        "id": rng.choice(["id-1", ""]),
        "name": name,
        "models": rng.choice(['["big-pickle","kilo-auto/free"]', "[]", ""]),
        "strategy": rng.choice(["", "stale-strategy"]),
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": "2026-01-02T00:00:00Z",
    }}
    if maybe(rng, 0.5):
        out["combo"]["kind"] = rng.choice(["llm", "", None])
    if maybe(rng, 0.3):
        out["combo"]["matchRules"] = rng.choice(['{"rules":[]}', ""])
    if maybe(rng, 0.3):
        out["combo"]["customPrompt"] = rng.choice(["be brief", ""])
    if maybe(rng, 0.3):
        out["combo"]["autoMembers"] = rng.choice([[], ["big-pickle"], None])
    style = rng.random()
    if style < 0.25:
        out["settings"] = None
    elif style < 0.9:
        strategies = {}
        if maybe(rng, 0.7):
            strategies[name] = {"strategy": rng.choice(
                ["round-robin", "sticky", "", "fusion"])}
        if maybe(rng, 0.3):
            strategies["other"] = {"strategy": "random"}
        out["settings"] = {
            "comboStrategy": rng.choice(["", "fallback", "capacity", "smart"]),
            "comboStrategies": strategies if maybe(rng, 0.85) else None,
        }
    return out


def client(rng):
    conns = []
    for i in range(rng.randint(0, 6)):
        c = connection(rng, cid="c%d" % i)
        # Client helpers read provider/authType/priority/name and
        # the quotaHeaders override inside data.
        if maybe(rng, 0.4):
            data = {}
            if maybe(rng, 0.6):
                data["providerSpecificData"] = {"quotaHeaders": rng.choice([
                    {"limit": "x-quota-limit"}, {}, {"limit": ""}, "nope",
                ])}
            c["data"] = json.dumps(data)
        conns.append(c)
    queries = [{"v": rng.choice(["", "0", "1", "20", " 42 ", "-3", "abc",
                                  "3.5", "+7", "007", "99999999999999999999",
                                  "1e3", "  "]),
                "fallback": rng.choice([0, 20, -1, 500])}
               for _ in range(rng.randint(0, 4))]
    return {"connections": conns,
            "sortMode": rng.choice(["", "priority", "name"]),
            "queries": queries}


def suggested(rng):
    models = []
    for _ in range(rng.randint(0, 7)):
        mid = rng.choice([
            "big-pickle", "deepseek-v4-flash-free", "model-free",
            "paid-model", "x-free-y", "-free", "", "FREE-model",
            "kilo-auto/free", "another-free",
        ])
        m = {"id": mid, "name": rng.choice(["Model", "", mid])}
        if maybe(rng, 0.7):
            m["context_length"] = rng.choice(
                [0, 128000, 199999, 200000, 200001, 1000000, 262144.9,
                 "200000", None])
        if maybe(rng, 0.7):
            m["pricing"] = rng.choice([
                {"prompt": "0", "completion": "0"},
                {"prompt": "0", "completion": "0.001"},
                {"prompt": 0, "completion": 0},
                {"prompt": "0.0", "completion": "0"},
                {}, None, "free",
            ])
        models.append(m if maybe(rng, 0.92) else None)
    return {"models": models}


def shapes(rng):
    key = {
        "id": rng.choice(["k1", ""]),
        "key": rng.choice(["sk-synthetic-key-123456", "short", "",
                           "é" * 20]),
        "isActive": rng.choice([0, 1]),
        "createdAt": "2026-01-01T00:00:00Z",
    }
    for field, values in [
        ("name", ["main", "", None]),
        ("machineId", ["machine-1", None]),
        ("rateLimitRpm", [0, 60, None]),
        ("tokenQuota", [1000, None]),
        ("limitMicros", [0, 5000000]),
        ("limitTokens", [0, 100000]),
        ("budgetPeriod", ["", "monthly"]),
        ("alertPct", [0, 80]),
        ("hardCutoff", [True, False]),
        ("planId", ["plan-1", "", None]),
        ("maxBudgetPerSession", [0, 123]),
        ("maxIterations", [0, 5]),
        ("requireSessionID", [True, False]),
        ("tempBudgetIncreaseMicros", [0, 999]),
        ("tempBudgetExpiry", ["", FUTURE]),
        ("contextLimit", [0, 128000, None]),
        ("expiresAt", [FUTURE, "", None]),
        ("lastUsedAt", [PAST, None]),
        ("usedCount", [0, 12, None]),
        ("metadata", ['{"a":1}', "", None]),
        ("note", ["note", "", None]),
        ("keyDisplay", ["sk-syn••••3456", "", None]),
    ]:
        if maybe(rng, 0.35):
            key[field] = rng.choice(values)
    out = {
        "key": key,
        "privileged": maybe(rng),
        "accessPatterns": rng.choice([
            [], ["big-pickle"], ["big-pickle", "kilo-auto/free"],
            ["*"], ["oc/*"], ["!big-pickle"], ["-haiku"], ["  spaced  "],
            [""], ["big-pickle", "*"], None,
        ]),
        "usedTokens": rng.choice([0, 42, 100000]),
        "updateInfo": rng.choice([
            None,
            {"currentVersion": "1.0.0", "latestVersion": "1.1.0",
             "hasUpdate": True, "downloadUrl": "https://x.example/dl",
             "releaseNotes": "notes", "goVersion": "go1.27.5",
             "os": "linux", "arch": "amd64",
             "checkedAt": "2026-01-01T00:00:00Z",
             "sha256": "abc123", "source": "manifest"},
            {"currentVersion": "1.0.0", "latestVersion": "1.0.0",
             "hasUpdate": False, "downloadUrl": "", "releaseNotes": "",
             "goVersion": "", "os": "", "arch": "", "checkedAt": ""},
            {},
        ]),
        "trustEvent": rng.choice([
            None,
            {"id": 7, "kind": "quota", "level": "warn", "subject": "s",
             "title": "t", "detail": None,
             "createdAt": "2026-01-01T00:00:00Z", "read": False},
            {"id": 0, "kind": "", "level": "", "subject": None, "title": "",
             "detail": "d", "createdAt": "", "read": True},
        ]),
    }
    return out


BUILDERS = {
    "CoreSettingsJSON": settings,
    "CoreConnectionJSON": connection,
    "CoreCatalogJSON": catalog,
    "CoreCatalogConstantsJSON": catalog_constants,
    "CoreComboJSON": combo,
    "CoreClientJSON": client,
    "CoreSuggestedJSON": suggested,
    "CoreShapesJSON": shapes,
}

# Hand cases first: the two catalog entries, one full settings and
# connection example, empty shapes.
HAND = [
    ("CoreCatalogJSON", {"id": "opencode"}),
    ("CoreCatalogJSON", {"id": "kilocode"}),
    ("CoreCatalogConstantsJSON", {"category": "free"}),
    ("CoreSettingsJSON", {}),
    ("CoreSettingsJSON", None),
    ("CoreConnectionJSON", {"id": "c1", "provider": "opencode",
                            "authType": "none", "isActive": 1,
                            "createdAt": "2026-01-01T00:00:00Z",
                            "updatedAt": "2026-01-01T00:00:00Z",
                            "data": ""}),
    ("CoreComboJSON", {"combo": {"id": "id-1", "name": "fast",
                                 "models": '["big-pickle"]',
                                 "createdAt": "2026-01-01T00:00:00Z",
                                 "updatedAt": "2026-01-01T00:00:00Z"},
                       "settings": None}),
    ("CoreClientJSON", {"connections": [], "sortMode": "", "queries": []}),
    ("CoreSuggestedJSON", {"models": []}),
    ("CoreShapesJSON", {"key": {"id": "k1", "key": "sk-synthetic-key-123456",
                                "isActive": 1,
                                "createdAt": "2026-01-01T00:00:00Z"},
                        "privileged": False, "accessPatterns": [],
                        "usedTokens": 0, "updateInfo": None,
                        "trustEvent": None}),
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
