package main

import (
	"bytes"
	"encoding/json"
	"strings"
	"unicode/utf8"
	"unsafe"
)

// 构建时可用 --model 更改本地列出的模型。实际请求使用用户在 Marcel 中选择的名称。
var modelsJSON = `{"data":[{"id":"gpt-4o-mini"}]}`

var buffer [1 << 20]byte

func main() {}

//go:wasmexport buf
func buf() uint32 {
	return uint32(uintptr(unsafe.Pointer(&buffer[0])))
}

//go:wasmexport run
func run(op, n uint32) int32 {
	if n > uint32(len(buffer)) || !utf8.Valid(buffer[:n]) {
		return -1
	}
	in := buffer[:n]
	var out []byte
	switch op {
	case 1:
		out = []byte(modelsJSON)
	case 2:
		out = request(in)
	case 3:
		out = event(in)
	}
	if len(out) == 0 || len(out) > len(buffer) {
		return -1
	}
	return int32(copy(buffer[:], out))
}

// 保留历史、工具参数和未知字段的原始 JSON，避免大整数被浮点数舍入。
func request(in []byte) []byte {
	var body, options map[string]json.RawMessage
	var model string
	if json.Unmarshal(in, &body) != nil || json.Unmarshal(body["model"], &model) != nil ||
		strings.TrimSpace(model) == "" || !bytes.HasPrefix(body["messages"], []byte("[")) {
		return nil
	}
	if raw, ok := body["stream_options"]; ok && json.Unmarshal(raw, &options) != nil {
		return nil
	}
	// Marcel 默认已经请求了流式输出和用量。常见路径原样返回，
	// 省掉整段对话和工具定义的第二次 JSON 编码。
	if bytes.Equal(body["stream"], []byte("true")) && bytes.Equal(options["include_usage"], []byte("true")) {
		return in
	}
	if options == nil {
		options = make(map[string]json.RawMessage)
	}
	body["stream"] = json.RawMessage("true")
	options["include_usage"] = json.RawMessage("true")
	body["stream_options"] = encode(options)
	return encode(body)
}

func encode(fields map[string]json.RawMessage) []byte {
	var out bytes.Buffer
	enc := json.NewEncoder(&out)
	enc.SetEscapeHTML(false)
	if enc.Encode(fields) != nil {
		return nil
	}
	return bytes.TrimSpace(out.Bytes())
}

// Marcel 已经切好 SSE 事件。不能在 finish_reason 处收尾，后面可能还有用量帧。
func event(in []byte) []byte {
	data := bytes.TrimSpace(in)
	if bytes.Equal(data, []byte("[DONE]")) {
		return []byte(`{"done":true}`)
	}
	var frame struct {
		Choices []json.RawMessage `json:"choices"`
		Error   json.RawMessage   `json:"error"`
	}
	if json.Unmarshal(data, &frame) != nil || frame.Choices == nil ||
		(frame.Error != nil && !bytes.Equal(frame.Error, []byte("null"))) {
		return nil
	}
	// 保留中文、思考、工具参数片段和 usage。各片段由 Marcel 按顺序合并。
	out := append([]byte(`{"chunks":[`), data...)
	return append(out, ']', '}')
}
