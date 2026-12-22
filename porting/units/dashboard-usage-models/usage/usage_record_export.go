// Recording wrappers for the dashboard-usage-models/usage
// unit, installed only into the throwaway recording copy (see
// make-original.sh in the unit) as part of package handlers —
// the usage stats/chart/dashboard/details handlers and their
// unexported helpers live here, and the dashboard handlers
// (cache, compression, api-keys, connection usage) are
// exported methods reached through a seeded temp database.
//
// Each export takes a state JSON string (synthetic activity
// events in 9router-rs's shape, plus query parameters, an
// injected now, and a timezone offset) and returns a JSON
// string. The adapter half of each wrapper translates events
// into the rows the Go writers would have written (success ->
// usageHistory + daily success + requestDetails success;
// error -> daily error + requestDetails error; zen/kilo ->
// opencode/kilocode provider+connection; kind -> endpoint);
// the recorded half is the original handler or fold running
// over those rows. Handlers that read the wall clock are fed
// rows shifted by whole days (calendar windows: today, daily
// rows, heatmap) or by the exact now-delta (sliding windows),
// and seeded timestamps/dates/labels in the response are
// normalized back to the state's, so recordings replay
// deterministically. TZ must be UTC in the recording process
// for the handler-backed wrappers (state tzOffsetSec 0);
// the pure period wrapper records other offsets.
package handlers

import (
	"database/sql"
	json "encoding/json/v2"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"sort"
	"strings"
	"time"

	"9router/proxy/internal/analyticsrange"
	"9router/proxy/internal/db"
	"9router/proxy/internal/dbtest"
	"9router/proxy/internal/handlers/dashboard"
	"9router/proxy/internal/usagetracker"
)

const badState = `{"error":"bad state"}`

const dayMs = 86_400_000

// canonical renders v as JSON with object keys sorted at
// every depth (encoding/json/v2 marshals maps in randomized
// order otherwise).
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

// --- state ---

type recordEvent struct {
	ID             int64  `json:"id"`
	Timestamp      int64  `json:"timestamp"`
	Kind           string `json:"kind"`
	Model          string `json:"model"`
	RequestedModel string `json:"requestedModel"`
	Upstream       string `json:"upstream"`
	InputTokens    int64  `json:"inputTokens"`
	OutputTokens   int64  `json:"outputTokens"`
	CachedTokens   *int64 `json:"cachedTokens"`
	DurationMs     int64  `json:"durationMs"`
	Status         string `json:"status"`
	StatusCode     *int64 `json:"statusCode"`
	FinishReason   string `json:"finishReason"`
	ToolCalls      *int64 `json:"toolCalls"`
	FailoverFrom   string `json:"failoverFrom"`
	Client         string `json:"client"`
}

type recordFlight struct {
	ID             int64  `json:"id"`
	Timestamp      int64  `json:"timestamp"`
	Client         string `json:"client"`
	Model          string `json:"model"`
	RequestedModel string `json:"requestedModel"`
	Upstream       string `json:"upstream"`
}

type recordState struct {
	Events       []recordEvent  `json:"events"`
	InFlight     []recordFlight `json:"inFlight"`
	Period       string         `json:"period"`
	Views        *string        `json:"views"`
	NowMs        int64          `json:"nowMs"`
	TzOffsetSec  int64          `json:"tzOffsetSec"`
	Limit        *string        `json:"limit"`
	Offset       *string        `json:"offset"`
	ID           string         `json:"id"`
	ConnectionID string         `json:"connectionId"`
	Page         *string        `json:"page"`
	CacheLimit   *string        `json:"cacheLimit"`
	Since        *string        `json:"since"`
	TrendHours   *string        `json:"trendHours"`
}

func decodeState(state string) (*recordState, bool) {
	var s recordState
	if err := json.Unmarshal([]byte(state), &s); err != nil {
		return nil, false
	}
	if len(s.Events) > 500 || len(s.InFlight) > 100 {
		return nil, false
	}
	if s.NowMs < 0 || s.NowMs > 4_102_444_800_000 {
		return nil, false
	}
	// Real zone offsets fit in a day; beyond that Go's
	// FixedZone arithmetic and the port's diverge.
	if s.TzOffsetSec < -86400 || s.TzOffsetSec > 86400 {
		return nil, false
	}
	seenIDs := map[string]bool{}
	for _, e := range s.Events {
		switch e.Kind {
		case "chat", "responses", "anthropic":
		default:
			return nil, false
		}
		if e.Status != "ok" && e.Status != "error" {
			return nil, false
		}
		if e.Timestamp < 0 || e.Timestamp > s.NowMs+7*dayMs {
			return nil, false
		}
		id := detailID(e)
		if seenIDs[id] {
			return nil, false
		}
		seenIDs[id] = true
	}
	return &s, true
}

