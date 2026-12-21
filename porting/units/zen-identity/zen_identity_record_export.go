package upstreams

// Recording scaffolding for 9router-rs unit 4 (rust-anything). This file
// exists only in a throwaway copy of bansos-router-go. Identity and
// headers are stateful (identity file, local OpenCode DB, cache,
// burned session, rotation count, env) and mint random values, so each
// wrapper injects the full state as JSON, calls the real original, and
// normalizes freshly minted values (ses_/msg_ ids, project/trace/span
// hex) to deterministic placeholders. Everything else — header sets,
// state transitions, file contents — is recorded byte-exact.

import (
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/jamesandrs/bansos-router-go/internal/cli"
)

var errInvalidJSONInput = errors.New("invalid JSON input")

// SQLite fixtures from zen_identity_test.go (synthetic): session_v2
// newest ses_new/proj_new; legacy session newest ses_b/proj_b.
const zenRecordDBBothB64 = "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"
const zenRecordDBLegacyB64 = "U1FMaXRlIGZvcm1hdCAzAAIAAQEAQCAgAAAAAgAAAAIAAAAAAAAAAAAAAAEAAAAEAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAC52iQ0AAAABAZ4AAZ4AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAYAEHFxsbAYEXdGFibGVzZXNzaW9uc2Vzc2lvbgJDUkVBVEUgVEFCTEUgc2Vzc2lvbiAoaWQgdGV4dCwgcHJvamVjdF9pZCB0ZXh0LCB0aW1lX2NyZWF0ZWQgaW50ZWdlcikNAAAAAgHcAAHuAdwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABACBBcZAXNlc19icHJval9iFBABBBcZAXNlc19hcHJval9hCg=="

type zenState struct {
	File          *string      `json:"file"`
	LocalDB       string       `json:"localDB"`
	Cached        *zenIdentity `json:"cached"`
	CacheAgeMs    int64        `json:"cacheAgeMs"`
	Burned        string       `json:"burned"`
	RotationCount int          `json:"rotationCount"`
	UAEnv         string       `json:"uaEnv"`
	RotationEnv   string       `json:"rotationEnv"`
}

func setupZenState(state zenState) (cleanup func(), err error) {
	dir, err := os.MkdirTemp("", "zenid-record")
	if err != nil {
		return nil, err
	}
	home := filepath.Join(dir, "home")
	bansosDir := filepath.Join(dir, "bansos")
	if err := os.MkdirAll(home, 0o755); err != nil {
		return nil, err
	}
	if err := os.MkdirAll(bansosDir, 0o755); err != nil {
		return nil, err
	}
	_ = os.Setenv("BANSOS_DIR", bansosDir)
	_ = os.Setenv("HOME", home)
	_ = os.Unsetenv("LOCALAPPDATA")
	_ = os.Setenv("BANSOS_OPENCODE_UA", state.UAEnv)
	_ = os.Setenv("BANSOS_ZEN_ROTATION", state.RotationEnv)
	if state.File != nil {
		if err := os.WriteFile(filepath.Join(bansosDir, "zen-identity.json"), []byte(*state.File), 0o644); err != nil {
			return nil, err
		}
	}
	if state.LocalDB != "" {
		b64 := zenRecordDBBothB64
		if state.LocalDB == "legacy" {
			b64 = zenRecordDBLegacyB64
		}
		data, err := base64.StdEncoding.DecodeString(b64)
		if err != nil {
			return nil, err
		}
		dbPath := filepath.Join(home, ".local", "share", "opencode", "opencode.db")
		if err := os.MkdirAll(filepath.Dir(dbPath), 0o755); err != nil {
			return nil, err
		}
		if err := os.WriteFile(dbPath, data, 0o644); err != nil {
			return nil, err
		}
	}
	zenIdentityMu.Lock()
	cachedZenIdentity = state.Cached
	if state.Cached != nil {
		lastIdentityCheck = time.Now().Add(-time.Duration(state.CacheAgeMs) * time.Millisecond)
	} else {
		lastIdentityCheck = time.Time{}
	}
	zenRotationCount = state.RotationCount
	burnedZenSession = state.Burned
	zenIdentityMu.Unlock()
	return func() { _ = os.RemoveAll(dir) }, nil
}

func zenStateAfter() map[string]any {
	zenIdentityMu.Lock()
	defer zenIdentityMu.Unlock()
	out := map[string]any{
		"burned":        burnedZenSession,
		"rotationCount": zenRotationCount,
	}
	if cachedZenIdentity != nil {
		out["cached"] = *cachedZenIdentity
	} else {
		out["cached"] = nil
	}
	if data, err := os.ReadFile(zenIdentityFile()); err == nil {
		out["file"] = string(data)
	} else {
		out["file"] = nil
	}
	return out
}

