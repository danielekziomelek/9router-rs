package protocols

// Recording scaffolding for 9router-rs translator sub-unit A
// (rust-anything). Throwaway copy only; real bansos-router-go never
// modified. Bodies cross as JSON text parsed with jsonv.Parse (member
// order, duplicates and number literals preserved; empty string =
// undefined). Outputs are jsonv String() with nondeterminism
// normalized: freshly minted ids (call_/chatcmpl_/msg_/fc_/resp_
// base36, not present in the input) become per-kind placeholders
// preserving distinctness, and created/created_at numbers within a
// day of now (the time fallbacks) become 0.

import (
	"errors"
	"regexp"
	"strconv"
	"time"

	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
)

var errRespInvalidJSON = errors.New("invalid JSON input")

func respParseOrUndefined(s string) (jsonv.Value, error) {
	if s == "" {
		return jsonv.Undefined(), nil
	}
	v, err := jsonv.Parse([]byte(s))
	if err != nil {
		return jsonv.Null(), errRespInvalidJSON
	}
	return v, nil
}

var respMintedRE = regexp.MustCompile(`^(call|chatcmpl|msg|fc|resp)_[0-9a-z]+$`)

func respKnownStrings(v jsonv.Value, known map[string]bool) {
	switch v.Kind() {
	case jsonv.KindString:
		if s, ok := v.AsString(); ok {
			known[s] = true
		}
	case jsonv.KindArray:
		for _, item := range v.Items() {
			respKnownStrings(item, known)
		}
	case jsonv.KindObject:
		for _, m := range v.Members() {
			known[m.Key] = true
			respKnownStrings(m.Value, known)
		}
	}
}

func respNormalize(out jsonv.Value, known map[string]bool) jsonv.Value {
	placeholders := map[string]string{}
	counts := map[string]int{}
	nowSec := time.Now().Unix()
	var walk func(v jsonv.Value) jsonv.Value
	walk = func(v jsonv.Value) jsonv.Value {
		switch v.Kind() {
		case jsonv.KindString:
			s, _ := v.AsString()
			if known[s] {
				return v
			}
			m := respMintedRE.FindStringSubmatch(s)
			if m == nil {
				return v
			}
			if p, ok := placeholders[s]; ok {
				return jsonv.Str(p)
			}
			counts[m[1]]++
			p := m[1] + "_<minted" + strconv.Itoa(counts[m[1]]) + ">"
			placeholders[s] = p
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
				value := m.Value
				if (m.Key == "created" || m.Key == "created_at") && value.Kind() == jsonv.KindNumber {
					if f, ok := value.AsFloat(); ok && f > float64(nowSec-86400) && f < float64(nowSec+86400) {
						value = jsonv.Int(0)
						members = append(members, jsonv.Member{Key: m.Key, Value: value})
						continue
					}
				}
				members = append(members, jsonv.Member{Key: m.Key, Value: walk(value)})
			}
			return jsonv.Object(members...)
		}
		return v
	}
	return walk(out)
}

func respEncode(out jsonv.Value, inputs ...jsonv.Value) string {
	known := map[string]bool{}
	for _, in := range inputs {
		respKnownStrings(in, known)
	}
	return respNormalize(out, known).String()
}

// RespChatToResponsesJSON records ChatToResponsesBody.
func RespChatToResponsesJSON(bodyJSON string, model string) (string, error) {
	body, err := respParseOrUndefined(bodyJSON)
	if err != nil {
		return "", err
	}
	out, err := ChatToResponsesBody(body, model)
	if err != nil {
		return "", err
	}
	return respEncode(out, body, jsonv.Str(model)), nil
}

// RespResponsesToChatJSON records ResponsesToChatJson.
func RespResponsesToChatJSON(respJSON string, model string) (string, error) {
	resp, err := respParseOrUndefined(respJSON)
	if err != nil {
		return "", err
	}
	out, err := ResponsesToChatJson(resp, model)
	if err != nil {
		return "", err
	}
	return respEncode(out, resp, jsonv.Str(model)), nil
}

// RespToChatResponseJSON records ToChatResponse.
func RespToChatResponseJSON(respJSON string, model string) (string, error) {
	resp, err := respParseOrUndefined(respJSON)
	if err != nil {
		return "", err
	}
	out, err := ToChatResponse(resp, model)
	if err != nil {
		return "", err
	}
	return respEncode(out, resp, jsonv.Str(model)), nil
}

// RespRenderResponseJSON records RenderResponse.
func RespRenderResponseJSON(chatJSON string, model string) (string, error) {
	chat, err := respParseOrUndefined(chatJSON)
	if err != nil {
		return "", err
	}
	out, err := RenderResponse(chat, model)
	if err != nil {
		return "", err
	}
	return respEncode(out, chat, jsonv.Str(model)), nil
}

// RespExtractReasoningJSON records ExtractReasoningText (raw text).
func RespExtractReasoningJSON(messageJSON string) (string, error) {
	message, err := respParseOrUndefined(messageJSON)
	if err != nil {
		return "", err
	}
	return ExtractReasoningText(message)
}

// RespSanitizeChatJSON records SanitizeChatBody.
func RespSanitizeChatJSON(bodyJSON string, supportsDeveloperRole bool) (string, error) {
	body, err := respParseOrUndefined(bodyJSON)
	if err != nil {
		return "", err
	}
	out, err := SanitizeChatBody(body, supportsDeveloperRole)
	if err != nil {
		return "", err
	}
	return respEncode(out, body), nil
}

// RespParseChatTurnJSON records ParseChatTurn.
func RespParseChatTurnJSON(bodyJSON string) (string, error) {
	body, err := respParseOrUndefined(bodyJSON)
	if err != nil {
		return "", err
	}
	out, err := ParseChatTurn(body)
	if err != nil {
		return "", err
	}
	return respEncode(out, body), nil
}

// RespParseResponsesTurnJSON records ParseResponsesTurn.
func RespParseResponsesTurnJSON(bodyJSON string) (string, error) {
	body, err := respParseOrUndefined(bodyJSON)
	if err != nil {
		return "", err
	}
	out, err := ParseResponsesTurn(body)
	if err != nil {
		return "", err
	}
	return respEncode(out, body), nil
}
