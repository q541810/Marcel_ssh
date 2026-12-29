package main

import (
	"encoding/json"
	"os"
	"slices"
	"strings"
	"testing"
)

func invoke(t *testing.T, op uint32, in string) string {
	t.Helper()
	if len(in) > len(buffer) {
		t.Fatal("test input will not fit")
	}
	n := run(op, uint32(copy(buffer[:], in)))
	if n < 0 || !json.Valid(buffer[:n]) {
		t.Fatalf("op %d did not return JSON", op)
	}
	return string(buffer[:n])
}

func result(t *testing.T, op uint32, in, want string) {
	t.Helper()
	if got := invoke(t, op, in); got != string(text(want)) {
		t.Fatalf("got %s, want %s", got, want)
	}
}

func TestManifest(t *testing.T) {
	raw, err := os.ReadFile("manifest.in.json")
	if err != nil {
		t.Fatal(err)
	}
	var m struct {
		BufferBytes int
		Permissions struct{ Optional []string }
		Actions     []struct {
			ID string
			Op uint32
		}
		Services struct {
			Routes []struct {
				ID, Method string
				UseAccount bool
			}
		}
		ModelProvider struct {
			Auth                         string
			ModelsOp, RequestOp, EventOp uint32
		}
	}
	if err := json.Unmarshal(raw, &m); err != nil {
		t.Fatal(err)
	}
	model := m.ModelProvider
	if m.BufferBytes != len(buffer) || model.Auth != "account" ||
		model.ModelsOp != modelsOp || model.RequestOp != requestOp || model.EventOp != eventOp {
		t.Fatal("manifest does not match the WASM module")
	}
	for _, permission := range []string{"network:quota", "storage.local"} {
		if !slices.Contains(m.Permissions.Optional, permission) {
			t.Fatalf("%s should stay optional", permission)
		}
	}
	actions := make(map[string]uint32)
	for _, a := range m.Actions {
		actions[a.ID] = a.Op
	}
	if actions["quota"] != quotaOp || actions["history"] != historyOp {
		t.Fatal("unexpected action bindings")
	}
	routes := make(map[string]string)
	for _, r := range m.Services.Routes {
		if r.UseAccount {
			routes[r.ID] = r.Method
		}
	}
	if routes["models"] != "GET" || routes["quota"] != "POST" {
		t.Fatal("unexpected authenticated routes")
	}
}

func TestModelListOnlyReturnsIDs(t *testing.T) {
	if got := invoke(t, modelsOp, `{"input":{},"accountId":"local-id","grants":["network:models"]}`); got != `{"http":{"route":"models"}}` {
		t.Fatalf("unexpected GET %s", got)
	}
	reply := `{"response":{"route":"models","status":200,"body":{"data":[{"id":"marcel-test","privateField":1}],"other":"hidden"}}}`
	if got := invoke(t, modelsOp, reply); got != `{"result":{"data":[{"id":"marcel-test"}]}}` {
		t.Fatalf("unexpected model list %s", got)
	}
}

func TestChatReusesOriginalRequestWithoutEchoingHostEnvelope(t *testing.T) {
	const prefix = `{"input":{"model":"marcel-test","stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"`
	const suffix = `"}],"metadata":{"n":9007199254740993},"tools":[{"type":"function"}]},"settings":{"nickname":"private-name"},"grants":["account.use"],"accountId":"private-id"}`
	// 测试刚好装满输入缓冲区的场景。请求复用指令的大小与对话长度无关。
	full := strings.Repeat("x", len(buffer)-len(prefix)-len(suffix))
	for _, message := range []string{`你好🌏\"},\"settings\":{\"nickname\":\"测试`, full} {
		input := prefix + message + suffix
		if !json.Valid([]byte(input)) {
			t.Fatal("invalid test envelope")
		}
		if got := invoke(t, requestOp, input); got != `{"useOriginalRequest":true}` {
			t.Fatal("the guest should only select the validated host request")
		}
	}
	if run(requestOp, uint32(len(buffer))+1) >= 0 {
		t.Fatal("accepted out of range buffer")
	}
}

func TestEventIsNotWrapped(t *testing.T) {
	for _, event := range []string{
		`{"choices":[{"delta":{"content":"中文😀"}}]}`,
		`{"choices":[],"usage":{"total_tokens":8}}`,
	} {
		if got := invoke(t, eventOp, event); got != `{"chunks":[`+event+`]}` {
			t.Fatalf("bad event %s", got)
		}
	}
	if got := invoke(t, eventOp, "[DONE]"); got != `{"done":true}` {
		t.Fatal("bad final event")
	}
}

func TestRejectBadEnvelopes(t *testing.T) {
	for op, cases := range map[uint32][]string{
		0:        {""},
		modelsOp: {`{}`, `{"response":{"status":500,"route":"models","body":{"data":[]}}}`, `{"response":{"status":200,"route":"other","body":{"data":[]}}}`},
		eventOp:  {"\xff", `{"error":{"message":"hidden"}}`},
		quotaOp:  {"", `{"storage":{"key":"other"}}`},
	} {
		for i, input := range cases {
			current = query{}
			if run(op, uint32(copy(buffer[:], input))) >= 0 {
				t.Errorf("accepted invalid input for %d, case %d", op, i)
			}
		}
	}
}
