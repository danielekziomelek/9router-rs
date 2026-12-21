package server

// Recording scaffolding for 9router-rs unit 2 (rust-anything). This file
// exists only in a throwaway copy of bansos-router-go: ordered.go's
// functions are unexported and take any/map[string]any, so they cannot be
// bridged directly. Each wrapper below calls the real original; the JSON
// text parameters are how synthetic bodies cross the bridge. Invalid or
// trailing-garbage JSON records as "" (ordered output always starts with
// "{" or another JSON token, never empty).

import (
	"encoding/json"
	"io"
	"net/http"
	"strings"

	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
)

func decodeUseNumber(s string, v any) bool {
	dec := json.NewDecoder(strings.NewReader(s))
	dec.UseNumber()
	if err := dec.Decode(v); err != nil {
		return false
	}
	var extra any
	return dec.Decode(&extra) == io.EOF
}

// OrderedMarshalJSON records orderedMarshalWithOrder over a body parsed
// with UseNumber (number literals preserved, as in production).
func OrderedMarshalJSON(bodyJSON string, order []string) string {
	var b map[string]any
	if !decodeUseNumber(bodyJSON, &b) {
		return ""
	}
	return string(orderedMarshalWithOrder(b, order, len(bodyJSON)))
}

// OrderedMarshalValueJSON records orderedMarshal (priority sort at every
// level) over any JSON value.
func OrderedMarshalValueJSON(valueJSON string) string {
	var v any
	if !decodeUseNumber(valueJSON, &v) {
		return ""
	}
	return string(orderedMarshal(v))
}

// OrderedBodyKeyOrder records withBodyKeyOrder's derivation: caller keys
// deduplicated in first-seen order, stream_options appended last when
// streaming and absent.
func OrderedBodyKeyOrder(keys []string, stream bool) []string {
	members := make([]jsonv.Member, 0, len(keys))
	for _, k := range keys {
		members = append(members, jsonv.Member{Key: k, Value: jsonv.Null()})
	}
	r, err := http.NewRequest(http.MethodPost, "http://record.invalid/", nil)
	if err != nil {
		return nil
	}
	withBodyKeyOrder(r, jsonv.Object(members...), stream)
	return bodyKeyOrder(r)
}

// OrderedMarshalFloat64 records appendOrdered's float64 fallback
// (encoding/json formatting), which parsed bodies never hit because
// UseNumber keeps literals — but transform-built bodies do.
func OrderedMarshalFloat64(x float64) string {
	return string(appendOrdered(nil, x))
}

// OrderedMarshalInt64 records appendOrdered's int64 path.
func OrderedMarshalInt64(x int64) string {
	return string(appendOrdered(nil, x))
}

// OrderedMarshalStringSlice records appendOrdered's fallback for typed
// slices (encoding/json, HTML escaping included).
func OrderedMarshalStringSlice(xs []string) string {
	return string(appendOrdered(nil, xs))
}

// OrderedMarshalStringMap records appendOrdered's fallback for typed
// maps (encoding/json: alphabetical keys, HTML escaping).
func OrderedMarshalStringMap(m map[string]string) string {
	return string(appendOrdered(nil, m))
}
