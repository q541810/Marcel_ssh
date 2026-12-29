package main

import (
	"encoding/json"
	"slices"
	"strconv"
	"strings"
)

const historyKey = "quota"

type settings struct {
	Nickname string
	Details  bool
	Region   string
}

type message struct {
	Input     json.RawMessage
	AccountID string
	Settings  settings
	Grants    []string
	Response  *response
	Storage   *struct {
		Key   string
		Value *string
	}
}

type reading struct {
	Remaining uint64 `json:"remaining"`
	Region    string `json:"region"`
	Count     uint64 `json:"count"`
}

// 每次手动操作都启动新实例。实例只在等待宿主处理请求时保留上下文，
// 重启后仍要使用的查询结果由 Marcel 按插件和账号隔离存放。
var current query

type query struct {
	op       uint32
	waiting  string
	display  settings
	canStore bool
	latest   reading
}

func text(s string) []byte {
	return encode(map[string]string{"result": s})
}

func (q *query) step(op uint32, input []byte) []byte {
	var m message
	if json.Unmarshal(input, &m) != nil {
		return nil
	}
	if m.Input != nil {
		*q = query{op: op, display: m.Settings, canStore: slices.Contains(m.Grants, "storage.local")}
		if m.AccountID == "" {
			return text("请先在本机插件管理中登录账号。")
		}
		if op == historyOp {
			if !q.canStore {
				return text("请在插件管理中允许本机存储，才能查看上次查询结果。")
			}
			return q.read()
		}
		if !slices.Contains(m.Grants, "network:quota") {
			return text("请在插件管理中授权「查询余额」。")
		}
		q.waiting = "quota"
		// 查询只发送区域。用户输入、昵称、本机账号 ID 都不离开设备。
		return encode(map[string]any{"http": map[string]any{
			"route": "quota", "body": map[string]string{"region": m.Settings.Region},
		}})
	}
	if op != q.op {
		return nil
	}
	step := q.waiting
	q.waiting = ""
	switch step {
	case "quota":
		var result struct{ Remaining *uint64 }
		if !m.Response.decode("quota", &result) || result.Remaining == nil {
			return text("额度服务未返回有效数字，请稍后重试。")
		}
		q.latest = reading{Remaining: *result.Remaining, Region: q.display.Region}
		if !q.canStore {
			return q.show()
		}
		return q.read()
	case "get":
		if m.Storage == nil || m.Storage.Key != historyKey {
			return nil
		}
		var last reading
		if m.Storage.Value != nil {
			if json.Unmarshal([]byte(*m.Storage.Value), &last) != nil || last.Count == 0 || last.Region == "" {
				return text("本机查询记录损坏，请在插件管理中清除数据后重试。")
			}
		}
		if op == historyOp {
			if m.Storage.Value == nil {
				return text("这个账号还没有查询记录。")
			}
			q.latest = last
			return q.show()
		}
		q.latest.Count = last.Count + 1
		q.waiting = "set"
		return encode(map[string]any{"storage": map[string]string{
			"op": "set", "key": historyKey, "value": string(encode(q.latest)),
		}})
	case "set":
		if m.Storage != nil && m.Storage.Key == historyKey {
			return q.show()
		}
	}
	return nil
}

func (q *query) read() []byte {
	q.waiting = "get"
	return encode(map[string]any{"storage": map[string]string{"op": "get", "key": historyKey}})
}

func (q *query) show() []byte {
	s := ""
	if name := strings.TrimSpace(q.display.Nickname); name != "" {
		s += name + "，"
	}
	if q.op == historyOp {
		s += "上次"
	}
	s += "剩余额度 " + strconv.FormatUint(q.latest.Remaining, 10)
	if q.display.Details {
		s += "（" + q.latest.Region
		if q.canStore {
			s += "，累计查询 " + strconv.FormatUint(q.latest.Count, 10) + " 次"
		}
		s += "）"
	}
	return text(s)
}
