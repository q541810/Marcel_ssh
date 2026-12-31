# Marcel SSH MCP Server

把 Marcel SSH 的 SSH / SFTP 能力通过 [MCP](https://modelcontextprotocol.io) 暴露给外部
AI agent（Claude Code、zcode、DeepSeek Harness 等）。外部 agent 调用这些工具，就像调用
它自己的工具一样。

---

## 快速开始

> [!IMPORTANT]
> 外部 Agent 可以使用已保存的连接。通过 stdio 或 HTTP 调用时，Marcel 都不会对命令做风险评估或弹出审批。请只接入你信任的客户端，并在客户端配置审批规则。

### 方式一（推荐）：用设置页

在 Windows 上打开 **设置 → 工具与扩展 → 让外部 Agent 接入 Marcel SSH**。
手机端请看 [Android 上怎么用](#android-上怎么用)。

界面上直接给出**可以原样粘贴的客户端配置**（已填好本机可执行文件的绝对路径），
点一下复制就行。不需要敲命令行，也不需要知道这个功能在后端怎么工作。

两种接入方式在这里都能配：

- **stdio**（默认，绝大多数场景）：配置粘过去即可。不需要保持任何东西在运行——
  客户端会自己启动 Marcel SSH。
- **HTTP**：在这里打开开关，服务就跑起来了；端口、令牌、连接地址都在界面上，
  令牌可以直接复制，不用去翻日志。

### 方式二：命令行

适合脚本化、CI、或你本来就在终端里干活的场景。

```bash
marcel-ssh --mcp-server
```

进程进入无头模式：**不启动 GUI**，从 stdin 读 JSON-RPC、往 stdout 写结果，
日志走 stderr。

可选参数：

| 参数 | 说明 |
|------|------|
| `--config-dir <path>` | 指定配置目录（默认与 GUI 同一个目录） |
| `MARCEL_CONFIG_DIR` | 同上，环境变量形式 |

> **配置目录**：无头模式默认读**与 GUI 完全相同的目录**
> （Windows `%APPDATA%\com.marcel.ssh`、macOS `~/Library/Application Support/com.marcel.ssh`、
> Linux `$XDG_CONFIG_HOME/com.marcel.ssh` 或 `~/.config/com.marcel.ssh`）。
> 所以你在 UI 里存好的连接，外部 agent 直接就能用，无需重复配置。
>
> **单独指定配置目录仍会共用这份应用的系统凭据。** 测试独立客户端时，请用不同的应用标识构建，并使用该标识自己的默认目录。图形界面和独立 MCP 进程会使用同一份应用标识。

客户端配置：

```json
{
  "mcpServers": {
    "marcel-ssh": {
      "command": "C:\\Program Files\\Marcel SSH\\marcel-ssh.exe",
      "args": ["--mcp-server"]
    }
  }
}
```

macOS / Linux 把 `command` 换成对应的可执行文件路径即可。

**zcode** 等其它客户端：形状相同（`mcpServers` → 名字 → `command` + `args`），
按各自文档放到对应配置文件。

### 验证

让 agent 调用一次 `list_connections`。能列出你在 Marcel SSH 里保存的连接就通了。

---

## HTTP 模式（可选）

> 在 Windows 的 **设置 → 工具与扩展** 中找到「方式二：HTTP 常驻服务」，开启后即可复制客户端配置。
> 也可以用下面的命令启动。

stdio 适用于**绝大多数场景**——Claude Code、zcode、DSH 都是「启动子进程、走管道」
的模型，用上面的配置就够了。

HTTP 模式用于：需要**常驻服务**、**多个客户端同时接入**、或客户端只支持 HTTP/SSE 时。

```bash
marcel-ssh --mcp-server --mcp-http
```

启动时会把一个自动生成的访问令牌打印到 **stderr**：

```
[Marcel SSH] 已自动生成访问令牌（客户端需在 Authorization 头里带它）：

    a1b2c3d4....（64 位 hex）

[Marcel SSH] 本次启动有效，重启会换新令牌。要固定下来请用 --mcp-token。
```

| 参数 | 默认 | 说明 |
|------|------|------|
| `--mcp-http` | 关 | 启用 HTTP 传输 |
| `--mcp-port` | `8765` | 监听端口 |
| `--mcp-bind` | `127.0.0.1` | 绑定地址。**默认仅本机** |
| `--mcp-token` | 自动生成 | 访问令牌 |

客户端配置（示例）：

```json
{
  "mcpServers": {
    "marcel-ssh": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer <上面那个令牌>" }
    }
  }
}
```

### ⚠️ HTTP 模式的安全边界

stdio 客户端在本机启动 Marcel，通过进程间的管道通信。HTTP 客户端通过网络端口连接，
**能访问端口并持有有效令牌的客户端就能使用已保存的连接执行命令**。请像保管密码一样保管令牌和含令牌的客户端配置。

- **默认只绑 `127.0.0.1`**。要局域网访问必须显式改 `--mcp-bind`，此时启动日志会打
  风险警告。
- **强制令牌**，没有令牌直接拒绝启动（不是「可选认证」）。
- **限流** 60 次/秒，防止本机进程把它当高频执行通道刷。

**请勿将 MCP 服务直接暴露到公网。** 需要远程接入时，可以使用 SSH 隧道或私有网络。

---

## 工具清单

桌面端共 13 个 SSH / SFTP / 任务基础工具（Android 的对外 MCP 服务提供 11 个），
外加 `remote_subagent` 与按权限提供的 `memory_recall` / `memory` 两个共享记忆工具。
`remote_subagent` 没配模型时会返回说明清楚的失败结果，而不是从清单里消失。

## 共享长期记忆

外部 Agent 与 Marcel SSH 内置 Agent 可以共用同一份长期经验：在一侧查清的机器环境、
踩坑后的有效解法、用户偏好，另一侧可以直接查到。记忆按「全局 + 目标机器所在分组 + 目标机器」
返回，不会把其它机器的记忆混进来；**不提供历史会话读取**。

在 **设置 → 记忆** 中，可以分别设置两类调用方的权限。

| 设置 | 默认 | 说明 |
|------|------|------|
| 外部 MCP 客户端 | 只读 | Claude Code、ZCode 等可查询相关记忆；改为「可读写」才允许新增、修改和删除 |
| MCP 远程子 Agent | 可读写 | `remote_subagent` 自动带上目标机器的重点记忆，并能把验证过的新经验写回 |

两档都有「关闭」，且受「启用长期记忆」总开关约束。权限是**每台设备各自的本机授权**，
不会随跨设备同步扩散。修改或删除必须携带刚查到的 `version` 作为 `expected_version`。
版本冲突时，重新查询并核对内容后再改。

桌面应用、Android 应用里的 HTTP 服务和桌面独立启动的 MCP 服务，都跟随该设备在
**设置 → 记忆** 选择的记忆库。单次 MCP 调用使用请求开始时的选择，远程子 Agent 在
整个任务中固定同一个记忆库和目标机器。单个聊天会话的插件组合不影响外部客户端。

如果读取旧版本期间撤回写权限、移动机器分组，或修改连接的地址、端口、用户名，待提交的修改会停止。
即使连接名称不变，旧任务也不能继续把经验写给新目标。应用内服务可直接重新查询或发起新任务。
桌面独立服务会核对最新保存的连接。删除的机器无法再访问记忆，新增机器或更改机器地址、
端口或用户名后，请重启独立服务。通过 MCP 创建的临时连接只在本进程内有效。

| 当前记忆库 | 外部访问行为 |
|---|---|
| 内置 | 写入标为「MCP Agent」，可在内置记忆管理页查看、筛选与撤销 |
| 记忆插件 | 插件需支持接口 2.5 的结构化读写，并在 **本机插件** 中单独获得 `memory.external` 授权。修改交给该插件保存，不产生内置撤销记录 |
| 插件失效、未授权或版本不支持 | 不提供记忆工具，手动直接调用会返回错误。恢复授权并重新选择插件后，再刷新 MCP 工具列表或启动新任务。也可主动切回内置 |

服务不可用时不会改读其他库。普通 SSH 工具仍然可用。记忆插件只收到操作需要的范围键和
条目数据，不会获得 SSH 密码或历史会话。它可以通过另外授权的服务发送这些数据，请先确认
用途和服务地址，再开放外部访问。

### `memory_recall`

搜索目标机器可见的长期记忆，或按 id 取回完整正文。

| 参数 | 必填 | 说明 |
|------|------|------|
| `connection_id` | ✅ | 目标机器连接 ID，从 `list_connections` 获取 |
| `query` | | 空格分隔关键词；留空列出范围内最近更新的记忆，最多 50 条（给了 `ids` 时忽略） |
| `ids` | | 记忆 ID 数组，一次最多 5 个；给了就不搜索，直接返回这几条的完整正文 |

搜索结果里，正文不超过 600 字的整条返回；更长的只给头尾各 200 字，并多带
`contentTruncated: true` 与 `contentChars`（原文字数）。要改写这类记忆，先传 `ids` 读到全文，
不要只凭头尾改。

请原样使用查询返回的记忆 ID。插件记忆的外部 ID 与当前选择绑定，切换账号、重新选择
服务或重新授权后，需再次查询。旧 ID 不会定位到另一套库里的同名记录。

```jsonc
// 参数
{ "connection_id": "conn-1", "query": "nginx 配置" }
// 返回（节选）：memories 中包含 id、title、content、scope、kind、inject、version 等字段
{ "connectionId": "conn-1", "count": 1, "writable": false,
  "memories": [{ "id": "m1ab23", "title": "nginx 配置位置",
    "content": "实际位于 /opt/nginx，重载前先验证", "scope": "host",
    "scopeKey": "conn-1", "kind": "lesson", "inject": "full", "version": 2 }] }
// 按 id 取全文
{ "connection_id": "conn-1", "ids": ["m1ab23"] }
```

### `memory`

写入或更新共享记忆。外部客户端在只读模式下不会提供可写入的工具语义，直接调用也会被拒绝。

| 参数 | 说明 |
|------|------|
| `action` | `add` / `update` / `delete` |
| `connection_id` | 目标机器连接 ID |
| `scope` | `host`（新增时默认）/ `group` / `user`；分组名由目标机器真实配置解析，不接受客户端自造 |
| `kind` | `preference` / `fact` / `lesson` / `change` |
| `title`, `content` | 新增必填；标题最多 60 字；正文的上限看 `inject`：`full` 最多 600 字，`title` 最多 2000 字 |
| `inject` | 这条记忆进内置 Agent 系统提示词的方式：`full`（默认）整条进每次请求；`title` 只带标题，细节由 Agent 按需取回。偏好（preference）和置顶的记忆只能是 `full` |
| `id`, `expected_version` | 修改和删除必填，从刚才的查询结果取得 |

```jsonc
{ "action": "add", "connection_id": "conn-1", "scope": "host", "kind": "lesson",
  "title": "nginx 配置位置", "content": "实际位于 /opt/nginx，重载前先执行 nginx -t 验证" }
```

**不要写入密码、私钥、API Key、token 或含机密的连接串。** 记忆会进入后续模型请求。
机密只需记存放位置，不记值本身。内置库的改动会进入现有「对话与记忆」同步账本。
插件库成功写入后返回 `memoryId`，需要全文或最新版本时再调 `memory_recall`。
插件数据不会自动写入内置库或参加内置记忆同步。超时或取消后先检查实际结果，避免重复提交。

长操作不再依赖客户端的单次等待预算：上传、下载默认立即返回任务 ID；`ssh_execute`
10 秒内完成就直接返回，否则自动转成后台任务。所有任务统一用
`task_status` / `task_list` / `task_output` / `task_cancel` 管理。

### `list_connections`

列出所有已保存的连接（**不含**密码、私钥等敏感字段；临时连接会带 `temporary: true`）。

```jsonc
// 参数：无
// 返回：
[
  { "id": "conn-1", "name": "生产服务器", "host": "prod.example.com",
    "port": 22, "user": "deploy", "temporary": false }
]
```

拿到 `id` 后用它作为其它工具的 `connection_id`。

### `ssh_execute`

在远程服务器上执行一条命令。

| 参数 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `connection_id` | string | ✅ | 连接 ID |
| `command` | string | ✅ | shell 命令 |
| `timeout_ms` | integer | | 命令总时限（毫秒）。不填时，10 秒内完成直接返回，否则自动转后台；填了则到点结束，转后台后也按剩余时间生效 |
| `background` | boolean | | `true`：立即返回任务 ID；`false`：一直同步等待；不填：最多等 10 秒再自动转后台 |

```jsonc
// 10 秒内完成
{ "stdout": "...", "stderr": "", "exit_code": 0, "exit_code_known": true }

// 超过 10 秒自动转后台（命令仍在继续跑）
{ "task_id": "job_12", "kind": "command", "status": "running",
  "note": "用 task_status 查状态，用 task_output 读增量输出" }
```

> `exit_code` 非 0 是**命令的结果**，不是工具调用失败。`grep -q`、`test -f`
> 这类命令成功时也没有任何输出，别靠输出判断成败。
>
> `exit_code_known=false` 表示服务器根本没有返回 exit-status；此时 `exit_code`
> 只是兼容占位值，**不能据此判断命令失败**。`test_connection` 也会明确报告这种
> 「有输出但没有退出状态」的情况。
>
> exec 通道上 stdout 与 stderr 合流，统一从 `stdout` 返回；`stderr` 恒为空串
> （保留字段以稳定结构）。
>
> **sudo 密码**：命令需要 sudo 密码时，会依次尝试当前连接的 sudo 密码缓存、
> 已保存的 sudo 密码、当前连接实际使用的 SSH 登录密码。临时密码连接也支持最后一种；
> 私钥口令不会被当作 sudo 密码。无头模式**不会弹密码框**：没有匹配凭据或密码被服务器
> 拒绝时返回 `SudoAuthRequired`，且同一次 sudo 调用不会重复发送已被拒绝的密码。
> 此时命令可能已部分执行，不要不加检查地整段重试。

### `get_working_directory`

取远程当前工作目录。用于把相对路径解析成绝对路径。

```jsonc
// 参数：connection_id
// 返回：{ "connection_id": "conn-1", "working_directory": "/home/deploy" }
```

### `create_connection`

**动态创建临时连接**，不写入配置文件。

| 参数 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `name` | string | ✅ | 连接名（仅用于识别） |
| `host` | string | ✅ | 主机地址 |
| `port` | integer | | 默认 22 |
| `username` | string | ✅ | 用户名 |
| `auth_method` | string | ✅ | `"password"` 或 `"private_key"` |
| `password` | string | | `auth_method=password` 时必填 |
| `private_key_path` | string | | `auth_method=private_key` 时必填 |
| `passphrase` | string | | 私钥密码短语（如有加密） |

```jsonc
// 返回
{ "connection_id": "mcp-temp-<uuid>", "name": "...", "host": "...",
  "port": 22, "username": "...", "temporary": true }
```

**凭据只存在本进程内存里，不落盘、不进系统密钥链**，进程结束即消失。
适合「一次性连接一台机器，不想留痕」的场景。

### `test_connection`

测连通性：建会话 + 跑一条探针命令，返回诊断信息。

```jsonc
// 参数：connection_id
// 返回：
{ "status": "connected", "latency_ms": 412, "server_version": "Linux 6.8.0", "error": null }
{ "status": "failed", "latency_ms": 30017, "server_version": null,
  "error": "SSH error: 连接失败: connection timed out" }
```

### `sftp_upload`（Android 不提供）

上传本地文件到远端。

| 参数 | 说明 |
|------|------|
| `connection_id` | 连接 ID |
| `local_path` | 本地文件路径 |
| `remote_path` | 远端目标路径 |
| `background` | 默认 `true`：立即返回任务 ID；`false`：同步等待传完 |

```jsonc
// 默认（后台）
{ "task_id": "mcp-upload-<uuid>", "kind": "upload",
  "status": "running", "phase": "connecting" }

// background=false 且传完
{ "success": true, "bytes_transferred": 2048576, "duration_ms": 1230 }
```

写盘是**原子的**：数据先写到同目录的隐藏侧文件
`.{文件名}.marcel-upload-<uuid>`，完整校验通过后才 rename 成目标文件。所以目标
路径暂时不存在不代表传输失败；以 `task_status` 的终态为准。

同步上传/下载工具在 `tools/list` 根级声明了 `_meta.timeoutMs = 1800000`（30 分钟），
这是给支持该扩展的客户端的单次调用预算，不是服务端杀任务计时器。默认后台模式
本身通常几百毫秒就返回，不依赖这个值。

### `sftp_download`（Android 不提供）

下载远端文件到本地。本地父目录不存在会自动创建。参数和后台/同步语义与
`sftp_upload` 相同；目标文件通过 `.part` 临时文件 + 原子替换提交。

### `sftp_list`

列出远端目录。返回按名字排序（同一目录两次调用结果稳定）。

```jsonc
// 参数：connection_id, remote_path（可选，默认 "."）
// 返回：**裸数组**（不是 { "files": [...] }）
[
  { "name": "app.log", "path": "/var/log/app.log", "size": 1024000,
    "is_dir": false, "modified": null, "permissions": "644" }
]
```

> `remote_path` 默认 `"."`：SFTP 会话的起始目录就是登录用户的家目录，所以 `"."`
> 等价于家目录。**不要传 `"~"`**——SFTP 协议不做波浪号展开，那会被当成一个字面
> 目录名而报 ENOENT。路径请用绝对路径或 `.`。
>
> `modified` 恒为 `null`：底层 SFTP 元数据不保证提供 mtime，给不出就如实报 null，
> 不编造一个 `0`。

### `sftp_delete`

删除远端文件或目录。

| 参数 | 说明 |
|------|------|
| `connection_id` | 连接 ID |
| `remote_path` | 目标路径 |
| `recursive` | 是否递归删目录，默认 `false`（此时目录必须为空） |

⚠️ 不可恢复。

### 统一任务工具

`ssh_execute` 自动转后台、`sftp_upload` / `sftp_download` 后台模式、
`remote_subagent` 都会产生任务 ID。所有任务共用以下四个工具。

#### `task_status`

参数：`task_id`。

```jsonc
{
  "task_id": "mcp-upload-<uuid>",
  "kind": "upload",                 // command | upload | download | agent
  "status": "running",              // running | cancelling | completed | failed | cancelled | interrupted
  "phase": "transferring",          // connecting | transferring | verifying | committing | ...
  "connection_id": "conn-1",
  "local_path": "...",              // 文件任务才有
  "remote_path": "...",
  "bytes_transferred": 3145728,     // 文件任务
  "total_bytes": 8388608,
  "command": "...",                 // 命令任务
  "output_bytes": 1200,
  "exit_code": 0,
  "exit_code_known": true,
  "remote_may_continue": false,     // 取消/中断的命令：远端进程可能仍在跑
  "target_committed": true,         // 文件任务：目标文件是否已原子提交
  "started_at_ms": 0,
  "finished_at_ms": null,
  "error": null,
  "result": null                    // remote_subagent 的最终汇报
}
```

#### `task_list`

参数：`active_only`，默认 `false`。返回运行中 + 最近结束的任务，按开始时间倒序。
命令任务来自持久作业台账，MCP 自管的文件/agent 任务只存在当前 MCP 服务进程内。

#### `task_output`

参数：`task_id`、`offset`（默认 0）、`budget_bytes`（默认 32000，最大 32000）。

只对命令任务有效。返回增量 `delta` 与下次使用的 `offset`；如果输出太大导致中间
内容被环形缓冲淘汰，`lossy=true` 且 `skipped_bytes` 会如实说明，不能假装读全。

#### `task_cancel`

参数：`task_id`。

- 上传/下载：停止传输并清理 sidecar / `.part`；已有目标文件不被破坏。
- 命令：停止等待并关闭执行通道。**远端进程不保证被杀死**，`remote_may_continue`
  会为 `true`；需要确认时再用 `pgrep` / `ps` 查。
- 已完成/失败/取消的任务不会被改写终态。

### `remote_subagent`（可选）

把一个**自然语言的复杂任务**交给远程服务器上的子 agent 去跑：它会自己规划步骤、
调用上面那些工具、根据中间结果决定下一步，最后交回结论。

**注意**：只要以 `--mcp-server` 启动，这个工具就会出现在 `tools/list` 里，不会
因为「没配模型」而隐藏。没配模型时调用它，会返回一个 `status: "failed"` 且 `error` 说明
「尚未配置模型渠道与 API Key」的结果——按提示配好即可。

远程子 Agent 不能使用本机插件提供的模型渠道。如果默认模型来自插件，请在模型服务设置中改选可用的直连模型。其他 SSH 工具不受影响。

**共享记忆**：它启动时会自动带上目标机器的重点记忆，不需要先花一轮工具调用才看到历史经验；
细节可再用 `memory_recall` 搜索。默认可读写，可在 **设置 → 记忆 → MCP 远程子 Agent**
改为只读或关闭。无头任务没有对应 GUI 对话。使用插件库时需要额外授予
[`memory.external` 权限](#共享长期记忆)。开始时未获准的任务不会中途新增能力。
启动时记忆关闭或不可用，SSH 任务仍可继续，最终汇报会附上 `memory_notice` 说明本次未使用共享记忆。
已经注入记忆的任务若遇到切库或撤权，后续模型调用会停止，请按新选择重新发起任务。

之所以不做「没配就不列出」的门控：API Key 存在系统密钥链里，启动时无法廉价地
判断某个渠道是否真的可用；与其给一个可能误判的清单，不如让它在真正用不了时
给出**说清楚原因**的失败。

| 参数 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `connection_id` | string | ✅ | 连接 ID |
| `task` | string | ✅ | 任务描述（自然语言） |
| `timeout_seconds` | integer | | 总超时，默认 300 |
| `max_steps` | integer | | 工具调用步数上限，默认 25 |
| `background` | boolean | | 默认 `true`：立即返回任务 ID，最终汇报从 `task_status.result` 读取；`false` 同步等待 |

```jsonc
// background=false 的同步返回
{
  "status": "completed",
  "result": "……结论与说明……",
  "steps": [
    { "tool": "ssh_execute", "arguments": { "command": "df -h" }, "ok": true,
      "output_summary": "……" }
  ],
  "tool_calls": 3
}
```

**什么时候用 `remote_subagent` 而不是 `ssh_execute`**：

- 任务要多步、且**下一步取决于上一步的输出**（「先看磁盘，满了再找大文件」）
- 需要边查边改（部署、迁移、排查）
- 你自己编排要来回好几轮，而一句话就能说清

**什么时候别用**：单条命令、明确的文件传输——那些直接用基础工具，省时省 LLM 开销。

**它不会替你越权**：连接不存在、命令失败，它会如实报告并停下来，不会自作主张换一台
机器执行。`ssh_execute` 的 sudo 自动填充规则在这里同样生效：只能使用已有凭据，不能向用户
追问密码，也不能把密码写进命令或工具结果。

> 这个工具会调用 LLM，**消耗你自己的 API 额度**，且每次调用都是完整的一轮
> agent 循环。别拿它做基础工具能做的事。
>
> 默认后台模式下调用会立即返回 `{ "task_id": "...", "kind": "agent",
> "status": "running" }`；`task_cancel` 会停止后续模型与工具调用，但已经开始执行的
> 单条远端命令仍按命令取消的语义处理（不保证远端进程结束）。

---

## 安全模型

理解这一节很重要，因为它决定了你该在什么场合接哪些 agent。

### 命令不经过风险评估

外部调用的命令**不经过** Marcel SSH 内置的命令风险评估（`RiskAssessor`），
也**不弹审批**。这是刻意的产品决策：

> 是你把这个 agent 接进来的。外部 agent 自负其责，Marcel SSH 不做中间人。

对比：Marcel SSH **内置** agent 执行命令时，每一条都会过风险评估，命中高危档会
被拦下或要求人工审批。内置 agent 的模型可能被远端内容诱导，所以那里必须设闸门。

**因此**：只把 MCP server 接到你信任的 agent 上。不要把 stdio 端口转给不可信来源。

`remote_subagent` 继承同一条信任模型：它内部跑的每一步 SSH 操作**同样不审批**。区别只是
规划由 Marcel SSH 的模型完成而不是外部 agent——闸门状态完全一样。

### 凭据边界

- 已保存连接的密码 / 私钥密码短语在**系统密钥链**里，运行时由 Rust 侧读取，
  永不经过前端，也永不进入工具返回值。
- 临时连接（`create_connection`）的凭据只在**进程内存**，不落盘。
- sudo 自动填充只使用与当前主机、端口、账户匹配的专用凭据，或当前目标会话实际使用的
  SSH 登录密码；跳板机密码和私钥口令不参与。密码只经独立 SSH 通道发送，不进命令文本、
  工具结果或日志。
- `list_connections` 的返回里不含任何凭据字段。

### 主机密钥

无头模式**读的是与 GUI 同一个 `known_hosts.json`**（`<配置目录>/known_hosts.json`），
所以校验语义完全一致：未知主机按 TOFU 记录，**指纹与已记录的不符一律拒绝**。
跳过 PTY、跳过 UI 事件都不影响这条——区别只在「提醒谁」，不在「放不放行」。

> 只有该文件读不出来时才会退到 `%TEMP%` 下的 fallback 记录，此时启动日志会打警告。
> 退到 fallback 仍然校验，只是那份记录与 GUI 不共享。

### 工具能碰到的本地资源

外部调用被视为可信，所以工具对本机的权限**跟着 Marcel SSH 进程走**，没有额外的路径
沙箱：

- `sftp_upload` 的 `local_path` 可以是本进程权限内的任意可读文件
- `sftp_download` 的 `local_path` 可以是本进程权限内的任意可写路径（父目录会被创建）

也就是说，接入的 agent 能够读走本机上 Marcel SSH 能读的东西、往本机写它想写的文件。
这是「外部 agent 自负其责」这条决策的直接推论，不是遗漏。如果你不能接受，
就不要把不可信的 agent 接进来。

（返回值里不含凭据是一回事，工具本身能读写本地路径是另一回事——这里说的是后者。）

### 审计

所有外部调用都走统一的 `command_exec` 管理器，命令来源标记为 `ExternalMcp`
（区别于 `User` / `Agent` / `SystemTask`）。

无头模式**没有进程面板**（那是 GUI 的东西），所以这条标记的下游是日志与执行记录：
后台作业台账落在 `%TEMP%/marcel-ssh-mcp/ledger.jsonl`。

---

## 故障排查

| 现象 | 原因 / 处理 |
|------|------------|
| `list_connections` 返回空数组 | 配置目录不对。GUI 与无头模式必须指向同一目录；用 `--config-dir` 显式指定，或检查 `MARCEL_CONFIG_DIR` |
| `Connection not found` | `connection_id` 写错，或该连接已被删除。先调 `list_connections` |
| 连不上 / 认证失败 | 用 `test_connection` 看具体原因（网络、认证、主机密钥） |
| 命令跑了很久 | `ssh_execute` 超过 10 秒会自动返回任务 ID，命令仍在跑；用 `task_status` / `task_output` 继续，不要重复发同一条命令 |
| 命令超时 | 加 `timeout_ms`；注意超时返回的是**已收到的部分输出**，不是空 |
| 上传/下载没有立刻成功 | 默认返回任务 ID 是正常的；用 `task_status` 等到 `completed` 且 `target_committed=true`，不能把“已发起”当成“已传完” |
| `task_status` 查不到 ID | 上传/下载/agent 任务只在当前 MCP 服务进程内有效；服务重启后旧 ID 会失效。命令任务在作业台账保留期内仍可查 |
| `SudoAuthRequired` | 没有匹配当前连接的 sudo / SSH 登录密码，或密码已被服务器拒绝。MCP 不会弹密码框；先在 Marcel SSH 内置 Agent 中完成一次 sudo 认证并保存密码，或改用服务器允许的免密 sudo。不要盲目整段重试 |
| 客户端连不上 server | 确认 `command` 路径正确、`--mcp-server` 拼写正确。日志在 stderr，用 `RUST_LOG=debug` 提高详细度 |
| Windows 下没有任何输出 | 客户端必须用**管道**接 stdin/stdout（正常 MCP 客户端都这么做）。若你在终端里手敲 `marcel-ssh --mcp-server`，它会在读 stdin 时阻塞等待——这是正常的 |

---

## 平台支持

| 平台 | stdio | HTTP |
|------|-------|------|
| Windows / macOS / Linux | ✅ | ✅ |
| Android | ❌ | ✅ |

### Android 上怎么用

在 **设置 → 工具与扩展 → MCP 服务（对外）** 打开「启用 MCP 服务」，
把页面上的配置粘贴到支持 HTTP 的 MCP 客户端里（例如手机上 Termux 里的 Agent，连接 `127.0.0.1`）。
同一页的「外部 MCP」用来给 Marcel 内置的 Agent 添加工具。

- **谁能连**：默认「仅本机」（只绑 `127.0.0.1`）。选「局域网」会监听所有网卡，配置里的地址会自动换成手机的局域网 IP；
  同一网络里拿到令牌的设备都能执行**无审批**命令，只在可信网络或私有网络（Tailscale 等）里用。
- **保活**：服务开着时会启用前台服务（状态栏常驻通知），关掉服务后自动恢复；系统在极端情况下仍可能回收进程。
  重启 App 后服务是关闭状态，需要再打开。
- **对外服务不提供 `sftp_upload` 和 `sftp_download`。** 外部客户端的路径无法直接指向手机中的文件。安装 Linux 组件也不会把手机的文件访问权交给外部客户端。如需传文件，可以在应用内使用「文件」页或[内置 Agent 的上传下载](android-linux.md#在手机linux-和服务器之间传文件)。

---

## 实现位置

| 关注点 | 文件 |
|--------|------|
| 入口 / 参数 / 配置目录 | `src-tauri/src/mcp_server/cli.rs` |
| JSON-RPC 协议类型 | `src-tauri/src/mcp_server/protocol.rs` |
| stdio 并发分发 / 请求取消 | `src-tauri/src/mcp_server/stdio_transport.rs`、`request.rs` |
| HTTP 传输（认证 / 限流） | `src-tauri/src/mcp_server/http_transport.rs` |
| 工具 schema 与分发 | `src-tauri/src/mcp_server/tools.rs` |
| 共享记忆、作用域、访问权限与跨进程刷新 | `src-tauri/src/mcp_server/memory_tools.rs` |
| 内置与插件记忆的选择、版本和操作 | `src-tauri/src/mcp_server/memory_backend.rs` |
| 统一任务台账 / 进度 / 终态 | `src-tauri/src/mcp_server/tasks.rs` |
| 会话解析 / 命令执行 | `src-tauri/src/mcp_server/external_executor.rs` |
| SFTP 动作 | `src-tauri/src/mcp_server/sftp_ops.rs` |
| 无头 agent 任务 | `src-tauri/src/mcp_server/agent_task.rs` |
| GUI 托管的服务实例 | `src-tauri/src/mcp_server/runtime.rs` |
| GUI 命令层 | `src-tauri/src/commands/mcp_server.rs` |
| 设置页 | `src/components/settings/McpServerSection.tsx` |

请求分发（方法路由、参数校验、错误码）只有一份实现，挂在
`McpServer::handle_request` 上，stdio 与 HTTP 共用——两条接入路径的工具语义与
错误码因此逐字一致。stdio 的读循环、请求 worker 与 stdout writer 已分离：
长请求不会堵住后续请求，`notifications/cancelled` 在主循环即时处理。

任务 ID 的作用域要说清：

- 命令任务复用 `command_exec` 的作业台账，在台账保留期内可跨 MCP 服务重启查询；
- 上传/下载/`remote_subagent` 的任务只存在当前 MCP 服务进程内，重启后旧 ID
  返回未知（不会保留一条假 running）；
- 进程退出时先取消在途任务并等待清理，再关闭 SSH 会话。

无头连接能力在 `src-tauri/src/ssh/manager.rs` 的 `connect_headless` /
`disconnect_headless`。
