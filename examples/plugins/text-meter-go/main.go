package main

import (
	"strconv"
	"unicode"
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
	if op != 1 || n > uint32(len(buffer)) || !utf8.Valid(buffer[:n]) {
		return -1
	}
	return int32(copy(buffer[:], count(string(buffer[:n]))))
}

// 按编辑器的行数计算，末尾换行保留空行。CRLF 是一个换行、两个码点。
func count(text string) string {
	chars, visible, lines := 0, 0, 0
	if text != "" {
		lines = 1
	}
	var previous rune
	for _, c := range text {
		chars++
		if !unicode.IsSpace(c) {
			visible++
		}
		if c == '\r' || c == '\n' && previous != '\r' {
			lines++
		}
		previous = c
	}
	return strconv.Itoa(chars) + " 个字符 · " + strconv.Itoa(visible) + " 个非空白字符\n" +
		strconv.Itoa(len(text)) + " 字节 · " + strconv.Itoa(lines) + " 行"
}
