// Recording wrappers for the dashboard-usage-models/models
// unit, installed only into the throwaway recording copy (see
// make-original.sh in the unit) as part of package handlers.
//
// Each export takes a state JSON string and returns a JSON
// string. ModelsReadsJSON seeds a temp SQLite DB (kv scopes,
// settings row, combos, connections, requestDetails latency
// rows) and calls the real dashboard/chat handlers through
// httptest recorders, so the recorded shapes are the handlers'
// own. Inventory/routable/models-list outputs are filtered to
// the two lanes this port serves (opencode/kilocode groups,
// oc//kc/ ids, combos) because the unfiltered answers carry
// the whole no-auth registry; the filter is wrapper-side and
// documented in the unit README. Timestamps in seeded rows are
// fixed; breaker retryAfterMs is normalized to 0/1 (absent /
// present) because it is wall-clock dependent; console entry
// times are normalized to a placeholder for the same reason.
//
// Canonical form: encoding/json/v2 marshals Go maps in
// randomized key order, so results are canonicalized (object
// keys sorted recursively, numbers float64-rounded via the
// map[string]any round-trip).
package handlers

import (
	"context"
	json "encoding/json/v2"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"sort"
	"strings"

	"9router/proxy/internal/db"
	"9router/proxy/internal/dbtest"
	"9router/proxy/internal/handlers/chat"
	"9router/proxy/internal/handlers/dashboard"
	"9router/proxy/internal/log"
	"9router/proxy/internal/modelbreaker"
	"9router/proxy/internal/providers"
)

const badState = `{"error":"bad state"}`

func canonical(v any) string {
	raw, err := json.Marshal(v)
	if err != nil {
		return badState
	}
	var generic any
	if err := json.Unmarshal(raw, &generic); err != nil {
		return badState
	}
	var b strings.Builder
	writeCanonical(&b, generic)
	return b.String()
}

