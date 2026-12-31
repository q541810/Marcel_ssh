package main

import (
	"bytes"
	"encoding/json"
	"reflect"
	"testing"
)

func TestSampleBoundary(t *testing.T) {
	edge := bytes.Repeat([]byte{'a'}, sampleBytes-1)
	edge = append(edge, '\r', '\n', '\n')
	for data, want := range map[string]string{
		string(edge): "前 64 KiB · 换行一致 · LF 0 · CRLF 1 · CR 0",
		"":           "未发现换行 · LF 0 · CRLF 0 · CR 0",
		"\r\r\n\n":   "换行混用 · LF 1 · CRLF 1 · CR 1",
		"苹果 🍐\n":     "换行一致 · LF 1 · CRLF 0 · CR 0",
	} {
		if got := summarize([]byte(data)); got != want {
			t.Fatalf("%q != %q", got, want)
		}
	}
}

func TestRelay(t *testing.T) {
	var s session
	send := func(message object) object {
		data, _ := json.Marshal(message)
		return s.step(data)
	}
	if send(object{"input": object{"id": service}}) != nil {
		t.Fatal("missing file accepted")
	}
	input := object{"id": service, "files": []file{{ID: "borrowed"}}}
	read := send(object{"input": input})
	if !reflect.DeepEqual(read, object{"file": object{"op": "read", "id": "borrowed", "offset": 0, "length": sampleBytes + 1}}) {
		t.Fatal(read)
	}
	create := send(object{"chunk": object{"base64": []byte("secret\n")}})
	if string(create["file"].(object)["base64"].([]byte)) != "换行一致 · LF 1 · CRLF 0 · CR 0\n" {
		t.Fatal(create)
	}
	result := send(object{"file": file{ID: "report"}})
	if !reflect.DeepEqual(result, object{"result": object{"summary": "换行一致 · LF 1 · CRLF 0 · CR 0", "files": []string{"report"}}}) {
		t.Fatal(result)
	}
	if send(object{"file": file{ID: "report"}}) != nil {
		t.Fatal("replayed acknowledgement")
	}
}