// --- adapter mapping (mirrors dashboard_usage.rs) ---

func providerOf(upstream string) string {
	switch upstream {
	case "zen":
		return "opencode"
	case "kilo":
		return "kilocode"
	}
	return upstream
}

func connectionOf(upstream string) string {
	switch upstream {
	case "zen":
		return "opencode"
	case "kilo":
		return "kilocode"
	}
	return ""
}

func connectionName(id string) string {
	switch id {
	case "opencode":
		return "OpenCode Free"
	case "kilocode":
		return "Kilo Code"
	}
	return ""
}

func endpointOf(kind string) string {
	switch kind {
	case "chat":
		return "/v1/chat/completions"
	case "responses":
		return "/v1/responses"
	case "anthropic":
		return "/v1/messages"
	}
	return ""
}

func protocolOf(kind string) string {
	if kind == "anthropic" {
		return "Claude-Messages"
	}
	return "OpenAI-Chat"
}

func detailID(e recordEvent) string {
	return fmt.Sprintf("%d-%s", e.Timestamp, e.Model)
}

func cachedOf(e recordEvent) int64 {
	if e.CachedTokens == nil {
		return 0
	}
	return *e.CachedTokens
}

func rfc3339s(ms int64) string {
	return time.UnixMilli(ms).UTC().Format(time.RFC3339)
}

func rfc3339ms(ms int64) string {
	return time.UnixMilli(ms).UTC().Format("2006-01-02T15:04:05.000Z")
}

func utcDayKey(ms int64) string {
	return time.UnixMilli(ms).UTC().Format("2006-01-02")
}

// --- seeded temp database ---

type seededDB struct {
	repo    *db.Repo
	sqlDB   *sql.DB
	cleanup func()
	// replacements maps seeded timestamp/date strings in a
	// handler response back to the state's strings.
	replacements map[string]string
}

func openSeededDB() (*seededDB, bool) {
	tmp, err := os.CreateTemp("", "usage-record-*.sqlite")
	if err != nil {
		return nil, false
	}
	name := tmp.Name()
	tmp.Close()
	database, err := db.OpenDatabase(name)
	if err != nil {
		os.Remove(name)
		return nil, false
	}
	if err := dbtest.CreateTables(database); err != nil {
		database.Close()
		os.Remove(name)
		return nil, false
	}
	// dbtest's subset omits compressionAnalytics, which the
	// production schema (internal/db/schema_tables.go) has;
	// create it empty so the compression handler reads the
	// empty ledger instead of erroring.
	if _, err := database.Exec(`CREATE TABLE IF NOT EXISTS compressionAnalytics (
		id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL,
		provider TEXT, model TEXT, mode TEXT NOT NULL,
		originalTokens INTEGER NOT NULL, compressedTokens INTEGER NOT NULL,
		tokensSaved INTEGER NOT NULL, durationMs INTEGER DEFAULT 0,
		requestId TEXT, actualPromptTokens INTEGER DEFAULT 0,
		actualCompletionTokens INTEGER DEFAULT 0,
		actualTotalTokens INTEGER DEFAULT 0,
		actualCacheReadTokens INTEGER DEFAULT 0,
		actualCacheWriteTokens INTEGER DEFAULT 0,
		estimatedUsdSaved REAL DEFAULT 0, skipReason TEXT,
		rtkCategoryCounts TEXT DEFAULT '')`); err != nil {
		database.Close()
		os.Remove(name)
		return nil, false
	}
	seed := &seededDB{
		repo:         db.NewRepo(database),
		sqlDB:        database,
		replacements: map[string]string{},
		cleanup: func() {
			database.Close()
			os.Remove(name)
		},
	}
	// The synthetic keyless-lane connections.
	for _, conn := range []struct{ id, name string }{
		{"opencode", "OpenCode Free"},
		{"kilocode", "Kilo Code"},
	} {
		_, err := database.Exec(
			`INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt)
			 VALUES (?, ?, 'none', ?, 1, 1, '{}', '2026-01-01', '2026-01-01')`,
			conn.id, conn.id, conn.name)
		if err != nil {
			seed.cleanup()
			return nil, false
		}
	}
	return seed, true
}

