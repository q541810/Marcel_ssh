package main

import (
	"encoding/json"
	"strings"
)

type hit struct {
	Title   string `json:"title"`
	URL     string `json:"url"`
	Snippet string `json:"snippet"`
}

// 网址只用于让搜索结果与离线正文一一对应。整个插件没有任何网络权限。
var pages = []struct {
	hit
	text string
}{
	{
		hit{"本机插件", "https://example.com/marcel/plugins", "离线示例 · 在电脑或手机本机安装和授权插件。"},
		"离线示例 · 打开设置中的「工具与扩展 → 本机插件」，导入文件并核对来源。选择需要的权限，安装后还可以在管理页调整。要切换搜索或网页读取，需另外选中服务提供方。",
	},
	{
		hit{"文件传输", "https://example.com/marcel/files", "离线示例 · 在传输中心查看文件的传输进度。"},
		"离线示例 · 上传或下载文件后，可在传输中心查看进度。若传输失败，请先检查连接和目标目录的权限。",
	},
	{
		hit{"简短回复", "https://example.com/marcel/shortcuts", "离线示例 · 用 /brief 加空格请求简短回复。"},
		"离线示例 · 允许「Go 离线助手」在模型请求前补充参考内容。发送「/brief 如何查看进度」，助手会向模型传达你希望先看到一句话结论。",
	},
}

func lookup(op uint32, input json.RawMessage) object {
	var req struct {
		Query string
		Count int
		URL   string
	}
	if json.Unmarshal(input, &req) != nil {
		return nil
	}
	if op == webFetch {
		if req.URL == "" {
			return nil
		}
		for _, p := range pages {
			if p.URL == req.URL {
				return result(object{"title": p.Title, "text": p.text})
			}
		}
		return result(object{"title": "离线资料库", "text": "未收录该网页。当前只查询随包附带的示例资料。"})
	}

	terms := strings.Fields(strings.ToLower(req.Query))
	if len(terms) == 0 || req.Count <= 0 {
		return nil
	}
	hits := []hit{}
pagesLoop:
	for _, p := range pages {
		index := strings.ToLower(p.Title + " " + p.URL + " " + p.Snippet + " " + p.text)
		for _, term := range terms {
			if !strings.Contains(index, term) {
				continue pagesLoop
			}
		}
		hits = append(hits, p.hit)
		if len(hits) == req.Count {
			break
		}
	}
	return result(object{"results": hits})
}
