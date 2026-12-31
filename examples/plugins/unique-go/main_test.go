package main

import (
	"bytes"
	"encoding/json"
	"testing"
)

func TestUnique(t *testing.T) {
	for text, want := range map[string]string{
		"  苹果  \r\n\n苹果\r梨 🍐":        "苹果\n梨 🍐",
		" 下线 A\n下线 a\n  下线 A\n下线  A": "下线 A\n下线 a\n下线  A",
		" \n\t\r\n": "",
	} {
		if got := unique(text); got != want {
			t.Fatalf("%q → %q, want %q", text, got, want)
		}
	}
}

func TestPublicAndManual(t *testing.T) {
	for op, id := range map[uint32]string{1: "", 2: "text.unique", 3: "text.lines"} {
		var input any = "a\n a\nb"
		var expected any = "a\nb"
		if id != "" {
			input = object{"id": id, "arguments": object{"text": input}}
			expected = object{"text": expected}
		}
		req, _ := json.Marshal(object{"input": input})
		n := run(op, uint32(copy(buffer[:], req)))
		want, _ := json.Marshal(object{"result": expected})
		if n < 0 || !bytes.Equal(buffer[:n], want) {
			t.Fatalf("op %d, want %s", op, want)
		}
	}
}

func TestWrongCall(t *testing.T) {
	for _, invalid := range []string{
		"{}",
		`{"input":{"id":"text.lines","arguments":{"text":"a"}}}`,
		`{"input":{"id":"text.unique","arguments":{}}}`,
	} {
		if process(2, []byte(invalid)) != nil {
			t.Fatalf("should reject %s", invalid)
		}
	}
	if run(1, uint32(len(buffer)+1)) != -1 {
		t.Fatal("long input accepted")
	}
	buffer[0] = 0xff
	if run(1, 1) != -1 {
		t.Fatal("bad UTF-8 accepted")
	}
}