// noteReplacement records the seeded->state string mapping
// for one event instant (both timestamp precisions and the
// UTC date).
func (seed *seededDB) noteReplacement(seedMs, stateMs int64) {
	seed.replacements[rfc3339s(seedMs)] = rfc3339s(stateMs)
	seed.replacements[rfc3339ms(seedMs)] = rfc3339ms(stateMs)
	seed.replacements[utcDayKey(seedMs)] = utcDayKey(stateMs)
}

// normalize walks a decoded handler response replacing seeded
// strings with state strings.
func (seed *seededDB) normalize(v any) any {
	switch t := v.(type) {
	case map[string]any:
		out := make(map[string]any, len(t))
		for k, value := range t {
			out[k] = seed.normalize(value)
		}
		return out
	case []any:
		out := make([]any, len(t))
		for i, value := range t {
			out[i] = seed.normalize(value)
		}
		return out
	case string:
		if replacement, ok := seed.replacements[t]; ok {
			return replacement
		}
		return t
	default:
		return v
	}
}

// seedRows writes the Go-writer rows for every event at
// seedMs(event) = event.Timestamp + shiftMs.
func (seed *seededDB) seedRows(events []recordEvent, shiftMs int64) bool {
	type bucket struct {
		Requests         int64  `json:"requests"`
		PromptTokens     int64  `json:"promptTokens"`
		CompletionTokens int64  `json:"completionTokens"`
		CachedTokens     int64  `json:"cachedTokens"`
		Cost             int64  `json:"cost"`
		Errors           int64  `json:"errors,omitempty"`
		Endpoint         string `json:"endpoint,omitempty"`
		RawModel         string `json:"rawModel,omitempty"`
		Provider         string `json:"provider,omitempty"`
		APIKey           string `json:"apiKey,omitempty"`
	}
	type dayRow struct {
		Requests             int64              `json:"requests"`
		PromptTokens         int64              `json:"promptTokens"`
		CompletionTokens     int64              `json:"completionTokens"`
		CachedTokens         int64              `json:"cachedTokens"`
		Cost                 int64              `json:"cost"`
		TotalPromptTokens    int64              `json:"totalPromptTokens"`
		TotalCompletionToken int64              `json:"totalCompletionTokens"`
		TotalRequests        int64              `json:"totalRequests"`
		Errors               int64              `json:"errors,omitempty"`
		ByProvider           map[string]*bucket `json:"byProvider"`
		ByModel              map[string]*bucket `json:"byModel"`
		ByAPIKey             map[string]*bucket `json:"byApiKey"`
		ByEndpoint           map[string]*bucket `json:"byEndpoint"`
		ByAccount            map[string]*bucket `json:"byAccount"`
	}
	days := map[string]*dayRow{}
	dayFor := func(key string) *dayRow {
		row, ok := days[key]
		if !ok {
			row = &dayRow{
				ByProvider: map[string]*bucket{},
				ByModel:    map[string]*bucket{},
				ByAPIKey:   map[string]*bucket{},
				ByEndpoint: map[string]*bucket{},
				ByAccount:  map[string]*bucket{},
			}
			days[key] = row
		}
		return row
	}
	bucketFor := func(m map[string]*bucket, key string) *bucket {
		b, ok := m[key]
		if !ok {
			b = &bucket{}
			m[key] = b
		}
		return b
	}

	ordered := append([]recordEvent(nil), events...)
	sort.SliceStable(ordered, func(i, j int) bool {
		if ordered[i].Timestamp != ordered[j].Timestamp {
			return ordered[i].Timestamp < ordered[j].Timestamp
		}
		return ordered[i].ID < ordered[j].ID
	})
	for _, e := range ordered {
		seedMs := e.Timestamp + shiftMs
		seed.noteReplacement(seedMs, e.Timestamp)
		provider := providerOf(e.Upstream)
		connectionID := connectionOf(e.Upstream)
		day := dayFor(utcDayKey(seedMs))
		day.Requests++
		day.TotalRequests++
		if e.Status == "ok" {
			day.PromptTokens += e.InputTokens
			day.CompletionTokens += e.OutputTokens
			day.CachedTokens += cachedOf(e)
			day.TotalPromptTokens += e.InputTokens
			day.TotalCompletionToken += e.OutputTokens
			add := func(b *bucket) {
				b.Requests++
				b.PromptTokens += e.InputTokens
				b.CompletionTokens += e.OutputTokens
				b.CachedTokens += cachedOf(e)
			}
			add(bucketFor(day.ByProvider, provider))
			modelBucket := bucketFor(day.ByModel, e.Model+"|"+provider)
			if modelBucket.RawModel == "" {
				modelBucket.RawModel = e.Model
				modelBucket.Provider = provider
			}
			add(modelBucket)
			apiKeyBucket := bucketFor(day.ByAPIKey, "local-no-key|"+e.Model+"|"+provider)
			apiKeyBucket.RawModel = e.Model
			apiKeyBucket.Provider = provider
			apiKeyBucket.APIKey = "local-no-key"
			add(apiKeyBucket)
			endpoint := endpointOf(e.Kind)
			endpointBucket := bucketFor(day.ByEndpoint, endpoint+"|"+e.Model+"|"+provider)
			if endpointBucket.Endpoint == "" {
				endpointBucket.Endpoint = endpoint
				endpointBucket.RawModel = e.Model
				endpointBucket.Provider = provider
			}
			add(endpointBucket)
			if connectionID != "" {
				accountBucket := bucketFor(day.ByAccount, connectionID)
				if accountBucket.RawModel == "" {
					accountBucket.RawModel = e.Model
					accountBucket.Provider = provider
				}
				add(accountBucket)
			}
			tokensJSON := fmt.Sprintf(
				`{"prompt_tokens":%d,"completion_tokens":%d,"cached_tokens":%d,"cache_creation_input_tokens":0,"reasoning_tokens":0}`,
				e.InputTokens, e.OutputTokens, cachedOf(e))
			if _, err := seed.sqlDB.Exec(
				`INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens)
				 VALUES (?, ?, ?, ?, '', ?, ?, ?, 0, 'success', ?)`,
				rfc3339s(seedMs), provider, e.Model, connectionID, endpointOf(e.Kind),
				e.InputTokens, e.OutputTokens, tokensJSON); err != nil {
				return false
			}
		} else {
			day.Errors++
			providerBucket := bucketFor(day.ByProvider, provider)
			providerBucket.Requests++
			providerBucket.Errors++
			modelBucket := bucketFor(day.ByModel, e.Model+"|"+provider)
			modelBucket.Requests++
			modelBucket.Errors++
			if modelBucket.RawModel == "" {
				modelBucket.RawModel = e.Model
				modelBucket.Provider = provider
			}
		}
		// requestDetails row (success and error).
		status := "success"
		if e.Status != "ok" {
			status = "error"
		}
		account := connectionName(connectionID)
		if account == "" {
			account = "Default"
		}
		payload := map[string]any{
			"id":             detailID(e),
			"provider":       provider,
			"model":          e.Model,
			"requestedModel": e.RequestedModel,
			"connectionId":   connectionID,
			"connName":       connectionName(connectionID),
			"connEmail":      "",
			"account":        account,
			"apiKey":         "",
			"combo":          "",
			"protocol":       protocolOf(e.Kind),
			"cacheSource":    map[bool]string{true: "Upstream (Provider)", false: "None"}[cachedOf(e) > 0],
			"status":         status,
			"timestamp":      rfc3339ms(seedMs),
			"startedAt":      rfc3339ms(seedMs - e.DurationMs),
			"endedAt":        rfc3339ms(seedMs),
			"latency":        map[string]any{"ttft": 0, "total": e.DurationMs},
			"tokens": map[string]any{
				"prompt_tokens":               e.InputTokens,
				"completion_tokens":           e.OutputTokens,
				"cached_tokens":               cachedOf(e),
				"cache_creation_input_tokens": 0,
				"reasoning_tokens":            0,
			},
			"cost":    0,
			"request": map[string]any{"messages": []any{}},
		}
		seed.noteReplacement(seedMs-e.DurationMs, e.Timestamp-e.DurationMs)
		if e.Status == "ok" {
			payload["response"] = map[string]any{"content": ""}
		} else {
			message := e.FinishReason
			if message == "" {
				message = "request failed"
			}
			statusCode := int64(502)
			if e.StatusCode != nil {
				statusCode = *e.StatusCode
			}
			payload["response"] = map[string]any{
				"error": message, "status": statusCode, "content": "",
			}
		}
		payloadJSON, err := json.Marshal(payload)
		if err != nil {
			return false
		}
		if _, err := seed.sqlDB.Exec(
			`INSERT INTO requestDetails (id, timestamp, provider, model, connectionId, status, data)
			 VALUES (?, ?, ?, ?, ?, ?, ?)`,
			detailID(e), rfc3339ms(seedMs), provider, e.Model, connectionID, status,
			string(payloadJSON)); err != nil {
			return false
		}
	}
	for key, row := range days {
		data, err := json.Marshal(row)
		if err != nil {
			return false
		}
		if _, err := seed.sqlDB.Exec(
			`INSERT INTO usageDaily (dateKey, data) VALUES (?, ?)`, key, string(data)); err != nil {
			return false
		}
	}
	return true
}