var (
	mintedSesRE = regexp.MustCompile(`ses_[0-9a-f]{12}[0-9A-Za-z]{14}`)
	mintedMsgRE = regexp.MustCompile(`msg_[0-9a-f]{12}[0-9A-Za-z]{14}`)
	hexRE       = regexp.MustCompile(`^[0-9a-f]+$`)
	hexWordRE   = regexp.MustCompile(`\b[0-9a-f]{40}\b|\b[0-9a-f]{32}\b|\b[0-9a-f]{16}\b`)
)

// normalizeMinted replaces freshly minted values (not present in the
// input) with deterministic placeholders, preserving distinctness.
func normalizeMinted(out any, known map[string]bool) any {
	placeholders := map[string]string{}
	counts := map[string]int{}
	placeholder := func(kind, value string) string {
		if p, ok := placeholders[value]; ok {
			return p
		}
		counts[kind]++
		p := "<" + kind + strconv.Itoa(counts[kind]) + ">"
		if kind == "ses" || kind == "msg" {
			p = kind + "_<minted" + strconv.Itoa(counts[kind]) + ">"
		}
		placeholders[value] = p
		return p
	}
	var walk func(v any) any
	walk = func(v any) any {
		switch t := v.(type) {
		case string:
			s := mintedSesRE.ReplaceAllStringFunc(t, func(m string) string {
				if known[m] {
					return m
				}
				return placeholder("ses", m)
			})
			s = mintedMsgRE.ReplaceAllStringFunc(s, func(m string) string {
				if known[m] {
					return m
				}
				return placeholder("msg", m)
			})
			s = hexWordRE.ReplaceAllStringFunc(s, func(m string) string {
				if known[m] {
					return m
				}
				kind := map[int]string{32: "trace", 16: "span", 40: "project"}[len(m)]
				return placeholder(kind, m)
			})
			// compound trace values: 00-<32hex>-<16hex>-01, <32hex>-<16hex>-1-<16hex>
			parts := strings.Split(s, "-")
			changed := false
			for i, part := range parts {
				if (len(part) == 32 || len(part) == 16 || len(part) == 40) && hexRE.MatchString(part) && !known[part] {
					kind := map[int]string{32: "trace", 16: "span", 40: "project"}[len(part)]
					parts[i] = placeholder(kind, part)
					changed = true
				}
			}
			if changed {
				s = strings.Join(parts, "-")
			}
			return s
		case map[string]any:
			keys := make([]string, 0, len(t))
			for k := range t {
				keys = append(keys, k)
			}
			sort.Strings(keys)
			out := make(map[string]any, len(t))
			for _, k := range keys {
				out[k] = walk(t[k])
			}
			return out
		case []any:
			out := make([]any, len(t))
			for i, item := range t {
				out[i] = walk(item)
			}
			return out
		case zenIdentity:
			data, _ := json.Marshal(t)
			var m map[string]any
			_ = json.Unmarshal(data, &m)
			return walk(m)
		case map[string]string:
			m := make(map[string]any, len(t))
			for k, val := range t {
				m[k] = val
			}
			return walk(m)
		case http.Header:
			m := make(map[string]any, len(t))
			for k, vs := range t {
				items := make([]any, len(vs))
				for i, val := range vs {
					items[i] = val
				}
				m[k] = items
			}
			return walk(m)
		default:
			return v
		}
	}
	return walk(out)
}

func knownStrings(argsJSON string) map[string]bool {
	known := map[string]bool{}
	var v any
	if json.Unmarshal([]byte(argsJSON), &v) != nil {
		return known
	}
	var walk func(x any)
	walk = func(x any) {
		switch t := x.(type) {
		case string:
			known[t] = true
			for _, part := range strings.Split(t, "-") {
				known[part] = true
			}
		case map[string]any:
			for _, val := range t {
				walk(val)
			}
		case []any:
			for _, item := range t {
				walk(item)
			}
		}
	}
	walk(v)
	return known
}

func marshalNormalized(out any, argsJSON string) string {
	data, _ := json.Marshal(normalizeMinted(out, knownStrings(argsJSON)))
	return string(data)
}

func parseArgs(argsJSON string, target any) error {
	if err := json.Unmarshal([]byte(argsJSON), target); err != nil {
		return errInvalidJSONInput
	}
	return nil
}

