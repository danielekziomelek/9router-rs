package server

// Recording wrappers for the dashboard-read unit (throwaway copy
// only). Each takes one state JSON document, injects what the
// real daemon injects (config file contents, catalog models,
// relay state file, log file, activity events, uptime, peer
// address), calls the real read cores/handlers, and returns
// deterministic JSON: temp paths become placeholders, activity
// timestamps are shifted by whole days so window logic runs
// against the injected `now` in the injected fixed offset, and
// the doctor/status update+harness dependencies are pinned to
// the unported shapes (update null / absent, harnesses empty).
// Inline routing parameter parsing (usage/events/logs) is
// copied in logic from serve()/handleAdmin().

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/jamesandrs/bansos-router-go/internal/activity"
	"github.com/jamesandrs/bansos-router-go/internal/catalog"
	"github.com/jamesandrs/bansos-router-go/internal/config"
	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
	"github.com/jamesandrs/bansos-router-go/internal/logger"
	"github.com/jamesandrs/bansos-router-go/internal/security"
	"github.com/jamesandrs/bansos-router-go/internal/upstreams"
)

type dashUpstream struct {
	id      string
	models  []upstreams.ModelDef
	block   chan struct{}
	entered chan struct{}
}

func (u *dashUpstream) ID() string           { return u.id }
func (u *dashUpstream) Kind() string         { return "remote-keyless" }
func (u *dashUpstream) RelayAllowed() bool   { return true }
func (u *dashUpstream) ChatURL() string      { return "https://example.invalid/chat" }
func (u *dashUpstream) ResponsesURL() string { return "" }
func (u *dashUpstream) FetchCatalog(context.Context) ([]upstreams.ModelDef, bool) {
	if u.block != nil {
		u.entered <- struct{}{}
		<-u.block
	}
	return u.models, true
}
func (u *dashUpstream) RequestHeaders(*upstreams.ModelDef, http.Header) map[string]string {
	return nil
}
func (u *dashUpstream) TransformRequestBody(body map[string]any, _ upstreams.ModelDef) map[string]any {
	return body
}
func (u *dashUpstream) RetryShape(map[string]any, upstreams.ModelDef) map[string]any { return nil }
func (u *dashUpstream) Pace(context.Context, upstreams.ModelDef) error               { return nil }

func dashOut(value any) string {
	data, _ := json.Marshal(value)
	return string(data)
}

func dashParse(state string, into any) bool {
	return json.Unmarshal([]byte(state), into) == nil
}

func dashBad() string { return dashOut(map[string]any{"error": "bad state"}) }

// dashRelayDir points BANSOS_DIR at a temp dir holding the
// injected relay-state.json (or none) until cleanup runs.
func dashRelayDir(content *string) (cleanup func(), ok bool) {
	dir, err := os.MkdirTemp("", "dash-relay-*")
	if err != nil {
		return nil, false
	}
	if content != nil {
		if err := os.WriteFile(filepath.Join(dir, "relay-state.json"),
			[]byte(*content), 0o600); err != nil {
			_ = os.RemoveAll(dir)
			return nil, false
		}
	}
	old, had := os.LookupEnv("BANSOS_DIR")
	_ = os.Setenv("BANSOS_DIR", dir)
	return func() {
		if had {
			_ = os.Setenv("BANSOS_DIR", old)
		} else {
			_ = os.Unsetenv("BANSOS_DIR")
		}
		_ = os.RemoveAll(dir)
	}, true
}

func dashCatalog(ids []string, models []upstreams.ModelDef, sec security.Config,
	ready, refreshing bool) (*catalog.Catalog, func()) {
	ups := make([]upstreams.Upstream, 0, len(ids))
	var blocker *dashUpstream
	for _, id := range ids {
		up := &dashUpstream{id: id}
		for _, m := range models {
			if m.Source == id {
				up.models = append(up.models, m)
			}
		}
		// The blocker must be an upstream the refresh actually
		// fetches (strict allowlist), or entered never fires.
		if refreshing && blocker == nil && sec.UpstreamAllowed(id) {
			up.block = make(chan struct{})
			up.entered = make(chan struct{}, 1)
			blocker = up
		}
		ups = append(ups, up)
	}
	if refreshing && blocker == nil {
		// No injected upstream is fetchable (strict, none
		// allowed): hold the refresh on a dummy upstream the
		// catalog copy of the policy allows. It serves no
		// models and its id matches no model source, so
		// servable/counts are unchanged; health/status do not
		// expose upstream ids.
		blocker = &dashUpstream{id: "\x00dash-blocker",
			block: make(chan struct{}), entered: make(chan struct{}, 1)}
		ups = append(ups, blocker)
		sec.AllowedUpstreams = append(append([]string{}, sec.AllowedUpstreams...),
			blocker.id)
	}
	cat := catalog.New(ups, nil, sec)
	cat.Seed(models)
	if refreshing && blocker != nil {
		done := make(chan struct{})
		go func() {
			cat.Refresh(context.Background())
			close(done)
		}()
		<-blocker.entered
		return cat, func() {
			close(blocker.block)
			<-done
		}
	}
	if ready {
		cat.Refresh(context.Background())
	}
	return cat, func() {}
}