// wholeDayShift shifts state time to wall time by whole days
// (calendar windows preserved); exactShift by the exact delta
// (sliding windows preserved).
func wholeDayShift(stateNowMs int64) int64 {
	wall := time.Now().UnixMilli()
	return ((wall - stateNowMs) / dayMs) * dayMs
}

func exactShift(stateNowMs int64) int64 {
	return time.Now().UnixMilli() - stateNowMs
}

func callHandler(handler http.HandlerFunc, target string) (int, any) {
	req := httptest.NewRequest(http.MethodGet, target, nil)
	rec := httptest.NewRecorder()
	handler(rec, req)
	var body any
	if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
		return rec.Code, nil
	}
	return rec.Code, body
}

// querySafe reports whether a state string can ride a query
// string verbatim (the recording builds handler targets by
// concatenation).
func querySafe(values ...*string) bool {
	for _, value := range values {
		if value == nil {
			continue
		}
		for _, c := range *value {
			ok := c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' ||
				c >= '0' && c <= '9' || c == ',' || c == '.' ||
				c == '_' || c == '-'
			if !ok {
				return false
			}
		}
	}
	return true
}

// --- exports ---

// UsagePeriodJSON records the period resolvers:
// resolveUsagePeriod, parseChartPeriod, detailsSince,
// parseUsageStatsViews and analyticsrange.Resolve.
func UsagePeriodJSON(state string) string {
	s, ok := decodeState(state)
	if !ok {
		return badState
	}
	loc := time.FixedZone("", int(s.TzOffsetSec))
	now := time.UnixMilli(s.NowMs).In(loc)
	window := resolveUsagePeriod(s.Period, now)
	kind, count := parseChartPeriod(s.Period)
	viewsRaw := ""
	if s.Views != nil {
		viewsRaw = *s.Views
	}
	views := parseUsageStatsViews(viewsRaw)
	analytics := analyticsrange.Resolve(s.Period, now)
	var sinceMs any
	if !window.since.IsZero() {
		sinceMs = window.since.UnixMilli()
	}
	var cutoffMs any
	if !analytics.Unbounded() {
		cutoffMs = analytics.Cutoff().UnixMilli()
	}
	return canonical(map[string]any{
		"daily":        window.daily,
		"days":         window.days,
		"sinceMs":      sinceMs,
		"chartKind":    kind,
		"chartCount":   count,
		"detailsSince": detailsSince(s.Period, now),
		"views": map[string]any{
			"provider": views.provider,
			"model":    views.model,
			"account":  views.account,
			"apiKey":   views.apiKey,
			"endpoint": views.endpoint,
		},
		"analytics": map[string]any{
			"cutoffMs":  cutoffMs,
			"hours":     analytics.Hours(),
			"unbounded": analytics.Unbounded(),
			"label":     analytics.Label(s.Period),
		},
	})
}

