package protocols

// Recording scaffolding for 9router-rs translator sub-unit B
// (rust-anything). Throwaway copy only; real bansos-router-go never
// modified. Bodies cross as JSON text parsed with jsonv.Parse (member
// order, duplicates and number literals preserved; empty string =
// undefined). Stateful encoders/decoders/filter are driven by a JSON
// array of ops/frames and return the concatenated frames.
//
// Nondeterminism is normalized on both sides identically: minted id
// tokens (call_/chatcmpl_/msg_/fc_/resp_/rs_ base36, toolu_<i>_<ts>,
// call_<label>_<ts>) that do not appear in any input argument become
// per-kind placeholders preserving distinctness, and created /
// created_at numbers within a day of now become 0.

import (
	"errors"
	"io"
	"regexp"
	"strconv"
	"strings"
	"time"

	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
)

var errStreamInvalidJSON = errors.New("invalid JSON input")

func streamParseOrUndefined(s string) (jsonv.Value, error) {
	if s == "" {
		return jsonv.Undefined(), nil
	}
	v, err := jsonv.Parse([]byte(s))
	if err != nil {
		return jsonv.Null(), errStreamInvalidJSON
	}
	return v, nil
}

var streamMintedRE = regexp.MustCompile(`\b(toolu_-?[0-9]+_[0-9a-z]+|call_(?:-?[0-9]+|undefined)_[0-9a-z]+|(?:call|chatcmpl|msg|fc|resp|rs)_[0-9a-z]+)\b`)
var streamCreatedRE = regexp.MustCompile(`(\\?"(?:created|created_at)\\?":)([0-9]+)`)

func streamNormalize(out string, inputs ...string) string {
	known := map[string]bool{"call_id": true}
	for _, in := range inputs {
		for _, tok := range streamMintedRE.FindAllString(in, -1) {
			known[tok] = true
		}
	}
	placeholders := map[string]string{}
	counts := map[string]int{}
	out = streamMintedRE.ReplaceAllStringFunc(out, func(tok string) string {
		if known[tok] {
			return tok
		}
		if p, ok := placeholders[tok]; ok {
			return p
		}
		// Placeholder keeps the kind (and the toolu/call label).
		parts := strings.Split(tok, "_")
		kind := parts[0]
		counts[kind]++
		var p string
		if len(parts) == 3 {
			p = kind + "_" + parts[1] + "_<minted" + strconv.Itoa(counts[kind]) + ">"
		} else {
			p = kind + "_<minted" + strconv.Itoa(counts[kind]) + ">"
		}
		placeholders[tok] = p
		return p
	})
	nowSec := time.Now().Unix()
	out = streamCreatedRE.ReplaceAllStringFunc(out, func(m string) string {
		sub := streamCreatedRE.FindStringSubmatch(m)
		n, err := strconv.ParseInt(sub[2], 10, 64)
		if err == nil && n > nowSec-86400 && n < nowSec+86400 {
			return sub[1] + "0"
		}
		return m
	})
	return out
}

func streamTools(bodyJSON string) (*CallerTools, error) {
	body, err := streamParseOrUndefined(bodyJSON)
	if err != nil {
		return nil, err
	}
	return CallerToolsFromBody(body), nil
}

func streamStringItems(v jsonv.Value) []string {
	if !isArr(v) {
		return nil
	}
	out := []string{}
	for _, item := range v.Items() {
		if s, ok := item.AsString(); ok {
			out = append(out, s)
		} else {
			out = append(out, jsStringify(item))
		}
	}
	return out
}

// StreamParseAnthropicJSON records ParseAnthropicRequest.
func StreamParseAnthropicJSON(bodyJSON string) (string, error) {
	body, err := streamParseOrUndefined(bodyJSON)
	if err != nil {
		return "", err
	}
	out, err := ParseAnthropicRequest(body)
	if err != nil {
		return "", err
	}
	return streamNormalize(out.String(), bodyJSON), nil
}

// StreamAnthropicMessageJSON records OpenAiCompletionToAnthropicMessage.
func StreamAnthropicMessageJSON(respJSON string, model string) (string, error) {
	resp, err := streamParseOrUndefined(respJSON)
	if err != nil {
		return "", err
	}
	msg, err := OpenAiCompletionToAnthropicMessage(resp, model)
	if err != nil {
		return "", err
	}
	members := []jsonv.Member{}
	for _, k := range msg.Keys() {
		val, _ := msg.Get(k)
		members = append(members, jsonv.Member{Key: k, Value: val})
	}
	return streamNormalize(jsonv.Object(members...).String(), respJSON, model), nil
}

// StreamImageToOpenAiJSON records ImageToOpenAi.
func StreamImageToOpenAiJSON(blockJSON string) (string, error) {
	block, err := streamParseOrUndefined(blockJSON)
	if err != nil {
		return "", err
	}
	out, err := ImageToOpenAi(block)
	if err != nil {
		return "", err
	}
	return streamNormalize(out.String(), blockJSON), nil
}

