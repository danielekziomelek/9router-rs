package server

// Recording scaffolding for the 9router-rs /v1/responses endpoint
// unit (rust-anything). Throwaway copy only; make-original.sh also
// extracts the handleResponses lowering into
// responsesTurnToChatBody (identical code, handler calls it).
//
// Bodies cross as JSON text parsed with encoding/json into
// map[string]any / any, exactly as the handler's parsed turn and
// the SSE callers' decoded frames exist in Go: float64 numbers,
// duplicate keys last-wins. Results marshal with encoding/json
// (sorted keys, HTML escaping), as prior server units recorded.

import (
	"encoding/json"
	"errors"
)

var errInvalidJSONInput = errors.New("invalid JSON input")

func parseMapBody(bodyJSON string) (map[string]any, error) {
	var body map[string]any
	if err := json.Unmarshal([]byte(bodyJSON), &body); err != nil || body == nil {
		return nil, errInvalidJSONInput
	}
	return body, nil
}

func marshalMapBody(body map[string]any) (string, error) {
	data, err := json.Marshal(body)
	if err != nil {
		return "", errInvalidJSONInput
	}
	return string(data), nil
}

// EndpointTurnToChatJSON records the handleResponses lowering:
// parsed responses turn -> sanitized chat body (stream_options
// included when stream).
func EndpointTurnToChatJSON(parsedJSON string, supportsDev bool) (string, error) {
	parsed, err := parseMapBody(parsedJSON)
	if err != nil {
		return "", err
	}
	sanitized, _ := responsesTurnToChatBody(parsed, supportsDev)
	return marshalMapBody(sanitized)
}

// EndpointSSEErrorJSON records sseErrorMessage over a decoded
// upstream frame.
func EndpointSSEErrorJSON(vJSON string) (string, error) {
	var v any
	if err := json.Unmarshal([]byte(vJSON), &v); err != nil {
		return "", errInvalidJSONInput
	}
	return sseErrorMessage(v), nil
}

// EndpointErrBodyJSON records errBody.
func EndpointErrBodyJSON(msg string) string {
	data, _ := json.Marshal(errBody(msg))
	return string(data)
}
