package server

// Recording wrappers for the combo-failover unit (throwaway copy
// only). Each takes one state JSON document, injects what the real
// forward path injects (catalog models, combos, security, headers,
// cooldown parks), calls the real decision cores, and returns
// deterministic JSON. Inline decision blocks (same-model retry,
// transient classification, 200-error envelope) are copied
// byte-for-byte in logic from forward(); timing outputs are
// categorical (ceil seconds) because cooldown remaining is
// wall-clock dependent.

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"sort"
	"strings"
	"time"

	"github.com/jamesandrs/bansos-router-go/internal/catalog"
	"github.com/jamesandrs/bansos-router-go/internal/config"
	"github.com/jamesandrs/bansos-router-go/internal/logger"
	"github.com/jamesandrs/bansos-router-go/internal/routing"
	"github.com/jamesandrs/bansos-router-go/internal/security"
	"github.com/jamesandrs/bansos-router-go/internal/upstreams"
)

type failUpstream struct{ id string }

func (u failUpstream) ID() string           { return u.id }
func (u failUpstream) Kind() string         { return "remote-keyless" }
func (u failUpstream) RelayAllowed() bool   { return true }
func (u failUpstream) ChatURL() string      { return "https://example.invalid/chat" }
func (u failUpstream) ResponsesURL() string { return "" }
func (u failUpstream) FetchCatalog(context.Context) ([]upstreams.ModelDef, bool) {
	return nil, false
}
func (u failUpstream) RequestHeaders(*upstreams.ModelDef, http.Header) map[string]string {
	return nil
}
func (u failUpstream) TransformRequestBody(body map[string]any, _ upstreams.ModelDef) map[string]any {
	return body
}
func (u failUpstream) RetryShape(map[string]any, upstreams.ModelDef) map[string]any { return nil }
func (u failUpstream) Pace(context.Context, upstreams.ModelDef) error               { return nil }

func failServer(models []upstreams.ModelDef, sec security.Config, cooling []string) *Server {
	ups := []upstreams.Upstream{
		failUpstream{"zen"}, failUpstream{"kilo"}, failUpstream{"llm7"},
		failUpstream{"ovh"}, failUpstream{"local"},
	}
	cat := catalog.New(ups, nil, sec)
	cat.Seed(models)
	for _, id := range cooling {
		cat.MarkRefused(id)
	}
	return &Server{cat: cat, log: logger.New("record", io.Discard)}
}

func failOut(value any) string {
	data, _ := json.Marshal(value)
	return string(data)
}

func failParse(state string, into any) bool {
	return json.Unmarshal([]byte(state), into) == nil
}