// StreamRestoreBridgedJSON records RestoreBridgedCalls.
func StreamRestoreBridgedJSON(messagesJSON string, bodyJSON string) (string, error) {
	messages, err := streamParseOrUndefined(messagesJSON)
	if err != nil {
		return "", err
	}
	body, err := streamParseOrUndefined(bodyJSON)
	if err != nil {
		return "", err
	}
	out, err := RestoreBridgedCalls(messages, body)
	if err != nil {
		return "", err
	}
	return streamNormalize(out.String(), messagesJSON, bodyJSON), nil
}

// StreamMcpJSON records McpAlias(name) and McpAliasOrigin(alias).
// Neither original can fail, so the wrapper returns no error.
func StreamMcpJSON(name string, alias string) string {
	// McpAlias/McpAliasOrigin never return an error.
	aliased, _ := McpAlias(name)
	origin, _ := McpAliasOrigin(alias)
	var originVal jsonv.Value = jsonv.Null()
	if origin != nil {
		originVal = str(*origin)
	}
	out := arr(str(aliased), originVal)
	return streamNormalize(out.String(), name, alias)
}

// StreamSseHelpersJSON records SseData + SseEvent + SseDone +
// RenderResponsesEvent + CreateSseFrameSplitter, concatenated.
func StreamSseHelpersJSON(dataJSON string, event string) (string, error) {
	data, err := streamParseOrUndefined(dataJSON)
	if err != nil {
		return "", err
	}
	var b strings.Builder
	s, err := SseData(data)
	if err != nil {
		return "", err
	}
	b.WriteString(s)
	s, err = SseEvent(event, data)
	if err != nil {
		return "", err
	}
	b.WriteString(s)
	s, err = SseDone()
	if err != nil {
		return "", err
	}
	b.WriteString(s)
	s, err = RenderResponsesEvent(event, data)
	if err != nil {
		return "", err
	}
	b.WriteString(s)
	splitter, err := CreateSseFrameSplitter()
	if err != nil {
		return "", err
	}
	b.WriteString(splitter.String())
	return streamNormalize(b.String(), dataJSON, event), nil
}

// StreamFrameDataJSON records FrameData over a JSON array of frames.
func StreamFrameDataJSON(framesJSON string) (string, error) {
	framesVal, err := streamParseOrUndefined(framesJSON)
	if err != nil {
		return "", err
	}
	out := []V{}
	for _, frame := range streamStringItems(framesVal) {
		data, ok := FrameData(frame)
		out = append(out, arr(str(data), jsonv.Bool(ok)))
	}
	return streamNormalize(arr(out...).String(), framesJSON), nil
}

type streamChunkReader struct {
	chunks []string
	pos    int
	off    int
}

func (r *streamChunkReader) Read(p []byte) (int, error) {
	for r.pos < len(r.chunks) && r.off >= len(r.chunks[r.pos]) {
		r.pos++
		r.off = 0
	}
	if r.pos >= len(r.chunks) {
		return 0, io.EOF
	}
	n := copy(p, r.chunks[r.pos][r.off:])
	r.off += n
	return n, nil
}

// StreamSseSplitJSON records ReadSSE fed the given chunks (each
// chunk is one read, split at the reader's buffer like a network
// stream).
func StreamSseSplitJSON(chunksJSON string) (string, error) {
	chunksVal, err := streamParseOrUndefined(chunksJSON)
	if err != nil {
		return "", err
	}
	chunks := streamStringItems(chunksVal)
	frames := []V{}
	err = ReadSSE(&streamChunkReader{chunks: chunks}, func(frame string) error {
		frames = append(frames, str(frame))
		return nil
	})
	if err != nil {
		return "", err
	}
	return streamNormalize(arr(frames...).String(), chunksJSON), nil
}

// StreamCallerToolsJSON records CallerTools Has/Any/Names/Bridge/
// OwnArgs/RenameOwnArgs for one name + arguments.
func StreamCallerToolsJSON(bodyJSON string, name string, argsJSON string) (string, error) {
	tools, err := streamTools(bodyJSON)
	if err != nil {
		return "", err
	}
	names := []V{}
	for _, n := range tools.Names() {
		names = append(names, str(n))
	}
	bridgeVal := jsonv.Null()
	if tr := tools.Bridge(name); tr != nil {
		if call := tr(argsJSON, "call_probe"); call != nil {
			bridgeVal = obj(mem("name", str(call.Name)), mem("arguments", str(call.Arguments)))
		} else {
			bridgeVal = str("untranslatable")
		}
	}
	ownVal := jsonv.Null()
	if call := tools.OwnArgs(name, argsJSON); call != nil {
		ownVal = obj(mem("name", str(call.Name)), mem("arguments", str(call.Arguments)))
	}
	out := obj(
		mem("any", jsonv.Bool(tools.Any())),
		mem("names", arr(names...)),
		mem("has", jsonv.Bool(tools.Has(name))),
		mem("bridge", bridgeVal),
		mem("ownArgs", ownVal),
		mem("rename", jsonv.Bool(tools.RenameOwnArgs(name))),
	)
	return streamNormalize(out.String(), bodyJSON, name, argsJSON), nil
}

