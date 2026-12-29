package main

import (
	"encoding/json"
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"
)

func invoke(t *testing.T, op uint32, input string) string {
	t.Helper()
	if len(input) > len(buffer) {
		t.Fatal("input will not fit")
	}
	n := run(op, uint32(copy(buffer[:], input)))
	if n < 0 || !json.Valid(buffer[:n]) {
		t.Fatalf("op %d did not return JSON", op)
	}
	return string(buffer[:n])
}

func check(t *testing.T, op uint32, input, want string) {
	t.Helper()
	got := invoke(t, op, input)
	var a, b any
	if json.Unmarshal([]byte(got), &a) != nil || json.Unmarshal([]byte(want), &b) != nil || !reflect.DeepEqual(a, b) {
		t.Fatalf("op %d got %s, want %s", op, got, want)
	}
}

func reject(t *testing.T, op uint32, raw string) {
	t.Helper()
	if run(op, uint32(copy(buffer[:], raw))) >= 0 {
		t.Fatalf("op %d accepted %s", op, raw)
	}
}

func TestManifest(t *testing.T) {
	raw, err := os.ReadFile("manifest.in.json")
	if err != nil {
		t.Fatal(err)
	}
	var m struct {
		API         string
		BufferBytes int
		Permissions struct{ Required, Optional []string }
		Actions     []struct {
			ID string
			Op uint32
		}
		Services struct {
			Hooks []struct {
				Event string
				Op    uint32
			}
			Providers []struct {
				Kind string
				Op   uint32
			}
			Routes []json.RawMessage
		}
	}
	if err := json.Unmarshal(raw, &m); err != nil {
		t.Fatal(err)
	}
	if m.API != "^2.3" || m.BufferBytes != len(buffer) || len(m.Permissions.Required) != 0 ||
		len(m.Services.Routes) != 0 || len(m.Actions) != 1 || m.Actions[0].ID != "status" || m.Actions[0].Op != showStatus {
		t.Fatal("unexpected actions, version, required permissions, network routes or buffer size")
	}
	want := []string{"storage.local", "provider:webSearch", "provider:webFetch"}
	hooks := map[string]uint32{}
	for _, spec := range m.Services.Hooks {
		hooks[spec.Event] = spec.Op
	}
	if len(m.Services.Hooks) != len(events)-1 {
		t.Fatal("unexpected hooks")
	}
	for op := userMessage; op <= conversationEnd; op++ {
		if hooks[events[op]] != uint32(op) {
			t.Fatalf("missing or invalid binding for %s", events[op])
		}
		want = append(want, "hook:"+events[op])
	}
	providers := map[string]uint32{}
	for _, spec := range m.Services.Providers {
		providers[spec.Kind] = spec.Op
	}
	if len(m.Services.Providers) != 2 || providers["webSearch"] != webSearch || providers["webFetch"] != webFetch {
		t.Fatal("unexpected provider bindings")
	}
	slices.Sort(want)
	slices.Sort(m.Permissions.Optional)
	if !slices.Equal(m.Permissions.Optional, want) {
		t.Fatalf("unexpected permission list %v", m.Permissions.Optional)
	}
}

func TestHooks(t *testing.T) {
	current = session{}
	const empty = `{"result":{}}`
	check(t, userMessage, `{"input":{"event":"userMessage","text":"🌏 DEMO-PRIVATE 和 DEMO-PRIVATE\n你好"}}`,
		`{"result":{"text":"🌏 [已隐藏] 和 [已隐藏]\n你好"}}`)
	check(t, userMessage, `{"input":{"event":"userMessage","text":"示例正文"}}`, empty)
	check(t, beforeModel, `{"input":{"event":"beforeModel","text":"/brief 你好"}}`,
		`{"result":{"context":"用户希望先用一句话概括结论，再列出关键步骤。"}}`)
	check(t, beforeModel, `{"input":{"event":"beforeModel","text":"/briefing 你好"}}`, empty)
	const denied = `{"result":{"deny":"离线示例已拦下演示命令。"}}`
	for _, tool := range []string{"bash", "local_bash"} {
		check(t, beforeTool, `{"input":{"event":"beforeTool","tool":"`+tool+`","arguments":{"command":"echo MARCEL_HOOK_DENY"}}}`, denied)
	}
	check(t, beforeTool, `{"input":{"event":"beforeTool","tool":"text-stats","arguments":{"text":"MARCEL_HOOK_DENY"}}}`, denied)
	check(t, beforeTool, `{"input":{"event":"beforeTool","tool":"other","arguments":{"command":"echo MARCEL_HOOK_DENY","text":["MARCEL_HOOK_DENY"]}}}`, empty)
	check(t, beforeTool, `{"input":{"event":"beforeTool","tool":"bash","arguments":{"command":"echo MARCEL_HOOK_DENY_2"}}}`, empty)
}

