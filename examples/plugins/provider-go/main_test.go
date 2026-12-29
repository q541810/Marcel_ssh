package main

import (
	"bytes"
	"encoding/json"
	"os"
	"strconv"
	"strings"
	"testing"
)

func invoke(t *testing.T, op uint32, input string) []byte {
	t.Helper()
	if len(input) > len(buffer) {
		t.Fatal("oversize test input")
	}
	n := run(op, uint32(copy(buffer[:], input)))
	if n < 0 || !json.Valid(buffer[:n]) {
		t.Fatalf("operation %d did not return valid JSON", op)
	}
	return bytes.Clone(buffer[:n])
}

func TestManifestAndCatalog(t *testing.T) {
	raw, err := os.ReadFile("manifest.in.json")
	if err != nil {
		t.Fatal(err)
	}
	var manifest struct {
		BufferBytes   int
		ModelProvider struct{ ModelsOp, RequestOp, EventOp uint32 }
	}
	if json.Unmarshal(raw, &manifest) != nil || manifest.BufferBytes != len(buffer) ||
		manifest.ModelProvider.ModelsOp != 1 || manifest.ModelProvider.RequestOp != 2 ||
		manifest.ModelProvider.EventOp != 3 {
		t.Fatal("manifest and WASM interface disagree")
	}
	var catalog struct{ Data []struct{ ID string } }
	if json.Unmarshal(invoke(t, 1, "{}"), &catalog) != nil ||
		len(catalog.Data) != 1 || strings.TrimSpace(catalog.Data[0].ID) == "" {
		t.Fatal("missing model")
	}
}

func TestRequestPreservesContentAndOptions(t *testing.T) {
	in := `{
		"model":"manual-id",
		"messages":[{"role":"user","content":"中文 🌏"},{"role":"tool","tool_call_id":"a","content":"已查到"}],
		"tools":[{"type":"function","function":{"name":"lookup"}}],
		"metadata":{"n":9007199254740993},
		"stream":false,"stream_options":{"include_usage":false,"other":11}
	}`
	var request map[string]json.RawMessage
	if err := json.Unmarshal(invoke(t, 2, in), &request); err != nil {
		t.Fatal(err)
	}
	for k, want := range map[string]string{
		"model":          `"manual-id"`,
		"messages":       `[{"role":"user","content":"中文 🌏"},{"role":"tool","tool_call_id":"a","content":"已查到"}]`,
		"tools":          `[{"type":"function","function":{"name":"lookup"}}]`,
		"metadata":       `{"n":9007199254740993}`,
		"stream":         "true",
		"stream_options": `{"include_usage":true,"other":11}`,
	} {
		if string(request[k]) != want {
			t.Errorf("%s was lost or changed", k)
		}
	}
	for _, extra := range []string{"", `,"stream_options":null`} {
		out := invoke(t, 2, `{"model":"test","messages":[]`+extra+"}")
		if !bytes.Contains(out, []byte(`"stream_options":{"include_usage":true}`)) {
			t.Error("stream_options was not initialized")
		}
	}
}

func TestLargeStreamingRequestUsesOriginalBuffer(t *testing.T) {
	input := []byte(`{"model":"demo","stream_options":{"include_usage":true,"future":9007199254740993},"stream":true,"messages":[{"role":"user","content":"` + strings.Repeat("内容测试🌏", 16384) + `"}]}`)
	got := request(input)
	if len(got) != len(input) || &got[0] != &input[0] {
		t.Fatal("already compatible request should retain its exact bytes")
	}
	if !bytes.Equal(invoke(t, 2, string(input)), input) {
		t.Fatal("streaming body was modified")
	}
}

func TestStreamPreservesToolFragmentsAndUsageUntilDone(t *testing.T) {
	for _, data := range []string{
		`{"choices":[{"delta":{"content":"你好 🌏"}}]}`,
		`{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"lookup","arguments":"{\"city\":"}}]}}]}`,
		`{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"南京\"}"}}]}}]}`,
		`{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}`,
		`{"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}`,
	} {
		if string(invoke(t, 3, data)) != `{"chunks":[`+data+`]}` {
			t.Fatal("lost, modified, or ended a partial event")
		}
	}
	if string(invoke(t, 3, " [DONE]\r\n")) != `{"done":true}` {
		t.Fatal("terminal event was not recognized")
	}
}

func TestRejectBadInputsWithoutReturningPartialData(t *testing.T) {
	for op, cases := range map[uint32][]string{
		0: {""},
		2: {"null", "[]", "{}", `{"messages":[],"model":""}`, `{"model":"a","messages":null}`,
			`{"model":"a","messages":[],"stream_options":false}`},
		3: {"\xff", "", "data: [DONE]", "[DO", "{}", `{"choices":`, `{"choices":null}`,
			`{"error":{"message":"not forwarded"}}`, `{"choices":[],"error":{"message":"not forwarded"}}`},
	} {
		for i, input := range cases {
			if run(op, uint32(copy(buffer[:], input))) >= 0 {
				t.Errorf("operation %d accepted invalid case %d", op, i)
			}
		}
	}
	if run(2, uint32(len(buffer))+1) >= 0 {
		t.Fatal("accepted length beyond buffer")
	}
	prefix := `{"choices":[],"extra":`
	large := prefix + strconv.Quote(strings.Repeat("a", len(buffer)-len(prefix)-3)) + "}"
	if len(large) != len(buffer) || run(3, uint32(copy(buffer[:], large))) >= 0 {
		t.Fatal("expanded event should fail without truncation")
	}
}