func streamOps(opsJSON string) ([]jsonv.Value, error) {
	opsVal, err := streamParseOrUndefined(opsJSON)
	if err != nil {
		return nil, err
	}
	if !isArr(opsVal) {
		return nil, nil
	}
	return opsVal.Items(), nil
}

func streamEncoderResult(frames []string, input, output int, ok bool, finish string, inputs ...string) string {
	joined := strings.Join(frames, "")
	out := obj(
		mem("frames", str(joined)),
		mem("usage", arr(jsonv.Int(int64(input)), jsonv.Int(int64(output)), jsonv.Bool(ok))),
		mem("finish", str(finish)),
	)
	return streamNormalize(out.String(), inputs...)
}

// StreamAnthropicEncoderJSON drives AnthropicEncoder through ops:
// [{op:"start"|"push"|"finish"|"fail"|"probe", chunk:{}, message:""}].
// "probe" appends a synthetic usage/finish marker frame.
func StreamAnthropicEncoderJSON(model string, bodyJSON string, opsJSON string) (string, error) {
	tools, err := streamTools(bodyJSON)
	if err != nil {
		return "", err
	}
	ops, err := streamOps(opsJSON)
	if err != nil {
		return "", err
	}
	enc := NewAnthropicEncoder(model, tools)
	frames := []string{}
	for _, op := range ops {
		switch strOr(get(op, "op"), "") {
		case "start":
			frames = append(frames, enc.Start()...)
		case "push":
			frames = append(frames, enc.Push(get(op, "chunk"))...)
		case "finish":
			frames = append(frames, enc.Finish()...)
		case "fail":
			frames = append(frames, enc.Fail(strOr(get(op, "message"), ""))...)
		case "probe":
			in, out, ok := enc.Usage()
			frames = append(frames, "probe usage="+strconv.Itoa(in)+","+strconv.Itoa(out)+","+strconv.FormatBool(ok)+" finish="+enc.FinishReason()+"\n")
		}
	}
	in, out, ok := enc.Usage()
	return streamEncoderResult(frames, in, out, ok, enc.FinishReason(), model, bodyJSON, opsJSON), nil
}

// StreamResponsesEncoderJSON drives ResponsesEncoder through ops.
func StreamResponsesEncoderJSON(model string, bodyJSON string, opsJSON string) (string, error) {
	tools, err := streamTools(bodyJSON)
	if err != nil {
		return "", err
	}
	ops, err := streamOps(opsJSON)
	if err != nil {
		return "", err
	}
	enc := NewResponsesEncoder(model, tools)
	frames := []string{}
	for _, op := range ops {
		switch strOr(get(op, "op"), "") {
		case "start":
			frames = append(frames, enc.Start()...)
		case "push":
			frames = append(frames, enc.Push(get(op, "chunk"))...)
		case "finish":
			frames = append(frames, enc.Finish()...)
		case "fail":
			frames = append(frames, enc.Fail(strOr(get(op, "message"), ""))...)
		case "probe":
			in, out, ok := enc.Usage()
			frames = append(frames, "probe usage="+strconv.Itoa(in)+","+strconv.Itoa(out)+","+strconv.FormatBool(ok)+" finish="+enc.FinishReason()+"\n")
		}
	}
	in, out, ok := enc.Usage()
	return streamEncoderResult(frames, in, out, ok, enc.FinishReason(), model, bodyJSON, opsJSON), nil
}

// StreamChatDecoderJSON drives ChatStreamDecoder over frames,
// rendering chunks as chat SSE; finish appends the closing chunk.
func StreamChatDecoderJSON(model string, framesJSON string, finish bool) (string, error) {
	framesVal, err := streamParseOrUndefined(framesJSON)
	if err != nil {
		return "", err
	}
	dec := NewChatStreamDecoder(model)
	var b strings.Builder
	write := func(chunks []jsonv.Value) {
		for _, c := range chunks {
			b.WriteString("data: " + c.String() + "\n\n")
		}
	}
	for _, frame := range streamStringItems(framesVal) {
		write(dec.Push(frame))
	}
	if finish {
		write(dec.Finish())
	}
	return streamNormalize(b.String(), model, framesJSON), nil
}

// StreamChatFilterJSON drives ChatToolCallFilter over frames plus
// the final Flush, concatenated.
func StreamChatFilterJSON(bodyJSON string, framesJSON string) (string, error) {
	tools, err := streamTools(bodyJSON)
	if err != nil {
		return "", err
	}
	framesVal, err := streamParseOrUndefined(framesJSON)
	if err != nil {
		return "", err
	}
	filter := NewChatToolCallFilter(tools)
	var b strings.Builder
	for _, frame := range streamStringItems(framesVal) {
		b.WriteString(filter.RewriteFrame(frame))
	}
	b.WriteString(filter.Flush())
	return streamNormalize(b.String(), bodyJSON, framesJSON), nil
}
