# 本机插件接口 V2

本文约定的是 **插件接口 2.2.0**。应用版本、插件版本、清单格式号和宿主函数命名空间各自独立。插件可提供手动文本操作、模型渠道，或同时提供两者。可从 [开发说明](plugin-development.md) 和 [Go / Rust 示例](../examples/plugins/README.md) 开始。

## 插件包

扩展名为 `.marcel-plugin` 或 `.zip`。使用普通单卷 ZIP，压缩方法为存储或 Deflate，根目录只放两个文件。

| 文件 | 内容 |
| --- | --- |
| `manifest.json` | UTF-8 JSON 对象，声明插件身份、版本、支持设备、权限和操作 |
| `plugin.wasm` | 单个 wasm32 核心模块，可按下文使用受限的 WASI Preview 1 |

不要加入外层目录、隐藏文件、重复文件、符号链接或加密条目。宿主只在内存里读取这两个文件。包本身和解压后的模块各不超过 16 MiB，清单不超过 64 KiB。

### 清单示例

这是 [Rust 示例模板](../examples/plugins/memory-rust/manifest.in.json) 的写法。下面的全零摘要仅为占位，构建时由 [示例脚本](../examples/plugins/build.py) 填入模块的实际 SHA-256。

```json
{
  "formatVersion": 1,
  "id": "example.memory-rust",
  "name": "临时记忆示例",
  "version": "1.0.0",
  "description": "写入一句话，再用关键词检索。",
  "api": "^2.0",
  "runtime": "wasm32-wasip1",
  "platforms": ["windows", "android"],
  "permissions": { "required": [], "optional": ["host.info"] },
  "actions": [
    { "id": "remember", "name": "写入临时记忆", "op": 1 },
    { "id": "search", "name": "按关键词检索", "op": 2 },
    { "id": "environment", "name": "查看运行环境", "op": 3 }
  ],
  "bufferBytes": 262144,
  "moduleSha256": "0000000000000000000000000000000000000000000000000000000000000000"
}
```

