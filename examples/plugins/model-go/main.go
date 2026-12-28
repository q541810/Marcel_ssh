package main

import (
	"encoding/json"
	"unicode/utf8"
	"unsafe"
)

const model = "example-local"

// 每个实例只有一块输入输出缓冲，宿主串行调用。容量与清单的 bufferBytes 对齐。
var buffer [256 << 10]byte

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
	var response map[string]any
	switch op {
	case 1:
		response = map[string]any{
			"model":    model,
			"stream":   true,
			"messages": []map[string]string{{"role": "user", "content": string(buffer[:n])}},
		}
	case 2:
		response = map[string]any{
			"object": "list",
			"data":   []map[string]string{{"id": model, "object": "model"}},
		}
	default:
		return -1
	}
	data, err := json.Marshal(response)
	if err != nil || len(data) > len(buffer) {
		return -1
	}
	return int32(copy(buffer[:], data))
}