// DashViewsJSON: securityView + settingsView for one config.
func DashViewsJSON(state string) string {
	var in struct {
		Config config.Config `json:"config"`
	}
	if !dashParse(state, &in) {
		return dashBad()
	}
	return dashOut(map[string]any{
		"security": securityView(in.Config.Security),
		"settings": settingsView(in.Config),
	})
}

// DashConfigJSON: configView with the saved file contents,
// running config, upstream ids and flags injected.
func DashConfigJSON(state string) string {
	var in struct {
		SavedContent *string       `json:"savedContent"`
		Running      config.Config `json:"running"`
		Upstreams    []string      `json:"upstreams"`
		PortFlag     bool          `json:"portFlag"`
		BindFlag     bool          `json:"bindFlag"`
		Unsafe       bool          `json:"unsafe"`
		CanRestart   bool          `json:"canRestart"`
	}
	if !dashParse(state, &in) {
		return dashBad()
	}
	dir, err := os.MkdirTemp("", "dash-config-*")
	if err != nil {
		return dashBad()
	}
	defer func() { _ = os.RemoveAll(dir) }()
	file := filepath.Join(dir, "config.json")
	if in.SavedContent != nil {
		if err := os.WriteFile(file, []byte(*in.SavedContent), 0o600); err != nil {
			return dashBad()
		}
	}
	cat, done := dashCatalog(in.Upstreams, nil, in.Running.Security, false, false)
	defer done()
	s := &Server{cfg: in.Running, configFile: file, cat: cat,
		log: logger.New("record", io.Discard),
		portFlag: in.PortFlag, bindFlag: in.BindFlag, unsafe: in.Unsafe}
	if in.CanRestart {
		s.restartHook = func() {}
	}
	return strings.ReplaceAll(dashOut(s.configView()), file, "CONFIG_PATH")
}

// DashDoctorJSON: handleDoctor with update-check failing and no
// harness statuses (the unported doctor-lite shapes).
func DashDoctorJSON(state string) string {
	var in struct {
		Version       string          `json:"version"`
		ConfigContent *string         `json:"configContent"`
		Security      security.Config `json:"security"`
	}
	if !dashParse(state, &in) {
		return dashBad()
	}
	dir, err := os.MkdirTemp("", "dash-doctor-*")
	if err != nil {
		return dashBad()
	}
	defer func() { _ = os.RemoveAll(dir) }()
	file := filepath.Join(dir, "config.json")
	if in.ConfigContent != nil {
		if err := os.WriteFile(file, []byte(*in.ConfigContent), 0o600); err != nil {
			return dashBad()
		}
	}
	s := &Server{cfg: config.Config{Security: in.Security}, configFile: file,
		version: in.Version, log: logger.New("record", io.Discard)}
	s.checkUpdate = func() (jsonv.Value, error) {
		return jsonv.Null(), errors.New("update check not ported")
	}
	s.harnessStatuses = func() ([]jsonv.Value, error) {
		return nil, errors.New("harness setup not ported")
	}
	rec := httptest.NewRecorder()
	s.handleDoctor(rec, httptest.NewRequest("GET", "/bansos-go/doctor", nil))
	return strings.ReplaceAll(rec.Body.String(), file, "CONFIG_PATH")
}

// DashRelayJSON: relayView over the injected relay-state file.
func DashRelayJSON(state string) string {
	var in struct {
		Content  *string         `json:"content"`
		Security security.Config `json:"security"`
	}
	if !dashParse(state, &in) {
		return dashBad()
	}
	cleanup, ok := dashRelayDir(in.Content)
	if !ok {
		return dashBad()
	}
	defer cleanup()
	s := &Server{cfg: config.Config{Security: in.Security}}
	return dashOut(s.relayView())
}

type dashHealthState struct {
	Version       string               `json:"version"`
	UptimeSeconds int                  `json:"uptimeSeconds"`
	Port          int                  `json:"port"`
	Models        []upstreams.ModelDef `json:"models"`
	Upstreams     []string             `json:"upstreams"`
	Security      security.Config      `json:"security"`
	RelayContent  *string              `json:"relayContent"`
	Ready         bool                 `json:"ready"`
	Refreshing    bool                 `json:"refreshing"`
}

