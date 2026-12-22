package server

// Recording scaffolding for 9router-rs unit 6 (rust-anything).
// Throwaway copy only.

import (
	"encoding/json"
	"errors"
	"net/http"
	"regexp"
	"strconv"

	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
	"github.com/jamesandrs/bansos-router-go/internal/protocols"
	"github.com/jamesandrs/bansos-router-go/internal/upstreams"
)

var errInvalidJSONInput = errors.New("invalid JSON input")

func parseBody(bodyJSON string) (map[string]any, error) {
	var body map[string]any
	if err := json.Unmarshal([]byte(bodyJSON), &body); err != nil || body == nil {
		return nil, errInvalidJSONInput
	}
	return body, nil
}

func marshalBody(body map[string]any) (string, error) {
	data, err := json.Marshal(body)
	if err != nil {
		return "", errInvalidJSONInput
	}
	return string(data), nil
}

// ZenClampJSON records clampMaxTokens.
func ZenClampJSON(bodyJSON string, maxTokens int64, reasoning bool) (string, error) {
	body, err := parseBody(bodyJSON)
	if err != nil {
		return "", err
	}
	return marshalBody(clampMaxTokens(body, upstreams.ModelDef{
		MaxTokens: int(maxTokens), Reasoning: reasoning,
	}))
}

// ZenRetryAfterJSON records retryAfterMs; -1 when not ok.
func ZenRetryAfterJSON(retryAfter string, retryAfterMsHeader string, msg string) int64 {
	h := http.Header{}
	if retryAfter != "" {
		h.Set("Retry-After", retryAfter)
	}
	if retryAfterMsHeader != "" {
		h.Set("Retry-After-Ms", retryAfterMsHeader)
	}
	ms, ok := retryAfterMs(h, msg)
	if !ok {
		return -1
	}
	return ms
}

// ZenClientErrorJSON records forwardError.clientError + retryHeaders.
func ZenClientErrorJSON(status int64, typ string, message string, retryAfter int64) string {
	fe := &forwardError{
		status: int(status), typ: typ, message: message, retryAfterMs: retryAfter,
	}
	st, t, code, sec, retryable := fe.clientError()
	out := map[string]any{
		"status": st, "type": t, "code": code,
		"retryAfterSec": sec, "retryable": retryable,
		"headers": fe.retryHeaders(),
	}
	data, _ := json.Marshal(out)
	return string(data)
}

var zenMintedRE = regexp.MustCompile(`^(call|chatcmpl|msg|fc|resp)_[0-9a-z]+$`)

// zenNormalizeMinted replaces freshly minted ids (not present in the
// input) with per-kind placeholders preserving distinctness, as in
// the translator-responses unit.
func zenNormalizeMinted(out jsonv.Value, known map[string]bool) jsonv.Value {
	placeholders := map[string]string{}
	counts := map[string]int{}
	var walk func(v jsonv.Value) jsonv.Value
	walk = func(v jsonv.Value) jsonv.Value {
		switch v.Kind() {
		case jsonv.KindString:
			str, _ := v.AsString()
			if known[str] {
				return v
			}
			m := zenMintedRE.FindStringSubmatch(str)
			if m == nil {
				return v
			}
			if p, ok := placeholders[str]; ok {
				return jsonv.Str(p)
			}
			counts[m[1]]++
			p := m[1] + "_<minted" + strconv.Itoa(counts[m[1]]) + ">"
			placeholders[str] = p
			return jsonv.Str(p)
		case jsonv.KindArray:
			items := make([]jsonv.Value, 0, len(v.Items()))
			for _, item := range v.Items() {
				items = append(items, walk(item))
			}
			return jsonv.Array(items...)
		case jsonv.KindObject:
			members := make([]jsonv.Member, 0, len(v.Members()))
			for _, m := range v.Members() {
				members = append(members, jsonv.Member{Key: m.Key, Value: walk(m.Value)})
			}
			return jsonv.Object(members...)
		}
		return v
	}
	return walk(out)
}

func zenKnownStrings(v jsonv.Value, known map[string]bool) {
	switch v.Kind() {
	case jsonv.KindString:
		if str, ok := v.AsString(); ok {
			known[str] = true
		}
	case jsonv.KindArray:
		for _, item := range v.Items() {
			zenKnownStrings(item, known)
		}
	case jsonv.KindObject:
		for _, m := range v.Members() {
			known[m.Key] = true
			zenKnownStrings(m.Value, known)
		}
	}
}

// ZenAttemptPlanJSON replicates the Zen attempt build in forward():
// model set, clamp, transform, prompt_cache_key on responses wire,
// then the encode closure (responses wire: ordered bytes parsed and
// encoded through ChatToResponsesBody; chat wire: ordered marshal).
func ZenAttemptPlanJSON(bodyJSON string, modelID string, wireAPI string, maxTokens int64, reasoning bool, session string) (string, error) {
	body, err := parseBody(bodyJSON)
	if err != nil {
		return "", err
	}
	current := upstreams.ModelDef{
		ID: modelID, WireAPI: wireAPI,
		MaxTokens: int(maxTokens), Reasoning: reasoning,
	}
	attemptBody := map[string]any{}
	for k, v := range body {
		attemptBody[k] = v
	}
	attemptBody["model"] = current.ID
	attemptBody = clampMaxTokens(attemptBody, current)
	transformed := upstreams.ZenTransformForRecord(attemptBody, current)
	if transformed == nil {
		transformed = attemptBody
	}
	responsesWire := current.WireAPI == "responses"
	if responsesWire && session != "" {
		transformed["prompt_cache_key"] = session
	}
	ordered := orderedMarshalWithOrder(transformed, nil, 0)
	if responsesWire {
		if parsed, perr := jsonv.Parse(ordered); perr == nil {
			if v, err := protocols.ChatToResponsesBody(parsed, current.ID); err == nil {
				known := map[string]bool{}
				if input, ierr := jsonv.Parse([]byte(bodyJSON)); ierr == nil {
					zenKnownStrings(input, known)
				}
				known[modelID] = true
				known[session] = true
				return zenNormalizeMinted(v, known).String(), nil
			}
		}
	}
	return string(ordered), nil
}

// ZenCatalogFetchJSON records FetchCatalog via the upstreams helper.
func ZenCatalogFetchJSON(listingStatus int64, listingBody string, indexStatus int64, indexBody string) string {
	return upstreams.ZenCatalogFetchForRecord(listingStatus, listingBody, indexStatus, indexBody)
}
