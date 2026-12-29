// Package chat 共享两个 Go 模型示例的 Chat Completions 流式事件转换。
package chat

import (
	"bytes"
	"encoding/json"
)

// Event 接收 Marcel 切好的 SSE 数据。不能在 finish_reason 处收尾，后面可能还有用量帧。
func Event(in []byte) []byte {
	data := bytes.TrimSpace(in)
	if bytes.Equal(data, []byte("[DONE]")) {
		return []byte(`{"done":true}`)
	}
	var frame struct {
		Choices []json.RawMessage `json:"choices"`
		Error   json.RawMessage   `json:"error"`
	}
	if json.Unmarshal(data, &frame) != nil || frame.Choices == nil ||
		(frame.Error != nil && !bytes.Equal(frame.Error, []byte("null"))) {
		return nil
	}
	// 保留中文、思考、工具参数片段和 usage。各片段由 Marcel 按顺序合并。
	out := append([]byte(`{"chunks":[`), data...)
	return append(out, ']', '}')
}