func dashHealthServer(in dashHealthState) (*Server, func(), bool) {
	cleanup, ok := dashRelayDir(in.RelayContent)
	if !ok {
		return nil, nil, false
	}
	cat, done := dashCatalog(in.Upstreams, in.Models, in.Security, in.Ready, in.Refreshing)
	s := &Server{
		cfg:     config.Config{Port: in.Port, Security: in.Security},
		cat:     cat,
		version: in.Version,
		log:     logger.New("record", io.Discard),
		// +500ms so int(elapsed) is the injected uptime exactly.
		startedAt: time.Now().Add(-time.Duration(in.UptimeSeconds)*time.Second - 500*time.Millisecond),
	}
	s.peekUpdate = func() (jsonv.Value, error) { return jsonv.Null(), nil }
	return s, func() { done(); cleanup() }, true
}

// DashHealthJSON: handleHealth over the injected catalog.
func DashHealthJSON(state string) string {
	var in dashHealthState
	if !dashParse(state, &in) {
		return dashBad()
	}
	s, cleanup, ok := dashHealthServer(in)
	if !ok {
		return dashBad()
	}
	defer cleanup()
	rec := httptest.NewRecorder()
	s.handleHealth(rec, httptest.NewRequest("GET", "/health", nil))
	return rec.Body.String()
}

// DashStatusJSON: handleStatus (peeked update pinned to null,
// so no `update` field) over the injected catalog.
func DashStatusJSON(state string) string {
	var in dashHealthState
	if !dashParse(state, &in) {
		return dashBad()
	}
	s, cleanup, ok := dashHealthServer(in)
	if !ok {
		return dashBad()
	}
	defer cleanup()
	rec := httptest.NewRecorder()
	s.handleStatus(rec, httptest.NewRequest("GET", "/bansos-go/status", nil))
	return rec.Body.String()
}

// DashLogsJSON: tailLines over the injected log contents with
// the handleAdmin lines-parameter parsing. repeat expands
// content into that many "<content>-<i>" lines (capped, so a
// fuzzed repeat cannot allocate unboundedly) to reach the
// 512KiB tail window from a small state.
func DashLogsJSON(state string) string {
	var in struct {
		Content *string `json:"content"`
		Repeat  int     `json:"repeat"`
		Query   string  `json:"query"`
	}
	if !dashParse(state, &in) {
		return dashBad()
	}
	dir, err := os.MkdirTemp("", "dash-logs-*")
	if err != nil {
		return dashBad()
	}
	defer func() { _ = os.RemoveAll(dir) }()
	file := filepath.Join(dir, "bansosd.log")
	if in.Content != nil || in.Repeat > 0 {
		var body strings.Builder
		if in.Repeat > 0 {
			repeat := min(in.Repeat, 300_000)
			base := ""
			if in.Content != nil {
				base = *in.Content
			}
			for i := 0; i < repeat; i++ {
				body.WriteString(base + "-" + strconv.Itoa(i) + "\n")
			}
		} else {
			body.WriteString(*in.Content)
		}
		if err := os.WriteFile(file, []byte(body.String()), 0o600); err != nil {
			return dashBad()
		}
	}
	req := httptest.NewRequest("GET", "/bansos-go/logs?"+in.Query, nil)
	// --- copied parameter parsing (handleAdmin logs) ---
	max := 200
	if n, err := strconv.Atoi(req.URL.Query().Get("lines")); err == nil && n > 0 {
		max = min(n, 2000)
	}
	// --- end copied block ---
	return dashOut(map[string]any{"path": "LOG_PATH", "lines": tailLines(file, max)})
}

type dashActivityState struct {
	Events        []activity.Event    `json:"events"`
	InFlight      []activity.InFlight `json:"inFlight"`
	Query         string              `json:"query"`
	Now           int64               `json:"now"`
	OffsetSeconds int                 `json:"offsetSeconds"`
}

// dashActivityStore imports the injected events into a real
// store in the injected fixed offset. Event timestamps shift
// by whole days so the window start lands on the same local
// date as the injected now; in-flight timestamps shift by the
// exact delta so their ages (the 120s prune) are preserved.
// Returns the store plus the event shift to undo on output.
func dashActivityStore(in dashActivityState) (*activity.Store, int64, int64, func(), bool) {
	oldLocal := time.Local
	time.Local = time.FixedZone("", in.OffsetSeconds)
	dir, err := os.MkdirTemp("", "dash-activity-*")
	if err != nil {
		time.Local = oldLocal
		return nil, 0, 0, nil, false
	}
	cleanup := func() {
		time.Local = oldLocal
		_ = os.RemoveAll(dir)
	}
	dayStart := func(ts int64) int64 {
		t := time.UnixMilli(ts).Local()
		return time.Date(t.Year(), t.Month(), t.Day(), 0, 0, 0, 0, time.Local).UnixMilli()
	}
	realNow := time.Now().UnixMilli()
	shift := dayStart(realNow) - dayStart(in.Now)
	events := make([]activity.Event, len(in.Events))
	for i, event := range in.Events {
		event.Timestamp += shift
		events[i] = event
	}
	store := activity.New(dir)
	store.ImportEvents(events, false)
	for _, flight := range in.InFlight {
		flight.Timestamp += realNow - in.Now
		store.StartRequest(flight)
	}
	return store, shift, realNow - in.Now, cleanup, true
}

