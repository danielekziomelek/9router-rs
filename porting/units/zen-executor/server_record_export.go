package server

// Recording scaffolding for 9router-rs unit 6 (rust-anything).
// Throwaway copy only.

import (
	"encoding/json"
	"errors"
	"net/http"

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

// ZenAttemptPlanJSON replicates the Zen attempt build in forward():
// model set, clamp, transform, prompt_cache_key on responses wire,
// ordered encode on chat wire (responses encode goes through the
// translator unit, so the transformed body is returned there).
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
	if responsesWire {
		return marshalBody(transformed)
	}
	return string(orderedMarshalWithOrder(transformed, nil, 0)), nil
}

// ZenCatalogFetchJSON records FetchCatalog via the upstreams helper.
func ZenCatalogFetchJSON(listingStatus int64, listingBody string, indexStatus int64, indexBody string) string {
	return upstreams.ZenCatalogFetchForRecord(listingStatus, listingBody, indexStatus, indexBody)
}
