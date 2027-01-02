# 本机插件接口 V2

本文约定的是 **插件接口 2.17.0**。2.17 支持[调整主导航布局](plugin-ui.md#调整主导航布局)，也可通过普通协作服务[指定文件列表的排序规则](#接管内置服务和调用原实现)。

2.16 支持[引用连接、对话和任务，设置任务上下文](#对象引用与任务上下文)、[保存自管凭据和选取响应头](#自管凭据与响应头)，也允许[任务引擎独立运行和接收指定工具的公开结果](plugin-composition.md#使用任务引擎)。

2.15 支持用普通协作能力[接管内置服务和调用原实现](#接管内置服务和调用原实现)、在运行中[申请更新动态能力](#动态注册与发现)，以及在用户确认后[换包迁移](#换包迁移)。

2.14 支持[查询已连接的服务和事件](plugin-composition.md#查询已连接的服务和事件)、[在服务调用前后处理数据](plugin-composition.md#在服务调用前后处理数据)、[运行插件自己管理的代码](plugin-javascript.md#运行插件自己管理的代码)、[按需申请联网](#按需申请联网)和[由插件选择模型地址](#由插件选择模型地址)。

2.13 增加[生命周期通知](#本机自动化)、[后台服务与托管连接](#后台服务与托管连接)。2.12 增加[可复用界面组件](plugin-ui.md#可复用界面组件)。2.11 支持[申请调用本轮工具](#申请调用本轮工具)、[按顺序处理工具调用](plugin-composition.md#按顺序处理工具调用)和[结构化状态](#结构化状态)。

2.10 支持[替换内置查询工具](#替换内置查询工具)和[跨入口共享选项](plugin-ui.md#跨入口共享选项)。本机默认和[对话组合](plugin-composition.md#对话组合与控制事件)可分别选择工具提供方。

2.9 支持[兼容导入](#兼容导入)、[JavaScript 兼容接口](plugin-javascript.md)、[带返回值的扩展点](plugin-composition.md#定义带返回值的扩展点)、[任务引擎](plugin-composition.md#使用任务引擎)、[历史和上下文编排](plugin-composition.md#编排历史和上下文)、[工具编排](plugin-composition.md#选择工具和安排执行顺序)与[消息和工作区布局](plugin-ui.md#调整主界面和对话布局)。

2.8 支持[主动申请宿主操作](#主动申请宿主操作)、[扩展路由和流式连接](#扩展路由和流式连接)、[附加登录参数](#登录与凭据)、[等待输入和事件](#长任务与诊断)、[会话卡片](plugin-ui.md#插件会话卡片)与[控件联动](plugin-ui.md#展示数据和联动)。对话组合新增[请求和分段回复处理](plugin-composition.md#控制模型请求和分段回复)、[指定工具的结果加工](plugin-composition.md#加工指定工具的输出)、[多子任务安排](plugin-composition.md#按优先级安排多个子任务)，并可[检查依赖](plugin-composition.md#检查依赖)和[调整处理顺序](plugin-composition.md#调整处理顺序)。

2.7 新增 [JavaScript 模块](#javascript-模块)、[动态注册与发现](#动态注册与发现)、[对话组合与控制事件](plugin-composition.md#对话组合与控制事件)、[可替换的宿主服务](#可替换的宿主服务)、[主界面布局和状态](plugin-ui.md#调整主界面和对话布局)、[长任务与诊断](#长任务与诊断)。2.6 新增[多供应商与响应格式](#多供应商与响应格式)、[账号额度与查询参数](#账号额度与查询参数)、[对话控制](#对话控制)、[本机自动化](#本机自动化)、[工作区标签、临时授权和远程操作](plugin-ui.md)。从 2.5 起，可以[提供或调用其他插件的能力、发布和订阅事件](plugin-composition.md)，在界面上添加[宿主操作按钮](plugin-ui.md#宿主操作按钮)，也可以接入[记忆管理、复盘与外部访问](#记忆管理复盘与外部访问)。从[开发说明](plugin-development.md)和 [Go / Rust 示例](../examples/plugins/README.md) 开始。应用版本、插件版本、服务版本、清单格式号和宿主函数命名空间各自独立。

## 插件包

扩展名为 `.marcel-plugin` 或 `.zip`。使用普通单卷 ZIP，压缩方法为存储或 Deflate。按清单里的 `runtime` 选择包结构。

| `runtime` | ZIP 根目录 | 能做什么 |
| --- | --- | --- |
| `ui` | 仅 `manifest.json` | 从接口 2.4 起可直接添加、包裹、替换界面，打开声明式页面或带本地脚本的自定义页面。[完整示例](plugin-ui.md#只用一个清单做插件)无需编译 |
| `wasm32-wasip1` | `manifest.json` 和 `plugin.wasm` | 手动操作、模型、工具、服务、事件，均可搭配界面。模块为单个 wasm32 核心模块，可使用受限的 WASI Preview 1 |
| `javascript` | `manifest.json`、`plugin.js` 及所需模块 | 2.7 起通过内嵌 QuickJS 执行 ES 模块。2.9 起可选子目录与兼容接口。与 WASM 共用授权和服务协议 |

`manifest.json` 是 UTF-8 JSON 对象。界面源码内嵌在清单里。不要加入外层目录、隐藏文件、重复文件、符号链接、加密条目或无关文件。包本身和解压后的模块各不超过 16 MiB，清单不超过 64 KiB。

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
| `id` | 稳定标识。首字符是小写字母，末字符是小写字母或数字，中间可使用小写字母、数字、点、短横线或下划线，均为 ASCII。相同标识会进入替换确认。`marcel-model-v26-` 是渠道保留前缀，不能用作插件或供应商标识的开头 |
| `name`、`description` | 名称必需，说明可省略。显示为普通文本，名称不能空白或包含换行和方向控制符 |
| `version` | 完整语义版本，如 `1.2.3` 或 `1.2.3-beta.1`。构建元数据不参与升降级排序 |
| `api`、`app` | `api` 指定必需的插件接口范围。`app` 可选，额外限定 Marcel 应用版本。语法采用 Rust semver，如 `^2.0`、`>=1.18.0, <2`，精确版本使用 `=1.18.0` |
| `runtime` | 纯界面填 `ui`。WASM 模块填 `wasm32-wasip1`，JavaScript 模块填 `javascript`。每个包选一种运行环境 |
| `runtimeFeatures` | 可选。JavaScript 包可声明 `js.compat`（2.9）或 `js.external`（2.14），用数组列出。前者提供兼容接口，后者允许执行插件提供的源码。不认识的扩展会阻止导入 |
| `imported` | 仅由宿主为转换结果生成。普通包和转换器都不能自行填写 |
| `platforms` | 非空且不重复。只写 `["android"]` 或 `["windows"]` 即可单端发布。清单也能识别 `linux`、`macos`、`ios`，不代表这些平台已有可用客户端 |
| `permissions` | 必须同时列出 `required` 与 `optional` 两个数组。权限名为无空格的可打印 ASCII，不能重复或在两组同时出现 |
| `actions` | 手动操作列表。已有模型、工具、对外服务、动态目录等可运行入口时可以省略或填空数组。仅声明服务依赖或迁移操作不算入口。操作标识规则与插件标识相同。`op` 为非零无符号 32 位整数。操作标识与编号均须在插件内唯一 |
| `modelProvider` | 可选。从接口 2.1 起支持。提供模型时必须同时声明必需权限 `model.provider`，详见下文 |
| `services` | 可选。从接口 2.2 起支持[多步操作、设置和账号](#服务账号与设置)。接口 2.3 新增[工具、服务和事件](#agent-工具服务和事件)，2.5 新增[插件间协作](plugin-composition.md)。声明后手动操作等采用多步协议；[换包迁移](#换包迁移)等离线操作单独约定 |
| `ui` | 从接口 2.4 起支持[界面扩展](#界面扩展)。纯界面包必填且非空，有后端模块的包可选。每项都要有对应的 `ui:<id>` 权限 |
| `bufferBytes` | WASM 与 JavaScript 包必填。单次输入与输出的 UTF-8 字节上限，取值 1 至 1,048,576。WASM 须按实际共享缓冲区大小填写 |
| `moduleSha256` | WASM 与 JavaScript 包必填。单文件对模块原始字节求 SHA-256，64 位小写十六进制。多文件见下文 |

**纯界面包** 可申请入口的 `ui:<id>` 权限，宿主按钮还需对应的 `host:<operation>`，状态节点还需 `state:<signal>`。请省略 `actions`，也可填空数组。不能声明 `modelProvider`、`services`、`bufferBytes` 或 `moduleSha256`。如需手动操作、插件间协作、独立账号、网络路由或本机存储，请用 WASM 或 JavaScript 包。

### 兼容检查

导入时先校验包和清单，按当前平台、接口、应用版本、运行环境、必需权限判断能否使用。预览不会执行**待安装包**。使用兼容导入时，用户选定的已安装转换器会先在独立实例中离线运行。未知必需权限会阻止安装，带后端模块的包中未知可选权限保留显示且不能授予。WASM 包还要核验模块摘要和实际导入导出。**静态导入的宿主函数必须全部存在**，把权限写成可选并不能解决函数缺失。

旧包的 `^2.0` 到 `^2.16` 范围都包含 2.17.0，精确限定 `=2.6.0` 则不匹配。请按实际用到的最新能力填写 `api`。模型渠道至少需要 2.1，多步服务至少需要 2.2，`services.tools`、`providers` 和 `hooks` 至少需要 2.3，`ui` 至少需要 2.4。使用 `host` 节点、`provides`、`requires`、`publishes`、`subscribes` 或扩展记忆权限时至少需要 2.5。多供应商、额度、自动化、`agentMode`、`agentContext` 和 `workflow` 至少需要 2.6。JavaScript 模块、手动刷新动态目录、长任务及对话组合控制至少需要 2.7。主动宿主操作、扩展路由和会话卡片等 2.8 能力至少需要 2.8。兼容导入、任务引擎和工具编排等需要 2.9。替换内置查询工具、共享输入或显示共享选项需要 `^2.10`。`callTools`、`chainTools`、`toolChain`、`stores`、`storeImports` 和界面读取结构化状态至少需要 2.11。组件定义与引用至少需要 2.12，生命周期事件、相应任务等待条件和 `jobs[].service` 至少需要 2.13。

使用 `modules`、`wrap`、`dispatch: "around"`、`js.external`、`services.resources` 或静态模型的 `$network` 至少需要 2.14。使用 `services.catalog.live: true` 或 `services.migration` 至少需要 2.15，请填写 `api: "^2.15"`。依赖内置服务 `marcel.editor.save` 或 `marcel.conversation.model` 的包也请把下限设为 2.15。

在 `services.hostOperations` 中使用 `objects.current`、`objects.list`、`objects.open`、`objects.create` 或 `task.context`，在 `services.resources` 中使用 `credentials` 或 `responseHeaders`，或使用 `services.independentEngine`、`services.engineTools`，请填写 `api: "^2.16"`。这些能力须在原包声明，不能通过动态目录添加。旧包预留的可选权限不会自动启用新能力。

使用主导航位置 `app.navigation` 或依赖内置服务 `marcel.files.order` 时，请填写 `api: "^2.17"`。旧宿主能识别普通 `provides` 和 `requires`，不代表它已经提供或会调用这项服务。

即使填写更宽的范围，宿主也会核对实际能力。兼容旧版时请省略它不认识的字段，包括空数组。兼容 2.15 时请省略 `independentEngine` 和 `engineTools`，不要显式写 `false` 或 `[]`；兼容 2.14 时还要省略 `catalog.live`。

每项必需的 `host:<operation>` 权限都要在本机支持的入口中找到能执行该操作的按钮。只在其他平台有对应入口，或本机所有按钮都放错位置时，该版本不兼容。可选操作不影响安装，只能在匹配的位置使用。详见[宿主操作按钮](plugin-ui.md#宿主操作按钮)。

本机导入可以明确确认降级或预发行版本。宿主另提供 `Device::select_compatible` 供将来接入可信版本索引。在同一插件中排除已撤回、预发行和不兼容项，更新时还排除不高于已装版本的项。剩余项按版本优先，同版优先当前平台专用包。该判断只能核对声明，安装仍需校验实际包。当前没有市场、后台下载或自动更新。

## 兼容导入

要让 Marcel 识别一种新格式，在 JavaScript 或 WASM 插件中声明导入器。用户安装并授权转换器后，在它的卡片上点 **兼容导入**，选择已授权的格式和文件。导入器只负责把本次文件转换为独立包。后续运行、停用和回退不依赖转换器。

下面的声明放在转换器清单里。每种格式需要唯一标识、名称、单独的非零操作编号和对应的必需或可选权限。扩展名用于文件选择，不是内容校验。用小写字母和数字，内部也可以有短横线和下划线。

```json
{
  "api": "^2.9",
  "permissions": { "required": [], "optional": ["importer:notes"] },
  "services": {
    "importers": [
      { "id": "notes", "name": "笔记工具包", "op": 7, "extensions": ["zip"], "archive": true }
    ]
  }
}
```

### 输入与返回

宿主把已选文件交给一次性实例。只调用声明的 `op`，输入为下面这样的 JSON 文本，不走多步协议。转换期间没有账号、设置、网络、本机存储、宿主信息或 `host.step`。请只解析数据，不要执行原包的脚本。

```json
{
  "format": "notes",
  "files": {
    "meta.json": { "size": 2, "text": "{}" },
    "lib/main.mjs": { "size": 1536000 }
  }
}
```

- `archive` 省略或为 `false` 时只提供名为 `source` 的单文件。设为 `true` 时读取普通 ZIP，按相对路径列出文件，目录用 `/` 分隔。禁止越出包目录、同名条目和符号链接。文件和解压后内容分别受 16 MiB 上限保护。
- `size` 为字节数。按小文件优先的顺序，把能装入转换器 `bufferBytes` 的内容附在目录内。无空字节的 UTF-8 用 `text`，其余用 `base64`。只有大小时仍可直接引用原文件，目录本身装不下时停止。
- 直接返回含 `manifest` 和 `files` 的对象。每个输出文件只能指定 `text`、`base64`、`source` 之一。后者是对应输入文件的完整相对路径，可以改名和重新组织目录。纯界面包省略 `files`。不允许自填 `moduleSha256` 或 `imported`。

例如转出能在手机上独立运行的 JavaScript 模块，下面只展示返回格式，实际代码来自用户选择的文件。转换器可按原包需要声明单端或双端。

```json
{
  "manifest": {
    "formatVersion": 1, "id": "notes.reader", "version": "1.0.0", "name": "笔记阅读",
    "runtime": "javascript", "runtimeFeatures": ["js.compat"], "api": "^2.9",
    "platforms": ["android"], "permissions": { "required": [], "optional": [] },
    "bufferBytes": 65536, "actions": [{ "id": "read", "name": "阅读", "op": 1 }]
  },
  "files": {
    "plugin.js": { "text": "export { run } from './lib/main.mjs'" },
    "lib/main.mjs": { "source": "lib/main.mjs" }
  }
}
```

### 身份与更新

宿主按转换器标识、格式标识和结果清单的原始 `id` 生成独立标识。请用稳定的原始标识，版本号单独填写。转换器升级后可以继续更新同一插件。不同转换器、不同格式和原生包不会因为源标识相同而相互替换。

在结果清单的 `ui[].slot`、`ui[].key`、`services.outputTools[]` 和 `services.engineTools[]` 中，使用 `plugin:$self:局部标识` 引用自己的工具或子位置。以原始插件标识为所有者的同类引用也会重定位。其他插件标识、示例文本和脚本保持原样。

`imported` 记录转换器标识、名称、版本、格式、原始标识和源文件 SHA-256。安装确认时重新读取原文件并用同一修订重新转换，源文件和生成包的摘要都要相符。请保持输出确定，避免随机标识和当前时间。原包改变、授权变化、试启动失败或取消时不会替换已安装版本。

转换结果必须符合普通包的所有约束。把其他运行环境的入口文件改名不能补齐缺失的接口，例如需要桌面原生库的代码不能因此在手机上运行。转换器和每个转换包分别授权。转换器可以生成可执行代码，安装前请同时核对转换器与原作者。

## 界面扩展

在清单顶层声明 `"api": "^2.4"` 和 `ui` 数组。每个入口用 `slot` 选择位置，用 `id` 绑定一项必需或可选权限。例如授予 `ui:estimate` 可打开 `id` 为 `estimate` 的页面。可在现有组件旁加按钮、包裹或替换指定展示区、打开独立页面，也能为其他插件预留子位置。完整位置、跨端规则、表单和脚本示例见[插件界面开发指南](plugin-ui.md)。

界面权限只控制该入口的使用。WASM 或 JavaScript 包中的按钮可以调用本插件声明的手动操作，沿用原来的输入、返回值和授权检查。未授予某个入口时，手动操作仍可从管理页试运行。仅添加 `ui` 不会切换到多步协议。需要账号、联网或持久化时，按下文声明 `services` 及相应权限。

## 模块调用

以下模块导出和宿主函数适用于 `wasm32-wasip1` 包。JavaScript 与 WASM 共用后文的服务协议。纯界面包的交互方式见[界面开发指南](plugin-ui.md)。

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

`host.info` 允许读取运行环境。导入 `marcel_v1.host_info(ptr: i32, cap: i32) -> i32` 时必须在清单声明该权限。授权后，宿主在目标内存中写入 UTF-8 JSON 并返回字节数，未授权返回 `-1`，空间不足返回 `-2`。无效内存访问会终止本次运行。成功示例为 `{"platform":"android","arch":"aarch64","app":"1.18.0","api":"2.17.0"}`，实际值取自当前宿主。

WASI 模块名为 `wasi_snapshot_preview1`。只提供下列标准签名，每一项导入都会被核对。

| 导入 | 当前行为 |
| --- | --- |
| `args_get`、`args_sizes_get`、`environ_get`、`environ_sizes_get` | 空参数和空环境 |
| `clock_time_get`、`random_get` | 实时时钟、单调时钟与系统随机数，随机数请求每次最多 65,536 字节 |
| `fd_write` | 只接受标准输出和标准错误，统计字节数后丢弃内容，最多 1,024 个向量 |
| `sched_yield`、`proc_exit` | 前者直接返回，后者终止客体调用 |
| `poll_oneoff` | 返回 ENOSYS，不提供阻塞等待 |
| `fd_close`、`fd_fdstat_get`、`fd_fdstat_set_flags`、`fd_prestat_get`、`fd_prestat_dir_name` | 返回 EBADF，没有预先打开的目录 |

插件不能直接访问网络、设备文件、命令行、SSH 连接、密钥链或 Tauri 命令。账号、网络、[自管凭据](#自管凭据)、本机存储和用户手选的文件可通过下文的服务协议请求宿主代办。需要长期等待时使用[后台服务与托管连接](#后台服务与托管连接)，脚本和 WASM 实例不会常驻。

## JavaScript 模块

从 2.7 起可直接分发 ES 模块。根文件 `plugin.js` 导出命名函数 `run(op, input, host)`，同步和 `async` 都支持。`op` 是清单中的非零无符号 32 位编号，以 JavaScript `Number` 传入。接口 2.17 修正了旧宿主把大于 `2147483647` 的编号传成负数的问题，工作流恢复和流式事件也按原编号调用。`input` 是原始字符串。手动操作可直接处理字符串，涉及服务时先用 `JSON.parse(input)` 读取与 WASM 相同的多步输入。返回字符串时按原文交付，返回其他可序列化值时按 JSON 交付。声明并获准 `host.info` 后，`host.info` 为只读环境信息，否则为 `null`。

采用[多步协议](#多步操作)时可以在函数内 `await host.step({http: {route: "list"}})`，解析已批准路由的回包，再返回 `{result: ...}`。每次等待一个步骤。支持的步骤取决于当前入口及授权。申请调用本轮工具时，或在跨插件调用、事件、按需联网步骤中带 `resume` 时，宿主会释放整个实例。此时请直接返回多步协议对象，下一次调用从宿主交回的状态继续。流式模型仍由宿主按 `eventOp` 分帧调用，请求和事件共用本次实例。事件转换没有 `host.step`。

- 默认支持包内同层的静态导入，如 `import { parse } from "./helper.js"`。文件名以 `.js` 结尾，前面只用 ASCII 字母、数字、点、短横线和下划线，不能以点开头。源码为不含空字节的 UTF-8。静态依赖不能成环，单条导入链最多 64 层（含入口）。
- 从 2.9 起，在清单顶层加 `"runtimeFeatures":["js.compat"]` 可加载子目录和 `.mjs`，并获得常用编码、网址、压缩和流式接口。`fetch` 仍需走获准的路由，文件操作只访问获准的插件私有存储。不会启动 Node 或 Bun，也不会下载依赖。具体支持范围和限制见[JavaScript 兼容指南](plugin-javascript.md)。
- 从 2.14 起，声明 `js.external`、`services` 和必需权限 `code.execute` 后，可用 [`host.module`](plugin-javascript.md#运行插件自己管理的代码) 运行自己管理的代码。它不会自动得到外层插件的权限。
- 只有 `plugin.js` 时，直接对其原始字节求摘要。多文件时，按完整的包内路径将所有 JavaScript 模块按 ASCII 升序排列。每个文件依次拼接文件名字节数、文件名、源码字节数、源码，两个长度均为四字节小端无符号整数。对完整拼接结果求摘要，含长度与文件名合计不超过 16 MiB。
- 每个实例使用独立堆，堆预算 32 MiB，调用栈预算 512 KiB，初始化 3 秒，每次进入模块执行 2 秒。实际进程占用还包括引擎、源码、网络和宿主数据。界面中 `web.script` 的脚本仍使用[独立的界面环境](plugin-ui.md#自定义-html-页面)。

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
- 未声明 `services` 时，`auth` 为 `none` 或 `bearer`。后者由宿主在发送前填入本机专属密钥，用户填写时无需加 `Bearer `。声明 `services` 后改用 `none` 或 `account`。宿主不会把代填的渠道密钥或鉴权请求头交给插件。请勿把鉴权信息写进插件、地址、输入或输出。

| 调用 | 传给插件的 UTF-8 文本 | 插件返回 |
| --- | --- | --- |
| `modelsOp` | `{}` | 如 `{"data":[{"id":"demo"}]}`。模型 ID 非空、无首尾空白且唯一。未声明 `services` 时列表完全来自本机 |
| `requestOp` | Chat Completions 格式的请求 JSON，默认流式，含模型、消息及此次可用的工具等 | 固定地址用发给服务的完整 JSON 对象，不另传地址、方法或请求头。按需联网的具名供应商见[由插件选择模型地址](#由插件选择模型地址) |
| `eventOp` | 默认传每一行 SSE 的 `data:` 内容，移除前缀及其后至多一个空格。包括 `[DONE]`。其他行跳过，多条数据行各调用一次 | JSON 对象，字段为 `chunks`（默认空数组）和 `done`（默认 `false`）。每个块采用 Chat Completions 的增量格式 |

例如第一行正文可返回 `{"chunks":[{"choices":[{"index":0,"delta":{"content":"你好"}}]}]}`，结束时返回 `{"done":true}`。没有内容要追加时可返回 `{}`。只接受一个候选，整个回复使用同一个候选编号。非空 `finish_reason` 后可再发空 `choices` 的用量帧。工具参数可以分片，同一工具的编号、标识和名称要保持一致，拼接后参数必须是 JSON 对象。工具执行仍走 Agent 原有的授权与审批流程。没有明确收到 `done: true` 就断开会报错，未完成的工具调用不会执行。

每次列出模型、发起请求或重试都使用独立实例。同一请求中，完成 `requestOp` 的实例继续处理后续所有 `eventOp`，等待网络时仍占用一个运行名额。在 `requestOp` 内用 [`resume`](plugin-composition.md#手机上的多层调用) 让出名额时，要重新初始化后续处理依赖的状态。单次传入和传出的内容各自必须放得进 `bufferBytes`，完整请求也受此限制。输入过长时请先缩短对话或减少附件。

### 多供应商与响应格式

从 2.6 起，可以用 `services.modelProviders` 单独提供多个模型渠道，也可与默认的 `modelProvider` 并用。每项需要 `id`、`name`、`route`、`modelsOp`、`requestOp` 和 `eventOp`。各操作编号在整个包内唯一。通常 `route` 引用本插件声明的 POST 路由，由该路由决定地址及是否使用当前账号。声明 `model.provider` 为必需权限，另为每条固定路由声明 `network:<id>`。未授权的供应商不可用。使用宿主账号的供应商共用此插件的本机账号选择。若要在运行时决定地址，见[由插件选择模型地址](#由插件选择模型地址)。

模型列表可通过多步操作向已授权的服务查询。用户选择的渠道同时绑定插件和供应商，列模型、转换请求和处理响应都按该绑定分派。供应商缺失时不切换到默认渠道。同步只保留渠道标识和设置，旧设备可保留新渠道，升级并授权后才能使用。

`modelProvider` 和每个 `services.modelProviders` 项都可以声明 `streamFormat`。宿主不根据响应内容猜测格式。

| 值 | 给 `requestOp` 的原请求 | 给 `eventOp` 的输入 |
| --- | --- | --- |
| `sse` 或省略 | `stream: true` | 逐条传入上表所述的 SSE 数据 |
| `ndjson` | `stream: true` | 每个非空行一份 JSON，接受 CRLF，最后一行可无换行 |
| `json` | `stream: false` | 正常读完响应后传入单份完整 JSON，可跨行。此次回包必须有 `done: true`，否则以格式错误结束，不因这个错误自动重发 |

三种格式共用同一份工具调用与完成检查。单条输入必须是 UTF-8，并能放进插件缓冲区。`eventOp` 直接返回事件对象，不套多步操作的 `result`。

### 由插件选择模型地址

从 2.14 起，清单里的 `services.modelProviders` 可以用 `"route":"$network"`。例如，插件根据用户选择的地区决定把对话发到哪个服务。`model.provider` 和 `network.request` 都必须列为必需权限，还要声明网络资源。以下是清单片段：

```json
{
  "api": "^2.14",
  "permissions": {"required":["model.provider","network.request"],"optional":[]},
  "services": {
    "resources": ["network"],
    "modelProviders": [{
      "id":"regional","name":"分区模型","route":"$network",
      "modelsOp":1,"requestOp":2,"eventOp":3,"streamFormat":"sse"
    }]
  }
}
```

这类渠道的 `requestOp` 要**返回请求描述**，而不是自己发请求。比如在 JavaScript 的 `run` 中处理首次输入：

```js
if (op === 2) {
  const { input: body } = JSON.parse(input)
  return { result: { network: {
    endpoint: "https://api.example.com/v1/chat/completions", method: "POST", body
  } } }
}
```

宿主按[联网申请](#按需申请联网)核对目标和方法，获准后才发送，再按 `streamFormat` 把响应交给 `eventOp`。不要在这里先用 `host.step` 发送同一请求。审批等待与网络计时分开；模型传输先限制等待响应头的时间，再按数据块的空闲时间判断超时，不会因为持续生成的总时长超过首字时限而中断。原有 `modelProvider` 和固定路由仍按原协议返回请求体或 `useOriginalRequest`。从 2.15 起，[动态注册](#动态注册与发现)的模型也可使用 `$network`，前提是原包开启了 `catalog.live` 和 `catalog.models`，并满足上述资源与权限要求。

## 服务、账号与设置

从 2.2 起，手动操作和模型渠道都可以声明 `services`。作者声明账号、设置项和固定的服务操作，宿主用同一个插件包生成桌面和手机的设置页。`services.accounts` 的登录和密钥输入由宿主管理。需要自行处理登录和路由时，可改用[按需申请联网](#按需申请联网)，另行申请[自管凭据与响应头](#自管凭据与响应头)。自定义页面用独立的 [`ui` 声明](plugin-ui.md)。以下是[账号示例](../examples/plugins/accounts-go/manifest.in.json)的简化片段，示例服务地址仅用于演示结构。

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

模型插件可以将收到的消息发给**任何获准访问的地址**，也可以写入已授权的本机存储，或通过已获准的服务与事件传给其他插件。每个接收方还可以使用它自己的授权。请逐一核对作者、插件间的连接、登录服务和可接收访问令牌或正文的地址。

### 按需申请联网

已知地址和方法、需要 Marcel 代填账号时，用 `services.routes` 和 `http`。如果要自己实现登录、刷新或选择服务地址，从 2.14 起可在 `services.resources` 加入 `"network"`，并声明 `network.request`。这项权限可以是必需或可选，**只允许提出申请**。例如，给现有手动操作加一个可选的在线查询：

```json
{
  "api": "^2.14",
  "permissions": {"required":[],"optional":["network.request"]},
  "services": {"resources":["network"]}
}
```

先检查多步输入的 `grants`。有 `network.request` 时，可在 JavaScript 的 `run` 中发出以下步骤。WASM 直接输出相同的步骤对象。

```js
const { network } = await host.step({ network: {
  endpoint: "https://api.example.com/items", method: "GET", query: { lang: "zh" }
} })
return { result: `状态 ${network.status}：${network.text}` }
```

- `endpoint` 和 `method` 必填。使用 HTTPS；仅回环 IP 可用 HTTP，例如 `http://127.0.0.1:8080/items`。地址不含用户信息、查询串或片段；`headers` 和 `query` 的值用字符串。方法为 `GET`、`HEAD`、`POST`、`PUT`、`PATCH`、`DELETE` 或 `OPTIONS`。除 `GET`、`HEAD` 外，可用 `body` 传 JSON 或 `text` 传文本，二选一。不自动重试或跟随重定向。
- 响应形如 `{"network":{"status":200,"text":"示例","contentType":"text/plain"}}`，`contentType` 可能省略。与 `http` 不同，非 2xx 状态也交给插件，正文按 UTF-8 文本交付。默认不转交其他响应头。从 2.16 起可另行申请[选择响应头](#选择响应头)。宿主不会自动保存 Cookie。
- 在手机上等待审批时可直接 `return {network:{endpoint,method:"GET",resume:{page:1}}}`，**不要用 `await host.step` 等待带 `resume` 的步骤**。宿主释放实例，收到响应后重新加载原修订，把 `resume` 和 `network` 并列传给同一操作。状态须是 JSON 对象且与响应一起放得进缓冲区。不带 `resume` 时，原实例和异步调用保留。模型转换完成后的最终 `$network` 请求没有下一步，不能带 `resume` 或 `responseHeaders`。
- 用户按来源（协议、主机和端口）和请求方法决定拒绝、仅允许本次，或允许到当前应用进程退出。后者也覆盖同一来源、同一方法下的其他路径，可在插件管理中撤回。换包、停用、改权或切换账号后，旧许可失效。重新批准不会恢复旧请求，已发送的数据无法收回。
- A 调用 B 的服务、事件或环绕处理时，如果 B 需要联网，由 **B** 申请并使用自己的许可，不借用 A 的授权。审批期间，原调用及双方协作关系仍须有效。由 B 通过 `host.module` 运行的代码则没有独立身份，只能通过 B 显式提供的回调使用这些能力。
- 请求不会自动带上 Marcel 管理的账号、渠道密钥或其他宿主凭据。自行登录时，插件负责自己的凭据和会话；普通设置、本机文本存储和日志都不是密钥库。

### 自管凭据与响应头

从 2.16 起，插件自行登录时可以用 `credential` 保存会话，也可以在普通 `network` 步骤中点名读取响应头。以下清单片段同时申请两项能力，实际只列用到的资源和权限：

```json
{
  "api": "^2.16",
  "permissions": {
    "required": [],
    "optional": ["credentials.local", "network.request", "network.responseHeaders"]
  },
  "services": {"resources": ["credentials", "network", "responseHeaders"]}
}
```

`services.resources` 顺序不限，不能重复。`credentials` 对应 `credentials.local`，可以单独使用；`responseHeaders` 对应 `network.responseHeaders`，必须同时声明 `network` 和 `network.request`。各项权限可列为必需或可选。先检查本次 `grants`，跨插件调用按实际执行步骤的插件核对，不借用调用方的授权。以下均为[多步操作](#多步操作)中的对象，JavaScript 可直接交给 `await host.step(…)`，WASM 输出相同的 JSON。

#### 自管凭据

`credential` 只读写此插件自行保存的字符串，不能枚举键或读取 Marcel 管理的登录令牌、渠道密钥、SSH 凭据。`key` 为非空字符串。仅 `set` 必须带字符串 `value`，其他操作须省略，不能传 `null`。

| 步骤 | 回执 |
| --- | --- |
| `{"credential":{"op":"set","key":"session","value":"示例值"}}` | 写入或覆盖成功返回 `{"credential":{"found":true}}`，不回显值 |
| `{"credential":{"op":"get","key":"session"}}` | 有值返回 `{"credential":{"found":true,"value":"示例值"}}`，无值返回 `{"credential":{"found":false}}` |
| `{"credential":{"op":"remove","key":"session"}}` | 删除已有项返回 `{"credential":{"found":true}}`，原本不存在则为 `{"credential":{"found":false}}` |

- `scope` 放在 `credential` 内。默认 `"plugin"`，按插件标识和包摘要保存，同包不同账号共用。`"account"` 另按当前选中的本机插件账号区分，要求已获 `account.use`。不能自填账号标识，没有选中账号时拒绝，不回退到插件范围。两种范围的同名键互不覆盖。
- 宿主通过本机密钥链保存。`set` 时还会检查将来 `get` 的完整回包能否放进 `bufferBytes`。密钥链读取失败或权限不足会中止步骤，不等于 `found:false`。**获准的插件可以读到明文**，也可能通过其他已授权的服务转交；不要把凭据放进日志、普通存储、检查点或返回给用户的正文。
- 同包热重载保留凭据。撤权会阻止后续访问，不等同于 `remove`。移除账号使该账号范围内的凭据失效；换成不同摘要的包或卸载会使旧包的自管凭据失效，迁移与回退都不会恢复。删除本机凭据不等于在服务方退出登录。

#### 选择响应头

仅对普通 `network` 步骤，在请求中加入非空的 `responseHeaders` 数组，逐项填写合法 HTTP 头名。名称不能含 `*`，也不能重复（不区分大小写）。除联网权限和[按来源、方法的批准](#按需申请联网)外，还须获准 `network.responseHeaders`；缺少权限时不会先发请求再丢弃响应头。

```json
{"network":{"endpoint":"https://example.com/session","method":"GET","responseHeaders":["X-Session","Set-Cookie","X-Missing"]}}
```

可能收到：

```json
{"network":{"status":200,"text":"ok","headers":{"x-session":["示例值"],"set-cookie":["a=1; Secure","b=2; Secure"]}}}
```

`network.headers` 只含点名且存在的头，键名小写，单值也是数组，同名多值不合并。全部未命中时为 `{}`；没请求时省略 `headers`。选中的值必须是 UTF-8 文本。可与 `resume` 同用，整个回包连同转义都要放得进 `bufferBytes`。响应头可能包含登录凭据，插件须自行管理会话。固定路由的 `http` 和模型最终的 `$network` 请求不支持此字段。

### 账号额度与查询参数

- **查询额度**　在 `services` 声明 `quotaOp` 和 `accounts`，另申请 `account.quota`。`quotaOp` 是独立的非零操作编号。用户在插件设置中手动发起查询时，宿主检查所选账号是否可用，首次 `input` 为 `{}`。按多步协议返回如 `{"result":{"remaining":12.5,"limit":100,"unit":"次","resetsAt":"2027-02-01T00:00:00Z"}}`。仅 `remaining` 必需。数字须非负，单位为可见单行文本，重置时间为 RFC 3339。未提供的字段直接省略，不能填 `null` 或附带其他服务原文。此入口不自动刷新。插件的其他操作仍可按授予的网络权限访问服务。
- **带参数查询**　每条 GET 或 POST 路由可声明 `queryKeys`，例如 `["q","cursor"]`。参数名是互不重复的可见单行文本。`http` 步骤可返回 `{"http":{"route":"lookup","query":{"q":"中文","cursor":"a+b"}}}`。值必须是字符串，宿主按键和值分别编码。没有声明的参数、重复键或其他值类型会中止此次调用。方法、主机与路径前缀固定，最终模型请求和文件传输不追加这些参数。参数值可能被服务记录，请勿把机密放入网址。

### 多步操作

以下协议要求声明 `services`，不适用于[兼容导入](#兼容导入)、[换包迁移](#换包迁移)等离线操作。第一次调用 `run` 时，宿主将原输入放入 `input`。手动操作用字符串，`modelsOp` 用空对象，`requestOp` 用原请求对象。以手动操作为例，`accountId` 为本机随机标识或 `null`，`grants` 为本设备实际授予的权限。

```json
{"input":"","settings":{"nickname":"","details":true,"region":"east"},"accountId":"0035ff1d-0ac9-4157-a542-7f89cffcdca7","grants":["model.provider","account.use","network:models","network:quota","storage.local"]}
```

声明了 `services.requires` 且非空时，首次输入还包含 `available`，列出本次有权调用且已就绪的能力标识。要查版本或订阅人数用 [`modules`](plugin-composition.md#查询已连接的服务和事件)，要让其他插件在某次服务调用前后修改数据用 [`wrap`](plugin-composition.md#在服务调用前后处理数据)。每次只输出一个步骤。通常宿主仍用原实例和同一编号调用 `run`，这次只传右栏的对象。需要跨步骤使用的设置和中间结果由实例自行保存。跨插件步骤可用 [`resume`](plugin-composition.md#手机上的多层调用) 交回实例名额。

| 插件输出 | 下一次输入或最终效果 |
| --- | --- |
| `{"http":{"route":"models"}}` | GET 无请求体。返回如 `{"response":{"route":"models","status":200,"body":{"data":[{"id":"demo"}]}}}` |
| `{"http":{"route":"quota","body":{"region":"east"}}}` | POST 要有 JSON 请求体，可为 `null`。返回如 `{"response":{"route":"quota","status":200,"body":{"remaining":42}}}` |
| `{"storage":{"op":"set","key":"quota","value":"42"}}` | `{"storage":{"key":"quota","value":"42"}}` |
| `{"storage":{"op":"get","key":"quota"}}` | 同上，键不存在时 `value` 为 `null` |
| `{"storage":{"op":"delete","key":"quota"}}` | `{"storage":{"key":"quota","value":null}}` |
| `{"credential":{"op":"get","key":"session"}}` | 2.16 起可读取[自管凭据](#自管凭据)，未写入时为 `{"credential":{"found":false}}` |
| `{"call":{"id":"text.lines","input":{"text":"  备份  "}}}` | 调用本机选定的实现，收到 `{"response":{"id":"text.lines","result":{"text":"备份"}}}`。见[能力调用](plugin-composition.md#调用服务) |
| `{"catalog":{"tools":[]}}` | 2.15 起，开启 `catalog.live` 并获准后可[提交完整动态目录](#动态注册与发现)。此例申请清空全部动态入口，收到 `{"catalog":{"pending":true}}`，不代表已经应用 |
| `{"emit":{"id":"text.checklist","input":{"count":2}}}` | 发布自定义事件，收到 `{"emitted":{"id":"text.checklist","delivered":1}}`。见[发布与订阅](plugin-composition.md#发布与订阅事件) |
| `{"useOriginalRequest":true}` | 仅限固定地址的 `requestOp`。完成准备，沿用 Marcel 最初生成的 Chat Completions 请求。即使经过多步操作，也不会把账号标识、设置、授权列表或上一步回包一并发给模型服务 |
| `{"result":"剩余额度 42"}` | 完成手动操作，返回纯文本。模型操作的 `result` 为模型列表、请求 JSON 对象或 [`$network` 请求描述](#由插件选择模型地址)，例如 `{"result":{"data":[{"id":"demo"}]}}` |

- 如果固定地址的模型服务可以直接接收 Chat Completions，请优先使用 `useOriginalRequest`，省去插件重复解析和拼接大段对话的开销。Marcel 仍会先把原请求交给插件，检查输入大小、授权和当前账号，再向清单中的模型地址发送请求。需要修改请求体时，把完整的新请求对象放入返回值的 `result` 字段。
- 普通协作调用链共享 32 步宿主操作，包括网络、自管凭据、存储、状态、进度、等待、文件、主动申请、动态目录提交、跨插件调用和事件投递，随后仍可返回最终结果。主动申请的 `tool` 占一步，经用户批准后，被调用的工具单独计算步骤，不能再发起 `tool`。流的 `read` 按下文单独记账。各步的完整输入和输出（包括 JSON 外层及转义）都要放得下各自的 `bufferBytes`。模型流的 `eventOp` 始终走原有事件协议，不能发起额外步骤。
- 每次 `http` 路由请求最长 30 秒。宿主只接收 2xx 的 JSON 响应，空响应体转换为 `null`。只能填写路由预先声明的路径段、查询参数和元数据请求头，登录凭据由宿主附加。宿主不跟随重定向，不把响应头、失败原文或系统错误交给插件。权限不足、格式不符或请求失败即停止。先看 `grants`，在用户拒绝可选权限时提供可用的替代操作。
- 普通 `storage` 的键为非空字符串，值为字符串。每个包的全部账号共用 4 MiB，按键和值的 UTF-8 长度加每条 64 字节记账。单次写入独立提交。取消和失败不能撤回已经完成的写入或发出的请求。模型管理器重试时会从 `requestOp` 起重新执行，请把前置操作设计成可安全重复，避免重复扣费、创建任务或累加计数。
- 更改设置、清空插件数据或更换账号都会取消旧请求。移除账号会删除相应存储。启用中的同一包保存权限会保留账号、密钥与账号数据，取消旧修订中的请求，并使前次绑定失效。停用、替换、回退或修复无效授权会移除原账号及其数据。普通设置和匿名数据按包摘要保存，保留当前和上一个不同的包。清除数据会删除两版的普通存储数据，保留设置与账号，不代替 `credential` 的 `remove`。卸载清除插件在本机的账号、凭据、设置和键值数据。原始安装文件和已交付的对话附件会保留，用户可以在「设备存储 → 本机插件附件」中移除附件。

### 换包迁移

从 2.15 起，**新包**可用 `services.migration` 声明需要读取的旧数据。仅适用于手动替换同 `id`、不同包摘要的原生插件包（含热重载时确认替换的新包），不适用于兼容导入的转换结果。旧包须已启用、状态正常、已获 `storage.local`；新包须把 `storage.local` 列为必需权限并获授权。旧包不必声明迁移。

例如，给已有手动操作的 `2.0.0` 版插件加以下清单片段，从 `1.x` 读取一项全局文本和一项设置。也可查看[带读取操作的完整脚本](plugin-javascript.md#换包时迁移普通数据)。

```json
{
  "api": "^2.15",
  "permissions": {"required":["storage.local"],"optional":[]},
  "services": {
    "settings": [{"id":"caption","label":"标题","kind":"text","default":"未命名"}],
    "migration": {"from":"^1","op":7,"keys":["draft"],"settings":["title"]}
  }
}
```

- `from` 是旧**插件版本**的 Rust semver 范围，不是接口或应用版本。`op` 为包内独立的非零 u32。`keys` 与 `settings` 可各自省略，但合计至少指定一项，按原名逐个列出，每个数组内不能重复。没有通配或枚举操作。
- `keys` 只读无账号空间中的普通文本。键名须有可见内容，不能含换行、控制符或方向控制符，最长 128 个 UTF-8 字节。`settings` 填旧设置的标识，宿主按旧清单解析设置（包括默认值）。不存在的键或设置会省略，不传 `null`。不会交出账号、凭据、账号内数据、结构化状态、授权或未点名的数据。
- 预览不会执行迁移。用户须打开「迁移旧版数据」，点「替换并启用」，核对旧版本范围和字段名后再点「确认迁移并替换」。普通换包、重装同一包和回退都不会自动调用它。全局文本和设置也可能含敏感信息；迁移后，新包在日常运行时能按自己的权限使用结果。

宿主用**新包的一次性离线实例**调用 `run`，不复用旧包实例，也不能使用新包平时获得的宿主权限。输入直接是以下 JSON 文本，`from`、`to` 是实际插件版本，不含多步协议的 `input`、`accountId`、`grants` 等外层字段：

```json
{"from":"1.2.3","to":"2.0.0","values":{"draft":"备忘"},"settings":{"title":"周报"}}
```

JavaScript 可在 `run(op, raw, host)` 中这样处理。此时 `host.info` 为 `null`，没有 `host.step`，不能联网、直接访问存储或调用其他服务。WASM 在共享缓冲区读写相同的 JSON。

```js
if (op === 7) {
  const { values, settings } = JSON.parse(raw)
  return {
    values: typeof values.draft === 'string' ? { note: values.draft } : {},
    settings: typeof settings.title === 'string' ? { caption: settings.title } : {}
  }
}
```

直接返回 `{"values":{"note":"备忘"},"settings":{"caption":"周报"}}`，**不要套 `result`**。只允许 `values` 和 `settings` 两个对象，均可省略，禁止重复字段。`values` 是新包的全局文本，可改名，键名限制同上，值必须是字符串。`settings` 必须符合新清单，缺项采用新默认值。未返回的旧值不会自动复制。

输入、输出和每次 `storage.get` 读取新值的完整回包都要放得进新包的 `bufferBytes`，新设置和存储仍受原有校验及配额限制。目标包摘要已有本机数据时不覆盖，可取消迁移后直接替换。迁移与换包一起提交；版本不匹配、数据在迁移期间改变、输出不合法、执行失败或取消时，不会切换到新包。成功后旧包的普通设置和全局文本仍可随上一版回退，账号和凭据不保留。

### 申请调用本轮工具

从 2.11 起，对话工具或内置查询的替换实现可在本轮申请其他已开放的工具。例如，向 `services.callTools` 加入 `"job_list"`，声明并取得 `invoke:tool.job_list` 权限，再直接返回以下步骤。

```json
{"tool":{"name":"job_list","arguments":{},"resume":{"step":"count"}}}
```

宿主释放发起方实例。用户先核对要执行的工具和参数，再核对要分享的具体结果。即使开启 Auto，也不能跳过这两次确认。批准后，宿主重新加载同一修订，向原操作传入 `{"tool":{"success":true,"text":"{\"count\":0,\"statuses\":{}}"},"resume":{"step":"count"}}`。请在 `resume` 保存继续执行需要的信息。拒绝、停用或撤权会中止本次操作。

可申请的查询、其他插件的公开输出和失败处理见[调用本轮的其他工具](plugin-composition.md#调用本轮的其他工具)。如需依次调整同一次查询的参数或结果，请用 [`toolChain`](plugin-composition.md#按顺序处理工具调用)。

### 结构化状态

从 2.11 起，WASM 和 JavaScript 模块可保存 JSON 数据，供其他入口读取。例如，在 `services.stores` 声明 `[{"id":"stats","name":"统计"}]`，在权限中加入 `store:stats`。每个状态独立授权。

| 插件输出 | 作用 |
| --- | --- |
| `{"store":{"op":"set","key":"stats","value":{"count":3}}}` | 保存整个值，允许保存 `null` |
| `{"store":{"op":"get","key":"stats"}}` | 读取最新值和版本 |
| `{"store":{"op":"delete","key":"stats","expected":"上次收到的版本"}}` | 仅在版本仍匹配时删除 |

三种操作都返回操作后的状态，例如 `{"store":{"key":"stats","version":"…","exists":true,"value":{"count":3}}}`。未保存或已删除时 `exists` 为 `false`，`value` 为 `null`。写入和删除可传 `expected`，请原样使用读取时的 `version`。版本不符会中止操作，重新读取后再决定如何处理，避免覆盖其他入口刚保存的更新。

默认状态仅在本机当前进程内有效，按插件修订和账号隔离。需要重启后恢复时加 `"persist":true` 并获准使用 `storage.local`，与其他本机存储共用限额。状态不会跨设备同步，请勿存入凭据。可[在界面展示和订阅](plugin-ui.md#展示结构化状态)，也可让[获准的其他插件只读](plugin-composition.md#在插件之间共享状态)。

### 主动申请宿主操作

从 2.8 起，手动操作、对话工具、长任务和本机自动化能在运行途中发起申请。界面按钮的 `host:<operation>` 不会给模块主动调用权，模块需要同时列出操作和各自的 `invoke:<operation>` 权限。例如在清单中加入以下字段。

```json
{
  "api": "^2.8",
  "permissions": {"required":[],"optional":["invoke:model.ask","invoke:memory.search"]},
  "services": {"hostOperations":["model.ask","memory.search"]}
}
```

先检查 `grants`。一次调用可以返回 `{"host":{"operation":"model.ask","input":"归纳下列公开内容……"}}`，也可以用 `{"service":{"host":{"operation":"model.ask","input":"归纳下列公开内容……"}}}`。两者都在 Marcel 中等待用户选择目标、确认操作。成功后收到 `{"host":{"operation":"model.ask","result":"归纳结果"}}`。`input` 与 `result` 都是字符串，省略 `input` 表示空串。返回 JSON 文本时需再解析一层。跨插件能力也可用 [`service.capability`](plugin-composition.md)，授权仍由双方分别决定。

| 操作 | 输入和交付内容 |
| --- | --- |
| `chat.create`、`chat.send` | 创建留空，只在选定主机下新增空白对话，不切换页面。发送填正文，仅提交给选定的已有对话，可能触发模型请求 |
| `task.status`、`task.cancel`、`model.list` | 输入留空。分别查询进度、停止核对时的任务、查询可用模型。不会交付任务原文或模型密钥 |
| `model.ask` | 用当前模型单独回答一段文字，返回公开回复，不附对话历史、工具或附件 |
| `memory.search`、`memory.add` | 按关键词检索所选记忆库，或把正文写入当前机器范围。规则见[对话操作](plugin-ui.md#对话操作) |
| `web.search`、`web.fetch` | 输入查询词或网址。使用所选搜索或提取服务，返回公开的搜索结果或网页正文。内置直读不带网页登录状态，不跟随重定向，内置 API 及直读响应解压后最多 4 MiB |
| `image.generate` | 输入提示词。需要已指定并授权交付文件的生图服务。用户从宿主取图，申请方只收到 `{"images":[{"mime":"image/png","size":123}]}` 这样的 JSON 文本 |
| `terminal.execute`、`terminal.inspect` | 执行填命令，读取指标填 `{"command":"…","fields":["load"]}` 这样的 JSON 文本。命令仍须经过风险检查和确认。只在用户同意分享后交付指定数字或布尔值 |
| `files.list`、`files.mkdir`、`files.rename`、`files.upload`、`files.download` | 建目录和改名填新名称，其余留空。限定到用户选定的远程位置。本机文件由用户选择，插件拿不到文件字节或本机路径。详见[终端和文件操作](plugin-ui.md#终端和文件操作) |

- 对话工具只能向本轮对话申请对话操作，原组合的服务选择和协作关系仍有效。提供方或账号失效时停止，不能改投另一家。手动操作、长任务和自动化可由用户当次选择目标。插件没有后台代点权限，拒绝、取消或来源失效会中断本次调用。
- `model.ask` 默认只批一次。用户可为同一次运行、同一对话和模型明确批准最多 32 次。每发起一次扣一次，失败也会占用次数，宿主不会为本次请求自动重试。换对话、模型或凭据后不能沿用原确认，长任务进入下一段也须重新批准。次数不代表金额，收费、取消后的结算按所选服务执行。已提交的外部操作无法保证撤回。
- 模型适配器、服务提供方、事件钩子和嵌套协作者不能发起此类申请。服务不得直接或经协作关系重新进入申请它的插件。宿主优先复用本次调用尚未使用的协作名额。名额不足时提示忙碌，可结束其他操作后再试。

#### 对象引用与任务上下文

从 2.16 起，以下五项操作都走主动申请。按需在原包声明操作及同名的 `invoke:` 权限。不能用界面按钮的 `host:` 权限、通配符或旧的 `invoke:chat.create` 代替。

```json
{
  "api": "^2.16",
  "permissions": {
    "required": [],
    "optional": ["invoke:objects.current", "invoke:objects.list", "invoke:objects.open", "invoke:objects.create", "invoke:task.context"]
  },
  "services": {"hostOperations": ["objects.current", "objects.list", "objects.open", "objects.create", "task.context"]}
}
```

**先由用户核对目标和操作，每次只批准一次**。手动操作、长任务和自动化从可用的已连接会话中选择；对话工具发起时，来源必须仍绑定本轮主对话，不能换到同一主机的另一标签。`objects.current` 和 `task.context` 要求已绑定可用主对话；其余三项从对话工具以外发起时，可以先选尚未绑定主对话的会话。

对象引用只有 `kind` 和非空白的 `id`，例如 `{"kind":"connection","id":"c1"}`。`connection` 指连接配置，`conversation` 指主对话，`task` 指主任务。引用用于识别对象，不是 SSH 会话句柄，也不授予读取正文、切换连接或执行命令的权限。

下表列的是**解码后的内容**。无参数时省略 `host.input` 或填空字符串 `""`，不要用 `"{}"` 代替空字符串。有参数时把表中的对象编码成 JSON **字符串**放入 `host.input`；成功后将 `host.result` 字符串解析一次。不接受表外的输入字段。

| `operation` | 输入内容 | 成功回执内容示例 |
| --- | --- | --- |
| `objects.current` | 无参数 | `{"connection":{"kind":"connection","id":"c1"},"conversation":{"kind":"conversation","id":"d1"},"task":{"kind":"task","id":"t1"}}`。所选会话的当前主对话没有在忙的主任务时，`task` 为 `null` |
| `objects.list` | 无参数或 `{"offset":0,"limit":20}`。字段可分别省略；`offset` 默认 0，为非负安全整数，`limit` 默认 20，为 1 至 100 的整数 | `{"connection":{"kind":"connection","id":"c1"},"items":[{"conversation":{"kind":"conversation","id":"d1"},"title":"巡检"}],"nextOffset":null}`。下一页用返回的 `nextOffset`，末页为 `null` |
| `objects.open` | `{"conversation":{"kind":"conversation","id":"d1"}}` | `{"connection":{"kind":"connection","id":"c1"},"conversation":{"kind":"conversation","id":"d1"}}`。切换所选会话绑定的主对话并打开对话面板 |
| `objects.create` | 无参数 | `{"connection":{"kind":"connection","id":"c1"},"conversation":{"kind":"conversation","id":"d2"}}`。新建空白主对话，不切换当前对话；与 `chat.create` 不同，返回新对话引用 |
| `task.context` | `{"directory":"/srv/project","context":"本次只核对配置"}`，两项至少填一项。清除时只填 `{"clear":true}` | `{"ack":true}`。只确认已设置或清除，不回显资料 |

例如 JavaScript 申请列出一页主对话，`host.step` 已处理外层对象：

```js
const { host: reply } = await host.step({
  host: { operation: "objects.list", input: JSON.stringify({ limit: 10 }) }
});
const { items, nextOffset } = JSON.parse(reply.result);
```

再申请打开其中一项时，只传 `items[i].conversation` 作为 `conversation` 的值，不要传整条列表项。下面是完整的步骤和下一次输入，外层的引号转义不可省略：

```json
{"host":{"operation":"objects.open","input":"{\"conversation\":{\"kind\":\"conversation\",\"id\":\"d1\"}}"}}
```

```json
{"host":{"operation":"objects.open","result":"{\"connection\":{\"kind\":\"connection\",\"id\":\"c1\"},\"conversation\":{\"kind\":\"conversation\",\"id\":\"d1\"}}"}}
```

- `objects.list` 和 `objects.open` 只面向所选连接下未归档、未被其他标签占用的主对话，不含子对话。列表只分享标题和引用，不交付消息。每次都要重新核对，旧列表不保证仍能打开。目标失效会中止申请或阻止回执交付；已完成的切换或创建不一定撤回，重试前先核对。
- `task.context` 的 `directory` 须是以 `/` 开头、不含控制字符的远程 POSIX 绝对路径。设置时不探测目录是否存在，也不折叠 `..`。`context` 须为非空白字符串，不含 NUL。确认时核对完整内容，提交须匹配原申请。清除也要单独批准，不能和其他字段混用。
- 每个终端会话和主对话的组合只在本进程保留最后一次获准的整份设置，不合并旧字段。新的远程交互任务启动时取得快照；同一会话的远程子任务可继承父快照，本机侧和后台唤醒不会另取。重新设置、清除、重连、换包、切换账号或撤权后，旧快照不能继续使用；运行中的任务不会自动改用新值。启动主任务时发现原绑定已失效，本次启动会被拒绝，同时丢弃这份旧绑定。用户可以重新设置，或在没有绑定的情况下重新发起任务；临时读取错误不会清除设置。
- `directory` 是同一远程会话上内置 `bash` 的起始目录，也是内置文件读写、编辑、看图、列目录和搜索工具解析相对路径的基准。它不改终端目录，不限制绝对路径，不是沙箱，也不会跳过工具审批。目录和资料会随实际模型请求副本作为低信任的配对工具结果发送，不是系统指令、用户消息或操作授权，不作为对话消息写入历史。不要放入秘密。

### 扩展路由和流式连接

接口 2.8 可以在 `services.routes` 的单条路由上开放下列字段。每条仍需用户授权 `network:<id>`。使用 `services.routes` 的模型请求及宿主管理的文件传输要使用独立的固定路由。动态模型若不使用 [`$network`](#动态注册与发现)，也须预留固定的 JSON POST 路由。

| 路由字段 | 用法 |
| --- | --- |
| `pathKeys` | 如 `["project","item"]`。请求必须提供 `"path":{"project":"资料","item":"42"}`，按声明顺序逐段追加。每段非空，允许文字、数字和 `-._~`，不能为 `.` 或 `..`。不能改协议、域名、端口或原路径 |
| `headerKeys` | 如 `["X-Trace-Id","Vendor-Version"]`，请求用 `"headers":{"X-Trace-Id":"q1"}`。仅限获准的元数据，名称不分大小写。鉴权、Cookie、代理和传输控制头由宿主管理 |
| `bodyFormat` | 仅限 POST。`"form"` 对应 `"form":{"q":"中文"}`，按表单编码。`"binary"` 对应 `"binary":"YQ=="`，按标准 Base64 解码后发送原始字节。省略时仍用 JSON 的 `body`，三者不可混用 |
| `cookies` | 设置为 `true` 时，宿主为本次多步调用中同一账号、同一路由保存临时 Cookie。不能跨次复用、读取原值或与流式连接并用。账号仍通过 `useAccount` 单独授权 |
| `stream` | `"http"` 按行读取 UTF-8 文字，保留已有换行。`"websocket"` 用 GET 路由建立双向文本连接。地址仍用路由的 HTTP 或 HTTPS 写法，握手和凭据由宿主管理 |

例如，路由 `{"id":"feed","name":"进度","endpoint":"https://example.org/events","method":"GET","stream":"http"}` 可依次使用下表中的步骤。每次返回一个对象。

| 步骤 | 成功返回 |
| --- | --- |
| `{"stream":{"op":"open","request":{"route":"feed"}}}` | `{"stream":{"status":200,"done":false}}`。WebSocket 成功状态为 101 |
| `{"stream":{"op":"read"}}` | `{"stream":{"text":"进度 70%","done":false}}`，结束时为 `{"stream":{"done":true}}` |
| `{"stream":{"op":"send","text":"继续"}}` | 仅限 WebSocket。返回 `{"stream":{"done":false}}` |
| `{"stream":{"op":"close"}}` | 主动关闭，返回 `{"stream":{"done":true}}`。收到结束标志后无需再关闭 |

一次多步操作同时只能打开一条流，累计收发最多 16 MiB、读取最多 4096 次，每次交付仍须放入 `bufferBytes`。每次读写最长 30 秒，流式操作有 5 分钟总时限。等待用户审批时已打开的连接仍计时，建议先完成需要确认的步骤。取消、撤权、断线或超时会中断操作，宿主不自动重连或重发。

### 登录与凭据

以下规则适用于宿主管理的 `services.accounts`。省略 `accounts.oauth` 时由用户手动填写密钥。鉴权头默认为 `Authorization`，前缀默认为 `"Bearer "`（含末尾空格）。宿主将前缀与当前账号的访问令牌或密钥直接拼接。无前缀要明确填 `""`。可自定义合法鉴权头和可打印 ASCII 前缀。不能覆盖主机、Cookie、来源、请求体、代理、连接、转发等控制头，详见[校验规则](../src-tauri/src/plugins/package/services.rs)。

填写 `oauth` 时使用系统默认浏览器和公开客户端授权码流程。按 [RFC 8252 的回环回调](https://www.rfc-editor.org/rfc/rfc8252.html#section-7.3) 注册 `http://127.0.0.1:{动态端口}/oauth/callback`，服务方须允许端口变化。宿主生成独立的 `state` 与 [PKCE S256](https://www.rfc-editor.org/rfc/rfc7636.html#section-4.2) 验证串，等待浏览器回调最多 5 分钟。请勿将客户端密钥写进包。登录信息留在浏览器和宿主，插件只得到账号标识。

- `authorizationEndpoint`、`tokenEndpoint` 填最终地址，`clientId` 填公开客户端标识。可选 `scopes` 每项一个范围。可选 `issuer` 须与授权页同源，填入后回调必须包含完全相符的 [`iss`](https://www.rfc-editor.org/rfc/rfc9207.html#section-2.4)。未指定且授权、令牌地址同源时，回调可以省略 `iss`，提供时须与授权源匹配。
- 从 2.8 起，服务需要指定资源或租户时，可在 `oauth` 内加 `"authorizationParams":{"audience":"api://public-client","prompt":"select_account","access_type":"offline"}` 和 `"tokenParams":{"resource":"https://api.example.com/","tenant":"team-1"}`。前者只加入浏览器登录地址，后者同时用于首次换取和后续刷新令牌的表单。两处独立声明，无需使用时分别省略。宿主负责编码，在安装和添加账号时展示各自的公开参数。
- 两处都接受 `resource`、`audience`、`organization`、`tenant`，标识可用字母、数字和 `-._~:/+`。登录页还支持 `prompt`、`ui_locales`（英文字母、数字、连字符和下划线组成的单词，以单个空格分隔）、`access_type`（`online` 或 `offline`）和 `include_granted_scopes`（`"true"` 或 `"false"`）。值须为清单中的固定非空字符串，不得重复同名字段。请勿填写密钥、令牌或个人登录信息。回调、授权码和校验参数由 Marcel 管理。
- 若两端点跨源，登录和刷新前会从授权方读取 [OAuth 元数据](https://www.rfc-editor.org/rfc/rfc8414.html#section-3.3) 或 OpenID Connect 发现文档，核实发行方、授权地址和令牌地址。支持带路径的同源 `issuer`。校验失败不会向令牌地址提交授权码或刷新令牌。
- 每次元数据与令牌请求最长 30 秒，响应最多 256 KiB。令牌端点需接受表单请求，返回含 `access_token` 的 JSON 对象。可带 `expires_in`（秒）、`refresh_token` 和 `token_type`（仅 Bearer）。宿主按需刷新，支持刷新令牌轮换。服务返回 401 时只标记对应令牌，下一次请求再刷新或提示重新登录。不会自行换到其他账号。
- 同一次运行中的并发调用会共用同一账号的刷新结果。开发版与正式版共用本机配置时，另一进程同时刷新该账号会提示稍后重试。刷新进程意外退出时，最多等待 60 秒可再次尝试。
- 凭据使用系统密钥链或 Android Keystore 保护。宿主会拦截常见的明文凭据回显，不能阻止已获授权的服务以其他方式转交数据。请勿使用不可信的登录服务或资源地址。

## Agent 工具、服务和事件

接口 2.3 起，插件可以只提供扩展。以下片段放在清单顶层。手动操作、模型操作、工具、服务和事件的 `op` 均为包内唯一的非零 u32。不要在多个入口复用一个编号。

```json
{
  "api": "^2.3",
  "permissions": {
    "required": ["tool:count"],
    "optional": ["provider:imageGeneration", "files.write", "hook:userMessage"]
  },
  "services": {
    "tools": [{
      "id": "count",
      "name": "统计字符",
      "description": "统计用户指定的非空白字符数。",
      "parameters": {
        "type": "object",
        "properties": {"text": {"type": "string"}},
        "required": ["text"],
        "additionalProperties": false
      },
      "op": 1
    }],
    "providers": [{"kind": "imageGeneration", "op": 2}],
    "hooks": [{"event": "userMessage", "op": 3}]
  }
}
```

每一个工具、提供方和事件各有一项对应的权限，大小写必须一致。分别用 `tool:<id>`、`provider:<kind>` 和 `hook:<event>`，按需列入 `required` 或 `optional`。不能用通配符。文件读写另行授权，调用服务、设置和账号仍沿用上面的协议。声明和授权一项服务后，用户还要在本机选择它。

扩展使用上述多步协议，第一次输入是含 `input`、`settings`、`accountId` 和 `grants` 的对象。除非另有说明，下文只列出其中的 **input** 和最终的 **result** 内容。完整最终回包必须如 `{"result":{"text":"共 3 个字符"}}`，不能省略外层。不要使用重复的 JSON 键。

同一个任务使用启动时的工具、事件、服务和插件协作选择。用户可以[按对话选择组合](plugin-development.md#给不同对话选择插件组合)。宿主在执行前检查实际安装的修订、权限和服务选择。停用、卸载、重装或回退不能让新包接手旧请求。同一服务切回原选项也会生成新选择。服务失效时不会自动切回内置。已经完成的外部调用与存储写入不会因取消而回滚。

2.9 起，发布方和订阅方可以共同声明 `dispatch`，通过 `point:<id>` 和 `respond:<id>` 双向授权。可收集多个结果，或按顺序取首个有效结果。详见[定义带返回值的扩展点](plugin-composition.md#定义带返回值的扩展点)。

### 接管内置服务和调用原实现

从 2.15 起，Marcel 在本机通过[普通协作能力](plugin-composition.md#声明服务和事件)调用插件，也可作为提供方。`native:marcel` 是宿主保留的协作身份，不是可安装的插件，也不是要填进 `call.id` 的能力名。下表中的服务只在当前设备作决定，不是远程 API，也不是 `services.providers`、工具或事件。编辑器保存与新对话选模从 2.15 起可用，文件列表排序从 2.17 起可用。

| 能力 `id` | `input.arguments`（也就是反向调用的 `call.input`） | `result` 与原实现 |
| --- | --- | --- |
| `marcel.editor.save`（编辑器保存） | `{"loadedMtime":10,"remoteMtime":11}`。`loadedMtime` 为打开文件或上次保存后的基准修改时间，`remoteMtime` 为保存前探测的远程修改时间。两者都是无符号 64 位整数，后者也可为 `null`，两个字段都必填 | `{"action":"conflict"}`。`save` 继续保存，`cancel` 取消并保留编辑内容，`conflict` 要求用户确认覆盖。原实现仅在 `remoteMtime` 非空且与 `loadedMtime` 不同时返回 `conflict`，否则返回 `save` |
| `marcel.conversation.model`（新对话选模） | `{"candidates":[{"vision":false},{"vision":true}]}`。非空数组，按本次允许的候选顺序排列，每项仅含是否支持图片的布尔值 `vision` | `{"candidate":1}`。只能返回从 0 开始且小于数组长度的整数下标，原实现返回 `{"candidate":0}` |
| `marcel.files.order`（文件列表排序） | `{"showHidden":false,"count":12}`。`showHidden` 是是否显示隐藏项的布尔值，`count` 是过滤后的条目数（非负整数），两个字段都必填 | `{"keys":[{"field":"directory","descending":true},{"field":"name","descending":false}]}`。这是内置实现 `1.0.0` 的返回值：先按是否为目录降序（目录在前），再按名称升序 |

参数和结果都不能多传字段，即使插件没有声明 `parameters` 或 `returns` 也会校验。只交换这些业务数据，不传文件或共享状态。原实现只处理传入的参数：反向调用不会写文件或创建对话。插件仍可按自己的其他授权保存或转发收到的数据。

- **保存远程文件**时不发送文件名、路径或正文。探测失败时可能收到 `null`；已知文件不存在时直接停止。返回 `save` 也不能跳过已有的覆盖确认，宿主在写入前还会复核远端变化。用户确认覆盖时不再调用本项服务。
- **新建主对话**时，首选模型占第 0 项，其后是用户允许且当前可用的额外候选；首选不可用时不会把其他模型递补为第 0 项。插件看不到模型名、渠道、密钥和对话内容。选择可能改变此次费用，不改全局偏好。它不同于[模型路由](#可替换的宿主服务)在模型请求时提出的切换建议。
- **文件列表排序**只向插件询问规则，不传文件名、路径或逐项数据。`keys` 按排序优先级列出 1 至 4 项，每项只含 `field` 和布尔值 `descending`（`true` 降序，`false` 升序）。`field` 只能是 `directory`（是否为目录）、`name`（名称）、`size`（大小）或 `modified`（修改时间），同一字段不能重复。宿主在本地稳定排序，插件不能通过返回值增删条目。大小或修改时间未知时，不论升降序都排在已知值之后；同为未知时继续比较下一个键。修改时间来自目录查询（SFTP 为秒，Android 文档提供方为毫秒），不会逐项额外请求。桌面和手机的文件列表、手机应用内的 Linux、对端及授权目录选择器使用这条规则；不改变目录树或系统选择器。已选服务出错时，列表会显示错误，可点「重试」。

两个方向分别授权、分别选择，只做一个方向就只声明相应一项：

1. **让 Marcel 调用插件**：在 `services.provides` 以表中 `id` 提供服务，填满足 Marcel 要求 `^1` 的完整服务版本，例如 `1.0.0`，声明并获准 `provide:<id>`。用户在「本机插件」的「Marcel · 插件协作」中选择插件并点「确认选择」。仅安装或授权不会接管。
2. **让插件调用原实现**：在 `services.requires` 声明同名能力，版本范围须包含内置实现 `1.0.0`，声明并获准 `require:<id>`。用户在该插件的「插件协作」中选择「Marcel 内置实现」并确认。按普通 `call` 或 `service.capability` 调用；此选择直达原实现，即使在同名接管操作里也不会绕回插件。若用户选的是另一个插件，则调用那个插件。

例如，先在插件下连接原实现，再让 Marcel 选用该插件接管保存。以下清单片段只申请这两项权限，遇到冲突就取消保存，不需要文件、联网或存储权限：

```json
{
  "api": "^2.15",
  "permissions": {"required":["provide:marcel.editor.save","require:marcel.editor.save"],"optional":[]},
  "services": {
    "provides": [{"id":"marcel.editor.save","name":"保存前检查","version":"1.0.0","op":1}],
    "requires": [{"id":"marcel.editor.save","name":"原保存策略","version":"^1"}]
  }
}
```

此时提供方收到的完整首次输入示例：

```json
{
  "input":{"id":"marcel.editor.save","arguments":{"loadedMtime":10,"remoteMtime":11}},
  "settings":{},"accountId":null,
  "grants":["provide:marcel.editor.save","require:marcel.editor.save"],
  "available":["marcel.editor.save"]
}
```

```js
export async function run(op, raw, host) {
  const { input, available } = JSON.parse(raw)
  if (op !== 1 || !available.includes(input.id)) throw new Error('请先连接保存策略')
  const { response } = await host.step({ call: { id: input.id, input: input.arguments } })
  return { result: { action: response.result.action === 'conflict' ? 'cancel' : response.result.action } }
}
```

这里反向调用收到 `{"response":{"id":"marcel.editor.save","result":{"action":"conflict"}}}`，插件最终返回 `{"result":{"action":"cancel"}}`。

只接管选模时，只需提供 `marcel.conversation.model` 并申请 `provide:marcel.conversation.model`。例如，下面的输入只选第一个支持图片的模型；如果都不支持，就用首选：

```json
{
  "input":{"id":"marcel.conversation.model","arguments":{"candidates":[{"vision":false},{"vision":true}]}},
  "settings":{},"accountId":null,"grants":["provide:marcel.conversation.model"]
}
```

```js
const { input } = JSON.parse(raw)
const index = input.arguments.candidates.findIndex(item => item.vision)
return { result: { candidate: index < 0 ? 0 : index } }
```

这个例子返回 `{"result":{"candidate":1}}`。若还要反向调用原实现，另加同名 `requires` 和 `require:marcel.conversation.model`，并选择「Marcel 内置实现」。参见[动态提供两项服务的 JavaScript 示例](plugin-javascript.md#运行时提议更新动态能力)。

只接管文件列表排序时，提供 `marcel.files.order` 并申请 `provide:marcel.files.order`。例如，下面的完整回包保留目录优先，同类条目按修改时间从新到旧排列：

```json
{"result":{"keys":[{"field":"directory","descending":true},{"field":"modified","descending":true}]}}
```

若要先取得内置排序规则，再按需调整，另行声明同名 `requires`、获准 `require:marcel.files.order` 并连接「Marcel 内置实现」。[反向调用](plugin-composition.md#与内置服务协作)只返回规则，不会读取目录。

未选择插件时 Marcel 用内置实现。已选插件失效、缺必需依赖或返回无效结果时，本次调用失败，不会自动换用其他插件或内置实现。补齐依赖、重新选择或点「恢复内置服务」并「确认恢复内置」后再试。改选会中止使用原连接的请求。

### 动态注册与发现

在 `services.catalog` 指定独立的非零操作编号 `op`，并声明、获准 `catalog.publish`（必需或可选）。它允许插件**提交候选目录**，不能自行启用入口。两种提交方式共用同一份目录和确认流程：

- **手动刷新（2.7 起）**：`"catalog":{"op":20}` 即可。用户在「管理」的「动态能力」中点「刷新能力」，宿主用 `input: {}` 调用 `op: 20`。插件按[多步协议](#多步操作)把完整目录放在 `result` 中，例如返回 `{"result":{}}` 申请清空动态入口。刷新可以使用原有授权；取消预览不会撤回已发出的请求或已完成的写入。
- **运行中申请（2.15 起）**：原包须显式开启 `services.catalog.live`。插件在自己的多步操作中把完整目录放在 `catalog` 中，例如输出 `{"catalog":{}}` 申请清空动态入口。宿主校验后交回 `{"catalog":{"pending":true}}`，插件继续本次操作。这个回复只表示待确认，不会调用 `catalog.op`，也不改变本次授权。不开 `live` 的旧包仍只能手动刷新。

例如，让一个手动操作提出添加一页说明，管理页刷新也返回相同内容。先在清单中声明：

```json
{
  "api": "^2.15",
  "permissions": {"required":["catalog.publish"],"optional":[]},
  "actions": [{"id":"suggest","name":"申请添加说明页","op":1}],
  "services": {"catalog":{"op":20,"live":true}}
}
```

```js
export async function run(op, raw, host) {
  const snapshot = { ui: [
    { id: 'tip', slot: 'ui.component', label: '提示', version: '1.0.0',
      view: { kind: 'text', text: '可在管理页清除动态能力。' } },
    { id: 'help', slot: 'app.workspace', label: '说明', view: { kind: 'component', id: 'tip' } }
  ] }
  if (op === 20) return { result: snapshot }
  if (op === 1) {
    const { catalog } = await host.step({ catalog: snapshot })
    return { result: catalog.pending ? '请在本机插件中查看待确认更新' : '未提交' }
  }
}
```

**每次提交完整快照，不是增量。** 只允许下列四个数组，格式与对应的静态声明相同。省略一组或传空数组都会撤销该组原有的动态入口，`{}` 申请全部清空，不影响包内自带的入口。宿主把快照与原包合并后重新校验，包括标识、操作编号、权限和平台限制。不能改写原包、引入新代码、添加 `routes`、`requires`、工具替换或其他清单字段，也不能激活原包预留的未知权限。工具、协作能力和界面的可选权限由宿主生成，别在原包中再声明同名权限。

| 数组 | 声明与限制 |
| --- | --- |
| `tools` | 同 [`services.tools`](#声明工具)，生成可选权限 `tool:<id>` |
| `provides` | 同 [`services.provides`](plugin-composition.md#声明服务和事件)，生成 `provide:<id>`，使用方仍须选定提供方 |
| `modelProviders` | 同 [`services.modelProviders`](#多供应商与响应格式)，原包须声明 `catalog.models: true` 和必需权限 `model.provider`。供应商与请求去向一起确认，不生成单项模型权限 |
| `ui` | 同顶层 [`ui`](plugin-ui.md)，生成 `ui:<id>`。两种目录都不能添加 `web.script`、共享选项或结构化状态控件 |

**动态模型**可以使用原包预先声明、已获 `network:<id>` 授权的固定 JSON POST 路由。未开启 `live` 时只能这样做。开启 `live` 后也可以让 `route` 为 `$network`：在原包写 `"catalog":{"op":20,"live":true,"models":true}`、`"resources":["network"]`，并把 `model.provider` 和 `network.request` 都列为必需权限。此时可以不预留固定路由。例如快照中的一项是 `{"id":"regional","name":"分区模型","route":"$network","modelsOp":21,"requestOp":22,"eventOp":23}`。`requestOp` 返回[请求描述](#由插件选择模型地址)，实际发送前仍按来源和方法核对联网许可，不自动附加账号或渠道密钥。`network.request` 与固定路由授权不能互换，也没有 `network:$network` 权限。

**动态界面**在旧模式下可复用原包支持的宿主操作按钮，不能定义或引用组件。开启 `live` 后，手动刷新和主动申请都能装配[界面组件](plugin-ui.md#可复用界面组件)，但不能动态添加宿主操作按钮。可引用包内或同一快照中的组件，也可复用原包已声明的外部组件引用和版本范围；跨插件使用仍须另行授权并选择提供方。不能借嵌套、窄屏布局或备用内容绕过限制。上例需同时启用 `ui:tip` 和 `ui:help`。

**核对并应用**：运行中提交后不会自动弹窗。用户从插件列表点「查看待确认更新」，无需再运行插件。每个插件只保留最近一次有效候选（含手动预览），在本进程内保留最多 15 分钟。新候选取代旧候选。主动申请被丢弃、过期、插件修订变化或当前账号失效后均不能再应用。

- 预览列出新增、变更和移除项。未改变的动态入口可保留原授权，新增或定义改变的工具、协作能力和界面需重新勾选。核对模型和组件去向，点「确认更新」才生效。这里不能修改原包权限；缺少路由等授权时先回「管理」调整。
- 「清除动态能力」使用空目录，点「确认清除」后生效，不调用插件。应用变更会更新安装修订、中断旧请求并清除该插件的长任务和进度，相关服务、协作和对话组合需重新选择。撤销 `catalog.publish`、切换账号、停用、换包或回退会清除动态目录。
- 在 Agent 中调用 `plugin_capabilities` 可用 `section` 选择 `host`（默认，版本、运行环境、权限、限额、自动化和后台服务）、`ui`（位置、组件、操作、图标和状态）、`active`（本轮可用工具、服务和事件）或 `all`。它是按当前任务权限过滤的只读查询，不能读取账号、凭据、插件代码或配置，也不会授予新权限。

### 声明工具

- 每个工具的 `id` 符合插件标识规则，`name` 和 `description` 都不能为空。模型使用宿主生成的唯一名称。不要依赖生成出的名称，也不能借工具 ID 覆盖内置工具。要接手已有查询入口，使用下方的具名提供方。
- `parameters` 为根类型是 `object` 的 JSON Schema。支持嵌套对象和数组、布尔子规则、`type`、`enum`、`const`、`required`、`properties`、`additionalProperties`、`items`、长度或数量与数值上下限、`allOf`、`anyOf`、`oneOf` 和 `not`。标题、描述、示例、格式和默认值是注解，不会自动填值。不支持引用、正则或远程加载规则。详见 [校验规则](../src-tauri/src/plugins/package/parameters.rs)。
- 只有用户启动的主任务在非计划模式下获得额外工具和生图入口。工具参数经宿主校验，遵循 Agent 当前审批模式。启用工具或批准一次调用不会自动授予文件、账号、网络等能力。
- `input` 例如 `{"arguments":{"text":"一二三"}}`。基础结果用普通文本 `text` 和文件句柄列表 `files`，至少提供一段非空文本或一个文件。不要返回 HTML 元数据或路径。文字会送入模型，附件由宿主单独交付。例见 [离线小工坊](../examples/plugins/studio-rust/README.md)。
- 从 2.8 起，工具可附带 `card`，按[插件会话卡片](plugin-ui.md#插件会话卡片)展示。卡片显示内容不替代交给模型的 `text`。只有设置 `services.shareOutput: true` 且获 `output.share` 权限的工具可额外提供 `publicText`，由组合中已点名该工具的处理者读取。带工作文件的调用不能共享正文。详见[加工指定工具的输出](plugin-composition.md#加工指定工具的输出)。

### 进度、等待和文件

扩展调用可以报告进度与等待异步结果。每次往返占用一步。只有插件工具和图片生成可以请求宿主选择文件并向对话交付附件。接口 2.5 还允许在[插件间传递工作文件](plugin-composition.md#传递文件)。模型转换没有文件选择器。

| 插件输出 | 宿主回复或效果 |
| --- | --- |
| `{"progress":{"message":"正在绘制","percent":25}}` | `{"progress":true}`。单行消息非空，百分比可省略，提供时为 0 到 100 的整数 |
| `{"wait":{"milliseconds":800}}` | `{"wait":true}`。允许 1 到 30000 毫秒，等待可取消。长任务可配合已授权路由查询进度 |
| `{"file":{"op":"pick"}}` | 需 `files.read`。打开宿主选择器，每次调用最多选一次。用户取消会停止该次调用 |
| `{"file":{"op":"read","id":"…","offset":0,"length":3000}}` | 需 `files.read`。按原始字节读取，返回 `{"chunk":{"base64":"…","eof":true}}`。为 Base64 和外层 JSON 留出缓冲区 |
| `{"file":{"op":"create","name":"note.txt","mime":"text/plain","base64":"aGk="}}` | 需 `files.write`。在宿主创建一个本次调用可用的工作文件 |
| `{"transfer":{"route":"draw","body":{"prompt":"远山"},"output":{"name":"view.png","mime":"image/png"}}}` | 需此路由和 `files.write`。将服务返回的二进制直接写到工作文件，不经 WASM 缓冲区 |
| `{"transfer":{"route":"upload","input":"…"}}` | 需声明 POST 路由和 `files.read`。把所选文件的原始字节发送给该服务。省略 `output` 时返回和 `http` 相同的 JSON 响应 |
| `{"result":{"text":"图片已生成","files":["…"]}}` | 用 `files.write` 交付本次句柄。重复、外部或已失效句柄不可用，未交付的工作文件随本次调用释放 |

选择、创建和下载成功后得到 `{"file":{"id":"…","name":"view.png","mime":"image/png","size":8192}}`。ID 仅在本次调用有效，大小按字节计。宿主提供的初始文件若有则在 `input.files`，不能从模型参数构造。文件名不接受路径。`mime` 可省略，由宿主结合名称与内容判断。单次调用的全部工作文件合计上限 128 MiB。

传输只走清单里用户已授权的固定路由，账号附加规则与 `http` 一致，不跟随重定向。`transfer` 的连接限时 30 秒，单次请求含等待生成和传输最多 5 分钟，JSON 内嵌文件也按此计时。可随时停止。超时或取消不会自动重发，请先核对服务端的处理结果和费用。GET 不带 `body` 或 `input`。POST 在 JSON `body` 和文件 `input` 中选一个。若响应是 JSON 内嵌图片，给 `output` 增加 `"base64Path":"/data/0/b64_json"`，按 JSON Pointer 读取指定的 Base64 字符串，解压后的 JSON 响应上限 16 MiB。直接下载大文件时优先让服务返回原始二进制。完整请求与文件交付示例见 [Rust 图片服务插件](../examples/plugins/image-service-rust/lib.rs)。

图片、音频和视频通过格式检查后可以预览。自动预览的图片还须在 8 MiB 和 16,777,216 像素以内，超出预算按普通附件交付。原件仅保存在当前设备。历史消息只有宿主分配的附件标识、名称、类型和大小。删除会话或卸载插件不连带删除已交付文件，用户可在设备存储中管理。

### 服务提供方

每种服务可以独立选择。同一包中每种 `kind` 只出现一次。用户可随时切回内置，图片生成可选择不使用。保留已有工具的总开关和主子任务权限。

| kind | input | result |
| --- | --- | --- |
| `imageGeneration` | `{"prompt":"远山","size":"1024x1024"}`。尺寸为可选非空字符串 | 同插件工具。用文件句柄返回生成图片 |
| `webSearch` | `{"query":"本机插件","count":5}` | `{"results":[{"title":"插件指南","url":"https://example.com/guide","snippet":"摘要"}]}` |
| `webFetch` | `{"url":"https://example.com/guide"}`。批量请求逐个网址调用 | `{"title":"插件指南","text":"网页正文"}` |
| `memory` | 包含 `action`、`scopes` 和该操作所需字段 | 基本操作返回 `{"text":"…"}`，`list` 和 `apply` 返回下文的结构化对象，失败可用 `{"error":"未找到该条记忆"}` |

网页工具只向插件传递查询所需字段。相关 URL 应为公开 HTTP(S) 地址，避免私网、嵌入式账号和含令牌的地址。网页地址是待处理的数据，插件没有自由访问它的权限。访问外部搜索或读取服务需要获准的固定路由，或另行[申请联网](#按需申请联网)。内置服务的密钥不会交给插件。

**长期记忆** 每个操作都带 `scopes` 数组，例如 `[{"scope":"user","key":""},{"scope":"host","key":"…"}]`。Agent 只带用户全局、目标所在分组和目标机器中可用的范围。管理操作可以带多个目标。分组和机器使用对当前插件稳定的不透明键，不传连接名和主机凭据。换分组名会改变分组键。插件需要检查旧记录与移动目标都位于本次可用范围，不能仅凭记录 ID 操作。给模型的结果使用普通文本。

| action | 额外字段 |
| --- | --- |
| `inject` | `readOnly` 表示子任务。返回用作参考的文本，没有匹配记忆时允许空字符串 |
| `search`、`get` | 分别传 `query` 或 `ids` 字符串数组 |
| `add` | `scope` 为上述范围对象之一。另传 `kind`（preference、fact、lesson 或 change）、`title`、`content`、`inject`（full 或 title） |
| `update`、`delete` | 都提供 `id`。更新只带变化字段，删除可附上 `reason` |

同一宿主中，对同一插件修订的记忆调用串行执行。跨机查询须为工具指定对应目标。读指定对话历史仍由 Marcel 在本机处理。只读子任务不会获得写入工具，插件自身仍需遵守 `readOnly`。

### 替换内置查询工具

从 2.10 起，在 WASM 或 JavaScript 包中声明具体工具的 `provider`。例如，你已有自己的文件索引，想让 Agent 调用原来的文件搜索工具时查这份索引。将下列字段并入清单，用户授权后还需在[本机或对话组合里选用](plugin-development.md#让插件接手内置工具)。

```json
{
  "api": "^2.10",
  "permissions": {"required":["provider:tool.search_files"],"optional":[]},
  "services": {"providers":[{"kind":"tool.search_files","op":7}]}
}
```

| `kind` | 插件收到的 `arguments` |
| --- | --- |
| `tool.search_files` | 必填非空 `pattern`，可选 `directory`、`regex`、`max_matches` |
| `tool.read_file` | 必填非空 `path`，可选 `start_line`、`max_lines`、`show_line_numbers` |
| `tool.list_directory` | 可选 `path`、`offset`、`limit`、`sort_by` |
| `tool.system_info` | 可选 `category` |
| `tool.connection_info` | 空对象 |

以搜索为例，多步协议的 `input` 是 `{"tool":"search_files","arguments":{"pattern":"timeout","directory":"logs"}}`。只交给选定的实现，参数按原工具规则检查，不能传未声明的字段。插件自行处理缺省参数。最终返回 `{"result":{"text":"在索引中找到 3 项"}}`，正文不能为空。宿主标明来源，禁止附带卡片、文件或共享正文。替换权限本身不提供原始查询结果、SSH 会话、连接信息、文件字节或凭据。除自己的数据和已获授权的服务外，从 2.11 起可另行[申请调用本轮工具](#申请调用本轮工具)。不要把秘密写在路径和查询词里。

- 只在用户发起的非计划模式主任务里接手原本可用的工具。计划模式、子任务和后台唤醒保留各自的内置工具规则。命令、写入、历史回读等不能按这个协议替换。
- 同一个工具在一轮内只用一个实现。审批遵守工具档位和插件规则，Auto 可能直接执行。停用、改选、权限或版本失效时不会改投内置或其他插件。插件读取不能证明用户已经核对过服务器上的文件，不会解除写入前的读取要求。
- [工具调用调整和结果补充](plugin-composition.md#调整工具调用和补充结果)仍作用于相同工具名。要联合多个插件查询，可由选中的提供方通过[扩展点](plugin-composition.md#定义带返回值的扩展点)汇总回复。每个接收方仍须分别授权并连接。

### 可替换的宿主服务

接口 2.7 继续使用 `services.providers`。例如 `{"kind":"conversationTitle","op":7}` 配合 `provider:conversationTitle`。先声明和授权，再由用户选择提供方。每行的输入均指多步协议内的 `input`，返回值均放在 `result` 中。未知字段、类型不符和超出 `bufferBytes` 的内容会导致失败。

| `kind` | 插件能看到什么 | 返回值与生效范围 |
| --- | --- | --- |
| `conversationTitle` | 首条用户消息保存后，传 `{"text":"…"}` | `{"title":"标题"}`。在第一次模型请求前执行，失败保留原标题 |
| `historySummary` | 待压缩区域内可核验的用户、助手正文 `{"messages":[{"role":"user","text":"…"}]}` | `{"summary":"摘要"}`。用于手动、压力和上下文超限压缩。宿主保留原有压缩卡，校验确实缩短后写入。插件失败不会自动改投模型 |
| `historySearch` | 查询词、当前范围内的候选标题与命中次数，可能包含不直接匹配的标题 | `{"matches":[{"index":0,"score":9}]}`。只返回本批候选。跨批按分数降序，同分按返回顺序 |
| `filePreview` | 用户在文本编辑器确认的 `{"name":"a.md","text":"…"}` | `{"text":"预览"}` 或 `{"html":"<p>预览</p>"}`，HTML 只展示支持的静态内容，不能添加脚本或按钮动作 |
| `fileEdit` | 同文件预览，使用本次确认的编辑草稿 | `{"text":"修改后的完整内容"}`。用户比较并接受后才改草稿，可以撤销，写回文件仍须手动保存 |
| `fileTransfer` | `{"name":"a.txt","direction":"upload"}` 或 `download`，无路径和文件正文 | `{}` 放行，`{"deny":"理由"}` 阻止，或 `{"name":"建议名.txt"}` 建议新文件名。只作用于文件管理器单文件上传、下载，包括桌面拖入单文件和手机复制到指定位置 |
| `modelRouting` | 当次可用模型的临时编号、视觉能力与上下文大小 | `{}` 保持当前选择或 `{"candidate":1}` 提议切换。每次切换需用户确认 |
| `notification` | 允许系统提醒时的 `{"event":"agentTaskDone"}`，仅主任务成功，Android 还须在后台 | `{}` 沿用提醒，`{"mute":true}` 静音，或 `{"body":"单行正文"}`。审批、提问、安全和失败提醒不交给该服务 |
| `taskPolicy` | 任务中心当前可见页的 `tab` 和 `items`，仅状态和子任务标记 | `{}` 保持原顺序，或 `{"order":[1,0]}` 按从零开始的下标完整重排，不可删项或重复 |

- 标题、压缩、模型路由支持[对话组合](plugin-composition.md#对话组合与控制事件)，其余六项由本机选择。已有组合缺少新增项时继续用内置。用户已指定的插件不可用时，不会改投另一个插件。通知与任务排序只调整展示，失败时保留原提醒或原列表。
- **检索** 按 `{"query":"部署","batch":0,"last":true,"candidates":[{"index":0,"title":"上线","titleMatched":false,"matchCount":2}]}` 分批。`index` 仅在一次检索中有效，`score` 为有符号 32 位整数。最后一批可以为空。消息正文、命令输出、附件和会话标识留在宿主。识别到疑似敏感查询会提示更换关键词或手选内置。路径和敏感字段识别有局限，授权前仍要核对插件的网络与存储权限。
- **路由** 额外候选由用户在本机模型设置中勾选。首次可收到 `{"phase":"initial","current":0,"candidates":[{"candidate":0,"vision":true,"contextWindow":128000}]}`。原模型编号为 0，其余按勾选顺序从 1 起，不适配时会跳号。首包前遇到 429 或 503 且还有重试机会时可收到 `phase:"retry"` 和 `status`。不提供用户原文或凭据。只影响本轮主对话，不更改默认模型、摘要服务和子任务设置。
- **任务排序** 至少两张卡才触发。`agents` 页每项含 `status`（`planning`、`executing`、`waiting_approval`、`awaiting_parent`）与布尔值 `subtask`。`jobs` 页只含 `status`（`running`、`completed`、`failed`、`killed`、`interrupted`）。没有命令、正文或任务编号。

### 记忆管理、复盘与外部访问

三个权限都需要 `provider:memory`。如果其中一项为必需，`provider:memory` 也应放入 `required`。只提供上面的基本操作时，不要声明这三项。

| 权限 | 允许的用途 |
| --- | --- |
| `memory.manage` | 管理插件记忆、整理助手、复制用户选定的内置记忆 |
| `memory.reflect` | 后台复盘在本机选定的库中查询、保存提取出的记忆。不会将整段对话作为记忆操作输入 |
| `memory.external` | 对外 MCP 服务在已有读写设置范围内访问所选记忆库，详见 [MCP 服务](mcp-server.md) |

支持其中任意一项，均须在原来的 `memory` 操作编号上实现 `list` 和 `apply`。下方示例省略外层 `input` 和 `result`。操作失败时返回 `{"result":{"error":"记忆已更新，请刷新后重试"}}` 等可读提示。示例实现见[离线长期记忆](../examples/plugins/persistent-memory-rust/README.md)。

同一记忆插件的请求可能需要排队。宿主在交付写入前复核当前选择、访问权限和机器归属。记忆插件通过服务调用或事件向其他插件传递内容时，接收方及其活动账号也会影响复盘范围。已提交的写入无法靠关闭开关撤回，插件仍需自行保证批次内的版本校验与原子写入。

**按范围分页读取**。宿主发送

```json
{"action":"list","scopes":[{"scope":"user","key":""}],"offset":0,"limit":32}
```

插件按稳定顺序，在限定范围内跳过 `offset` 条，最多返回 `limit` 条。若有下一页，`more` 为 `true`，这一页至少要返回一条。单次读取的所有分页合计限时 5 分钟，条目及索引累计预算 16 MiB。每页仍须放得进插件自己的 `bufferBytes`。

- `id` 为无首尾空白的非空单行标识，在整个插件库内唯一。`version` 为正整数，从 1 起递增，不超过 `9007199254740991`。
- `source` 可为 `user`、`agent`、`assistant`、`reflection` 或 `mcp`，缺省为 `agent`。可选的 `createdAt`、`updatedAt` 为 RFC 3339 时间。
- 标题和正文都不能为空。标题最多 60 字。正文长度取决于注入方式，全文带入（`inject: "full"`）最多 600 字，仅带入标题（`inject: "title"`）最多 2000 字。置顶和偏好条目始终全文注入。请勿额外返回本地路径、会话标识或其他未声明的字段。

```json
{"items":[{"id":"note-1","scope":{"scope":"user","key":""},"kind":"preference","title":"语言","content":"使用简体中文","inject":"full","pinned":false,"version":1,"source":"user"}],"more":false}
```

**整批写入**。宿主发送

```json
{
  "action":"apply",
  "scopes":[{"scope":"user","key":""}],
  "source":"user",
  "now":"2026-12-31T10:00:00Z",
  "ops":[
    {"op":"update","id":"note-1","expectedVersion":1,"content":"优先使用简体中文"},
    {"op":"add","scope":{"scope":"user","key":""},"kind":"preference","title":"回复","content":"先给出结论","inject":"full","pinned":false}
  ]
}
```

- `source` 为 `user`、`assistant`、`reflection` 或 `mcp`，`now` 为本批操作时间。新增条目由插件分配标识。更新只传变化的字段。删除如 `{"op":"delete","id":"note-1","expectedVersion":1}`。
- 更新和删除须校验原条目所属范围。移动还要校验新范围，`expectedVersion` 必须与已存版本一致。所有操作都能完成才一并写入，任一冲突都不应留下半批修改。每次更新都将版本加一并记录来源，也要计入基本操作做出的改动。会话里的 Agent 和后台复盘不能将用户手动创建的全文条目改为仅标题。
- [记忆模型](../src-tauri/src/memory/model.rs)定义了标题、正文、注入方式和置顶规则。成功后按操作次序返回 `{"ids":["note-1","note-2"]}`。更新和删除要返回原标识，不能替换为其他条目。

### 事件 Hooks

在 `services.hooks` 中给每个事件分配独立编号，权限用 `hook:<event>`。默认按插件 ID 升序，同一对话组合可[调整处理顺序](plugin-composition.md#调整处理顺序)。只处理主任务里的实际用户输入，包含中途插入的消息。后台作业通知自身和子任务不触发。触发条件和内容如下，所有 `input` 还会包含同名的 `event`。

| event | 额外输入字段 | 可返回的 result |
| --- | --- | --- |
| `userMessage` | `text` 为用户正文，不含附件对象、系统提示和历史 | `{}` 通过，`{"text":"新正文"}` 改写或 `{"deny":"理由"}` 拒绝。改写结果继续交给下一项检查，最终正文写入本机历史 |
| `beforeModel` | `text` 为最近接纳的用户正文。每次主循环模型请求前触发 | `{}`、`{"context":"补充资料"}` 或 `{"deny":"理由"}`。参考资料仅加入本次请求，拒绝不撤销已保存的用户消息 |
| `beforeTool` | `tool` 和 `arguments`。已通过审批，尚未执行 | `{}` 或 `{"deny":"理由"}`。不能改参数、批准被拦操作或改变审批模式 |
| `afterTool` | 实际执行的 `tool` 和 `success`，不含原始输出 | `{}` |
| `taskFinished` | `status` 和 `reply` | `{}` |
| `conversationEnd` | 最近接纳的 `text`、`status` 和 `reply`。空闲 10 分钟、同一机器的另一对话开始新一轮、或断开连接时触发 | `{}` |

前三种检查的非空返回只能有一个合法字段，值为非空字符串。调用失败或回包无效会阻止相应操作。宿主会遮盖工具参数中识别出的常见凭据字段和私密网址，但普通命令和用户正文仍可能含秘密。你的插件如果还获准联网或写入本机存储，请告知用户会如何使用这些数据。

后三种事件仅作通知，不能改写既成结果，应用退出、取消、超时或积压时可能无法送达。`status` 取 `completed`、`failed`、`cancelled`。完成时的 `reply` 是公开回复，失败或取消时为空，通知不提供内部推理。参见 [Go 离线助手](../examples/plugins/automation-go/main.go)。

### 对话控制

从接口 2.6 起，组合中的 `agentMode`、`agentContext` 和 `workflow` 使用 `services.hooks` 和独立的 `hook:<event>` 权限。只有用户在本机为对话选用的组合里明确加入该插件才触发。仅启用插件不接管所有对话。这些事件每次都返回多步协议的 `result` 对象，`{}` 表示沿用原行为。另行选用的 `agentEngine` 必须明确决定下一步。控制插件不可用、被撤权或返回无效决定时会停止相应操作，不会换用其他插件继续。

| 事件 | `input` 除 `event` 以外的字段 | 可返回的 `result` |
| --- | --- | --- |
| `agentMode` | 当前 `mode` 为 `plan`、`agent` 或 `auto`，`tools` 为当前可用工具名数组 | 可选 `name` 和 `system` 补充本次系统指令。`tools` 仅可保留所给名称的子集。省略表示不变，空数组表示不开放普通工具 |
| `agentContext` | `contextWindow` 与完整旧轮次 `turns`，每项含 `index`、`messages` 条数与 `tokens` 估算，无正文 | `keep` 为仍保留的轮次编号数组，省略表示全部保留。确实删减了本次请求中的旧轮次时可传 `summary`。`context` 可另附参考文字 |
| `workflow` | `phase: "round"`、`mode`、`round`、`maxRounds`、`canDelegate`、`previousTools`。上批各项为 `tool`、`success`、`blocked`、`timedOut` | 可选一种动作。`{"pause":"请核对结果"}` 等待用户继续，`{"finish":"结论"}` 代替本次模型回复，或 `{"subtask":{"description":"核查","prompt":"核对最近的结果","mode":"plan"}}` 申请子任务 |
| `workflow` | `phase: "retry"`、`round`、`cause`（`empty`、`request` 或 `stream`）、`attempt`、`maxRetries`、`delayMs` | `{"retry":false}` 叫停，或 `{"retryAfterMs":2000}` 延后已有重试。毫秒数为非负 32 位整数，取宿主及各插件要求中的最大值 |

- 按本轮开始时确定的顺序处理。后续插件只能继续收窄工具和可见轮次。名称或编号重复、请求不可用的项目、多个插件同时要求改变本轮流程都会报错。流程控制不会增加宿主的重试次数。
- 历史选择只影响本次主模型请求，按原顺序保留工具调用与结果配对、宿主提示、压缩卡片和本次任务。看不到未完成的计划时会补回计划快照。数据库中的原记录保持不变。压力压缩先运行，可能已经调用所选摘要服务或模型。`finish` 仍要处理插话、未完成计划等收尾工作，不能据此判断整轮一定没有费用。
- 暂停和派发都要用户逐次确认，拒绝会停止本轮。仅 `canDelegate: true` 可申请子任务，`mode` 省略时为 `plan`，也可指定 `agent`。Plan 父任务只能申请 Plan 子任务。子任务继承工具限制和撤权检查，保留必要的交回能力，不另触发这些控制事件。Plan 仍可能按设置执行命令。插件不能取消宿主的风险检查或扩大原有工具权限。

接口 2.7 扩展了七项组合权限。`promptSections`、`historyText`、`requestTransform`、`replyTransform` 分别调整提示词、已完成的历史、当次请求和回复。`toolPlan`、`toolResult` 允许提出工具修改或追加说明。`agentDriver` 可以决定下一步和提议带有临时角色的子任务。触发时机、可读内容和审批规则见[对话组合与控制事件](plugin-composition.md#对话组合与控制事件)。

接口 2.8 增加 `modelRequest`、`replyStream`、`toolPolicy`、`toolOutput` 和 `agentTeam`。每项单独授权，只有进入本机对话组合才生效。工具超时与重试只开放给明确支持的只读查询。原始记录仍用于命令审批、压缩和历史。[协议、执行次序和示例](plugin-composition.md#对话组合与控制事件)中列出每个事件的具体条件。

2.9 可以交给[配置的任务引擎](plugin-composition.md#使用任务引擎)决定每一步、保存本次任务状态，并在模型回复后申请继续。`historyView` 可读取经过核验的旧轮正文并组织选用的内容，`contextAssembly` 只看结构和估算大小，可组合本次请求中的片段。`toolRegistry` 能缩小并调整发给模型的工具清单、安排多个工具的执行批次。[历史和上下文](plugin-composition.md#编排历史和上下文)与[工具编排](plugin-composition.md#选择工具和安排执行顺序)均独立授权。

`hook:agentEngine` 默认仅提供流程信息。需要按内容做决定时，可分别申请 `engine.userText`（本轮已接收的用户正文）和 `engine.replyText`（最终可见回复）。这两项和下方的 `engine.toolResults` 都依赖同一插件的引擎授权；任一列为必需时，`hook:agentEngine` 也必须列为必需。不会交付推理、附件或原始工具结果。

从 2.16 起，在 `services.hooks` 声明 `agentEngine` 后，可分别选用以下两项：

- `services.independentEngine: true`：获准且在当前组合中作为唯一生效的引擎时，主任务可以不配置宿主模型。宿主在决策输入中给出 `input.independent: true`，每步只能申请一个工具或结束。原有工具范围和审批仍然生效，失败不自动改用宿主模型。
- `services.engineTools`：用数组逐项列出工具名或稳定别名，例如 `["job_list","plugin:demo.other:find"]`，不允许重复或使用通配符。另获 `engine.toolResults` 授权后，引擎可在下一步的 `input.toolResults` 中收到一次公开结果，如 `[{"tool":"job_list","text":"…","truncated":false}]`。只回传该引擎上一步申请、获准且成功执行的指定工具的结果。没有可交付内容时省略该字段。仅支持未被接管的内置 `job_list`、`web_search`、`http_get` 的公开摘要，以及组合中声明 `services.shareOutput: true`、获准 `output.share` 的插件工具提供的合规 `publicText`。列名不会授予调用权或开放历史结果。

具体决策、结果回传与截断规则见[使用任务引擎](plugin-composition.md#使用任务引擎)。

### 本机自动化

`services.automations` 每项含唯一 `id`、显示名 `name`、非零独立编号 `op` 和 `event`。每项单独申请 `automation:<id>`，可放在可选权限里。授权后在应用进程内运行，无需打开对话或选择组合。

| `event` | 触发时机 |
| --- | --- |
| `timer` | 另填正整数 `intervalSeconds`。登记后等待首个周期，不补发休眠期间错过的次数 |
| `connected`、`disconnected` | 用户可见的 SSH 会话建立、断开。后台无终端会话不触发 |
| `filesChanged` | 文件管理器完成远程写操作，包括获准的文件操作按钮。不扫描远端，不追踪命令或外部程序造成的变化 |

从 2.13 起还可使用以下事件：

| `event` | 触发时机 |
| --- | --- |
| `appStarted`、`appStopping` | 界面进程启动、正常退出前。不是页面打开或关闭。退出通知只尽力送达 |
| `foreground`、`background` | 应用界面恢复可见或转入后台，不按窗口焦点切换计数 |
| `networkOnline`、`networkOffline` | 系统报告网络连通性变化，不代表指定服务器可用 |
| `reconnected` | 可见 SSH 会话重连成功。旧的 `connected` 仍会触发，避免重复处理同一业务 |
| `activated`、`deactivated` | 本插件激活就绪、正常退出时仍有授权的清理通知。停用、撤权、卸载直接由宿主清理，不给旧代码最后一次运行机会 |
| `updated`、`accountChanged` | 本插件的包内容或当前账号变化，通知发给新修订，不附带旧账号或旧包数据 |
| `dependencyChanged` | 本插件已选择的协作依赖发生变化并且必需项就绪。缺少必需服务时暂停自动化，不自动更换提供方 |

其他事件省略 `intervalSeconds`。首次 `input` 只有 `{"event":"connected"}` 这样的类型，外层仍有设置、授权和账号标识。完成时返回 `{"result":{}}`。没有命令通道、文件选择器或直接调用主模型的入口。插件仍可使用已获准的路由、存储和协作能力，联网可能产生费用。

同插件按顺序处理，拥挤时会合并同类等待通知。退出、停用或更换修订后不转交未完成的通知，不保证每次触发都送达。多个开发进程各有自己的定时器。手机自动化跨插件调用需用 [`resume`](plugin-composition.md#手机上的多层调用) 释放实例。

## 长任务与诊断

从 2.7 起，在 `services.jobs` 中声明 `{"id":"index","name":"建立索引","op":30}`。需要 `job:index` 与 `storage.local`。用户手动启动后，每段都新建实例，`input` 为 `{"jobId":"index","checkpoint":null}`，恢复时 `checkpoint` 为最近一次成功保存的对象。

- 返回 `{"result":{"checkpoint":{"page":2},"progress":40}}` 保存下一段起点并释放名额。`progress` 可省略，提供时为 0 到 100 的整数。完成时只返回 `{"result":{"done":true}}`。每一段都受常规权限、缓冲区和执行时间限制。
- 从 2.8 起，任务可在声明中加 `"waitFor":["input","connected","disconnected","filesChanged"]`，只列实际需要的条件。返回 `{"result":{"checkpoint":{"page":2},"progress":40,"waitFor":"input"}}` 可暂停并释放实例。用户输入后，下一段 `input` 带原检查点与 `"wake":{"event":"input","text":"继续第二页"}`。
- 等连接、断开或文件变化时，只收到 `"wake":{"event":"connected"}` 这样的事件名，不提供主机、会话和路径。取消或暂停监听后不会自动继续。应用重启后由用户恢复监听，之前发生的事件不会补发。桌面多个窗口共用本机库时，只有登记等待的那一方接收唤醒。其他窗口可以暂停等待或确认接管。
- 检查点与普通存储共用 4 MiB 额度。不要写入凭据或临时文件句柄。暂停、失败或应用中断后由用户恢复，未保存的当前段可能重做，外部操作请设计成可安全重试。手机系统允许应用运行时才有进度，不保证后台常驻或自动重启。
- 取消和完成会清除检查点，修订变化或卸载会移除旧任务。协作者、选择或账号变化后不能把旧检查点直接交给新目标。
- **运行诊断** 只保留本次应用进程的记录，每个修订最多 50 条，总共 500 条。按调用显示耗时、状态和可用的内存估计，模型流合并记录。JavaScript 堆按采样估算，WASM 显示线性内存，两者都不代表手机进程总占用。扩展的「已返回」表示插件已交回结果，后续业务校验仍可能失败。日志不保存请求、输出、账号和凭据。

## 后台服务与托管连接

接口 2.13 沿用 `services.jobs`，每项增加一个可选的 `service` 对象。未写 `service` 的长任务仍按原规则由用户控制。例：

```json
{
  "id": "inbox", "name": "订阅消息", "op": 31,
  "service": {"start":"auto", "restore":true, "background":true, "route":"feed"}
}
```

- `start` 必填。`auto` 在授权、依赖就绪后启动；`manual` 由用户在「任务与诊断」启动。均需 `job:inbox` 与 `storage.local`。运行时暂停会等当前步骤交回检查点；等待中可直接暂停。暂停或停止后不会因网络恢复而自行重启。
- `onDemand` 由界面进程中已授权的操作、模型、工具或服务提供方调用触发，也包括这些入口实际调用的协作能力。仅预览、列出或选择能力不会启动服务。自动化、任务分段、单纯接收广播和独立无头进程不会自行领取按需服务。服务异步启动，不保证它会先于本次调用完成。
- `restore` 默认关闭。开启后只恢复安全的等待，不把结果未知的执行段或发送请求当成未执行。每段及时保存检查点，不依赖退出通知。若上次操作涉及扣费、发送或远程写入，恢复前先核对服务方的状态。
- 定时服务在 `waitFor` 数组中声明 `"timer"`，分段返回 `{"result":{"checkpoint":{},"waitFor":"timer","delaySeconds":30}}`。时长为正整数秒，下一段收到 `"wake":{"event":"timer"}`。重新恢复定时等待时从头计时，不补跑休眠期间的次数。
- 手机默认只在前台运行服务。`background:true` 还需用户另行开启通知和后台保活。复用现有前台服务，不会自动开启保活。Android 仍可能限制或终止进程。桌面最小化不要求前台服务。
- 无需连接的服务省略 `route`。指定后必须引用本包已授权的固定 `GET` 路由，如 `network:feed`，`stream` 为 `http` 或 `websocket`，不接受运行时路径、查询或请求头参数。账号鉴权由宿主处理；不要将凭据放入参数、消息或检查点。
- 首段可返回 `{"result":{"checkpoint":{},"waitFor":"message"}}`。等待期间只保留宿主管理的连接，不占用插件实例。HTTP 逐行交付并保留换行；WebSocket 逐条交付文本消息。握手和发送各限时 30 秒，空闲等待不套用普通短流的累计时限。收到消息后新段的 `input` 带上检查点与 `"wake":{"event":"message","text":"…"}`。WebSocket 可在返回下一次消息等待时带 `send` 文本。连接中断或读到流尾时从 1 秒开始逐次加倍等待，最长 60 秒。写入结果不确定时不会自动重发。授权失败或数据格式错误不重试。不保证消息不丢失或只投递一次；需要可靠交付时用服务端游标去重。
- 普通任务和服务可在 `waitFor` 数组中声明新的公共唤醒条件：`appStarted`、`appStopping`、`foreground`、`background`、`networkOnline`、`networkOffline`、`reconnected`。不向任务广播其他插件的生命周期或账号变化。

## 运行与回收

纯界面包没有后端模块实例。自定义页面的脚本在打开时加载，关闭时释放，预算见[自定义 HTML 页面](plugin-ui.md#自定义-html-页面)。以下实例与缓存规则适用于 WASM 和 JavaScript。

- 安装、修复无效授权、重新启用和回退都先用选定的权限试启动。同一健康包保存权限时只复核授权与安装记录，无须重复初始化模块。试启动实例随即丢弃。旧协议手动操作首次调用时加载可复用实例。声明 `services` 后每次手动操作独占新实例，结束即释放。同一安装修订的手动操作依次执行，模型请求独立运行。
- 工具、服务提供方和事件每次都新建实例。为加快连续调用，宿主可暂时保留同一安装修订的程序与清单。再次使用前仍会核验整包摘要、安装记录和本次授权。程序缓存不包含实例内存、账号、设置、输入或执行栈。
- 手机最多同时占用两个运行名额，桌面四个。检查模块、试启动和空闲缓存也计入这个上限。空闲实例或程序在约 60 秒后释放，名额紧张时优先释放最久未用的内容。已安装和已启用的数量不受这个名额限制。
- WASM 单实例线性内存上限为 32 MiB，最多一个函数表，至多 65,536 项。宿主还会预检函数、局部变量、数据段及控制结构的复杂度，详细数值见 [资源检查](../src-tauri/src/plugins/runtime/limits.rs)。程序和解释器还有额外内存开销。
- WASM 实例化、`_initialize` 和 `buf` 共用 3 秒预算，单次 `run` 为 2 秒。宿主分段检查截止时间和取消信号。读包、排队、校验和编译耗时另计。时间预算不能保证精确到毫秒中断。
- 取消、超时、执行错误、停用、更新、重新授权、回退、卸载或退出都可能让实例失效。临时状态随之丢弃。更改模型密钥也会终止旧修订的请求。旧请求与重试不能交给同名新包。
- 这是应用进程内的受限执行环境。请只使用来源可信的包。文件摘要用于确认内容一致性，不能验证作者身份或保证应用进程级隔离。