// ZenUAJSON records openCodeUA + zenUAForCount under an env pin.
func ZenUAJSON(uaEnv string, count int64) string {
	_ = os.Setenv("BANSOS_OPENCODE_UA", uaEnv)
	return openCodeUA() + "\n" + zenUAForCount(int(count))
}

// ZenRotationDisabledJSON records ZenRotationDisabled under an env value.
func ZenRotationDisabledJSON(rotationEnv string) bool {
	_ = os.Setenv("BANSOS_ZEN_ROTATION", rotationEnv)
	return ZenRotationDisabled()
}

// ZenTimeHexJSON records timeHexFrom.
func ZenTimeHexJSON(value string) (string, error) {
	n, err := strconv.ParseUint(value, 10, 64)
	if err != nil {
		return "", errInvalidJSONInput
	}
	return timeHexFrom(n), nil
}

// ZenSessionIDJSON records the generateSessionID layout with injected
// timestamp, counter and random bytes (hex).
func ZenSessionIDJSON(tsMillis int64, counter int64, randomHexBytes string) (string, error) {
	bytes, err := hex.DecodeString(randomHexBytes)
	if err != nil || len(bytes) != 14 {
		return "", errInvalidJSONInput
	}
	current := uint64(tsMillis)*0x1000 + uint64(counter)
	return "ses_" + timeHexFrom(^current) + unstableRandomFrom(bytes), nil
}

// ZenRequestIDJSON records the generateRequestID layout.
func ZenRequestIDJSON(tsMillis int64, randomHexBytes string) (string, error) {
	bytes, err := hex.DecodeString(randomHexBytes)
	if err != nil || len(bytes) != 14 {
		return "", errInvalidJSONInput
	}
	current := uint64(tsMillis)*0x1000 + 1
	return "msg_" + timeHexFrom(current) + unstableRandomFrom(bytes), nil
}

func unstableRandomFrom(bytes []byte) string {
	var b strings.Builder
	for _, c := range bytes {
		b.WriteByte(base62[int(c)%62])
	}
	return b.String()
}

// ZenIdentityFileJSON records identity file parse + MarshalIndent.
func ZenIdentityFileJSON(identityJSON string) (string, error) {
	var identity zenIdentity
	if err := json.Unmarshal([]byte(identityJSON), &identity); err != nil {
		return "", errInvalidJSONInput
	}
	data, err := json.MarshalIndent(identity, "", "  ")
	if err != nil {
		return "", errInvalidJSONInput
	}
	return string(data), nil
}

// ZenLoadIdentityJSON records loadZenIdentity under injected state.
func ZenLoadIdentityJSON(argsJSON string) (string, error) {
	var state zenState
	if err := parseArgs(argsJSON, &state); err != nil {
		return "", err
	}
	cleanup, err := setupZenState(state)
	if err != nil {
		return "", errInvalidJSONInput
	}
	defer cleanup()
	identity := loadZenIdentity()
	return marshalNormalized(map[string]any{
		"identity": identity,
		"state":    zenStateAfter(),
	}, argsJSON), nil
}

// ZenOpencodeHeadersJSON records opencodeHeaders under injected state.
// A panic from the original (negative rotation count indexing the UA
// pool) is recovered as an error with the same text: the Rust port
// returns it as an error too.
func ZenOpencodeHeadersJSON(argsJSON string) (result string, err error) {
	defer func() {
		if r := recover(); r != nil {
			result, err = "", errors.New(r.(runtime.Error).Error())
		}
	}()
	var args struct {
		State             zenState            `json:"state"`
		Caller            map[string][]string `json:"caller"`
		WithRequestHeader bool                `json:"withRequestHeader"`
	}
	if err := parseArgs(argsJSON, &args); err != nil {
		return "", err
	}
	cleanup, err := setupZenState(args.State)
	if err != nil {
		return "", errInvalidJSONInput
	}
	defer cleanup()
	var caller http.Header
	if args.Caller != nil {
		caller = http.Header(args.Caller)
	}
	headers := opencodeHeaders(caller, args.WithRequestHeader)
	return marshalNormalized(map[string]any{
		"headers": headers,
		"state":   zenStateAfter(),
	}, argsJSON), nil
}

// ZenRotateJSON records RotateZenFingerprint under injected state,
// with the same panic-to-error recovery as ZenOpencodeHeadersJSON.
func ZenRotateJSON(argsJSON string) (result string, err error) {
	defer func() {
		if r := recover(); r != nil {
			result, err = "", errors.New(r.(runtime.Error).Error())
		}
	}()
	var args struct {
		State zenState            `json:"state"`
		Prev  map[string][]string `json:"prev"`
	}
	if err := parseArgs(argsJSON, &args); err != nil {
		return "", err
	}
	cleanup, err := setupZenState(args.State)
	if err != nil {
		return "", errInvalidJSONInput
	}
	defer cleanup()
	out, variant := RotateZenFingerprint(http.Header(args.Prev))
	return marshalNormalized(map[string]any{
		"headers": out,
		"variant": variant,
		"state":   zenStateAfter(),
	}, argsJSON), nil
}