// DashUsageJSON: act.Stats with the serve() window parsing.
func DashUsageJSON(state string) string {
	var in dashActivityState
	if !dashParse(state, &in) {
		return dashBad()
	}
	store, _, _, cleanup, ok := dashActivityStore(in)
	if !ok {
		return dashBad()
	}
	defer cleanup()
	req := httptest.NewRequest("GET", "/bansos-go/usage?"+in.Query, nil)
	// --- copied parameter parsing (serve usage) ---
	window := req.URL.Query().Get("window")
	if window == "" {
		window = "all"
	}
	// --- end copied block ---
	return dashOut(store.Stats(window))
}

// DashEventsJSON: act.GetEvents/GetInFlight with the serve()
// limit/window parsing; timestamps unshifted on output.
func DashEventsJSON(state string) string {
	var in dashActivityState
	if !dashParse(state, &in) {
		return dashBad()
	}
	store, shift, flightShift, cleanup, ok := dashActivityStore(in)
	if !ok {
		return dashBad()
	}
	defer cleanup()
	req := httptest.NewRequest("GET", "/bansos-go/events?"+in.Query, nil)
	// --- copied parameter parsing (serve events) ---
	limit := 100
	if n, err := strconv.Atoi(req.URL.Query().Get("limit")); err == nil && n > 0 {
		limit = min(n, 500)
	}
	window := req.URL.Query().Get("window")
	if window == "" {
		window = "all"
	}
	// --- end copied block ---
	events := store.GetEvents(limit, window)
	for i := range events {
		events[i].Timestamp -= shift
	}
	inFlight := store.GetInFlight()
	for i := range inFlight {
		inFlight[i].Timestamp -= flightShift
	}
	return dashOut(map[string]any{"events": events, "inFlight": inFlight})
}

// DashAdminJSON: handleAdmin loopback guard for GET config,
// with the peer address injected as RemoteAddr.
func DashAdminJSON(state string) string {
	var in struct {
		Peer string `json:"peer"`
	}
	if !dashParse(state, &in) {
		return dashBad()
	}
	dir, err := os.MkdirTemp("", "dash-admin-*")
	if err != nil {
		return dashBad()
	}
	defer func() { _ = os.RemoveAll(dir) }()
	file := filepath.Join(dir, "config.json")
	cat, done := dashCatalog([]string{"zen", "kilo"}, nil, security.DefaultConfig(), false, false)
	defer done()
	s := &Server{cfg: config.Default(), configFile: file, cat: cat,
		log: logger.New("record", io.Discard)}
	req := httptest.NewRequest("GET", "/bansos-go/config", nil)
	req.RemoteAddr = in.Peer
	rec := httptest.NewRecorder()
	s.handleAdmin(rec, req, "GET", "/bansos-go/config")
	body := strings.ReplaceAll(rec.Body.String(), file, "CONFIG_PATH")
	return fmt.Sprintf("%d %s", rec.Code, body)
}

// DashHarnessJSON: DetectHarness over injected headers.
func DashHarnessJSON(state string) string {
	var in struct {
		Claimed   string `json:"claimed"`
		UserAgent string `json:"userAgent"`
	}
	if !dashParse(state, &in) {
		return dashBad()
	}
	req := httptest.NewRequest("GET", "/v1/chat/completions", nil)
	if in.Claimed != "" {
		req.Header.Set("x-bansos-client", in.Claimed)
	}
	if in.UserAgent != "" {
		req.Header.Set("User-Agent", in.UserAgent)
	}
	return dashOut(map[string]any{"client": DetectHarness(req)})
}

// DashExtractUsageJSON: extractUsage over an injected body.
func DashExtractUsageJSON(state string) string {
	var in struct {
		Body json.RawMessage `json:"body"`
	}
	if !dashParse(state, &in) {
		return dashBad()
	}
	var body any
	if len(in.Body) > 0 {
		_ = json.Unmarshal(in.Body, &body)
	}
	usage := extractUsage(body)
	if usage == nil {
		return dashOut(map[string]any{"usage": nil})
	}
	return dashOut(map[string]any{"usage": map[string]any{
		"input": usage.input, "output": usage.output,
		"cached": usage.cached, "hasCached": usage.hasCached,
	}})
}
