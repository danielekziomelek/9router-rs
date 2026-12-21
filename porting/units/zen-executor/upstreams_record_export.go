package upstreams

// Recording scaffolding for 9router-rs unit 6 (rust-anything).
// Throwaway copy only.

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
)

// ZenTransformForRecord exposes the zen transform to the server
// recording wrapper.
func ZenTransformForRecord(body map[string]any, m ModelDef) map[string]any {
	return (&zenUpstream{}).TransformRequestBody(body, m)
}

// ZenCatalogFetchForRecord records FetchCatalog against local test
// servers returning the given listing/index status+body. Output is
// the JSON array of model IDs, or "null" when the fetch fails.
func ZenCatalogFetchForRecord(listingStatus int64, listingBody string, indexStatus int64, indexBody string) string {
	home, err := os.MkdirTemp("", "zen-ex-home")
	if err != nil {
		return "null"
	}
	defer os.RemoveAll(home)
	t.SetenvForRecord(home)
	_ = filepath.Join(home, "x")
	listing := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(int(listingStatus))
		_, _ = w.Write([]byte(listingBody))
	}))
	defer listing.Close()
	index := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(int(indexStatus))
		_, _ = w.Write([]byte(indexBody))
	}))
	defer index.Close()
	up := &zenUpstream{
		client: http.DefaultClient, modelsURL: listing.URL, indexURL: index.URL,
	}
	models, ok := up.FetchCatalog(context.Background())
	if !ok {
		return "null"
	}
	ids := make([]string, len(models))
	for i, m := range models {
		ids[i] = m.ID
	}
	data, _ := json.Marshal(ids)
	return string(data)
}

type recordEnv struct{}

var t = recordEnv{}

func (recordEnv) SetenvForRecord(home string) {
	_ = os.Setenv("HOME", home)
	_ = os.Unsetenv("BANSOS_OPENCODE_UA")
	_ = os.Unsetenv("BANSOS_ZEN_ROTATION")
}
