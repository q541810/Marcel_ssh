# 插件协作

在电脑和手机上，同一个清单插件可以请另一个作者的插件整理文字，再把完成的项数告诉统计插件。每台设备都能自己选择由谁处理，作者只需支持自己愿意维护的平台。

## 离线试用

先从[本机插件](plugin-development.md#先在设备上试一次)导入 **待办清单** 和 **分行整理**。只试手动输入文字并生成清单，安装这两个包、授予必需权限就够了。想试完整流程，导入时一并选好以下权限，暂时不用的服务可以稍后再连接。

- **待办清单**　勾选读取当前草稿、替换当前草稿、发布已生成清单事件。
- **分行整理**　勾选调用逐行去重。
- **逐行去重**　导入并授权。想试更换提供方，还需勾选提供整理分行并去重。
- **清单统计**　导入并勾选订阅已生成清单事件。

**重新保存权限会使涉及该插件的协作选择失效，并清除它的原有账号、密钥和账号数据。** 如果导入时少选了一项，补授权后请重新核对相关连接。仅在协作面板切换提供方不需要重新授权。

在 **设置 → 工具与扩展 → 本机插件** 列表中，找到左栏插件的 **插件协作**。选好右栏的提供方或事件来源，核对能接收数据的插件、账号和地址，点 **确认选择**。

| 在哪个插件下设置 | 选择哪一项 | 选谁 | 用途 |
| --- | --- | --- | --- |
| 待办清单 | 调用 · 整理分行 | 分行整理 | 必需。去掉空行和每行两端的空白 |
| 分行整理 | 调用 · 逐行去重 | 逐行去重 | 可选。保留每行第一次出现的位置 |
| 清单统计 | 订阅 · 已生成清单 | 待办清单 | 可选。每次生成非空清单时收到项数，不含正文 |

1. 在 Agent 输入区点 **清单**。手动输入三行 `苹果`、`苹果`、`梨 🍐`，或点 **读取当前草稿** 并确认。
2. 点 **生成清单**。只连了分行整理时，预览有三行。连接了逐行去重时，预览只剩两行。
3. 预览无误再点 **替换当前草稿** 并确认。草稿没有自动发出，仍可编辑。
4. 已连接统计插件时，到 **插件工作台 → 清单统计 → 查看统计** 核对次数。生成时就计数，是否替换或发送草稿不影响统计。

还可以回到待办清单的 **整理分行** 一项，直接改选 **逐行去重**。此后文字只经过一个整理插件。要停止合作，选 **断开连接** 再确认。

已有插件包可直接导入。自己构建时，按[示例依赖](plugin-development.md#从源码构建示例)准备 Rust 和 Go，再运行

```sh
python examples/plugins/build.py checklist-rust --test
python examples/plugins/build.py lines-rust --test
python examples/plugins/build.py unique-go --test
python examples/plugins/build.py tally-rust --test
```

四个包都在 `scratch/v2-p6/packages/`。只做两插件试用时，前两条就够了。

## 声明服务和事件

以下接口适用于 `runtime: "wasm32-wasip1"`、`api: "^2.5"`。表中的数组放进 `services`，权限放进 `permissions.required` 或 `permissions.optional`。选择对象由本机用户决定。调用方填能力标识，不能指定要运行的插件、账号、地址或操作编号。

| 数组 | 每一项的必填字段 | 可选字段 | 权限 |
| --- | --- | --- | --- |
| `provides` 提供服务 | `id`、`name`、完整 `version`、`op` | `parameters`、`returns` | `provide:<id>` |
| `requires` 调用服务 | `id`、`name`、`version` 范围 | 无 | `require:<id>` |
| `publishes` 发布事件 | `id`、`name`、完整 `version` | `parameters` | `publish:<id>` |
| `subscribes` 接收事件 | `id`、`name`、`version` 范围、`op` | 无 | `subscribe:<id>` |

- `id` 按[插件标识规则](plugin-api.md#清单示例)填写，在同一数组内唯一。`name` 是显示名。`op` 是本包内全局唯一的非零无符号 32 位整数。仅提供服务或订阅事件也能组成插件，无须手动操作。
- 服务或事件的 `version` 只描述这项能力。像 `1.2.0` 这样的完整版本号可以匹配 `^1`。宿主按标识、版本范围和实际授权判断是否可用。提供方换包，即使接口没变，也要用户重新选择。
- `parameters` 校验传入的业务参数，`returns` 校验服务返回的业务结果，沿用[工具的 JSON Schema 子集](plugin-api.md#声明工具)。省略时仍要收发 JSON 对象，不可传 `null`、顶层数组或重复键。文件单独传递，不在业务结构中放路径或附件字节。
- `requires` 或 `subscribes` 对应的权限列为必需时，未授权、未完成选择或依赖失效都会阻止这个插件的调用。可选项缺失时，其他能力仍可工作。声明 `requires` 且非空的插件首次收到的[多步输入](plugin-api.md#多步操作)还包含 `available`，例如 `["text.lines"]`。调用可选服务前先检查这个数组，`grants` 只能说明有授权。

### 调用服务

手动操作、模型的 `modelsOp` 和 `requestOp`、工具、服务和事件处理都能按授权发出 `call` 或 `emit`。模型流的 `eventOp` 只做事件转换。手动操作和模型入口不能直接发出 `progress` 或 `wait`，它们调用的服务和订阅者可以使用这两步。有进度显示的入口会收到下游进度。

[分行整理的清单](../examples/plugins/lines-rust/manifest.in.json)提供 `text.lines` 服务，另外可以选择调用 `text.unique`。下面只展示服务相关的声明，省略了参数和结果校验。

```json
{
  "permissions": {
    "required": ["provide:text.lines"],
    "optional": ["require:text.unique"]
  },
  "services": {
    "provides": [{"id":"text.lines","name":"整理分行","version":"1.0.0","op":2}],
    "requires": [{"id":"text.unique","name":"逐行去重","version":"^1"}]
  }
}
```

[待办清单](../examples/plugins/checklist-rust/manifest.in.json)在 `requires` 中声明 `{"id":"text.lines","name":"整理分行","version":"^1"}`，并要求 `require:text.lines` 权限。一次调用按下面的顺序交换数据。

| 步骤 | JSON 内容 |
| --- | --- |
| 待办清单输出 | `{"call":{"id":"text.lines","input":{"text":"  苹果  "},"resume":{"publish":true}}}` |
| Marcel 调用分行整理的 `op:2` | `{"input":{"id":"text.lines","arguments":{"text":"  苹果  "}},"settings":{},"accountId":null,"grants":["provide:text.lines"],"available":[]}` |
| 分行整理输出 | `{"result":{"text":"苹果"}}` |
| Marcel 继续调用待办清单原来的操作 | `{"response":{"id":"text.lines","result":{"text":"苹果"}},"resume":{"publish":true}}` |

服务方得到自己的 `settings`、`accountId`、`grants` 和可用依赖。换一种实现时，调用方的输入、输出约定不变。返回文本也要放进对象中，如 `{"result":{"text":"苹果"}}`。最外层的手动操作仍按原约定返回字符串，如 `{"result":"- [ ] 苹果"}`。

### 发布与订阅事件

插件可在完成一步操作时主动输出 `emit`。一个事件可以有多个接收方，每个订阅插件只为该标识选定一个来源。传给每个接收方的内容相同，应只放完成工作必需的数据。这些事件与 [Agent 自动处理事件](plugin-api.md#事件-hooks) 分开声明。

| 步骤 | JSON 内容 |
| --- | --- |
| 待办清单输出 | `{"emit":{"id":"text.checklist","input":{"count":2},"resume":{"markdown":"- [ ] 苹果\n- [ ] 梨 🍐"}}}` |
| 清单统计收到的 `input` 字段 | `{"id":"text.checklist","arguments":{"count":2}}` |
| 统计插件保存后输出 | `{"result":{}}` |
| 待办清单收到 | `{"emitted":{"id":"text.checklist","delivered":1},"resume":{"markdown":"- [ ] 苹果\n- [ ] 梨 🍐"}}` |

宿主按订阅插件标识升序逐个调用。订阅者的最终结果必须是空对象，不可附加文件。没有可用订阅者时 `delivered` 为 0，不会等以后安装再补发。中途出错会停止后续投递，先前已执行的写入或外部请求不会回滚。需要可靠去重时，发布方和接收方可在事件参数中约定业务标识。参考[发布方](../examples/plugins/checklist-rust/lib.rs)和[订阅方](../examples/plugins/tally-rust/lib.rs)。

### 传递文件

使用[文件操作](plugin-api.md#进度等待和文件)得到的 `id`，在 `call` 或 `emit` 中明确列出本次愿意交给对方的文件。例如 `{"call":{"id":"image.resize","input":{"width":480},"files":["本次图片标识"]}}`。没有文件时可省略 `files`。

| 方向 | 授权与数据 |
| --- | --- |
| 发给服务方或订阅者 | 发起方需 `files.read` 和 `files.share`，每个接收方需 `files.read`。`files.share` 为必需时，读取权限也必须为必需 |
| 接收方读取 | `input.files` 是文件描述数组，含 `id`、`name`、`mime`、`size`。宿主给每个接收方分配本次专用的标识，不转交选择器或本机路径 |
| 服务方返回 | 服务方需 `files.write`，调用方需 `files.read`。服务方可返回 `{"result":{"width":480,"files":["返回图片标识"]}}`，调用方得到 `response.result` 中的 `width` 和 `response.files` 中的文件描述 |

仅在原操作允许文件时，子调用才能使用文件。带 `requires` 或 `publishes` 的手动操作可在本次调用中处理工作文件，不能打开系统选择器或直接向对话交付附件。模型转换、记忆和 Agent 自动处理事件不接受文件。相同句柄不能在同一列表中重复使用。宿主共享临时文件，无需为每个接收方复制原始字节。最后向用户交付时，仍需由插件工具或图片生成服务按 `files.write` 的规则返回。

**`files.share` 控制文件句柄的转交。** 有读取权限的插件可以把已读到的文字放入普通服务参数或事件，接收方还可能用自己的权限联网或保存。授权前请检查整条路径。

想在本机试一次文件往返，可以用[换行检查和换行报告服务](../examples/plugins/README.md#检查脚本文件的换行)。手动试运行会检查样本文字。通过 Agent 工具手选文件时，服务读取文件开头，生成 `line-endings.txt`，再交给工具作为附件返回。

### 手机上的多层调用

手机同时最多使用两个 WASM 运行名额，桌面四个。待办清单调用分行整理，分行整理再调用逐行去重，如果两个上游都保留实例，就需要三个名额。让待办清单或分行整理在 `call` 中加入 `resume` 即可让出一个。`emit` 也支持这样做。

- 省略 `resume` 时，上游实例保留，回复送到同一个实例。没有足够名额时，调用会报错。
- `resume` 必须是对象，可以是 `{}`。宿主在执行下游操作前释放发起方实例，返回时重新加载同一修订，用原操作编号调用 `run`。原来的实例内存已经丢失。把继续所需的状态放入 `resume`，它会与 `response` 或 `emitted` 一起返回，不会交给下游插件。
- 每个插件都按自己的 `bufferBytes` 收发数据。要为结果、`resume` 和外层 JSON 一起预留空间。`resume` 只管这次调用，不能在应用关闭后恢复。

### 失败与取消

同一次操作的全部插件共享 32 步宿主操作预算。一次 `call` 占一步，一次 `emit` 按实际接收者数计，最少一步。下游自己发起的网络、存储等操作也占预算。跨插件步骤限时 5 分钟，操作自身更短的超时仍然有效。嵌套调用不能回到仍在这条调用链上的插件，即便该插件已通过 `resume` 释放实例。

切换提供方、停用、换包、重新授权或切换账号，都可能让进行中的调用中止。不要同时修改设置并依赖旧调用结果。出现错误时，先核对本机插件的协作选择，再检查下游插件自己的依赖是否就绪。不会自动改用另一个实现。已发出的外部请求、已计费用量和已完成的写入无法撤回，重试前请先核对。