| 字段 | 规则 |
| --- | --- |
| `formatVersion` | 当前为整数 1。未知字段、重复字段和未来的清单格式会被拒绝 |
| `id` | 稳定标识。首字符是小写字母，末字符是小写字母或数字，中间可使用小写字母、数字、点、短横线或下划线，均为 ASCII。相同标识会进入替换确认 |
| `name`、`description` | 名称必需，说明可省略。显示为普通文本，名称不能空白或包含换行和方向控制符 |
| `version` | 完整语义版本，如 `1.2.3` 或 `1.2.3-beta.1`。构建元数据不参与升降级排序 |
| `api`、`app` | `api` 指定必需的插件接口范围。`app` 可选，额外限定 Marcel 应用版本。语法采用 Rust semver，如 `^2.0`、`>=1.18.0, <2`，精确版本使用 `=1.18.0` |
| `runtime` | 当前为 `wasm32-wasip1`，宿主使用 Wasmi 解释执行 |
| `platforms` | 非空且不重复。只写 `["android"]` 或 `["windows"]` 即可单端发布。清单也能识别 `linux`、`macos`、`ios`，不代表这些平台已有可用客户端 |
| `permissions` | 必须同时列出 `required` 与 `optional` 两个数组。权限名为无空格的可打印 ASCII，不能重复或在两组同时出现 |
| `actions` | 手动操作列表。仅提供模型时可以省略或填空数组。操作标识规则与插件标识相同。`op` 为非零无符号 32 位整数。操作标识与编号均须在插件内唯一 |
| `modelProvider` | 可选。从接口 2.1 起支持。提供模型时必须同时声明必需权限 `model.provider`，详见下文 |
| `services` | 可选。从接口 2.2 起支持[多步操作、设置和账号](#服务账号与设置)。存在此字段即采用多步协议，含仅使用本机存储的情况 |
| `bufferBytes` | 输入与输出复用的缓冲区大小，按字节计算，取值 1 至 1,048,576。请按实际分配填写 |
| `moduleSha256` | 直接对 `plugin.wasm` 的原始字节求 SHA-256，64 位小写十六进制 |

### 兼容检查

导入时先校验包和清单，按当前平台、接口、应用版本、运行环境、必需权限判断能否使用，再核验模块摘要和实际导入导出。预览不会运行模块。未知必需权限会阻止安装，未知可选权限保留显示且不能授予。**静态导入的宿主函数必须全部存在**，把权限写成可选并不能解决函数缺失。

旧包的 `^2.0`、`^2.1` 范围都包含 2.2.0，精确限定 `=2.1.0` 的包则不匹配。旧协议模型建议声明 `^2.1`，使用 `services` 请声明 `^2.2`。即使写了更宽的范围，模型接口仍要求至少 2.1，服务协议要求至少 2.2。无 `services` 的旧包即使预留了新服务的可选权限也不能取得这些权限。

本机导入可以明确确认降级或预发行版本。宿主另提供 `Device::select_compatible` 供将来接入可信版本索引。在同一插件中排除已撤回、预发行和不兼容项，更新时还排除不高于已装版本的项。剩余项按版本优先，同版优先当前平台专用包。该判断只能核对声明，安装仍需校验实际模块。当前没有市场、后台下载或自动更新。

## 模块调用

| 导出 | 类型 | 用途 |
| --- | --- | --- |
| `memory` | wasm32 非共享线性内存 | 插件持有的唯一内存 |
| `_initialize` | `() -> ()`，可选 | 每个新实例调用一次。不能包含 WASM start 段 |
| `buf` | `() -> i32` | 返回缓冲区起始地址，按无符号字节偏移解释，实例存续期间保持有效 |
| `run` | `(i32, i32) -> i32` | 两个参数依次是清单的操作编号和输入字节数，返回输出字节数 |

1. 宿主检查实际导入、导出和类型。初始化后调用 `buf()`，核对起始地址加 `bufferBytes` 位于当前内存中。入口必须由本模块实现。
2. 用户从公开操作中选择一项。宿主检查启用状态和本设备授权，根据操作标识取得编号，把 UTF-8 输入写在缓冲区开头，不加结束符。
3. 插件读取恰好指定长度的字节，在同一位置写回 UTF-8 文本并返回长度。可返回空文本。负数表示插件拒绝请求。超长或无效 UTF-8 会报错。输出按纯文本显示，`ERR:` 没有特殊含义。
4. 宿主重新获取内存视图、复制结果并清理已交换的缓冲区。插件自行维护的副本可能留在实例中。请勿将敏感数据作为试运行输入。

### 宿主函数与权限

`host.info` 允许读取运行环境。导入 `marcel_v1.host_info(ptr: i32, cap: i32) -> i32` 时必须在清单声明该权限。授权后，宿主在目标内存中写入 UTF-8 JSON 并返回字节数，未授权返回 `-1`，空间不足返回 `-2`。无效内存访问会终止本次运行。成功示例为 `{"platform":"android","arch":"aarch64","app":"1.18.0","api":"2.2.0"}`，实际值取自当前宿主。

WASI 模块名为 `wasi_snapshot_preview1`。只提供下列标准签名，每一项导入都会被核对。

| 导入 | 当前行为 |
| --- | --- |
| `args_get`、`args_sizes_get`、`environ_get`、`environ_sizes_get` | 空参数和空环境 |
| `clock_time_get`、`random_get` | 实时时钟、单调时钟与系统随机数，随机数请求每次最多 65,536 字节 |
| `fd_write` | 只接受标准输出和标准错误，统计字节数后丢弃内容，最多 1,024 个向量 |
| `sched_yield`、`proc_exit` | 前者直接返回，后者终止客体调用 |
| `poll_oneoff` | 返回 ENOSYS，不提供阻塞等待 |
| `fd_close`、`fd_fdstat_get`、`fd_fdstat_set_flags`、`fd_prestat_get`、`fd_prestat_dir_name` | 返回 EBADF，没有预先打开的目录 |

插件不能直接访问网络、设备文件、命令行、SSH 连接、密钥链或 Tauri 命令。账号、网络和本机存储可通过下文的服务协议请求宿主代办。当前没有插件后台常驻接口。

## 模型渠道

`model.provider` 允许插件接收完整的模型请求、转换正文并处理服务响应。插件可以影响模型看到的消息和 Agent 收到的工具调用。使用此模型的场景可能包含系统提示、对话历史、图片、工具结果、摘要或审批材料。用户需要同时信任插件作者和模型服务方。下面是 [Go 模型示例](../examples/plugins/provider-go/manifest.in.json) 中的清单片段。

```json
{
  "api": "^2.1",
  "permissions": { "required": ["model.provider"], "optional": [] },
  "actions": [],
  "modelProvider": {
    "endpoint": "https://api.openai.com/v1/chat/completions",
    "auth": "bearer",
    "modelsOp": 1,
    "requestOp": 2,
    "eventOp": 3
  }
}
```

- 三个编号都是非零无符号 32 位整数，与手动操作共用编号空间，不得重复。它们由宿主通过同一个 `run` 入口调用，不出现在试运行菜单。只有声明模型服务的包才能申请该权限，且不能列为可选。
- `endpoint` 是完整的 HTTPS 地址。仅设备本机的回环 IP 可用 HTTP，例如 `http://127.0.0.1:18189/v1/chat/completions`。不接受用户名、密码、查询串、片段及需改写路径的地址。宿主固定向授权地址 POST JSON，不跟随跳转。
- 未声明 `services` 时，`auth` 为 `none` 或 `bearer`。后者由宿主在发送前填入本机专属密钥，用户填写时无需加 `Bearer `。声明 `services` 后改用 `none` 或 `account`。插件不会收到渠道密钥或请求头。请勿把鉴权信息写进插件、地址、输入或输出。

| 调用 | 传给插件的 UTF-8 文本 | 插件返回 |
| --- | --- | --- |
| `modelsOp` | `{}` | 如 `{"data":[{"id":"demo"}]}`。模型 ID 非空、无首尾空白且唯一。未声明 `services` 时列表完全来自本机 |
| `requestOp` | Chat Completions 格式的流式请求 JSON，含模型、消息及此次可用的工具等 | 发给服务的完整 JSON 对象。宿主不接收额外的地址、方法或请求头参数 |
| `eventOp` | 每一行 SSE 的 `data:` 内容，移除前缀及其后至多一个空格。包括 `[DONE]`。其他行跳过，多条数据行各调用一次 | JSON 对象，字段为 `chunks`（默认空数组）和 `done`（默认 `false`）。每个块采用 Chat Completions 的增量格式 |

例如第一行正文可返回 `{"chunks":[{"choices":[{"index":0,"delta":{"content":"你好"}}]}]}`，结束时返回 `{"done":true}`。没有内容要追加时可返回 `{}`。只接受一个候选，整个回复使用同一个候选编号。非空 `finish_reason` 后可再发空 `choices` 的用量帧。工具参数可以分片，同一工具的编号、标识和名称要保持一致，拼接后参数必须是 JSON 对象。工具执行仍走 Agent 原有的授权与审批流程。没有明确收到 `done: true` 就断开会报错，未完成的工具调用不会执行。

每次列出模型、发起请求或重试都使用独立实例。同一请求的 `requestOp` 和后续所有 `eventOp` 共享实例，等待网络时仍占用一个运行名额。单次传入和传出的内容各自必须放得进 `bufferBytes`，完整请求也受此限制。输入过长时请先缩短对话或减少附件。

## 服务、账号与设置

从 2.2 起，手动操作和模型渠道都可以声明 `services`。宿主用同一个插件包生成桌面和手机的设置页。作者可以声明账号、设置项和固定的服务操作，不能注入 HTML 或执行前端脚本。以下是[账号示例](../examples/plugins/accounts-go/manifest.in.json)的简化片段，示例服务地址仅用于演示结构。

```json
{
  "api": "^2.2",
  "permissions": {
    "required": ["model.provider", "account.use", "network:models"],
    "optional": ["network:quota", "storage.local"]
  },
  "actions": [{"id": "quota", "name": "查看余额", "op": 4}],
  "modelProvider": {
    "endpoint": "https://api.example.com/v1/chat/completions",
    "auth": "account", "modelsOp": 1, "requestOp": 2, "eventOp": 3
  },
  "services": {
    "accounts": {
      "header": "X-Api-Key", "prefix": "",
      "oauth": {
        "authorizationEndpoint": "https://id.example.com/authorize",
        "tokenEndpoint": "https://id.example.com/token",
        "clientId": "marcel-public",
        "scopes": ["models"]
      }
    },
    "routes": [
      {"id": "models", "name": "模型目录", "method": "GET", "endpoint": "https://api.example.com/models", "useAccount": true},
      {"id": "quota", "name": "查询余额", "method": "POST", "endpoint": "https://api.example.com/quota", "useAccount": true}
    ],
    "settings": [
      {"id": "nickname", "label": "昵称", "kind": "text", "default": ""},
      {"id": "details", "label": "显示详情", "kind": "toggle", "default": true},
      {"id": "region", "label": "区域", "kind": "select", "options": ["east", "west"], "default": "east"}
    ]
  }
}
```

### 授权和请求目标

| 声明 | 用途 |
| --- | --- |
| `services.routes` | 每条路由的唯一 `id` 必须对应一个 `network:<id>` 权限，可选或必需。每条只对应一个明确的地址和方法。不能申请通配符。地址规则与模型地址相同 |
| `services.accounts` | 需同时声明必需权限 `account.use`，且至少有一个模型或路由使用账号。模型以 `auth: "account"` 指定，路由以 `useAccount: true` 指定。未指定的路由不附带账号 |
| `services.settings` | 设置项标识唯一，`default` 必填并且类型正确。`text` 使用字符串，`toggle` 使用布尔值，`select` 使用 `options` 中的一个字符串，选项不能重复。宿主按默认值补齐缺项，拒绝未知字段。普通设置会发给插件，同一包的账号共用，不能存放秘密 |
| `storage.local` | 可选或必需。允许存取本机普通文本，按插件、包摘要和本机账号分别保存。没有活动账号时使用独立的匿名空间 |

模型插件可以将收到的消息发给**任何已授权的路由**，也可以把它们写入已授权的本机存储。只授予确实需要的能力。地址显示的是宿主连接的服务，服务自身可能再转发数据。请逐一确认作者、登录服务和所有能接收访问令牌或正文的地址可信。

### 多步操作

声明了 `services` 才切换到以下协议。第一次调用 `run` 时，宿主将原输入放入 `input`。手动操作用字符串，`modelsOp` 用空对象，`requestOp` 用原请求对象。以手动操作为例，`accountId` 为本机随机标识或 `null`，`grants` 为本设备实际授予的权限。

```json
{"input":"","settings":{"nickname":"","details":true,"region":"east"},"accountId":"0035ff1d-0ac9-4157-a542-7f89cffcdca7","grants":["model.provider","account.use","network:models","network:quota","storage.local"]}
```

每次输出只能选择以下一种。宿主处理完一步后，仍用原实例和同一编号调用 `run`，这次只传右栏的对象。需要跨步骤使用的设置和中间结果由实例自行保存。

| 插件输出 | 下一次输入或最终效果 |
| --- | --- |
| `{"http":{"route":"models"}}` | GET 无请求体。返回如 `{"response":{"route":"models","status":200,"body":{"data":[{"id":"demo"}]}}}` |
| `{"http":{"route":"quota","body":{"region":"east"}}}` | POST 要有 JSON 请求体，可为 `null`。返回如 `{"response":{"route":"quota","status":200,"body":{"remaining":42}}}` |
| `{"storage":{"op":"set","key":"quota","value":"42"}}` | `{"storage":{"key":"quota","value":"42"}}` |
| `{"storage":{"op":"get","key":"quota"}}` | 同上，键不存在时 `value` 为 `null` |
| `{"storage":{"op":"delete","key":"quota"}}` | `{"storage":{"key":"quota","value":null}}` |
| `{"useOriginalRequest":true}` | 仅限 `requestOp`。完成准备，沿用 Marcel 最初生成的流式 Chat Completions 请求。即使经过多步操作，也不会把账号标识、设置、授权列表或上一步回包一并发给模型服务 |
| `{"result":"剩余额度 42"}` | 完成手动操作，返回纯文本。模型操作的 `result` 必须为模型列表或请求 JSON 对象，例如 `{"result":{"data":[{"id":"demo"}]}}` |

- 如果模型服务可以直接接收 Chat Completions，请优先使用 `useOriginalRequest`，省去插件重复解析和拼接大段对话的开销。Marcel 仍会先把原请求交给插件，检查输入大小、授权和当前账号，再向清单中的模型地址发送请求。需要修改请求体时，返回 `{"result":{...}}`，其中填入完整的新请求。
- 每次调用最多进行 32 步网络或存储操作，随后仍可返回最终结果。各步的完整输入和输出（包括 JSON 外层及转义）都要放得下 `bufferBytes`。模型流的 `eventOp` 始终走原有事件协议，不能发起额外步骤。
- 每次路由请求最长 30 秒。宿主只接收 2xx 的 JSON 响应，空响应体转换为 `null`。路由不可改写地址、方法、请求头或携带登录凭据参数。宿主不跟随重定向，不把响应头、失败原文或系统错误交给插件。权限不足、格式不符或请求失败即停止。先看 `grants`，在用户拒绝可选权限时提供可用的替代操作。
- 存储键为非空字符串，值为字符串。每个包的全部账号共用 4 MiB，按键和值的 UTF-8 长度加每条 64 字节记账。单次写入独立提交。取消和失败不能撤回已经完成的写入或发出的请求。模型管理器重试时会从 `requestOp` 起重新执行，请把前置操作设计成可安全重复，避免重复扣费、创建任务或累加计数。
- 更改设置、清空插件数据或更换账号都会取消旧请求。移除账号会删除相应存储。停用、替换、回退和重新授权会移除所有原账号及其数据。普通设置和匿名数据按包摘要保存，保留当前和上一个不同的包。清除数据会删除两版全部键值，保留设置与账号。卸载清除全部本机插件数据。

### 登录与凭据

省略 `accounts.oauth` 时由用户手动填写密钥。鉴权头默认为 `Authorization`，前缀默认为 `"Bearer "`（含末尾空格）。宿主将前缀与当前账号的访问令牌或密钥直接拼接。无前缀要明确填 `""`。可自定义合法鉴权头和可打印 ASCII 前缀。不能覆盖主机、Cookie、来源、请求体、代理、连接、转发等控制头，详见[校验规则](../src-tauri/src/plugins/package/services.rs)。

填写 `oauth` 时使用系统默认浏览器和公开客户端授权码流程。按 [RFC 8252 的回环回调](https://www.rfc-editor.org/rfc/rfc8252.html#section-7.3) 注册 `http://127.0.0.1:{动态端口}/oauth/callback`，服务方须允许端口变化。宿主生成独立的 `state` 与 [PKCE S256](https://www.rfc-editor.org/rfc/rfc7636.html#section-4.2) 验证串，等待浏览器回调最多 5 分钟。请勿将客户端密钥写进包。登录信息留在浏览器和宿主，插件只得到账号标识。

- `authorizationEndpoint`、`tokenEndpoint` 填最终地址，`clientId` 填公开客户端标识。可选 `scopes` 每项一个范围。可选 `issuer` 须与授权页同源，填入后回调必须包含完全相符的 [`iss`](https://www.rfc-editor.org/rfc/rfc9207.html#section-2.4)。未指定且授权、令牌地址同源时，回调可以省略 `iss`，提供时须与授权源匹配。
- 若两端点跨源，登录和刷新前会从授权方读取 [OAuth 元数据](https://www.rfc-editor.org/rfc/rfc8414.html#section-3.3) 或 OpenID Connect 发现文档，核实发行方、授权地址和令牌地址。支持带路径的同源 `issuer`。校验失败不会向令牌地址提交授权码或刷新令牌。
- 每次元数据与令牌请求最长 30 秒，响应最多 256 KiB。令牌端点需接受表单请求，返回含 `access_token` 的 JSON 对象。可带 `expires_in`（秒）、`refresh_token` 和 `token_type`（仅 Bearer）。宿主按需刷新，支持刷新令牌轮换。服务返回 401 时只标记对应令牌，下一次请求再刷新或提示重新登录。不会自行换到其他账号。
- 同一次运行中的并发调用会共用同一账号的刷新结果。开发版与正式版共用本机配置时，另一进程同时刷新该账号会提示稍后重试。刷新进程意外退出时，最多等待 60 秒可再次尝试。
- 凭据使用系统密钥链或 Android Keystore 保护。宿主会拦截常见的明文凭据回显，不能阻止已获授权的服务以其他方式转交数据。请勿使用不可信的登录服务或资源地址。

## 运行与回收

- 安装、重新授权和回退都先用选定的权限试启动。试启动实例随即丢弃。旧协议手动操作首次调用时加载可复用实例。声明 `services` 后每次手动操作独占新实例，结束即释放。同一安装修订的手动操作依次执行，模型请求独立运行。
- 手机最多同时占用两个运行名额，桌面四个。检查模块、试启动也会占用名额。空闲实例在约 60 秒后释放，名额紧张时优先释放最久未用的实例。已安装和已启用的数量不受这个名额限制。
- 单实例线性内存上限为 32 MiB，最多一个函数表，至多 65,536 项。宿主还会预检函数、局部变量、数据段及控制结构的复杂度，详细数值见 [资源检查](../src-tauri/src/plugins/runtime/limits.rs)。程序和解释器还有额外内存开销。
- 实例化、`_initialize` 和 `buf` 共用 3 秒预算，单次 `run` 为 2 秒。宿主分段检查截止时间和取消信号。读包、排队、校验和编译耗时另计。时间预算不能保证精确到毫秒中断。
- 取消、超时、执行错误、停用、更新、重新授权、回退、卸载或退出都可能让实例失效。临时状态随之丢弃。更改模型密钥也会终止旧修订的请求。旧请求与重试不能交给同名新包。
- 这是应用进程内的受限执行环境。请只使用来源可信的包。文件摘要用于确认内容一致性，不能验证作者身份或保证应用进程级隔离。