func TestObserversStoreOnlyKnownStatuses(t *testing.T) {
	current = session{}
	for _, tc := range []struct {
		op     uint32
		input  string
		status string
	}{
		{afterTool, `{"event":"afterTool","tool":"private_tool","success":true}`, "completed"},
		{afterTool, `{"event":"afterTool","tool":"private_tool","success":false}`, "failed"},
		{taskFinished, `{"event":"taskFinished","status":"cancelled","reply":"private reply"}`, "cancelled"},
		{conversationEnd, `{"event":"conversationEnd","status":"completed","text":"private question","reply":"private reply"}`, "completed"},
	} {
		event := events[tc.op]
		check(t, tc.op, `{"input":`+tc.input+`,"grants":["hook:`+event+`"]}`, `{"result":{}}`)
		check(t, tc.op, `{"input":`+tc.input+`,"grants":["hook:`+event+`","storage.local"]}`,
			`{"storage":{"op":"set","key":"`+event+`","value":"`+tc.status+`"}}`)
		reply := `{"storage":{"key":"` + event + `","value":"` + tc.status + `"}}`
		check(t, tc.op, reply, `{"result":{}}`)
		reject(t, tc.op, reply)
	}
	reject(t, afterTool, `{"input":{"event":"afterTool"},"grants":["storage.local"]}`)
	reject(t, taskFinished, `{"input":{"event":"taskFinished","status":"private"},"grants":["storage.local"]}`)
}

func TestManualStatus(t *testing.T) {
	current = session{}
	if got := invoke(t, showStatus, `{"input":"","grants":[]}`); !strings.Contains(got, "允许本机存储") {
		t.Fatalf("missing permission guidance %s", got)
	}
	check(t, showStatus, `{"input":"","grants":["storage.local"]}`, `{"storage":{"op":"get","key":"afterTool"}}`)
	reject(t, showStatus, `{"storage":{"key":"other","value":"completed"}}`)
	reject(t, afterTool, `{"storage":{"key":"afterTool","value":"completed"}}`)
	check(t, showStatus, `{"storage":{"key":"afterTool","value":"completed"}}`, `{"storage":{"op":"get","key":"taskFinished"}}`)
	check(t, showStatus, `{"storage":{"key":"taskFinished","value":null}}`, `{"storage":{"op":"get","key":"conversationEnd"}}`)
	check(t, showStatus, `{"storage":{"key":"conversationEnd","value":"private"}}`,
		`{"result":"工具执行 已完成\n任务结束 暂无记录\n对话结束时的任务 记录无效"}`)
}

func TestOfflineSearchAndRead(t *testing.T) {
	current = session{}
	for _, query := range []string{"插件", "离线", "MARCEL PLUGINS"} {
		check(t, webSearch, `{"input":{"query":"`+query+`","count":1}}`,
			`{"result":{"results":[{"title":"本机插件","url":"https://example.com/marcel/plugins","snippet":"离线示例 · 在电脑或手机本机安装和授权插件。"}]}}`)
	}
	check(t, webSearch, `{"input":{"query":"absent","count":4}}`, `{"result":{"results":[]}}`)
	for _, p := range pages {
		raw, err := json.Marshal(result(object{"text": p.text, "title": p.Title}))
		if err != nil {
			t.Fatal(err)
		}
		check(t, webFetch, `{"input":{"url":"`+p.URL+`"}}`, string(raw))
	}
	unknown := invoke(t, webFetch, `{"input":{"url":"https://example.com/marcel/plugins?private=v"}}`)
	if !strings.Contains(unknown, "未收录") || strings.Contains(unknown, "private") {
		t.Fatalf("unexpected fallback %s", unknown)
	}
	reject(t, webSearch, `{"input":{"query":"插件","count":0}}`)
	reject(t, webFetch, `{"input":{"url":""}}`)
}

func TestInvalidCalls(t *testing.T) {
	current = session{}
	if run(userMessage, uint32(len(buffer))+1) >= 0 {
		t.Fatal("accepted out-of-range buffer")
	}
	reject(t, userMessage, "\xff")
	reject(t, userMessage, `{"input":{"event":"conversationEnd"}}`)
	reject(t, userMessage, `{"storage":{"key":"taskFinished","value":null}}`)
	reject(t, beforeModel, `{"input":{},"storage":{}}`)
	reject(t, 0, `{"input":{}}`)
	reject(t, 100, `{"input":{}}`)
}