// UsageStatsJSON records GET /api/usage/stats. Daily windows
// run the real handler over seeded rows (whole-day shift);
// raw windows run the original fold (foldRow +
// applyRawAggregate + applyUsageStatsTotals) at the injected
// now, with active/recent/pending zeroed — those parts are
// recorded by the daily handler case and UsageStreamJSON,
// which share the same code in the port.
func UsageStatsJSON(state string) string {
	s, ok := decodeState(state)
	if !ok || s.TzOffsetSec != 0 || len(s.InFlight) > 0 ||
		!querySafe(&s.Period, s.Views) {
		return badState
	}
	for _, e := range s.Events {
		if e.Status != "ok" && e.Timestamp > s.NowMs-10_000 {
			return badState
		}
	}
	viewsRaw := ""
	if s.Views != nil {
		viewsRaw = *s.Views
	}
	now := time.UnixMilli(s.NowMs).UTC()
	window := resolveUsagePeriod(s.Period, now)
	if window.daily {
		seed, ok := openSeededDB()
		if !ok {
			return badState
		}
		defer seed.cleanup()
		if !seed.seedRows(s.Events, wholeDayShift(s.NowMs)) {
			return badState
		}
		target := "/api/usage/stats?period=" + s.Period
		if s.Views != nil {
			target += "&views=" + *s.Views
		}
		code, body := callHandler(HandleUsageStats(seed.repo), target)
		if code != http.StatusOK || body == nil {
			return badState
		}
		return canonical(seed.normalize(body))
	}
	// Raw fold at the injected now.
	agg := newRawAggregate()
	historySince := window.since.Truncate(time.Second).UnixMilli()
	ordered := append([]recordEvent(nil), s.Events...)
	sort.SliceStable(ordered, func(i, j int) bool {
		if ordered[i].Timestamp != ordered[j].Timestamp {
			return ordered[i].Timestamp < ordered[j].Timestamp
		}
		return ordered[i].ID < ordered[j].ID
	})
	for _, e := range ordered {
		if e.Status != "ok" || e.Timestamp < historySince {
			continue
		}
		agg.foldRow(db.UsageHistoryRow{
			Timestamp:        rfc3339s(e.Timestamp),
			Provider:         providerOf(e.Upstream),
			Model:            e.Model,
			ConnectionID:     connectionOf(e.Upstream),
			Endpoint:         endpointOf(e.Kind),
			PromptTokens:     int(e.InputTokens),
			CompletionTokens: int(e.OutputTokens),
			Status:           "success",
			Tokens:           fmt.Sprintf(`{"cached_tokens":%d}`, cachedOf(e)),
		})
	}
	resp := &UsageStatsResponse{
		ByProvider: make(map[string]ProviderUsageItem),
		ByModel:    make(map[string]ModelUsageItem),
		ByAccount:  make(map[string]AccountUsageItem),
		ByApiKey:   make(map[string]ApiKeyUsageItem),
		ByEndpoint: make(map[string]EndpointUsageItem),
	}
	connMap := map[string]string{
		"opencode": "OpenCode Free",
		"kilocode": "Kilo Code",
	}
	views := parseUsageStatsViews(viewsRaw)
	applyRawAggregate(resp, agg, map[string]string{}, connMap, map[string]string{}, views)
	for _, e := range s.Events {
		if e.Status != "ok" && e.Timestamp >= window.since.UnixMilli() {
			resp.TotalErrors++
		}
	}
	// avgTps from the success detail rows (GetModelTPSSince
	// semantics over the adapter rows).
	if views.model && len(resp.ByModel) > 0 {
		type acc struct{ tokens, duration int64 }
		sums := map[string]*acc{}
		for _, e := range s.Events {
			if e.Status != "ok" || e.Timestamp < window.since.UnixMilli() {
				continue
			}
			if e.DurationMs <= 0 || e.OutputTokens <= 0 {
				continue
			}
			provider := providerOf(e.Upstream)
			for _, key := range []string{e.Model, e.Model + " (" + provider + ")"} {
				a := sums[key]
				if a == nil {
					a = &acc{}
					sums[key] = a
				}
				a.tokens += e.OutputTokens
				a.duration += e.DurationMs
			}
		}
		for key, item := range resp.ByModel {
			for _, lookup := range []string{key, item.RawModel} {
				if a, ok := sums[lookup]; ok && a.tokens > 0 && a.duration > 0 {
					tps := round1(float64(a.tokens) / (float64(a.duration) / 1000.0))
					if tps > 0 {
						item.AvgTps = &tps
						item.AvgSpeed = &tps
						resp.ByModel[key] = item
					}
					break
				}
			}
		}
	}
	applyUsageStatsTotals(resp)
	return canonical(resp)
}

