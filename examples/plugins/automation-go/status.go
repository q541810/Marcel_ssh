package main

import "strings"

// 每次调用独占一个实例。实例只在宿主回复存储请求前保留下面的中间状态。
var current session

type session struct {
	op    uint32
	key   uint32
	value string
	lines []string
}

type storageReply struct {
	Key   string
	Value *string
}

var labels = map[string]string{
	"completed": "已完成",
	"failed":    "失败",
	"cancelled": "已取消",
}

// 每个事件独立覆盖一个固定键，只记最近状态。并发任务无须先读后写共用计数。
// 内容、回复、工具名和参数均不写入存储。
func (s *session) observe(op uint32, status string, success *bool) object {
	if op == afterTool {
		if success == nil {
			return nil
		}
		status = "failed"
		if *success {
			status = "completed"
		}
	}
	if labels[status] == "" {
		return nil
	}
	*s = session{op: op, key: op, value: status}
	return object{"storage": object{"op": "set", "key": events[op], "value": status}}
}

func (s *session) read() object {
	return object{"storage": object{"op": "get", "key": events[s.key]}}
}

func (s *session) resume(op uint32, reply storageReply) object {
	if s.op == 0 || op != s.op || reply.Key != events[s.key] {
		return nil
	}
	if op != showStatus {
		if reply.Value == nil || *reply.Value != s.value {
			return nil
		}
		*s = session{}
		return result(object{})
	}

	names := [...]string{afterTool: "工具执行", taskFinished: "任务结束", conversationEnd: "对话结束时的任务"}
	state := "暂无记录"
	if reply.Value != nil {
		state = labels[*reply.Value]
		if state == "" {
			state = "记录无效"
		}
	}
	s.lines = append(s.lines, names[s.key]+" "+state)
	if s.key < conversationEnd {
		s.key++
		return s.read()
	}
	summary := strings.Join(s.lines, "\n")
	*s = session{}
	return result(summary)
}
