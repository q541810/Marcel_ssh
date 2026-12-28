package main

import (
	"encoding/json"
	"testing"
)

func TestModel(t *testing.T) {
	prompt := "请解释 \"你好\"\n🌏"
	n := run(1, uint32(copy(buffer[:], prompt)))
	var body struct {
		Stream   bool
		Model    string
		Messages []struct{ Role, Content string }
	}
	if n < 0 || json.Unmarshal(buffer[:n], &body) != nil ||
		!body.Stream || body.Model != model || len(body.Messages) != 1 ||
		body.Messages[0].Role != "user" || body.Messages[0].Content != prompt {
		t.Fatal("request lost its settings or text")
	}
	n = run(2, 0)
	var list struct{ Data []struct{ ID string } }
	if n < 0 || json.Unmarshal(buffer[:n], &list) != nil ||
		len(list.Data) != 1 || list.Data[0].ID != body.Model {
		t.Fatal("model ID must match the request")
	}
}

func TestInvalidInput(t *testing.T) {
	if run(0, 0) >= 0 || run(1, uint32(len(buffer))+1) >= 0 {
		t.Fatal("unexpected operation or length accepted")
	}
	buffer[0] = 0xff
	if run(1, 1) >= 0 {
		t.Fatal("invalid UTF-8 accepted")
	}
	clear(buffer[:]) // NUL 在 JSON 中会转义，需检查编码后的长度。
	if run(1, uint32(len(buffer))) >= 0 {
		t.Fatal("truncated output")
	}
}
