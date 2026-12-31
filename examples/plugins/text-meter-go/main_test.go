package main

import "testing"

func TestCount(t *testing.T) {
	for _, tc := range []struct{ input, want string }{
		{"", "0 个字符 · 0 个非空白字符\n0 字节 · 0 行"},
		{"你好 🌏", "4 个字符 · 3 个非空白字符\n11 字节 · 1 行"},
		{"a\r\nb\rc\n", "7 个字符 · 3 个非空白字符\n7 字节 · 4 行"},
		{"\t\u3000e\u0301", "4 个字符 · 2 个非空白字符\n7 字节 · 1 行"},
	} {
		n := copy(buffer[:], tc.input)
		size := run(1, uint32(n))
		if size < 0 || string(buffer[:size]) != tc.want {
			t.Errorf("input=%q, want %q", tc.input, tc.want)
		}
	}
}

func TestRejectInvalidInput(t *testing.T) {
	buffer[0] = 0xff
	if run(1, 1) >= 0 || run(1, uint32(len(buffer))+1) >= 0 || run(2, 0) >= 0 {
		t.Fatal("unexpected acceptance of invalid input")
	}
}
