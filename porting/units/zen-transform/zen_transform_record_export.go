package upstreams

// Recording scaffolding for 9router-rs unit 5 (rust-anything). This
// file exists only in a throwaway copy of bansos-router-go. Bodies
// cross as JSON text parsed the way the server parses them
// (encoding/json into map[string]any, numbers float64); outputs are
// encoding/json marshals of the transformed body.

import (
	"encoding/json"
	"errors"

	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
	"github.com/jamesandrs/bansos-router-go/internal/protocols"
)

var errInvalidJSONInput = errors.New("invalid JSON input")

func parseBody(bodyJSON string) (map[string]any, error) {
	var body map[string]any
	if err := json.Unmarshal([]byte(bodyJSON), &body); err != nil || body == nil {
		return nil, errInvalidJSONInput
	}
	return body, nil
}

// ZenTransformJSON records TransformRequestBody.
func ZenTransformJSON(bodyJSON string, wireAPI string) (string, error) {
	body, err := parseBody(bodyJSON)
	if err != nil {
		return "", err
	}
	out := (&zenUpstream{}).TransformRequestBody(body, ModelDef{WireAPI: wireAPI})
	data, err := json.Marshal(out)
	if err != nil {
		return "", errInvalidJSONInput
	}
	return string(data), nil
}

// ZenRetryShapeJSON records RetryShape ("null" when nil).
func ZenRetryShapeJSON(bodyJSON string, wireAPI string) (string, error) {
	body, err := parseBody(bodyJSON)
	if err != nil {
		return "", err
	}
	out := (&zenUpstream{}).RetryShape(body, ModelDef{WireAPI: wireAPI})
	if out == nil {
		return "null", nil
	}
	data, err := json.Marshal(out)
	if err != nil {
		return "", errInvalidJSONInput
	}
	return string(data), nil
}

// ZenFingerprintToolsJSON records fingerprintTools.
func ZenFingerprintToolsJSON(shape string) string {
	data, _ := json.Marshal(fingerprintTools(shape))
	return string(data)
}

// ZenMcpAliasJSON records protocols.McpAlias.
func ZenMcpAliasJSON(name string) string {
	alias, _ := protocols.McpAlias(name)
	return alias
}

// ZenMcpAliasOriginJSON records protocols.McpAliasOrigin.
func ZenMcpAliasOriginJSON(alias string) string {
	origin, _ := protocols.McpAliasOrigin(alias)
	if origin == nil {
		return "null"
	}
	data, _ := json.Marshal(*origin)
	return string(data)
}

// ZenRestoreBridgedCallsJSON records protocols.RestoreBridgedCalls.
func ZenRestoreBridgedCallsJSON(messagesJSON string, toolsJSON string) (string, error) {
	messages, err := jsonv.Parse([]byte(messagesJSON))
	if err != nil {
		return "", errInvalidJSONInput
	}
	tools, err := jsonv.Parse([]byte(toolsJSON))
	if err != nil {
		return "", errInvalidJSONInput
	}
	body := jsonv.Object(jsonv.Member{Key: "tools", Value: tools})
	out, err := protocols.RestoreBridgedCalls(messages, body)
	if err != nil {
		return "", errInvalidJSONInput
	}
	return out.String(), nil
}