// ZenLowerHeaderCloneJSON records lowerHeaderClone.
func ZenLowerHeaderCloneJSON(headersJSON string) (string, error) {
	var headers map[string][]string
	if err := parseArgs(headersJSON, &headers); err != nil {
		return "", err
	}
	data, _ := json.Marshal(lowerHeaderClone(http.Header(headers)))
	return string(data), nil
}

// ZenSQLiteOrderKeyJSON records sqliteOrderKey.
func ZenSQLiteOrderKeyJSON(cellJSON string) (string, error) {
	var cell struct {
		Kind  string  `json:"kind"`
		Int   int64   `json:"int"`
		Float float64 `json:"float"`
		Text  string  `json:"text"`
	}
	if err := parseArgs(cellJSON, &cell); err != nil {
		return "", err
	}
	key, text := sqliteOrderKey(cli.SQLiteValue{
		Kind: cell.Kind, Int: cell.Int, Float: cell.Float, Text: cell.Text,
	})
	data, _ := json.Marshal([]any{key, text})
	return string(data), nil
}

// ZenQueryRowsJSON records queryOpenCodeDB's row selection over
// injected table rows (the SQLite file reader is a separate unit).
func ZenQueryRowsJSON(argsJSON string) (string, error) {
	var args struct {
		SessionV2 []map[string]cli.SQLiteValue `json:"sessionV2"`
		Session   []map[string]cli.SQLiteValue `json:"session"`
	}
	// cli.SQLiteValue fields are exported but untagged; decode manually.
	var raw struct {
		SessionV2 []map[string]struct {
			Kind  string  `json:"kind"`
			Int   int64   `json:"int"`
			Float float64 `json:"float"`
			Text  string  `json:"text"`
		} `json:"sessionV2"`
		Session []map[string]struct {
			Kind  string  `json:"kind"`
			Int   int64   `json:"int"`
			Float float64 `json:"float"`
			Text  string  `json:"text"`
		} `json:"session"`
	}
	if err := parseArgs(argsJSON, &raw); err != nil {
		return "", err
	}
	convert := func(rows []map[string]struct {
		Kind  string  `json:"kind"`
		Int   int64   `json:"int"`
		Float float64 `json:"float"`
		Text  string  `json:"text"`
	}) []map[string]cli.SQLiteValue {
		out := make([]map[string]cli.SQLiteValue, len(rows))
		for i, row := range rows {
			out[i] = map[string]cli.SQLiteValue{}
			for k, v := range row {
				out[i][k] = cli.SQLiteValue{Kind: v.Kind, Int: v.Int, Float: v.Float, Text: v.Text}
			}
		}
		return out
	}
	args.SessionV2 = convert(raw.SessionV2)
	args.Session = convert(raw.Session)
	for _, table := range []struct {
		rows    []map[string]cli.SQLiteValue
		orderBy string
	}{
		{args.SessionV2, "time_updated"},
		{args.Session, "time_created"},
	} {
		var best *zenIdentity
		var bestKey float64
		var bestText string
		for _, row := range table.rows {
			id, project := row["id"], row["project_id"]
			if id.Kind != "text" || project.Kind != "text" ||
				id.Text == "" || project.Text == "" {
				continue
			}
			key, text := sqliteOrderKey(row[table.orderBy])
			if best == nil || key > bestKey ||
				(key == bestKey && text > bestText) {
				identity := zenIdentity{Session: id.Text, Project: project.Text}
				best, bestKey, bestText = &identity, key, text
			}
		}
		if best != nil {
			data, _ := json.Marshal(best)
			return string(data), nil
		}
	}
	return "null", nil
}

// ZenIdentityCandidatesJSON records findLocalOpenCodeIdentity's
// candidate paths.
func ZenIdentityCandidatesJSON(home string, localAppData string) string {
	candidates := []string{
		filepath.Join(home, ".local", "share", "opencode", "opencode.db"),
		filepath.Join(home, "Library", "Application Support", "opencode", "opencode.db"),
	}
	if localAppData != "" {
		candidates = append(candidates, filepath.Join(localAppData, "opencode", "opencode.db"))
	}
	data, _ := json.Marshal(candidates)
	return string(data)
}