// UsageChartJSON records GET /api/usage/chart. Calendar
// windows (today, daily, all) run the real handler over
// whole-day-shifted rows; sliding hourly windows over
// exact-shifted rows; month records parseChartPeriod only
// (its bucket count is the wall-clock day-of-month, which a
// recording cannot pin). Bucket labels normalize to
// bucket-<i> on both sides.
func UsageChartJSON(state string) string {
	s, ok := decodeState(state)
	if !ok || s.TzOffsetSec != 0 || !querySafe(&s.Period) {
		return badState
	}
	kind, count := parseChartPeriod(s.Period)
	if kind == "month" {
		return canonical(map[string]any{"chartKind": kind, "chartCount": count})
	}
	seed, ok := openSeededDB()
	if !ok {
		return badState
	}
	defer seed.cleanup()
	shift := wholeDayShift(s.NowMs)
	if kind == "24h" || kind == "hourly" {
		shift = exactShift(s.NowMs)
	}
	if !seed.seedRows(s.Events, shift) {
		return badState
	}
	code, body := callHandler(HandleUsageChart(seed.repo), "/api/usage/chart?period="+s.Period)
	if code != http.StatusOK {
		return badState
	}
	if buckets, isArray := body.([]any); isArray {
		for i, raw := range buckets {
			if bucket, isMap := raw.(map[string]any); isMap {
				bucket["label"] = fmt.Sprintf("bucket-%d", i)
			}
		}
	}
	return canonical(seed.normalize(body))
}

