package upstreams

// Recording scaffolding for 9router-rs Kilo unit (rust-anything).
// Throwaway copy only; real bansos-router-go never modified.

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"net/http"
	"net/http/httptest"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
)

var errKiloInvalidJSON = errors.New("invalid JSON input")

func kiloParseOrUndefined(s string) (jsonv.Value, error) {
	if s == "" {
		return jsonv.Undefined(), nil
	}
	v, err := jsonv.Parse([]byte(s))
	if err != nil {
		return jsonv.Null(), errKiloInvalidJSON
	}
	return v, nil
}

// KiloIsFreeJSON records IsFreeKiloModel.
func KiloIsFreeJSON(modelJSON string) (bool, error) {
	m, err := kiloParseOrUndefined(modelJSON)
	if err != nil {
		return false, err
	}
	return IsFreeKiloModel(m)
}

// KiloIsChatJSON records IsChatKiloModel.
func KiloIsChatJSON(modelJSON string) (bool, error) {
	m, err := kiloParseOrUndefined(modelJSON)
	if err != nil {
		return false, err
	}
	return IsChatKiloModel(m)
}

// KiloModelJSON records KiloModel; paid is "", "true" or "false".
func KiloModelJSON(modelJSON string, paid string) (string, error) {
	m, err := kiloParseOrUndefined(modelJSON)
	if err != nil {
		return "", err
	}
	var paidPtr *bool
	if paid != "" {
		b := paid == "true"
		paidPtr = &b
	}
	def, err := KiloModel(m, paidPtr)
	if err != nil {
		return "", err
	}
	return def.String(), nil
}

// KiloCatalogJSON records FetchCatalog against a local test server
// returning status+body, with the given extra model ids (JSON array
// of strings). Output is the ModelDef array as jsonv, or "null" for
// ok=false.
func KiloCatalogJSON(status int64, body string, extraJSON string) string {
	var extra []string
	if extraJSON != "" {
		if err := json.Unmarshal([]byte(extraJSON), &extra); err != nil {
			return "null"
		}
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(int(status))
		_, _ = w.Write([]byte(body))
	}))
	defer srv.Close()
	u := newKiloUpstream(srv.Client(), "", extra)
	u.catalogURL = srv.URL
	models, ok := u.FetchCatalog(context.Background())
	if !ok {
		return "null"
	}
	items := make([]jsonv.Value, len(models))
	for i, m := range models {
		items[i] = m.ToJSONV()
	}
	return jsonv.Array(items...).String()
}

// KiloConfigJSON records newKiloUpstream config resolution: explicit
// apiKey/models arguments plus KILO_* env values (envJSON object;
// absent key = unset). Output: headers, extraIDs, paceMs (string,
// "NaN" when unparsable), chat/catalog URLs.
func KiloConfigJSON(apiKey string, modelsJSON string, envJSON string) string {
	var models []string
	if modelsJSON != "" {
		_ = json.Unmarshal([]byte(modelsJSON), &models)
	}
	env := map[string]string{}
	if envJSON != "" {
		_ = json.Unmarshal([]byte(envJSON), &env)
	}
	for _, key := range []string{"KILO_API_KEY", "KILO_MODELS", "KILO_FREE_PACE_MS"} {
		if v, ok := env[key]; ok {
			_ = os.Setenv(key, v)
		} else {
			_ = os.Unsetenv(key)
		}
	}
	u := newKiloUpstream(http.DefaultClient, apiKey, models)
	pace := strconv.FormatFloat(u.paceMs, 'g', -1, 64)
	if math.IsNaN(u.paceMs) {
		pace = "NaN"
	}
	out := map[string]any{
		"authorization": u.headers()["Authorization"],
		"userAgent":     u.headers()["User-Agent"],
		"extraIDs":      u.extraIDs,
		"paceMs":        pace,
		"chatURL":       u.ChatURL(),
		"catalogURL":    u.catalogURL,
		"id":            u.ID(),
		"kind":          u.Kind(),
		"relay":         u.RelayAllowed(),
		"responsesURL":  u.ResponsesURL(),
	}
	data, _ := json.Marshal(out)
	return string(data)
}

// KiloTransformJSON records TransformRequestBody (identity) +
// RetryShape (nil) over a Go-map body.
func KiloTransformJSON(bodyJSON string) string {
	var body map[string]any
	if err := json.Unmarshal([]byte(bodyJSON), &body); err != nil {
		return "null"
	}
	u := &kiloUpstream{}
	out := u.TransformRequestBody(body, ModelDef{})
	retry := u.RetryShape(body, ModelDef{})
	data, _ := json.Marshal(map[string]any{"body": out, "retryNil": retry == nil})
	return string(data)
}

// KiloPaceJSON records Pace branch behavior categorically (timing
// itself is not byte-recordable): paceMs as string float, paid flag,
// model id, ms since last free start, ctx already cancelled flag.
// Output: "immediate" | "waited" | "ctx-error".
func KiloPaceJSON(paceMs string, paid bool, id string, elapsedMs int64, cancelled bool) string {
	pace, err := strconv.ParseFloat(strings.TrimSpace(paceMs), 64)
	if err != nil {
		pace = math.NaN()
	}
	u := &kiloUpstream{paceMs: pace, paceToken: make(chan struct{}, 1)}
	u.lastFreeStart = time.Now().Add(-time.Duration(elapsedMs) * time.Millisecond)
	ctx := context.Background()
	if cancelled {
		var cancel context.CancelFunc
		ctx, cancel = context.WithCancel(ctx)
		cancel()
	}
	start := time.Now()
	err = u.Pace(ctx, ModelDef{ID: id, Paid: paid})
	if err != nil {
		return "ctx-error"
	}
	if time.Since(start) >= 100*time.Millisecond {
		return "waited"
	}
	return "immediate"
}
