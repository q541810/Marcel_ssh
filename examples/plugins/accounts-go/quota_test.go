package main

import (
	"encoding/json"
	"testing"
)

const (
	start       = `{"input":"private-input","settings":{"nickname":"","details":true,"region":"east"},"accountId":"local-id","grants":["network:quota","storage.local"]}`
	quotaResult = `{"response":{"status":200,"route":"quota","body":{"remaining":42,"account":"A","privateField":"hidden"}}}`
	read        = `{"storage":{"key":"quota","op":"get"}}`
	empty       = `{"storage":{"key":"quota","value":null}}`
)

func TestQuotaWritesCounterAndReadsWithoutNetwork(t *testing.T) {
	callback := empty
	for i, expected := range []string{"剩余额度 42（east，累计查询 1 次）", "剩余额度 42（east，累计查询 2 次）"} {
		current = query{}
		if got := invoke(t, quotaOp, start); got != `{"http":{"body":{"region":"east"},"route":"quota"}}` {
			t.Fatal("quota should only send region")
		}
		if got := invoke(t, quotaOp, quotaResult); got != read {
			t.Fatalf("expected history read, got %s", got)
		}
		var write struct {
			Storage struct{ Key, Op, Value string }
		}
		got := invoke(t, quotaOp, callback)
		if json.Unmarshal([]byte(got), &write) != nil || write.Storage.Key != historyKey || write.Storage.Op != "set" {
			t.Fatalf("expected history write, got %s", got)
		}
		if write.Storage.Value != string(encode(reading{Remaining: 42, Region: "east", Count: uint64(i + 1)})) {
			t.Fatal("wrong count or unrelated data persisted")
		}
		callback = string(encode(map[string]any{"storage": map[string]string{"key": historyKey, "value": write.Storage.Value}}))
		result(t, quotaOp, callback, expected)

		// 新实例模拟重启。只读宿主按账号提供的那一条记录。
		current = query{}
		if got := invoke(t, historyOp, start); got != read {
			t.Fatalf("expected read, got %s", got)
		}
		result(t, historyOp, callback, "上次"+expected)
	}
	current = query{}
	invoke(t, historyOp, start)
	result(t, historyOp, empty, "这个账号还没有查询记录。")
}

func TestIndependentOptionalPermissionsAndSettings(t *testing.T) {
	noAccount := `{"input":"","accountId":null,"grants":["storage.local","network:quota"]}`
	result(t, quotaOp, noAccount, "请先在本机插件管理中登录账号。")
	result(t, historyOp, noAccount, "请先在本机插件管理中登录账号。")
	storeOnly := `{"input":"","accountId":"a","grants":["storage.local"]}`
	result(t, quotaOp, storeOnly, "请在插件管理中授权「查询余额」。")
	if got := invoke(t, historyOp, storeOnly); got != read {
		t.Fatalf("history should not need network: %s", got)
	}
	networkOnly := `{"input":"private","settings":{"nickname":"  小明🌏  ","region":"west","details":false},"accountId":"a","grants":["network:quota"]}`
	result(t, historyOp, networkOnly, "请在插件管理中允许本机存储，才能查看上次查询结果。")
	if got := invoke(t, quotaOp, networkOnly); got != `{"http":{"body":{"region":"west"},"route":"quota"}}` {
		t.Fatalf("unexpected quota request %s", got)
	}
	result(t, quotaOp, quotaResult, "小明🌏，剩余额度 42")
	invoke(t, quotaOp, networkOnly)
	result(t, quotaOp, `{"response":{"route":"quota","status":200,"body":{"remaining":0}}}`, "小明🌏，剩余额度 0")
}

func TestInvalidQuotaDataCannotOverwriteHistory(t *testing.T) {
	for _, bad := range []string{
		`{"response":{"route":"quota","status":200,"body":{"error":"hidden"}}}`,
		`{"response":{"route":"quota","status":401,"body":{"remaining":2}}}`,
		`{"response":{"route":"other","status":200,"body":{"remaining":2}}}`,
	} {
		invoke(t, quotaOp, start)
		result(t, quotaOp, bad, "额度服务未返回有效数字，请稍后重试。")
	}
	invoke(t, quotaOp, start)
	invoke(t, quotaOp, quotaResult)
	result(t, quotaOp, `{"storage":{"key":"quota","value":"broken"}}`, "本机查询记录损坏，请在插件管理中清除数据后重试。")
}