// UsageDashboardJSON records GET /api/usage/dashboard over
// whole-day-shifted seeded rows.
func UsageDashboardJSON(state string) string {
	s, ok := decodeState(state)
	if !ok || s.TzOffsetSec != 0 {
		return badState
	}
	seed, ok := openSeededDB()
	if !ok {
		return badState
	}
	defer seed.cleanup()
	if !seed.seedRows(s.Events, wholeDayShift(s.NowMs)) {
		return badState
	}
	code, body := callHandler(HandleUsageDashboard(seed.repo), "/api/usage/dashboard")
	if code != http.StatusOK || body == nil {
		return badState
	}
	return canonical(seed.normalize(body))
}

// UsageDetailsJSON records GET /api/usage/request-details.
// Calendar periods (absent, all, today) seed whole-day
// shifted; the rest exact-shifted.
func UsageDetailsJSON(state string) string {
	s, ok := decodeState(state)
	if !ok || s.TzOffsetSec != 0 || !querySafe(&s.Period, s.Limit, s.Offset) {
		return badState
	}
	seed, ok := openSeededDB()
	if !ok {
		return badState
	}
	defer seed.cleanup()
	shift := exactShift(s.NowMs)
	if s.Period == "" || s.Period == "all" || s.Period == "today" {
		shift = wholeDayShift(s.NowMs)
	}
	if !seed.seedRows(s.Events, shift) {
		return badState
	}
	target := "/api/usage/request-details?period=" + s.Period
	if s.Limit != nil {
		target += "&limit=" + *s.Limit
	}
	if s.Offset != nil {
		target += "&offset=" + *s.Offset
	}
	code, body := callHandler(HandleRequestDetails(seed.repo), target)
	if code != http.StatusOK || body == nil {
		return badState
	}
	return canonical(seed.normalize(body))
}

// UsageDetailJSON records GET /api/usage/request-details/{id}
// (found wrapping plus cached_tokens normalization, and the
// unknown-id 404 envelope).
func UsageDetailJSON(state string) string {
	s, ok := decodeState(state)
	if !ok || s.TzOffsetSec != 0 {
		return badState
	}
	seed, ok := openSeededDB()
	if !ok {
		return badState
	}
	defer seed.cleanup()
	if !seed.seedRows(s.Events, wholeDayShift(s.NowMs)) {
		return badState
	}
	req := httptest.NewRequest(http.MethodGet, "/api/usage/request-details/x", nil)
	req.SetPathValue("id", s.ID)
	rec := httptest.NewRecorder()
	HandleRequestDetail(seed.repo)(rec, req)
	var body any
	if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
		return badState
	}
	return canonical(map[string]any{
		"status": rec.Code,
		"body":   seed.normalize(body),
	})
}