func writeCanonical(b *strings.Builder, v any) {
	switch t := v.(type) {
	case map[string]any:
		keys := make([]string, 0, len(t))
		for k := range t {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		b.WriteByte('{')
		for i, k := range keys {
			if i > 0 {
				b.WriteByte(',')
			}
			kb, _ := json.Marshal(k)
			b.Write(kb)
			b.WriteByte(':')
			writeCanonical(b, t[k])
		}
		b.WriteByte('}')
	case []any:
		b.WriteByte('[')
		for i, item := range t {
			if i > 0 {
				b.WriteByte(',')
			}
			writeCanonical(b, item)
		}
		b.WriteByte(']')
	default:
		raw, _ := json.Marshal(v)
		b.Write(raw)
	}
}

func decode(state string, v any) bool {
	return json.Unmarshal([]byte(state), v) == nil
}

// call runs one handler and returns {status, body} with the
// body decoded as generic JSON (nil when it does not parse).
func call(handler http.HandlerFunc, target string) map[string]any {
	req := httptest.NewRequest(http.MethodGet, target, nil)
	rec := httptest.NewRecorder()
	handler(rec, req)
	var body any
	_ = json.Unmarshal(rec.Body.Bytes(), &body)
	return map[string]any{"status": rec.Code, "body": body}
}

type modelsState struct {
	KV          map[string]map[string]string `json:"kv"`
	Settings    any                          `json:"settings"`
	Combos      []struct {
		Name   string   `json:"name"`
		Models []string `json:"models"`
	} `json:"combos"`
	Connections []struct {
		Provider string `json:"provider"`
		IsActive *int   `json:"isActive"`
		Data     any    `json:"data"`
	} `json:"connections"`
	Latency []struct {
		Provider string `json:"provider"`
		Model    string `json:"model"`
		TTFT     int64  `json:"ttft"`
		Total    int64  `json:"total"`
	} `json:"latency"`
	CapsProvider         *string `json:"capsProvider"`
	DeprecationsProvider string  `json:"deprecationsProvider"`
	RouteID              *string `json:"routeId"`
}

// ModelsReadsJSON records the models/misc dashboard reads over
// one seeded temp DB: disabled, alias, custom, deprecations,
// health, meta, caps, route-check, inventory (filtered),
// routable (filtered) and the /api/models listing (filtered).
func ModelsReadsJSON(state string) string {
	var st modelsState
	if !decode(state, &st) {
		return badState
	}
	// Custom caps publish into a process-global registry during
	// caps/listing reads; clear it so cases stay independent.
	providers.ClearCustomModelCaps()
	tmp, err := os.CreateTemp("", "models-record-*.sqlite")
	if err != nil {
		return badState
	}
	name := tmp.Name()
	_ = tmp.Close()
	defer func() { _ = os.Remove(name) }()
	database, err := db.OpenDatabase(name)
	if err != nil {
		return badState
	}
	defer func() { _ = database.Close() }()
	if err := dbtest.CreateTables(database); err != nil {
		return badState
	}
	exec := func(query string, args ...any) {
		_, _ = database.Exec(query, args...)
	}
	// Sorted insertion: several readers return rows in storage
	// order, and Go map iteration would make that nondeterministic.
	scopes := make([]string, 0, len(st.KV))
	for scope := range st.KV {
		scopes = append(scopes, scope)
	}
	sort.Strings(scopes)
	for _, scope := range scopes {
		keys := make([]string, 0, len(st.KV[scope]))
		for key := range st.KV[scope] {
			keys = append(keys, key)
		}
		sort.Strings(keys)
		for _, key := range keys {
			exec(`INSERT INTO kv (scope, key, value) VALUES (?, ?, ?)`,
				scope, key, st.KV[scope][key])
		}
	}
	if st.Settings != nil {
		raw, _ := json.Marshal(st.Settings)
		exec(`INSERT INTO settings (id, data) VALUES (1, ?)`, string(raw))
	}
	for i, combo := range st.Combos {
		models, _ := json.Marshal(combo.Models)
		exec(`INSERT INTO combos (id, name, kind, models, createdAt, updatedAt)
			VALUES (?, ?, 'llm', ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')`,
			fmt.Sprintf("combo-%d", i), combo.Name, string(models))
	}
	for i, conn := range st.Connections {
		active := 1
		if conn.IsActive != nil {
			active = *conn.IsActive
		}
		data := conn.Data
		if data == nil {
			data = map[string]any{}
		}
		raw, _ := json.Marshal(data)
		exec(`INSERT INTO providerConnections
			(id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
			VALUES (?, ?, 'none', ?, ?, ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')`,
			fmt.Sprintf("conn-%d", i), conn.Provider, conn.Provider, i+1, active, string(raw))
	}
	for i, row := range st.Latency {
		data := fmt.Sprintf(`{"latency":{"ttft":%d,"total":%d}}`, row.TTFT, row.Total)
		exec(`INSERT INTO requestDetails (id, timestamp, provider, model, connectionId, status, data)
			VALUES (?, '2026-01-01T00:00:00Z', ?, ?, 'conn-0', 'success', ?)`,
			fmt.Sprintf("rd-%d", i), row.Provider, row.Model, data)
	}

	comboNames := map[string]bool{}
	for _, combo := range st.Combos {
		comboNames[combo.Name] = true
	}
	repo := db.NewRepo(database)
	chatH := chat.NewChatHandler(repo)
	dash := dashboard.NewDashboardHandler(repo)
	dash.ChatH = chatH

	capsProvider := "opencode"
	if st.CapsProvider != nil {
		capsProvider = *st.CapsProvider
	}
	routeID := ""
	if st.RouteID != nil {
		routeID = *st.RouteID
	}

	out := map[string]any{
		"disabled": call(dash.HandleGetDisabledModels, "/api/models/disabled"),
		"alias":    call(dash.HandleGetModelAliases, "/api/models/alias"),
		"custom":   sortCustom(call(dash.HandleGetCustomModels, "/api/models/custom")),
		"deprecations": call(dash.HandleGetModelDeprecations,
			"/api/models/deprecations?provider="+url.QueryEscape(st.DeprecationsProvider)),
		"health": call(dash.HandleGetModelHealth, "/api/models/health"),
		"meta":   call(dash.HandleGetModelMeta, "/api/models/meta"),
		"caps": call(dash.HandleGetModelCaps,
			"/api/models/caps?provider="+url.QueryEscape(capsProvider)),
		"routeCheck": call(dash.HandleCheckModelRoute,
			"/api/models/route-check?id="+url.QueryEscape(routeID)),
		"inventory": filterInventory(call(dash.HandleGetModelInventory, "/api/models/inventory")),
		"routable":  filterRoutable(call(dash.HandleGetRoutableModels, "/api/models/routable"), comboNames),
		"models":    filterModelsList(call(chatH.HandleModels, "/api/models"), comboNames),
	}
	return canonical(out)
}

// laneID reports whether a published id belongs to one of the
// two lanes (or is a combo name/id the listing publishes).
func laneID(id string, comboNames map[string]bool) bool {
	return strings.HasPrefix(id, "oc/") || strings.HasPrefix(id, "kc/") ||
		strings.HasPrefix(id, "combo/") || comboNames[id]
}

func filterInventory(result map[string]any) map[string]any {
	body, _ := result["body"].(map[string]any)
	providers, _ := body["providers"].([]any)
	kept := []any{}
	for _, raw := range providers {
		group, _ := raw.(map[string]any)
		if group == nil {
			continue
		}
		if group["id"] == "opencode" || group["id"] == "kilocode" || group["kind"] == "combos" {
			kept = append(kept, group)
		}
	}
	return map[string]any{
		"status": result["status"],
		"body":   map[string]any{"providers": kept},
	}
}

func filterRoutable(result map[string]any, comboNames map[string]bool) map[string]any {
	body, _ := result["body"].(map[string]any)
	models, _ := body["models"].([]any)
	kept := []any{}
	for _, raw := range models {
		if id, ok := raw.(string); ok && laneID(id, comboNames) {
			kept = append(kept, id)
		}
	}
	// The catalog-dump path iterates the provider map, so lane
	// group order is nondeterministic in Go; normalize to
	// combos, then oc, then kc, preserving within-group order.
	sort.SliceStable(kept, func(i, j int) bool {
		return laneRank(kept[i].(string), comboNames) <
			laneRank(kept[j].(string), comboNames)
	})
	return map[string]any{
		"status": result["status"],
		"body":   map[string]any{"models": kept},
	}
}

func filterModelsList(result map[string]any, comboNames map[string]bool) map[string]any {
	body, _ := result["body"].(map[string]any)
	data, _ := body["data"].([]any)
	kept := []any{}
	for _, raw := range data {
		entry, _ := raw.(map[string]any)
		if entry == nil {
			continue
		}
		id, _ := entry["id"].(string)
		if laneID(id, comboNames) || entry["owned_by"] == "combo" {
			// Field subset: id/object/owned_by plus the limit and
			// thinking-level fields the dashboard reads. The
			// capabilities/pricing blocks are not recorded (the
			// server builds them from its own catalog).
			subset := map[string]any{}
			for _, key := range []string{"id", "object", "owned_by",
				"context_length", "max_completion_tokens", "thinking_levels"} {
				if value, ok := entry[key]; ok {
					subset[key] = value
				}
			}
			kept = append(kept, subset)
		}
	}
	sort.SliceStable(kept, func(i, j int) bool {
		return laneRank(kept[i].(map[string]any)["id"].(string), comboNames) <
			laneRank(kept[j].(map[string]any)["id"].(string), comboNames)
	})
	return map[string]any{
		"status": result["status"],
		"body": map[string]any{
			"object":      body["object"],
			"mode":        body["mode"],
			"connections": body["connections"],
			"data":        kept,
		},
	}
}

type breakersState struct {
	Pairs []struct {
		Provider string `json:"provider"`
		Model    string `json:"model"`
		Failures int    `json:"failures"`
		Success  bool   `json:"success"`
	} `json:"pairs"`
}

// ModelsBreakersJSON records GET /api/model-breakers after
// driving the real registry: each pair records `failures`
// failures (default options: threshold 5, disable after 3
// cycles), then a success when asked. retryAfterMs is
// normalized to 0 (no timer) or 1 (timer running).
func ModelsBreakersJSON(state string) string {
	var st breakersState
	if !decode(state, &st) {
		return badState
	}
	modelbreaker.ResetAll()
	defer modelbreaker.ResetAll()
	seen := map[string]bool{}
	for _, pair := range st.Pairs {
		breaker := modelbreaker.BreakerFor(pair.Provider, pair.Model, modelbreaker.Options{})
		for range pair.Failures {
			breaker.RecordFailure()
		}
		key := strings.ToLower(pair.Provider) + "\x00" + strings.ToLower(pair.Model)
		if pair.Failures <= 0 && !pair.Success && !seen[key] {
			// A never-failed pair is idle-evicted by the
			// next BreakerFor create, so its presence would
			// depend on pair order; failure+success leaves
			// the same closed zero status, deterministically.
			breaker.RecordFailure()
			breaker.RecordSuccess()
		} else if pair.Success {
			breaker.RecordSuccess()
		}
		seen[key] = true
	}
	repo := db.NewRepo(nil)
	dash := dashboard.NewDashboardHandler(repo)
	result := call(dash.HandleGetModelBreakers, "/api/model-breakers")
	// The registry keeps reset pairs registered, so a recording
	// process that ran earlier cases would leak them into this
	// answer; keep only this state's pairs. Within a rank the
	// registry order is process history, so sort by pair.
	want := map[string]bool{}
	for _, pair := range st.Pairs {
		// Registry keys lowercase both halves and status
		// rows split the key at its first slash, so a
		// provider containing a slash reshapes the row.
		key := strings.ToLower(pair.Provider) + "/" + strings.ToLower(pair.Model)
		provider, model, _ := strings.Cut(key, "/")
		want[provider+"\x00"+model] = true
	}
	if body, ok := result["body"].(map[string]any); ok {
		if models, ok := body["models"].([]any); ok {
			kept := []any{}
			for _, raw := range models {
				entry, ok := raw.(map[string]any)
				if !ok {
					continue
				}
				provider, _ := entry["provider"].(string)
				model, _ := entry["model"].(string)
				if !want[provider+"\x00"+model] {
					continue
				}
				if retry, ok := entry["retryAfterMs"].(float64); ok && retry > 0 {
					entry["retryAfterMs"] = float64(1)
				}
				kept = append(kept, entry)
			}
			rank := func(entry map[string]any) int {
				switch entry["state"] {
				case "disabled":
					return 0
				case "cooling":
					return 1
				default:
					return 2
				}
			}
			sort.SliceStable(kept, func(i, j int) bool {
				a, b := kept[i].(map[string]any), kept[j].(map[string]any)
				if rank(a) != rank(b) {
					return rank(a) < rank(b)
				}
				if a["provider"] != b["provider"] {
					return a["provider"].(string) < b["provider"].(string)
				}
				return a["model"].(string) < b["model"].(string)
			})
			body["models"] = kept
		}
	}
	return canonical(result)
}

type consoleState struct {
	Lines []struct {
		Level string `json:"level"`
		Msg   string `json:"msg"`
	} `json:"lines"`
	Level      string   `json:"level"`
	TailLines  []string `json:"tailLines"`
	TailLimit  int      `json:"tailLimit"`
	ParseLevel string   `json:"parseLevel"`
}

// ModelsConsoleJSON records the console-log reads: GET
// /api/translator/console-logs, GET .../level and the SSE
// stream's init frame (context pre-cancelled, so the handler
// writes the buffered init frame and returns), plus
// log.TailFileLines over a seeded temp file and
// log.ParseLevel. Entry times are normalized to "<time>".
func ModelsConsoleJSON(state string) string {
	var st consoleState
	if !decode(state, &st) {
		return badState
	}
	log.ClearConsoleLogs()
	defer log.ClearConsoleLogs()
	previous := log.GetLevel()
	defer log.SetLevel(previous)
	log.SetLevel(log.LevelDebug)
	for _, line := range st.Lines {
		switch line.Level {
		case "debug":
			log.Debug("record", line.Msg)
		case "warn":
			log.Warn("record", line.Msg)
		case "error":
			log.Error("record", line.Msg)
		default:
			log.Info("record", line.Msg)
		}
	}
	if lvl, ok := log.ParseLevel(st.Level); ok {
		log.SetLevel(lvl)
	}

	get := call(HandleConsoleLogsGet, "/api/translator/console-logs")
	level := call(HandleConsoleLogsLevelGet, "/api/translator/console-logs/level")

	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	streamReq := httptest.NewRequest(http.MethodGet,
		"/api/translator/console-logs/stream", nil).WithContext(ctx)
	streamRec := httptest.NewRecorder()
	HandleConsoleLogsStream(streamRec, streamReq)
	stream := canonicalStream(normalizeConsoleTimes(streamRec.Body.String()))

	// Tail over a seeded file (missing file when no lines and
	// limit asks for the missing-file form via tailLimit < 0).
	tailPath := ""
	if st.TailLimit >= 0 {
		tmp, err := os.CreateTemp("", "models-console-*.log")
		if err == nil {
			tailPath = tmp.Name()
			for _, line := range st.TailLines {
				_, _ = tmp.WriteString(line + "\n")
			}
			_ = tmp.Close()
			defer func() { _ = os.Remove(tailPath) }()
		}
	} else {
		tailPath = "/nonexistent/models-console-missing.log"
	}
	limit := st.TailLimit
	if limit < 0 {
		limit = -limit
	}
	tail, tailErr := log.TailFileLines(tailPath, limit)
	if tail == nil {
		tail = []string{}
	}

	parsed, parseOK := log.ParseLevel(st.ParseLevel)
	return canonical(map[string]any{
		"get":         normalizeConsoleValue(get),
		"level":       level,
		"stream":      stream,
		"tail":        tail,
		"tailError":   tailErr != nil,
		"parseLevel":  parsed.String(),
		"parseOK":     parseOK,
		"levelString": log.LevelString(),
	})
}

// normalizeConsoleValue rewrites every entry "time" in the
// decoded GET body to the placeholder.
func normalizeConsoleValue(result map[string]any) map[string]any {
	if body, ok := result["body"].(map[string]any); ok {
		if logs, ok := body["logs"].([]any); ok {
			for _, raw := range logs {
				if entry, ok := raw.(map[string]any); ok {
					entry["time"] = "<time>"
				}
			}
		}
	}
	return result
}

// normalizeConsoleTimes rewrites the "time":"..." values in
// raw SSE frames to the placeholder.
func normalizeConsoleTimes(frames string) string {
	var b strings.Builder
	for {
		idx := strings.Index(frames, `"time":"`)
		if idx < 0 {
			b.WriteString(frames)
			return b.String()
		}
		b.WriteString(frames[:idx])
		b.WriteString(`"time":"<time>"`)
		rest := frames[idx+len(`"time":"`):]
		end := strings.IndexByte(rest, '"')
		if end < 0 {
			return b.String()
		}
		frames = rest[end+1:]
	}
}

// sortCustom orders the custom-models list by canonical form:
// the handler iterates the kv map, so its order is unspecified.
func sortCustom(result map[string]any) map[string]any {
	if body, ok := result["body"].(map[string]any); ok {
		if models, ok := body["models"].([]any); ok {
			sort.Slice(models, func(i, j int) bool {
				return canonical(models[i]) < canonical(models[j])
			})
		}
	}
	return result
}

func laneRank(id string, comboNames map[string]bool) int {
	switch {
	case strings.HasPrefix(id, "oc/"):
		return 1
	case strings.HasPrefix(id, "kc/"):
		return 2
	default:
		return 0
	}
}

// canonicalStream re-emits each SSE data frame with sorted
// keys: the handler marshals a Go map, whose key order is
// randomized per call.
func canonicalStream(frames string) string {
	var out strings.Builder
	for _, frame := range strings.Split(frames, "\n\n") {
		if frame == "" {
			continue
		}
		if payload, ok := strings.CutPrefix(frame, "data: "); ok {
			var generic any
			if err := json.Unmarshal([]byte(payload), &generic); err == nil {
				out.WriteString("data: " + canonical(generic) + "\n\n")
				continue
			}
		}
		out.WriteString(frame + "\n\n")
	}
	return out.String()
}