// FailFindComboJSON: findCombo + combo queue build (forward's
// resolution block) against a seeded catalog.
func FailFindComboJSON(state string) string {
	var in struct {
		Combos    []routing.Combo       `json:"combos"`
		Requested string                `json:"requested"`
		Catalog   []upstreams.ModelDef  `json:"catalog"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	s := failServer(in.Catalog, security.DefaultConfig(), nil)
	cat := s.Catalog()
	combo := findCombo(in.Combos, in.Requested, func(id string) bool {
		_, ok := cat.Resolve(id)
		return ok
	})
	if combo == nil {
		// single-model resolution outcome
		if m, ok := cat.Resolve(in.Requested); ok {
			return failOut(map[string]any{"found": nil, "queue": []string{m.ID}, "error": ""})
		}
		return failOut(map[string]any{"found": nil, "queue": []string{},
			"error": "unknown model: " + in.Requested})
	}
	comboQueue := []upstreams.ModelDef{}
	seen := map[string]bool{}
	for _, id := range combo.Models {
		if m, ok := cat.Resolve(id); ok && !seen[m.ID] {
			seen[m.ID] = true
			comboQueue = append(comboQueue, m)
		}
	}
	if len(comboQueue) == 0 {
		return failOut(map[string]any{"found": combo.Name, "queue": []string{},
			"error": fmt.Sprintf("combo %q has no available models (tried: %s)",
				combo.Name, strings.Join(combo.Models, ", "))})
	}
	queue := []string{}
	for _, m := range comboQueue {
		queue = append(queue, m.ID)
	}
	return failOut(map[string]any{"found": combo.Name, "queue": queue, "error": ""})
}

// FailSelectJSON: selectFailover (combo queue or closest-shape
// pick) with tried/cooling/security injected.
func FailSelectJSON(state string) string {
	var in struct {
		Current  upstreams.ModelDef   `json:"current"`
		Catalog  []upstreams.ModelDef `json:"catalog"`
		Tried    []string             `json:"tried"`
		Cooling  []string             `json:"cooling"`
		Security security.Config      `json:"security"`
		Allowed  bool                 `json:"allowed"`
		Queue    []upstreams.ModelDef `json:"queue"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	s := failServer(in.Catalog, in.Security, in.Cooling)
	tried := map[string]bool{}
	for _, id := range in.Tried {
		tried[id] = true
	}
	cfg := config.Config{Security: in.Security}
	next, ok := s.selectFailover(in.Current, failUpstream{in.Current.Source}, tried, cfg,
		in.Allowed, 429, time.Now(), "", in.Queue)
	if !ok {
		return failOut(map[string]any{"next": nil})
	}
	return failOut(map[string]any{"next": next.ID})
}

// FailRetryJSON: the inline same-model retry decision from forward.
func FailRetryJSON(state string) string {
	var in struct {
		Allowed       bool   `json:"allowed"`
		Status        int    `json:"status"`
		XShouldRetry  string `json:"xShouldRetry"`
		RetryAfter    string `json:"retryAfter"`
		RetryAfterMs  string `json:"retryAfterMs"`
		Retry         int    `json:"retry"`
		WaitedMs      int64  `json:"waitedMs"`
		MaxTimeoutSec int    `json:"maxTimeoutSeconds"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	header := http.Header{}
	if in.XShouldRetry != "" {
		header.Set("x-should-retry", in.XShouldRetry)
	}
	if in.RetryAfter != "" {
		header.Set("Retry-After", in.RetryAfter)
	}
	if in.RetryAfterMs != "" {
		header.Set("Retry-After-Ms", in.RetryAfterMs)
	}
	// --- copied decision block (forward, same-model retry) ---
	retryable := in.Allowed &&
		(in.Status == 429 || in.Status >= 500) &&
		header.Get("x-should-retry") != "false"
	if !retryable {
		return failOut(map[string]any{"retry": false})
	}
	retryMs, ok := retryAfterMs(header, "")
	if !ok {
		retryMs = min(int64(1000)<<in.Retry, 8000)
	}
	if in.WaitedMs+retryMs > int64(in.MaxTimeoutSec)*1000 {
		return failOut(map[string]any{"retry": false})
	}
	wait := max(retryMs, 250)
	// --- end copied block ---
	return failOut(map[string]any{"retry": true, "retryMs": retryMs, "waitMs": wait})
}

// FailTransientJSON: transient classification + cooldown mark from
// forward's error branch. waitSec is ceil(remaining/1000).
func FailTransientJSON(state string) string {
	var in struct {
		Status       int    `json:"status"`
		Code         string `json:"code"`
		Msg          string `json:"msg"`
		NeedsTools   bool   `json:"needsTools"`
		NeedsVision  bool   `json:"needsVision"`
		RetryAfter   string `json:"retryAfter"`
		RetryAfterMs string `json:"retryAfterMs"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	header := http.Header{}
	if in.RetryAfter != "" {
		header.Set("Retry-After", in.RetryAfter)
	}
	if in.RetryAfterMs != "" {
		header.Set("Retry-After-Ms", in.RetryAfterMs)
	}
	cat := catalog.New(nil, nil, security.DefaultConfig())
	// --- copied classification block (forward, error branch) ---
	refused := in.Status == 401 || in.Status == 403
	capability := (in.NeedsTools && toolsUnsupportedRE.MatchString(in.Msg)) ||
		(in.NeedsVision && visionUnsupported.MatchString(in.Msg))
	unavailable := in.Code == "unavailable_model"
	transientStatus := refused || unavailable || capability ||
		in.Status == 429 || in.Status >= 500
	if !transientStatus {
		return failOut(map[string]any{"transient": false})
	}
	var waitMs int64
	mark := "none"
	switch {
	case unavailable:
		cat.MarkRateLimited("m", 5*60_000)
		waitMs = 5 * 60_000
		mark = "rateLimited"
	case refused:
		cat.MarkRefused("m")
		waitMs = cat.CooldownRemainingMs("m")
		mark = "refused"
	case in.Status == 429:
		ms, _ := retryAfterMs(header, in.Msg)
		cat.MarkRateLimited("m", int(ms))
		waitMs = cat.CooldownRemainingMs("m")
		mark = "rateLimited"
	case in.Status >= 500:
		waitMs = 5_000
	}
	// --- end copied block ---
	return failOut(map[string]any{
		"transient": true, "mark": mark,
		"waitSec": (waitMs + 999) / 1000,
		"cooling": cat.IsCoolingDown("m"),
	})
}

// FailCapabilityJSON: declaredToolNames/hasImageInput/incapable.
func FailCapabilityJSON(state string) string {
	var in struct {
		Body  map[string]any     `json:"body"`
		Model upstreams.ModelDef `json:"model"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	needsTools := len(declaredToolNames(in.Body)) > 0
	needsVision := hasImageInput(in.Body)
	incapable := (needsTools && in.Model.SupportsTools != nil && !*in.Model.SupportsTools) ||
		(needsVision && !hasImage(in.Model))
	what := "tool calls"
	if needsVision && !hasImage(in.Model) {
		what = "image input"
	}
	names := []string{}
	for name := range declaredToolNames(in.Body) {
		names = append(names, name)
	}
	sort.Strings(names)
	return failOut(map[string]any{
		"needsTools": needsTools, "needsVision": needsVision,
		"incapable": incapable, "what": what,
		"toolNames": names, "hasImage": hasImage(in.Model),
	})
}

// FailCooldownJSON: catalog cooldown ops in sequence; remaining
// reported as ceil seconds (categorical timing).
func FailCooldownJSON(state string) string {
	var in struct {
		Ops []struct {
			Op string `json:"op"`
			ID string `json:"id"`
			Ms int    `json:"ms"`
		} `json:"ops"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	cat := catalog.New(nil, nil, security.DefaultConfig())
	out := []any{}
	for _, op := range in.Ops {
		switch op.Op {
		case "rate":
			cat.MarkRateLimited(op.ID, op.Ms)
		case "refused":
			cat.MarkRefused(op.ID)
		}
		out = append(out, map[string]any{
			"cooling":      cat.IsCoolingDown(op.ID),
			"remainingSec": (cat.CooldownRemainingMs(op.ID) + 999) / 1000,
		})
	}
	return failOut(map[string]any{"results": out})
}

// FailEnvelopeJSON: the 200-error-envelope check from forward.
func FailEnvelopeJSON(state string) string {
	var in struct {
		Body        string `json:"body"`
		ContentType string `json:"contentType"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	// --- copied envelope block (forward) ---
	if strings.Contains(in.ContentType, "json") {
		var peek map[string]any
		if json.Unmarshal([]byte(in.Body), &peek) == nil {
			if e, hasErr := peek["error"]; hasErr && e != nil {
				if _, hasChoices := peek["choices"]; !hasChoices {
					msg := "upstream returned an error under HTTP 200"
					if em, ok := e.(map[string]any); ok {
						if m, ok := em["message"].(string); ok {
							msg = m
						}
					}
					return failOut(map[string]any{"message": msg})
				}
			}
		}
	}
	// --- end copied block ---
	return failOut(map[string]any{"message": nil})
}

// FailPeekJSON: real peekStreamError over a buffered body.
func FailPeekJSON(state string) string {
	var in struct {
		Body        string `json:"body"`
		ContentType string `json:"contentType"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	res := &http.Response{
		StatusCode: 200,
		Header:     http.Header{"Content-Type": {in.ContentType}},
		Body:       io.NopCloser(strings.NewReader(in.Body)),
	}
	_, msg := peekStreamError(res)
	return failOut(map[string]any{"message": msg})
}

// FailAllowedJSON: failoverAllowed + security gates.
func FailAllowedJSON(state string) string {
	var in struct {
		Header   string          `json:"header"`
		Security security.Config `json:"security"`
		Upstream string          `json:"upstream"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	return failOut(map[string]any{
		"failoverAllowed": in.Header != "1" && in.Security.CrossProviderFailoverAllowed(),
		"crossProvider":   in.Security.CrossProviderFailoverAllowed(),
		"upstreamAllowed": in.Security.UpstreamAllowed(in.Upstream),
		"strict":          in.Security.Strict(),
	})
}

// FailMaxAttemptsJSON: attempt budget from queue length.
func FailMaxAttemptsJSON(state string) string {
	var in struct {
		QueueLen int `json:"queueLen"`
	}
	if !failParse(state, &in) {
		return failOut(map[string]any{"error": "bad state"})
	}
	return failOut(map[string]any{"maxAttempts": max(maxFailoverRetries, in.QueueLen-1)})
}