// UsageStreamJSON records the SSE payload shape and grouping
// through a fresh usagetracker.Tracker (pending/active/
// recent dedupe/error provider), with connection names from
// the seeded synthetic connections.
func UsageStreamJSON(state string) string {
	s, ok := decodeState(state)
	if !ok {
		return badState
	}
	seed, ok := openSeededDB()
	if !ok {
		return badState
	}
	defer seed.cleanup()
	tracker := usagetracker.NewTracker()
	for _, flight := range s.InFlight {
		tracker.TrackPendingRequested(
			flight.RequestedModel, "", flight.Model,
			providerOf(flight.Upstream), connectionOf(flight.Upstream),
			true, false)
	}
	// Error provider: the newest error inside 10s of the
	// state now, reported through a dummy start/end pair.
	var newestError *recordEvent
	for i := range s.Events {
		e := &s.Events[i]
		if e.Status == "ok" || s.NowMs-e.Timestamp >= 10_000 {
			continue
		}
		if newestError == nil || e.Timestamp > newestError.Timestamp ||
			(e.Timestamp == newestError.Timestamp && e.ID > newestError.ID) {
			newestError = e
		}
	}
	if newestError != nil {
		provider := providerOf(newestError.Upstream)
		tracker.TrackPending("__record-dummy__", provider, "", true, false)
		tracker.TrackPending("__record-dummy__", provider, "", false, true)
	}
	ordered := append([]recordEvent(nil), s.Events...)
	sort.SliceStable(ordered, func(i, j int) bool {
		if ordered[i].Timestamp != ordered[j].Timestamp {
			return ordered[i].Timestamp < ordered[j].Timestamp
		}
		return ordered[i].ID < ordered[j].ID
	})
	for _, e := range ordered {
		status := "ok"
		if e.Status != "ok" {
			status = "error"
		}
		tracker.PushRecent(usagetracker.RecentRequest{
			Timestamp:        rfc3339s(e.Timestamp),
			Model:            e.Model,
			Provider:         providerOf(e.Upstream),
			PromptTokens:     int(e.InputTokens),
			CompletionTokens: int(e.OutputTokens),
			CachedTokens:     int(cachedOf(e)),
			Status:           status,
			RequestedModel:   e.RequestedModel,
			LatencyMs:        e.DurationMs,
			RequestID:        detailID(e),
		}, seed.repo)
	}
	payload := tracker.GetActiveState(seed.repo)
	// Active order is map iteration in Go; sort for a stable
	// recording (the port sorts the same way).
	sort.Slice(payload.ActiveRequests, func(i, j int) bool {
		a, b := payload.ActiveRequests[i], payload.ActiveRequests[j]
		if a.Account != b.Account {
			return a.Account < b.Account
		}
		if a.Model != b.Model {
			return a.Model < b.Model
		}
		return a.Provider < b.Provider
	})
	return canonical(payload)
}

// UsageEmptyJSON records the empty-state handlers on an
// empty seeded database: cache stats/entries, compression
// analytics, per-client-key usage, and per-connection usage
// for the synthetic connections (plus unknown/empty ids).
func UsageEmptyJSON(state string) string {
	s, ok := decodeState(state)
	if !ok || !querySafe(&s.Period, &s.ConnectionID, s.Page, s.CacheLimit, s.Since, s.TrendHours) {
		return badState
	}
	seed, ok := openSeededDB()
	if !ok {
		return badState
	}
	defer seed.cleanup()
	handler := &dashboard.DashboardHandler{Repo: seed.repo}
	param := func(value *string) string {
		if value == nil {
			return ""
		}
		return *value
	}
	cacheTarget := "/api/cache?period=" + s.Period +
		"&since=" + param(s.Since) + "&trendHours=" + param(s.TrendHours)
	cacheCode, cacheBody := callHandler(handler.HandleGetCache, cacheTarget)
	entriesTarget := "/api/cache/entries?page=" + param(s.Page) + "&limit=" + param(s.CacheLimit)
	entriesCode, entriesBody := callHandler(handler.HandleGetCacheEntries, entriesTarget)
	compressionTarget := "/api/analytics/compression?period=" + s.Period + "&since=" + param(s.Since)
	compressionCode, compressionBody := callHandler(handler.HandleGetCompressionAnalytics, compressionTarget)
	keysCode, keysBody := callHandler(handler.HandleGetUsageByAPIKey, "/api/usage/api-keys?period="+s.Period)
	// Connection usage through the path value, as chi sets it.
	connReq := httptest.NewRequest(http.MethodGet, "/api/usage/x", nil)
	connReq.SetPathValue("connectionId", s.ConnectionID)
	connRec := httptest.NewRecorder()
	handler.HandleGetConnectionUsage(connRec, connReq)
	var connBody any
	if err := json.Unmarshal(connRec.Body.Bytes(), &connBody); err != nil {
		return badState
	}
	// lastUpdated is the wall-clock read instant; normalize it
	// to the state now.
	if cacheMap, isMap := cacheBody.(map[string]any); isMap {
		if promptCache, isMap := cacheMap["promptCache"].(map[string]any); isMap {
			promptCache["lastUpdated"] = rfc3339s(s.NowMs)
		}
	}
	return canonical(map[string]any{
		"cache":       map[string]any{"status": cacheCode, "body": cacheBody},
		"entries":     map[string]any{"status": entriesCode, "body": entriesBody},
		"compression": map[string]any{"status": compressionCode, "body": compressionBody},
		"apiKeys":     map[string]any{"status": keysCode, "body": keysBody},
		"connection":  map[string]any{"status": connRec.Code, "body": connBody},
	})
}
