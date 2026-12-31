package main

import (
	"encoding/json"
	"strings"
	"unicode/utf8"
	"unsafe"
)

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
	result := process(op, buffer[:n])
	if result == nil {
		return -1
	}
	data, err := json.Marshal(result)
	if err != nil || len(data) > len(buffer) {
		return -1
	}
	return int32(copy(buffer[:], data))
}

type object map[string]any

// 两项公开能力共用一个去重算法，但入口权限和操作编号各自独立。
func process(op uint32, raw []byte) object {
	var message struct{ Input json.RawMessage }
	if json.Unmarshal(raw, &message) != nil {
		return nil
	}
	if op == 1 {
		var text *string
		if json.Unmarshal(message.Input, &text) != nil || text == nil {
			return nil
		}
		return object{"result": unique(*text)}
	}
	var input struct {
		ID        string
		Arguments struct{ Text *string }
	}
	if json.Unmarshal(message.Input, &input) != nil || input.Arguments.Text == nil {
		return nil
	}
	if op == 2 && input.ID == "text.unique" || op == 3 && input.ID == "text.lines" {
		return object{"result": object{"text": unique(*input.Arguments.Text)}}
	}
	return nil
}

func unique(text string) string {
	var out strings.Builder
	seen := make(map[string]bool)
	for line := range strings.Lines(strings.ReplaceAll(text, "\r", "\n")) {
		item := strings.TrimSpace(line)
		if item == "" || seen[item] {
			continue
		}
		seen[item] = true
		if out.Len() > 0 {
			out.WriteByte('\n')
		}
		out.WriteString(item)
	}
	return out.String()
}
