package main

import (
	"encoding/json"
	"unicode/utf8"
	"unsafe"

	"example.com/marcel/provider/chat"
)

const (
	modelsOp  = 1
	requestOp = 2
	eventOp   = 3
	quotaOp   = 4
	historyOp = 5
)

var buffer [1 << 20]byte

func main() {}

//go:wasmexport buf
func buf() uint32 {
	return uint32(uintptr(unsafe.Pointer(&buffer[0])))
}

//go:wasmexport run
func run(op, n uint32) int32 {
	if n > uint32(len(buffer)) {
		return -1
	}
	if op == requestOp {
		// 服务接受 Marcel 原有的 Chat Completions 请求。宿主已校验原文，
		// 直接让它复用正文，避免在 WASM 里解析长对话，外层的账号和设置也不会被转发。
		return int32(copy(buffer[:], `{"useOriginalRequest":true}`))
	}
	input := buffer[:n]
	if !utf8.Valid(input) {
		return -1
	}
	var out []byte
	switch op {
	case modelsOp:
		out = models(input)
	case eventOp:
		// 流式数据与 2.1 一致。每条事件直接返回 chunks 或 done。
		out = chat.Event(input)
	case quotaOp, historyOp:
		out = current.step(op, input)
	}
	if len(out) == 0 || len(out) > len(buffer) {
		return -1
	}
	return int32(copy(buffer[:], out))
}

func encode(value any) []byte {
	data, err := json.Marshal(value)
	if err != nil {
		return nil
	}
	return data
}

type response struct {
	Route  string
	Status int
	Body   json.RawMessage
}

func (r *response) decode(route string, body any) bool {
	return r != nil && r.Route == route && r.Status >= 200 && r.Status < 300 &&
		json.Unmarshal(r.Body, body) == nil
}

// 第一次给 Marcel 路由名。它通过清单决定服务地址并附加账号凭据，
// 再用同一个操作号传回 JSON。只把模型 ID 列表交给模型设置页。
func models(input []byte) []byte {
	var call struct {
		Input    json.RawMessage
		Response *response
	}
	if json.Unmarshal(input, &call) != nil {
		return nil
	}
	if call.Input != nil && call.Response == nil {
		return []byte(`{"http":{"route":"models"}}`)
	}
	var catalog struct {
		Data []struct {
			ID string `json:"id"`
		} `json:"data"`
	}
	if !call.Response.decode("models", &catalog) || catalog.Data == nil {
		return nil
	}
	return encode(map[string]any{"result": catalog})
}
