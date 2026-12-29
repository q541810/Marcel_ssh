package main

import (
	"encoding/json"
	"slices"
	"strings"
	"unicode/utf8"
	"unsafe"
)

const (
	userMessage = 1 + iota
	beforeModel
	beforeTool
	afterTool
	taskFinished
	conversationEnd
	webSearch
	webFetch
	showStatus
)

var events = [...]string{"", "userMessage", "beforeModel", "beforeTool", "afterTool", "taskFinished", "conversationEnd"}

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
	out := current.step(op, buffer[:n])
	if out == nil {
		return -1
	}
	data, err := json.Marshal(out)
	if err != nil || len(data) > len(buffer) {
		return -1
	}
	return int32(copy(buffer[:], data))
}

type object map[string]any

func result(value any) object {
	return object{"result": value}
}

func (s *session) step(op uint32, raw []byte) object {
	var call struct {
		Input   json.RawMessage
		Grants  []string
		Storage *storageReply
	}
	if json.Unmarshal(raw, &call) != nil {
		return nil
	}
	if call.Input == nil && call.Storage != nil {
		return s.resume(op, *call.Storage)
	}
	if call.Input == nil || call.Storage != nil || s.op != 0 {
		return nil
	}
	canStore := slices.Contains(call.Grants, "storage.local")
	if op == showStatus {
		if !canStore {
			return result("请在本机插件管理中允许本机存储，再触发想查看的事件。")
		}
		*s = session{op: showStatus, key: afterTool}
		return s.read()
	}
	if op == webSearch || op == webFetch {
		return lookup(op, call.Input)
	}

	var event struct {
		Event     string
		Text      string
		Tool      string
		Arguments map[string]json.RawMessage
		Success   *bool
		Status    string
	}
	if op < userMessage || op > conversationEnd || json.Unmarshal(call.Input, &event) != nil || event.Event != events[op] {
		return nil
	}
	switch op {
	case userMessage:
		// 只替换约定的示例字面量，不尝试识别真实凭据。无需修改时不回传正文。
		if strings.Contains(event.Text, "DEMO-PRIVATE") {
			return result(object{"text": strings.ReplaceAll(event.Text, "DEMO-PRIVATE", "[已隐藏]")})
		}
	case beforeModel:
		if strings.HasPrefix(event.Text, "/brief ") {
			return result(object{"context": "用户希望先用一句话概括结论，再列出关键步骤。"})
		}
	case beforeTool:
		// 只演示如何在审批通过后进一步阻止执行。没有替换命令或代用户批准的操作。
		shell := event.Tool == "bash" || event.Tool == "local_bash"
		if matches(event.Arguments["text"], "MARCEL_HOOK_DENY") ||
			(shell && matches(event.Arguments["command"], "echo MARCEL_HOOK_DENY")) {
			return result(object{"deny": "离线示例已拦下演示命令。"})
		}
	case afterTool, taskFinished, conversationEnd:
		if canStore {
			return s.observe(op, event.Status, event.Success)
		}
	}
	return result(object{})
}

// 其他工具可以有任意类型的同名参数。示例只匹配完整的字符串。
func matches(raw json.RawMessage, want string) bool {
	var text string
	return json.Unmarshal(raw, &text) == nil && text == want
}
