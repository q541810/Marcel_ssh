package main

import (
	"encoding/json"
	"strconv"
	"unicode/utf8"
	"unsafe"
)

const sampleBytes = 64 * 1024
const service = "text.line-endings"

var buffer [1 << 20]byte
var current session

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
	reply := current.step(buffer[:n])
	if reply == nil {
		return -1
	}
	data, err := json.Marshal(reply)
	if err != nil || len(data) > len(buffer) {
		return -1
	}
	return int32(copy(buffer[:], data))
}

type file struct{ ID string }
type object map[string]any
type session struct {
	waiting string
	summary string
}

// 每次调用由独立实例处理。只读一次，文件内容不会进入报告和模型上下文。
func (s *session) step(data []byte) object {
	var m struct {
		Input *struct {
			ID    string
			Files []file
		}
		Chunk *struct{ Base64 []byte }
		File  *file
	}
	if json.Unmarshal(data, &m) != nil {
		return nil
	}
	switch s.waiting {
	case "":
		if m.Input == nil || m.Input.ID != service || len(m.Input.Files) != 1 || m.Input.Files[0].ID == "" {
			return nil
		}
		s.waiting = "chunk"
		// 多取一个字节，识别样本恰好以 CR 结尾时紧随其后的 LF。
		return object{"file": object{"op": "read", "id": m.Input.Files[0].ID, "offset": 0, "length": sampleBytes + 1}}
	case "chunk":
		if m.Chunk == nil || m.Chunk.Base64 == nil {
			return nil
		}
		s.summary = summarize(m.Chunk.Base64)
		s.waiting = "report"
		return object{"file": object{"op": "create", "name": "line-endings.txt", "mime": "text/plain", "base64": []byte(s.summary + "\n")}}
	case "report":
		if m.File == nil || m.File.ID == "" {
			return nil
		}
		s.waiting = "done"
		return object{"result": object{"summary": s.summary, "files": []string{m.File.ID}}}
	}
	return nil
}

func summarize(data []byte) string {
	counts := [3]int{}
	for i := 0; i < len(data) && i < sampleBytes; i++ {
		switch data[i] {
		case '\n':
			counts[0]++
		case '\r':
			if i+1 < len(data) && data[i+1] == '\n' {
				counts[1]++
				i++
			} else {
				counts[2]++
			}
		}
	}
	kinds := 0
	for _, n := range counts {
		if n > 0 {
			kinds++
		}
	}
	summary := "未发现换行"
	if kinds == 1 {
		summary = "换行一致"
	}
	if kinds > 1 {
		summary = "换行混用"
	}
	if len(data) > sampleBytes {
		summary = "前 64 KiB · " + summary
	}
	return summary + " · LF " + strconv.Itoa(counts[0]) + " · CRLF " + strconv.Itoa(counts[1]) + " · CR " + strconv.Itoa(counts[2])
}
