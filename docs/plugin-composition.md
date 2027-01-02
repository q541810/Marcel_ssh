# 插件协作

在电脑和手机上，同一个清单插件可以请另一个作者的插件整理文字，再把完成的项数告诉统计插件。每台设备都能自己选择由谁处理，作者只需支持自己愿意维护的平台。

想在某个对话里[编排历史和上下文](#编排历史和上下文)、[接管任务流程](#使用任务引擎)、[安排多角色子任务](#按优先级安排多个子任务)或[调整工具顺序](#选择工具和安排执行顺序)，请看[对话组合与控制事件](#对话组合与控制事件)。

- 插件自己需要查询时，可[调用本轮的其他工具](#调用本轮的其他工具)。要让多个插件依次处理同一次查询，可[按顺序处理工具调用](#按顺序处理工具调用)。
- 两个插件互相提供能力时，先[声明服务和事件](#声明服务和事件)，再在本机[检查依赖](#检查依赖)。只需查看对方最新保存的值时，可以[共享状态](#在插件之间共享状态)。
- 想让插件判断远程文件能否保存、为新对话选模型、指定文件列表的排序规则，或从插件调用原来的判断逻辑，请看[与内置服务协作](#与内置服务协作)。
- 需要多个插件分别回答同一个问题时，可以[定义带返回值的扩展点](#定义带返回值的扩展点)。要在一次服务调用前后修改数据，用 [`wrap`](#在服务调用前后处理数据)。

## 离线试用

先从[本机插件](plugin-development.md#先在设备上试一次)导入 **待办清单** 和 **分行整理**。只试手动输入文字并生成清单，安装这两个包、授予必需权限就够了。想试完整流程，导入时一并选好以下权限，暂时不用的服务可以稍后再连接。

- **待办清单**　勾选读取当前草稿、替换当前草稿、发布已生成清单事件。
- **分行整理**　勾选调用逐行去重。
- **逐行去重**　导入并授权。想试更换提供方，还需勾选提供整理分行并去重。
- **清单统计**　导入并勾选订阅已生成清单事件。

**重新保存权限会使涉及该插件的协作选择失效。** 启用中的同一包调整权限会保留账号、密钥和账号数据。停用、换包、回退或修复失效授权会移除原账号及其数据。如果导入时少选了一项，补授权后请重新核对相关连接。仅在协作面板切换提供方不需要重新授权。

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

## 检查依赖

从接口 2.8 起，在电脑和手机上打开 **本机插件 → 需要连接的插件 → 插件协作 → 检查依赖**。例如，待办清单需要分行整理，后者还能选择逐行去重。检查会列出本机可用的服务和事件来源，不运行插件，也不会替你授权。从 2.9 起，还能为扩展点的处理方检查发起方和结果收集方式。

1. 从列表上方开始核对。先列出提供方自己需要的连接，再列出使用它的插件。已有的有效选择会保留。只有从未选过的必需项，且恰好有一个已授权、版本匹配的候选，才会建议连接。
2. 有多个合适的提供方时，手动选一个。以前断开过、原选择失效或换过包的项目也要手动核对。缺少插件、权限或兼容版本时先补齐。必需服务互相依赖时，需改选其他实现来解开循环。可选项可保持未连接。
3. 所有必需项都能解决后，核对收发双方、账号和联网地址，点 **确认连接 N 项**。执行前会再次核对本次涉及的插件、权限和选择。检查后有变化时，这批连接都不会写入，点 **重新检查** 再决定。

一次确认会改动本机的协作选择，其他使用这些插件的对话组合也会受到影响。只想检查时可取消。组合中的成员范围仍然有效，连接成功后还要把需要的插件加入对应组合。

## 与内置服务协作

Marcel 也能调用和提供[普通服务](#声明服务和事件)。编辑器保存和新对话选模从接口 2.15 起可用，文件列表排序从 2.17 起可用。**两个方向分别授权、分别选择**。`native:marcel` 是 Marcel 的内置身份，不是可安装的插件，也不是调用时填写的服务标识。

| 服务 | Marcel 发给插件的数据 | 插件能决定什么 |
| --- | --- | --- |
| 编辑器保存 `marcel.editor.save` | 仅打开时和保存前的修改时间，不含文件名、路径或正文 | 继续检查、取消保存并保留修改，或要求确认。不能跳过已有的覆盖确认 |
| 新对话选模 `marcel.conversation.model` | 仅本次允许的候选顺序和每项是否支持图片，不含模型名、渠道、凭据或对话内容 | 从候选中选一项用于新建的主对话，可能影响费用，不修改全局偏好 |
| 文件列表排序 `marcel.files.order` | 仅 `showHidden`（是否显示隐藏项）和 `count`（过滤后的条目数），不含文件名、路径或逐项数据 | 返回排序规则 `keys`，可按是否为目录、名称、大小或修改时间组合排序。宿主执行排序，不交出文件列表 |

**让 Marcel 调用插件。** 插件在 `services.provides` 提供对应服务，版本须匹配 `^1`，并获准 `provide:<id>`。在 **设置 → 工具与扩展 → 本机插件 → Marcel · 插件协作** 选择提供方，核对自动调用的数据范围、插件可用的账号和网络等权限，点 **确认选择**。有候选或已有选择时才显示对应项。默认用内置服务，仅安装或授权不会切换。

- 提示缺少必需项时，到所选插件的 **插件协作** 中[检查依赖](#检查依赖)，补齐后不用重选。若插件已停用、卸载或原选择失效，调用会报错，不会自动改用内置服务或另一插件。重新安装同名包也要重新选择。
- 要撤销，选 **恢复内置服务**，再点 **确认恢复内置**。即使已卸载最后一个插件，也能在这里清除失效选择。此后这项服务不再向原插件发送数据。

**让插件调用原实现。** 在 `services.requires` 声明同名服务，版本范围须包含 `1.0.0`，并获准 `require:<id>`。在该插件的 **插件协作** 里选择 **Marcel 内置实现**，点 **确认选择**。这是一项普通依赖，也可通过 **检查依赖** 核对并连接。检查不会替 Marcel 选择插件，断开这条连接也不会恢复 Marcel 的选择。

例如，保存检查插件可以先用 `call` 或 `service.capability` 询问原判断，再决定是否取消保存。即使 Marcel 已选中这个插件，反向调用也只在本机根据传入参数做判断，不会转回插件、实际写文件或创建对话。也可把已连接的原实现用作 [`wrap` 的原服务](#在服务调用前后处理数据)。两个方向都不传文件或共享状态，插件仍可按自己的授权保存或转发收到的数据。依赖编辑器保存或新对话选模时建议写 `"api":"^2.15"`，依赖文件列表排序时写 `"api":"^2.17"`。

例如，已获准 `require:marcel.files.order` 并连接「Marcel 内置实现」的排序插件，可以在同名服务中用 `{"call":{"id":"marcel.files.order","input":{"showHidden":false,"count":12}}}` 询问原实现。`response.result` 是 `{"keys":[{"field":"directory","descending":true},{"field":"name","descending":false}]}`，即目录在前、同类按名称升序。调用只拿到规则，不会读取目录。详见[清单、参数和调用示例](plugin-api.md#接管内置服务和调用原实现)。

## 对话组合与控制事件

例如，你希望某个插件只为巡检对话整理历史，另一段对话仍按原样发送。在 **设置 → 工具与扩展 → 本机插件 → 管理** 授予它 **整理历史正文**，再从巡检对话的 **模式菜单 → 插件组合** 把它加入组合、保存并选用。需要它调用别的插件时，先在 **插件协作** 中连接，再把所需成员一起加入组合。[电脑和手机分别设置](plugin-development.md#给不同对话选择插件组合)，同步对话不会替另一台设备授权。

| 在哪里选择 | 影响范围 |
| --- | --- |
| 对话的插件组合 | 组合成员中已授权的工具、自动处理事件和协作依赖。长期记忆、联网搜索、网页获取、图片生成、对话标题、历史压缩、模型路由和[内置查询工具](plugin-api.md#替换内置查询工具)各自选择提供方 |
| 本机插件的服务提供方 | **跟随全局** 的对话沿用本机选择。历史搜索、文件预览、文件编辑、文件传输、完成通知、任务排序始终按本机设置，切换对话组合不改变这些选择 |
| [Marcel · 插件协作](#与内置服务协作) | 编辑器保存判断、新对话选模和文件列表排序始终按本机选择，独立于文件编辑服务和请求时的模型路由。插件连接内置原实现时，不需要把 Marcel 或 Marcel 选中的插件加入组合；若连接的是另一个插件，仍须将它加入组合 |

老组合没有设置的对话标题、历史压缩、模型路由和内置查询工具继续用内置处理。组合里选定的初始模型和模型路由可以同时使用。前者在选用组合时切换一次，后者可在实际请求时提议换模型，需确认目标。各服务收发的内容见[可替换的宿主服务](plugin-api.md#可替换的宿主服务)。

插件可以[动态注册工具和协作服务](plugin-api.md#动态注册与发现)。应用新目录后，请重新核对相关的服务、协作连接和组合。控制事件仍须随安装包声明。Agent 可用 `plugin_capabilities` 的 `active` 视图核对本任务可见的插件工具、工具提供方和事件。

### 解决服务冲突

- **同一服务有多个插件**　安装页面会提示同类提供方。授权不会接管服务，也不会自动挑选第一个。每项服务或工具只有一个当前实现。可在组合列表核对实际选择，失效时手动重选或[恢复内置](plugin-development.md#让插件接手内置工具)。
- **插件需要其他插件**　先在本机检查依赖。已连接但组合里缺少成员时，可按提示加入指定的提供方。保存和启动时仍按实际修订、授权和依赖重新检查。
- **多个插件想处理同一步**　组合编辑页显示共同处理的事件和处理顺序。只有一个任务引擎可以接管流程。其他流程事件可放弃本次决定，如果同一步有多个决定，任务会停止。[调整工具调用](#调整工具调用和补充结果)只接受一项修改。要让多个插件接力调整同一个查询，请使用[按顺序处理工具调用](#按顺序处理工具调用)。

### 调整处理顺序

在 **模式菜单 → 插件组合** 新建或编辑组合。勾选多个插件后，点插件旁的上、下箭头调整顺序，再点 **保存组合**。同一个 Agent 事件的处理者按组合中的顺序执行。例如，先整理措辞、再翻译，后一个回复处理插件会拿到前一个处理后的文字。插件之间自行[发布与订阅事件](#发布与订阅事件)的顺序不受影响。

只调整顺序时，正在执行的任务和本次任务中的插话沿用启动时的顺序，新任务才采用新顺序。已有服务选择保持不变。旧组合在首次调整前、**跟随全局** 的对话都沿用插件 ID 升序。排序不会改变不同事件的触发阶段，多个流程决定冲突时仍会停止。异步通知可能先发后到。

### 何时触发

在 `services.hooks` 为每项分配独立操作编号，例如 `{"event":"historyText","op":8}`，并在 `permissions.required` 或 `permissions.optional` 声明对应权限 `hook:historyText`。**每项控制事件单独授权，且只在明确选用该插件的组合里运行。** 仅安装、授权或跟随全局不会触发它们。使用下列能力时，按需要的最高版本填写 `api`。

| 接口下限 | 新增的组合控制事件 |
| --- | --- |
| `^2.6` | `agentMode`、`agentContext`、`workflow` |
| `^2.7` | `promptSections`、`historyText`、`requestTransform`、`replyTransform`、`toolPlan`、`toolResult`、`agentDriver` |
| `^2.8` | `modelRequest`、`replyStream`、`toolPolicy`、`toolOutput`、`agentTeam` |
| `^2.9` | `historyView`、`contextAssembly`、`agentEngine`、`toolRegistry` |
| `^2.11` | `toolChain` |

`userMessage`、`beforeModel`、`beforeTool`、`afterTool`、`taskFinished` 和 `conversationEnd` 沿用原有的[事件授权](plugin-api.md#事件-hooks)。跟随全局的对话也能触发它们。定时自动化和插件长任务另由本机管理。

事件使用[多步协议](plugin-api.md#多步操作)。下文列的是 `input` 和 `result` 内部的字段，输入还含同名的 `event`。除必须明确决定的 [`agentEngine`](#使用任务引擎) 外，无需干预时返回 `{"result":{}}`。可选字段不用就省略，别填 `null`。

1. 主任务先用 `userMessage` 检查用户消息或插话，通过的正文才进入历史。后台作业通知本身和子任务不触发这些事件。
2. 每轮先用 `agentMode` 收窄工具范围，再由 `toolRegistry` 选择和排列工具。决定下一步时，`workflow`、`agentDriver`、`agentEngine` 和 `agentTeam` 中最多一项能提出动作。直接给出结论、申请工具或委派子任务时，跳过本步的主模型请求和正文处理。
3. 需要请求模型时，依次处理 `promptSections`、`agentContext`、`historyText`、`historyView`、`requestTransform`、`beforeModel` 和 `contextAssembly`。宿主再加入任务引擎的本次参考资料、补齐计划，由 `modelRequest` 检查本次请求。
4. `replyStream` 分段处理公开回复，成功后才由 `replyTransform` 处理完整正文。任务引擎可在模型给出完整文字答复、通过宿主收尾检查后申请继续。
5. 模型一次提议多项工具调用时，`toolRegistry` 可安排执行先后。`toolPlan` 可提出单项修改，`toolChain` 再按顺序处理指定查询的参数。宿主复核并完成审批后，`beforeTool` 仍可叫停。支持的只读查询可用 `toolPolicy` 设置超时和重试。
6. 执行后，`toolOutput` 和 `toolChain` 可依次加工指定结果，`toolResult` 可补充说明，`afterTool` 只观察成败。

任务使用开始时的插件、权限和协作选择。中途改组合不会让另一份插件接手旧请求。停用、换包、切换账号或撤权可能使等待中的请求和审批失效。请求或回复处理失败、流程决定无效时会停止，不能自动改投其他插件。遇到提示时，先核对当前设备的组合和授权，再决定是否重试。已发生的计费和写入不会撤销。

### 调整提示词和正文

| 事件和授权名称 | 插件收到的内容 | 可返回的决定 |
| --- | --- | --- |
| `promptSections` 组装提示词 | `sections` 数组，每项含 `id` 和带标题的 `text`。只开放内置的语言 `language` 和风格 `style` 两段 | `{"sections":[{"id":"style","text":"先列出检查结果"},{"id":"language"}]}` 按给定顺序排列，省略单项的 `text` 保留该段，没列的段落移除 |
| `historyText` 整理历史正文 | `contextWindow` 和旧轮次 `turns`。每轮含 `index` 和 `messages` 数组，每条含 `role`（`user` 或 `assistant`）及 `text` | `keep` 指定仍需保留的轮次编号，`summary` 概括此次移除的轮次，`context` 可附参考资料 |
| `requestTransform` 改写模型输入 | `text` 为本次用户或最近插话的正文。若正文已经归档，本步跳过 | `{"text":"本次发给模型的文字","context":"本次参考资料"}`，两项均可省略。只改当前请求的副本，保留原消息、附件和技能 |
| `replyTransform` 改写模型回复 | `text` 为模型成功返回的可见正文。纯工具调用、空正文、流程插件直接给出的结论均跳过 | `{"text":"最终给用户看的文字"}`，影响显示和历史。不能改变工具调用、用量或推理内容 |

**历史权限有区别。** [上下文与历史压缩](plugin-api.md#对话控制)的 `agentContext` 只看轮次编号、消息数量和长度估算。`historyText` 和 [`historyView`](#编排历史和上下文) 分别授权，都能读到仍保留、已完成且来源可核对的旧轮次正文。助手发起工具调用的消息、工具输出、内部推理、附件和宿主通知不进入这份正文。插件输入空间不足时只交出装得下的最近完整轮，并带 `truncated: true`。轮次编号可能不连续，请直接使用收到的 `index`。

例如，收到编号为 1 和 4 的两轮时，`{"result":{"keep":[4],"summary":"已确认维护时间"}}` 只在本次请求中省略编号为 1 的轮次。未展示的轮次不受这次筛选影响。`keep` 省略时全部保留，空数组移除本次展示的全部轮次。没有实际移除时不能返回 `summary`。后续插件不能恢复已移除的轮次或提示词段，也不能重复选择同一项。旧记录不会被这些操作写回或删除。要更改长期保存的压缩结果，请看[历史压缩服务](plugin-api.md#可替换的宿主服务)。

输入和回复的改写按顺序传给下一位同类处理者。`beforeModel` 仍看到用户实际提交并接纳的正文。启用 `replyTransform` 后，正文会等这一轮模型返回并处理成功后再显示。启用回复或工具改写时，工具卡先显示占位，等工具结果返回后再显示实际参数。

已识别的敏感正文在 `requestTransform` 和 `replyTransform` 里显示为 `[已隐藏]`，修改占位文字不能覆盖原文。普通文字中手打的密码未必能识别。插件还可能通过已授权的网络、存储或协作服务转发、保存它读到的内容。

### 编排历史和上下文

如果要按旧对话的内容挑出关键轮次，使用 `historyView`（编排历史轮次）。如果只想按长度取舍内容，或调整摘要和参考资料的位置，单独授权 `contextAssembly`（组装模型上下文）即可。两者都只影响发给模型的这一次请求，原始历史、工具调用与结果的配对、后续历史压缩仍由宿主管理。

**按正文选取旧轮次。** `historyView` 收到 `contextWindow` 和 `turns`，每项包含 `index`、`group` 和 `messages`。每条消息提供 `role` 和 `text`，可读范围、容量提示与 `historyText` 相同。连续可调整的轮次属于同一组。假设收到同组的 1、3、4 号轮次，以下决定让模型先看到第 4 号轮次，再看到第 1 号的临时摘要，省略第 3 号。

```json
{"result":{"turns":[{"index":4},{"index":1,"summary":"维护时间定在周五晚间。"}]}}
```

- 省略 `turns` 保持现状。`turns: []` 移除本次展示的全部轮次，没交给插件的内容不受影响。只能在同组内重排，各组的先后顺序不变。每个编号最多出现一次。
- `summary` 必须是非空文字。宿主用带插件署名的摘要替换整轮。下一位 `historyView` 处理者只收到剩余原文，按新的顺序排列，保留原来的轮次编号，不能读到上一位写的摘要或恢复被移除的轮次。

**按结构组装请求。** `contextAssembly` 收到 `contextWindow` 和 `blocks`。每块带 `index`、`kind` 和估算的 `tokens`，只有旧轮次还带 `group`。这项权限不提供正文。每次调用都从 0 重新给当前各块编号，请勿复用历史轮次编号或前一次的块编号。

| `kind` | 可做的调整 |
| --- | --- |
| `fixed` 固定内容、`task` 当前任务 | 必须全部按原顺序保留。首块是固定内容时，仍须排在最前。当前输入、插话和未完成调用不会被拆开 |
| `turn` 完整旧轮 | 可以省略或在同组内重排，不能跨越固定内容或当前任务 |
| `summary` 临时摘要、`reference` 参考资料 | 可以移动或省略，包括此前 `beforeModel` 新增的资料 |

例如，本次依次有固定内容 0、旧轮次 1、旧轮次 2、当前任务 3 和参考资料 4。以下决定省略第 1 块，把参考资料 4 移到任务前，并插入一条说明。

```json
{"result":{"blocks":[{"index":0},{"index":2},{"index":4},{"text":"金额均以元为单位。"},{"index":3}]}}
```

省略 `blocks` 保持现状。每个编号最多使用一次，插入的 `text` 必须为非空文字，宿主会标明插件来源。不能确定旧轮次边界时，宿主会保留相应内容，插件不能强行拆分。越界、重复或移除受保护的内容会停止本次请求。任务引擎和 `modelRequest` 后加的资料不在这一批块中。

**容量不足时**，`historyView` 可以只提供部分完整轮次，`contextAssembly` 则必须装下完整块列表，否则停止请求。请给 `bufferBytes` 留出空间。宿主会单独给每段新增的文字标注来源，若提示分段过多，请合并相邻的补充说明。

### 控制模型请求和分段回复

**`modelRequest`（控制模型请求）** 在主模型请求发出前检查一次。它收到 `contextWindow`、消息数 `messages`、工具数 `tools`、估算用量 `estimatedTokens`、当前重试上限 `maxRetries` 和是否允许超时重试 `retryOnTimeout`。这个事件不提供正文、工具定义、系统提示、模型名或渠道地址。

- 返回 `{"result":{"maxRetries":0,"retryOnTimeout":false}}` 可关闭本次请求的重试。也能加非空 `context` 作为参考资料。下一个处理者收到更新后的统计和上限。不能增加重试次数或重新打开已关闭的超时重试。
- 返回 `{"result":{"deny":"输入过长，请先整理历史"}}` 可阻止请求，`deny` 必须单独使用。决定只影响当前请求，重试时不会重复附加参考资料，用户已经提交的消息仍保留。

**`replyStream`（分段处理模型回复）** 适合边生成边处理公开文字。一次 `input` 如 `{"event":"replyStream","text":"检查完成。","index":0,"attempt":1,"done":false}`。宿主移除内部推理，再合并零碎文字。片段不保证按句或按单个词划分，工具参数、附件和用量均不在其中。

- `attempt` 从 1 开始，重试后重新从 `index: 0` 计数。首次出现正文前的空白保留到正文一起处理。最后一次 `done: true` 的 `text` 可能为空。每次尝试中，已加工正文比对应原文累计最多增加 1 MiB，超过时停止交付。没有公开正文的纯工具回复不保证触发此事件。
- 返回 `{"result":{"text":"已检查。"}}` 替换当前片段，返回 `{"result":{}}` 保留原片段。识别出敏感内容时，当前及后续片段用 `[已隐藏]` 代替，插件的改写不生效。
- 只启用分段处理时，用户陆续看到处理过的回复。若同时启用 `replyTransform`，先拼好分段结果，再处理整篇，一并显示。最终正文写入历史。加工失败、授权失效或整篇可见文字被删空时停止任务，避免自动重发已计费请求。

### 决定下一步

`agentDriver`（决定下一步）收到 `phase: "round"`、`mode`、从 1 开始的 `round`、`maxRounds`、`canDelegate`、`canCallTool`、`tools` 和 `previousTools`。`tools` 是当前模式下可直接申请的工具名，已经排除子任务入口。上批工具只提供 `tool`、`success`、`blocked`、`timedOut`，不提供原始参数、结果、推理或任务句柄。

| 返回的 `result` | 会发生什么 |
| --- | --- |
| `{}` | 本插件不作决定。没有其他决定时正常请求模型 |
| `{"model":true}` | 明确选择由模型处理。模型路由仍按所选服务执行 |
| `{"tool":{"name":"job_list","arguments":{"status":"running"}}}` | 仅当 `canCallTool` 为真且名称在 `tools` 中时，申请调用一个工具。`arguments` 须为对象 |
| `{"subtask":{"description":"核对目录","prompt":"列出当前目录","mode":"plan","role":{"name":"目录检查员","instructions":"只汇总目录结构","tools":["list_directory"]}}}` | 仅当 `canDelegate` 为真时，申请在当前会话的机器上派发子任务。可省略整个 `role` |
| `{"pause":"请先核对本轮结果"}` | 显示原因，批准后继续请求模型 |
| `{"finish":"本轮检查已完成"}` | 在回复中标明插件来源，本步不请求主模型。插话、未完成计划等收尾检查仍有效 |

一次只能选一个动作。**同一步的 `workflow`、`agentDriver`、`agentTeam` 和 `agentEngine` 合计最多有一个非空决定。** 待执行的团队任务也算一个决定。即使出自同一个插件，冲突也会停止，两个动作都不执行。前面三项可用 `{}` 表示不作决定，任务引擎必须明确选择。模型重试仍由 [`workflow` 的重试事件](plugin-api.md#对话控制)处理。

首轮和完整工具轮之后可以提出决定。模型答复后，只有[任务引擎](#使用任务引擎)能申请继续。遇到用户插话、截断恢复或宿主要求继续收尾时，通常先交给模型；[独立任务引擎](#使用任务引擎)不转交模型。最后一轮或上批有工具被拦截时，不开放新的工具和委派申请。**暂停后恢复、调用工具、派发子任务都需逐次确认，Auto 也一样。** 拒绝这次流程申请会停止本轮。批准后照常检查工具、命令风险和审批规则，仍可能被拒绝或需要再次确认。子任务会使用模型，已进行的历史压缩也可能产生费用。

子任务默认 `mode: "plan"`，也可用 `"agent"`。Plan 父任务只能派发 Plan 子任务。若保留了命令工具，Plan 子任务仍可按设置运行命令。临时角色必须写明 `name`、`instructions` 和不重复的 `tools`。工具只能选自收到的名称，实际可用范围还受父任务、本机和子任务模式限制。空数组仅保留交回结果的能力。角色说明随子任务指令发送，续派时保留角色及工具上限。旧版客户端不认识这种受限角色，无法续派。子任务不会再次触发流程插件。

### 使用任务引擎

`agentEngine`（接管任务流程）能在同一任务内记录进度。常规引擎可以先让模型核算总价，答复后再询问用户是否复核。从接口 2.16 起，也能用独立引擎直接查询作业并给出结论，无需配置 Marcel 的模型。

**一个组合只能启用一个任务引擎。** 在 `services.hooks` 声明 `agentEngine`，取得 `hook:agentEngine` 授权，再把插件加入当前对话明确选用的组合。仅安装、授权或「跟随全局」不生效。引擎只接管交互主任务，不接管子任务或后台唤醒。

**选择下一步。** `phase: "round"` 沿用 [`agentDriver` 的输入](#决定下一步)。`previousTools` 每项多一个 `handedBack`，表示子任务是否交回。另有 `from` 和 `state`。`from` 初始为 `"start"`，收到工具状态后为 `"tools"`，答复后获准继续则为 `"reply"`。

```json
{"result":{"next":{"model":true},"state":{"step":"estimate"},"context":"请先核算各项费用的合计。"}}
```

- `next` 必填。常规引擎从上表的 `model`、`tool`、`subtask`、`pause`、`finish` 中选择一个动作，独立引擎只能选 `tool` 或 `finish`，都沿用对应条件和审批。只有 `next` 为 `{"model":true}` 时可在同级添加非空 `context`，作为本次请求带插件署名的参考资料。
- `state` 初始为 `{}`。省略时沿用原值，传入新对象会整体替换。它只在本次任务的引擎回调之间传递，不随请求发给模型，也不会在重开对话后恢复。

**模型答复后。** 常规引擎选择请求模型或暂停获准后，模型给出完整文字答复并通过宿主收尾检查，才会回调 `phase: "reply"`。输入包含 `mode`、`round`、`maxRounds`、`state`、可见答复字数 `characters` 和是否还有轮数 `canContinue`。

**根据正文判断。** 只授予 `hook:agentEngine` 时不传正文。例如，只需在用户要求复核时启动的流程可以单独申请 `engine.userText`。要根据答复中的“还需确认”决定是否询问用户继续，可单独申请 `engine.replyText`。两项权限分别声明、授权，均要求同一插件修订已获 `hook:agentEngine`。

| 额外授权 | 触发时机 | 引擎收到的字段 |
| --- | --- | --- |
| `engine.userText` | `round` | `userText` 为当前任务最近一次已接收的用户正文。若发送前已改写，收到改写后的版本。插话生效后只取新输入。 |
| `engine.replyText` | `reply` | `replyText` 为主模型本次交付的最终可见文字，已去除推理标签。 |

未授权或正文为空时省略对应字段。即使两项都授权，也不会把工具原始参数或结果、子任务原文、历史、附件、技能、推理或宿主补问作为正文交给引擎。请按收到的字段判断，别把缺失的内容当成用户已确认。

宿主先检查全文。遇到可识别的凭据、私有地址或无法可靠拆分的旧附件等内容时，整个字段替换为 `[已隐藏]`。这不能识别自由文本中的所有秘密。超过插件缓冲区时，按 JSON 编码后剩余字节数保留完整字符组成的前缀，并在本次 `input` 额外标明 `truncated: true`。此时 `characters` 仍是完整可见答复的字数。遇到隐藏或截断的正文，请避免依据片段自动下结论。

| 目的 | 完整回包示例 |
| --- | --- |
| 结束任务。最后一轮只能这样返回 | `{"result":{"complete":true}}` |
| `canContinue: true` 时申请继续，说明原因，可更新状态 | `{"result":{"continue":"是否再按单价和数量分别复核？","state":{"step":"verify"}}}` |
| 获准继续后的下一次 `round`，此时 `from` 为 `"reply"` | `{"result":{"next":{"model":true},"context":"按单价和数量逐项复核，列出差异。"}}` |

每次继续都要用户确认，即使处于 Auto 模式。继续会占用下一轮，也可能再次计费。该轮仅任务引擎能提出流程动作，若要调用工具或派发子任务，仍须另行确认。获准后的新答复单独显示。模型仍在生成时撤销引擎的正文权限，宿主会停止当前请求，旧引擎不会收到最终回复。若答复已保存，拒绝继续、取消或撤权都会保留它。

常规引擎遇到用户插话时清空状态，先交给模型处理。请求超长时，宿主压缩历史后重试同一步，仍带上本步的 `context`，不会把它写入摘要。压缩重试、截断恢复、补问和宿主要求的收尾不会重复触发 `round`。流程插件直接 `finish`、以建议卡片收尾、子任务和后台唤醒都不触发 `reply`。

#### 独立运行和读取工具结果

下面的清单片段同时开启两项 **2.16** 能力。只想独立运行时，去掉 `engineTools` 和 `engine.toolResults`；常规引擎只想读取公开结果时，省略 `independentEngine`。

```json
{
  "api": "^2.16",
  "permissions": {"required": ["hook:agentEngine", "engine.toolResults"], "optional": []},
  "services": {
    "hooks": [{"event": "agentEngine", "op": 1}],
    "independentEngine": true,
    "engineTools": ["job_list"]
  }
}
```

**独立运行。** `round` 输入带 `independent: true`、`canDelegate: false`。有工具可用时，先检查 `canCallTool` 和 `tools`，例如返回 `{"result":{"next":{"tool":{"name":"job_list","arguments":{}}}}}`。即使在 Auto 下也要用户逐次确认，宿主仍检查工具权限和风险。若命令必须通过模型审批，独立任务会拦截它，不会绕过审批。不能再调用工具时只能 `finish`，例如 `{"result":{"next":{"finish":"没有正在运行的作业"}}}`。

用户插话会清空状态和上次工具结果，由独立引擎根据新输入重新决定；要看正文仍须 `engine.userText`。没有 `reply` 阶段。漏填动作、要求 `model`、`pause` 或 `subtask`，或流程无法继续时，任务停止，不回退到模型。独立引擎给出结论后，不会因未完成的计划或作业结算再要求模型补答。后台作业通知保留，不自动唤醒宿主模型。**本次主流程不用宿主模型，不等于关闭全局记忆等后台功能。** 插件仍可按自己的授权联网，所用服务也可能收费。

**只读自己申请的公开结果。** 在 `services.engineTools` 逐个列出不重复的名称，不用通配符；同一修订须另获 `engine.toolResults`。这不增加 `tools`，也不授予读取任意工具原文的权限。只有引擎自己申请、用户确认并成功执行的那一次调用，才可能在紧接着的 `round` 收到一项 `input.toolResults`，例如：

```json
{"from":"tools","toolResults":[{"tool":"job_list","text":"{\"count\":2,\"statuses\":{\"running\":2}}","truncated":false}]}
```

- 范围与[加工指定工具的输出](#加工指定工具的输出)中的公开字段相同：内置 `job_list` 的计数、内置 `web_search` 的标题和摘要、内置 `http_get` 的标题和状态，或同组合自定义工具主动提供的 `publicText`。自定义工具可填注册名或 `plugin:demo.stats:count`，提供方须声明 `services.shareOutput: true` 并获 `output.share`。实际调用和返回的 `tool` 使用注册名。
- 未授权、没点名、被拦截、超时、失败或没有可分享内容时，省略 `toolResults`，仍可按 `previousTools` 判断状态。结果不重放，不含命令输出、文件正文或其他插件的批注。每项的 `truncated` 与用户正文的截断标记独立，截断后不要把 `text` 当完整 JSON 解析。
- 拒绝流程申请会停止任务。等待确认时撤销引擎授权，或回传时引擎、来源工具的修订或分享授权失效，宿主会停止任务，不把结果交给旧引擎。已执行的操作不会撤销。

### 按优先级安排多个子任务

`agentTeam`（编排多角色子任务）可一次提出一组任务。`input` 与 `agentDriver` 的轮次信息相同，去掉 `canCallTool`，增加 `remaining`，表示为主模型留出汇总机会后，还能安排几项。`canDelegate` 为假或 `remaining` 为 0 时，只能返回空决定。

例如，`remaining` 至少为 2 时，可以让两位助手分别核算金额和检查日期。这里的 `tools` 留空数组，只让它们根据给定信息回答。

```json
{
  "result": {
    "team": {
      "roles": [
        {"name":"核算","instructions":"按给出的单价和数量复算总价","tools":[]},
        {"name":"校对","instructions":"仅核对给出的日期是否一致","tools":[]}
      ],
      "tasks": [
        {"role":"核算","description":"核算总价","prompt":"单价 15 元，三件合计 45 元，对吗？","priority":10},
        {"role":"校对","description":"核对截止日","prompt":"标题写 7 月 1 日截止，正文写 7 月 2 日截止，请指出差异。"}
      ],
      "stopOn":"failure"
    }
  }
}
```

- `roles` 沿用上面的角色规则，名称不能重复或带首尾空白。`tasks` 至少一项，最多 `remaining` 项。每项用 `role` 精确引用角色，必填 `description` 和 `prompt`，可选 `mode`，默认 `plan`。宿主先检查整份计划，有一项无效就不会启动任何一项。
- `priority` 是有符号 32 位整数，默认 0。数值大的先执行，同优先级按列出顺序。每轮只派一项，重新核对权限和可用工具。**即使在 Auto 下，每项也要单独确认，并可能产生模型费用。**
- `stopOn` 默认 `"failure"`，遇到失败就结束队列。`"success"` 表示一项成功就结束，`"never"` 表示普通成败不影响后续派发。遇到用户插话、子任务交回、超时或被拦截，剩余安排都会丢弃，先交给主模型处理。
- 队列只属于本次任务。拒绝确认、决定冲突或授权失效时停止。重开对话不会续跑剩余项，重新发起前先核对已经完成的子任务。

### 选择工具和安排执行顺序

`toolRegistry`（编排可用工具）能让某个组合只开放查询工具，也能让模型提出的多项调用分批执行。它有两个阶段，都提供 `mode` 和从 1 开始的 `round`。返回 `{"result":{}}` 保持现状。多个处理者按组合顺序执行，后一位看到前一位的工具列表或批次。

**`phase: "register"`** 在每轮 `agentMode` 之后、决定下一步之前执行。`tools` 是当轮可用工具的名称数组。例如，列表中有 `job_list` 和 `plugin_capabilities` 时，以下决定只保留这两项，按给出的顺序交给模型。

```json
{"result":{"tools":["plugin_capabilities","job_list"]}}
```

空数组关闭普通工具。不能引入新名称、重复选择或恢复先前移除的工具。缩小后的范围也约束子任务，保留必要的交回能力。只调整顺序不会改变子任务角色原有的工具范围。

**`phase: "schedule"`** 在模型一次提出多项调用后、`toolPlan` 改写前执行。`calls` 的每项含从 0 开始的原始 `index` 和已开放的工具名 `tool`。未开放或未知的名称显示为 `null`。这里不交出参数、调用标识或工具结果。`batches` 初始为按原顺序排列的一批。例如，收到 `[[0,1,2]]` 时，可让第 2 号调用先单独执行，再安排第 0、1 号。

```json
{"result":{"batches":[[2],[0,1]]}}
```

每个编号必须恰好出现一次，不能有空批次。批次无效时整组都不执行。宿主按批推进，只有最终工具支持安全并发时才会并发执行相邻项。排入同一批不保证同时运行。调整顺序不会放宽命令风险判断、审批和取消规则，历史里的结果仍与原始调用一一对应。

### 调整工具调用和补充结果

`toolPlan`（调整工具调用）处理模型刚提出的调用。原调用先检查工具、参数、权限和直接拒绝规则。流程插件已经单独确认的调用不会再交给它改写。每个处理者收到同一份 `tool`、`arguments` 和 `pluginTools`。后者列出本轮可选的自定义插件工具注册名。换工具时请直接使用数组中的完整名称。

- 返回 `{"arguments":{"status":"running"}}` 替换原工具的完整参数。要换工具，另加 `tool`，只能用原名或 `pluginTools` 中的名称。不能只给工具名或只给字段差异。
- 参数中有受保护的内容时会遮蔽，不能改写这次调用。新派发的子任务只能用 `prompt`、`description`、`mode`。续派、指定机器、模型或推理强度的子任务不接受改写。
- 两个处理者都提出实质改动、改写不合法或插件检查失败时，本次调用不执行。宿主按最终工具和参数重新检查，**有实质改动时，即便 Auto 也要人工确认**。批准前核对插件来源、执行目标和参数。`beforeTool` 检查最终调用，仍可拒绝。历史中保留模型原提议，执行结果通过同一个调用标识关联实际工具、参数和改写来源。

`toolResult`（处理工具结果）只在工具实际执行后收到 `tool`、`success`、`blocked`、`timedOut`。它可以返回 `{"append":"如需复查，请核对任务状态"}`。宿主按插件 ID 署名追加说明，不把原始输出交给插件。补充失败时保留已执行的结果和真实状态，丢弃本次补充，不会因此重跑工具。

### 按顺序处理工具调用

例如，让第一个插件只查运行中的作业，第二个插件再把数量整理成一句话。从接口 2.11 起，两者都可以使用 `toolChain`。在清单中列出要处理的查询，获得 **按顺序处理查询工具** 授权，再加入对话选用的组合。

```json
{
  "api": "^2.11",
  "permissions": {"required":["hook:toolChain"],"optional":[]},
  "services": {
    "hooks": [{"event":"toolChain","op":10}],
    "chainTools": ["job_list"]
  }
}
```

`chainTools` 逐项列出内置的 `search_files`、`web_search`、`http_get` 或 `job_list`，不能重复。插件接手的查询不参与。两个阶段都按[组合顺序](#调整处理顺序)执行，后一位拿到前一位的结果。不改动时返回 `{"result":{}}`。

| 阶段 | 收到的 `input` 示例 | 返回示例 |
| --- | --- | --- |
| 执行前 | `{"event":"toolChain","phase":"before","tool":"job_list","arguments":{}}` | `{"result":{"arguments":{"status":"running"}}}` |
| 执行成功后 | `{"event":"toolChain","phase":"after","tool":"job_list","text":"{\"count\":2,\"statuses\":{\"running\":2}}"}` | `{"result":{"text":"两项作业正在运行"}}` |

- 执行前，`toolPlan` 仍只允许一项实质修改。`toolChain` 接着处理同一个查询。可替换完整公开参数或返回 `{"result":{"deny":"请先选择查询范围"}}` 拒绝，不能换工具。宿主逐次校验，处理失败或被拒绝时不执行。最终参数与原提议不同，即使在 Auto 下也要确认。已经确认的流程插件调用跳过执行前的改写。
- 执行后，`toolOutput` 先处理[可分享的结果](#加工指定工具的输出)，再交给 `toolChain`。即使是流程插件提出的查询，成功后也能处理。改写只影响本次任务发给模型的文字，原始记录保留。处理失败时沿用原结果，工具不会重跑。
- `search_files` 分享查询条件和结果要分别确认。执行前拒绝会阻止查询，执行后拒绝则保留原结果。改动参数的确认另算。其他查询同样只处理公开参数，请勿在搜索词或网址中放入凭据、私网地址或文件路径。

**如何筛选文件搜索结果？** 执行前，可使用 `pattern`、`regex` 和 `max_matches`。目标主机和目录由宿主保留，不能在返回值中添加 `host` 或 `directory`。执行后，`text` 中是这样的 JSON 文本。

```json
{"matches":2,"rows":[
  {"index":0,"file":0,"line":12,"extension":"rs"},
  {"index":1,"file":0,"line":30,"extension":"rs"}
]}
```

`matches` 是原始匹配总数，`index` 和匿名文件编号 `file` 从 0 开始，`line` 是文件中的行号。无法识别的扩展名记为空字符串。要把第二条移到第一条前面，返回 `{"result":{"text":"{\"order\":[1,0]}"}}`。只列出想保留的编号，不可重复。下一位只能继续处理剩下的条目，最后由宿主把对应原行交给本轮模型。若中途改成普通文字，后续只能继续改文字。处理者始终看不到原行内容。

### 调整工具超时与重试

`toolPolicy`（调整工具超时与重试）只作用于通过审批的本机只读查询 `job_list` 和 `plugin_capabilities`。例如，收到 `{"event":"toolPolicy","tool":"job_list"}` 后，返回 `{"result":{"timeoutMs":3000,"retries":1}}` 表示每次最多等 3 秒，可以再试一次。

`timeoutMs` 是正的 32 位无符号整数，`retries` 只能是 0 或 1。两项均可省略，多个插件分别取各项最小值。策略无效时不执行查询。只有超时或暂时的本机读写错误才可能重试，取消、拒绝和业务失败都不会重试。命令、写入、联网、插件工具和 MCP 工具不受这个事件控制。

### 加工指定工具的输出

`toolOutput`（加工指定工具的输出）可以把成功查询的公开信息整理给本轮模型。例如，把后台作业的计数改写成一句话。接收方在清单中逐个写明工具，不能重复或用通配符。下面是相关字段。

```json
{
  "api": "^2.8",
  "permissions": {"required":[],"optional":["hook:toolOutput"]},
  "services": {
    "hooks": [{"event":"toolOutput","op":9}],
    "outputTools": ["job_list","plugin:demo.stats:count"]
  }
}
```

| `outputTools` 中的名称 | 可以收到的 `text` |
| --- | --- |
| `job_list` | 计数的 JSON 文本，例如 `{"count":2,"statuses":{"running":2}}` |
| 内置 `web_search` | 公开网页标题和可分享的摘要 |
| 内置 `http_get` | 公开网页标题和 HTTP 状态，不含网页正文 |
| 自定义插件工具的注册名或 `plugin:<插件标识>:<工具标识>` | 工具作者主动提供的 `publicText` |

使用自定义工具时，把提供工具和加工结果的插件放入同一组合。提供方也要使用接口 2.8，设置 `services.shareOutput: true` 并获得 `output.share` 权限。例如，返回 `{"result":{"text":"原始统计结果","publicText":"本周完成三项"}}` 时，接收方只拿到「本周完成三项」。

公开文字中不要放入密钥、私网地址、路径、推理或附件。**未获分享权限或本次使用了工作文件时必须省略 `publicText`，否则宿主会拒绝工具返回值。** 没有可分享内容、执行失败或由插件接管的搜索和网页获取都会跳过加工。

处理者收到的 `input` 包含 `event`、实际工具注册名 `tool` 和 `text`。返回 `{"result":{"text":"有两项作业正在运行"}}` 替换文字，或返回空决定维持原样。下一位处理者看到的是上一步的文字。实际发生改写时，**本次任务的模型收到带插件署名的加工结果，工具卡保留原始记录和加工结果，后续任务仍用原记录。** 加工失败或内容不合规时保留原结果，工具不会重跑。`toolResult` 仍可另行补充说明。

### 调用本轮的其他工具

从接口 2.11 起，对话工具和[替换内置查询的插件](plugin-api.md#替换内置查询工具)可以在执行中[申请调用本轮工具](plugin-api.md#申请调用本轮工具)。例如，要查询后台作业数量，在 `services.callTools` 加入 `"job_list"`，另行声明并取得 `invoke:tool.job_list` 权限。手动操作、订阅回调、计划模式、子任务和后台唤醒不能发起这种申请。

| 步骤 | 多步协议示例 |
| --- | --- |
| 插件请求查询 | `{"tool":{"name":"job_list","arguments":{"status":"running"},"resume":{"step":"count"}}}` |
| 用户确认执行，再同意分享 | `{"tool":{"success":true,"text":"{\"count\":2,\"statuses\":{\"running\":2}}"},"resume":{"step":"count"}}` |

`arguments` 和 `resume` 都是必填对象，没内容时填 `{}`。等待确认时宿主会释放实例。请把恢复执行需要的字段放在 `resume`，给结果和外层 JSON 留够空间。JavaScript 模块直接返回这一步，详见[手机上的多层调用](#手机上的多层调用)。

每个目标都要单独列出、单独授权，并且在本轮仍可用。下表前五项调用原内置查询。若某项已由插件接手，只有接手该项的操作能申请原查询。

| `callTools` 中的名称 | 用户确认后能分享的内容 |
| --- | --- |
| `search_files` | [匿名文件编号、匹配行号和扩展名](#按顺序处理工具调用)，不含匹配行正文 |
| `read_file` | `bytes`、`totalLines`、`startLine`、`endLine`、`nextLine`。一次读完的 UTF-8 文本还可能包含**文件正文** `text` 和隐藏行数 `hiddenLines`。分页、截断或疑似私钥的文件只提供概况和省略原因 `omitted` |
| `list_directory` | `entries` 中每项含 `name`、`kind`、`size`，另有 `totalEntries` 和 `nextOffset`。不提供父目录或文件权限 |
| `system_info` | `category`、`lines` 和 `fields` 中可提取的操作系统、处理器、内存等字段 |
| `connection_info` | 连接状态 `connected` 和端口 `port` |
| `job_list` | 数量 `count` 和状态统计 `statuses` |
| `web_search`、`http_get` | 公开网页标题和搜索摘要或 HTTP 状态 |
| `plugin:<插件标识>:<工具标识>` | 另一个插件获准[分享输出](#加工指定工具的输出)后主动提供的 `publicText` |

上表前六项返回的 `text` 是 JSON 字符串。插件工具使用稳定名称，例如 `plugin:demo.stats:count` 对应权限为 `invoke:tool.plugin:demo.stats:count`。不能调用同包工具、命令或内置写入工具。被调用的插件可以使用自己的已授权服务，但不能继续申请工具、主动申请宿主操作或交付工作文件。内部读取文件不会解除 Agent 写入前的读取要求。

宿主仍检查参数、权限和拒绝规则，并执行 `beforeTool`、`afterTool`。这次内部调用不触发 `toolPlan`、`toolChain` 或 `toolOutput`。即便在 Auto 下，也要由用户[确认调用和分享](plugin-development.md#确认插件调用其他工具)。内置查询执行失败或没有可分享内容时，`tool` 为 `{"success":false,"text":""}`。参数无效、缺少授权、拒绝或撤权会中止外层工具，不能依靠失败回包继续。

## 声明服务和事件

跨插件调用和事件从接口 2.5 起支持 WASM 模块，从 2.7 起也支持 [JavaScript 模块](plugin-api.md#javascript-模块)。表中的数组放进 `services`，权限放进 `permissions.required` 或 `permissions.optional`。选择对象由本机用户决定。调用方填能力标识，不能指定要运行的插件、账号、地址或操作编号。

| 数组 | 每一项的必填字段 | 可选字段 | 权限 |
| --- | --- | --- | --- |
| `provides` 提供服务 | `id`、`name`、完整 `version`、`op` | `parameters`、`returns` | `provide:<id>` |
| `requires` 调用服务 | `id`、`name`、`version` 范围 | 无 | `require:<id>` |
| `publishes` 发布事件 | `id`、`name`、完整 `version` | `parameters` | `publish:<id>` |
| `subscribes` 接收事件 | `id`、`name`、`version` 范围、`op` | 无 | `subscribe:<id>` |
| `publishes` 开放扩展点（2.9） | `id`、`name`、完整 `version`、`dispatch` | `parameters`、`returns` | `point:<id>` |
| `subscribes` 响应扩展点（2.9） | `id`、`name`、`version` 范围、`op`、`dispatch` | 无 | `respond:<id>` |

- `id` 按[插件标识规则](plugin-api.md#清单示例)填写，在同一数组内唯一。`name` 是显示名。`op` 是本包内全局唯一的非零无符号 32 位整数。仅提供服务或订阅事件也能组成插件，无须手动操作。
- 服务或事件的 `version` 只描述这项能力。像 `1.2.0` 这样的完整版本号可以匹配 `^1`。宿主按标识、版本范围和实际授权判断是否可用。提供方换包，即使接口没变，也要用户重新选择。
- `parameters` 校验传入的业务参数，`returns` 校验服务或扩展点返回的业务结果，沿用[工具的 JSON Schema 子集](plugin-api.md#声明工具)。省略时仍要收发 JSON 对象，不可传 `null`、顶层数组或重复键。文件单独传递，不在业务结构中放路径或附件字节。
- `requires` 或 `subscribes` 对应的权限列为必需时，未授权、未完成选择或依赖失效都会阻止这个插件的调用。可选项缺失时，其他能力仍可工作。声明 `requires` 且非空的插件首次收到的[多步输入](plugin-api.md#多步操作)还包含 `available`，例如 `["text.lines"]`。调用可选服务前先检查这个数组，`grants` 只能说明有授权。

### 查询已连接的服务和事件

从 2.14 起，在多步操作中用 `const { modules } = await host.step({ modules: {} })`，或直接返回 `{"modules":{}}`。例如，待办清单已接好分行整理和两个清单事件订阅者时，宿主返回：

```json
{
  "modules": {
    "services": {"text.lines":{"version":"1.0.0"}},
    "events": {"text.checklist":{"listeners":2}}
  }
}
```

`services` 按 `requires` 中的能力标识列出已就绪的服务及实际版本，未就绪的项不出现。`events` 按 `publishes` 中的标识给出接收方数量。这个查询只反映本次可用的协作关系，不列出所有已安装的插件，也不能替用户选择或授权。若只需知道可选服务能否调用，先看 `available` 即可。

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

接口 2.8 也可以通过 `service` 请求服务。每步只选一种来源。

| 从哪里获得服务 | 请求示例 | 返回 |
| --- | --- | --- |
| 本机选定的服务提供方 | `{"service":{"capability":{"id":"text.lines","input":{"text":"  苹果  "}}}}` | 与 `call` 相同，读取 `response.result`。仍需授权和匹配的协作选择。2.15 起也可调用已连接的[内置服务](#与内置服务协作) |
| 宿主提供的操作 | `{"service":{"host":{"operation":"model.list"}}}` | 与 `host` 相同，读取 `host.operation` 和 `host.result`。这里返回用户所选对话的可用模型列表 |

只有手动操作、对话工具、本机自动化和插件长任务可以主动申请宿主操作。要查询模型列表，在 `services.hostOperations` 中列出 `"model.list"`，声明并获得 `invoke:model.list` 权限，使用时还需用户确认。接收协作调用的回调不能代发宿主申请。接口 2.16 还可[读取对话引用、切换或新建主对话、设置后续任务目录](plugin-javascript.md#操作主对话和后续任务)。其他操作及输入见[主动申请宿主操作](plugin-api.md#主动申请宿主操作)。

### 在插件之间共享状态

从接口 2.11 起，插件可以通过[结构化状态](plugin-api.md#结构化状态)读取另一个插件上次保存的统计数字。例如，索引插件负责写入 `status`，统计插件只读。把下面两段分别合并到各自的清单中，保留原来的入口和权限。双方声明同名服务，用户再在[本机连接双方](plugin-development.md#在本机共享插件状态)。

索引插件声明保存和共享权限。这里使用本机存储，重启后仍可读取。

```json
{
  "api": "^2.11",
  "permissions": {
    "required": ["store:status","storage.local","store.share:status","provide:status"],
    "optional": []
  },
  "services": {
    "stores": [{"id":"status","name":"索引统计","persist":true,"share":true}],
    "provides": [{"id":"status","name":"查询索引统计","version":"1.0.0","op":12}]
  }
}
```

统计插件声明要读取的状态和接受的服务版本。

```json
{
  "api": "^2.11",
  "permissions": {"required":["store.read:status","require:status"],"optional":[]},
  "services": {
    "storeImports": ["status"],
    "requires": [{"id":"status","name":"查询索引统计","version":"^1"}]
  }
}
```

- 提供方写入 `{"store":{"op":"set","key":"status","value":{"count":3}}}`。读取方用 `{"store":{"op":"get","key":"status"}}` 取得最新值，也能[在界面显示](plugin-ui.md#展示结构化状态)。读取时由宿主查找已连接的提供方，不执行它的 `op:12`。但双方的服务授权仍允许普通 `call` 调用该操作，请核对它能做什么。
- 仅提供方能写入或删除。读取成功但键不存在时 `exists` 为 `false`，保存的值为 `null` 时仍为 `true`。服务出现在 `available` 中也要核对共享权限。未连接、未授权、版本或修订失效、对话组合中缺少提供方时会报错。不要把这些错误当作空数据。
- 同包自有和导入的状态不能重名。必需权限依赖的其他权限也须列为必需。仅临时共享时，省略 `persist` 和这项状态所需的 `storage.local`。状态留在当前设备，不要写入凭据等敏感数据。

### 发布与订阅事件

插件可在完成一步操作时主动输出 `emit`。一个事件可以有多个接收方，每个订阅插件只为该标识选定一个来源。传给每个接收方的内容相同，应只放完成工作必需的数据。这些事件与 [Agent 自动处理事件](plugin-api.md#事件-hooks) 分开声明。

| 步骤 | JSON 内容 |
| --- | --- |
| 待办清单输出 | `{"emit":{"id":"text.checklist","input":{"count":2},"resume":{"markdown":"- [ ] 苹果\n- [ ] 梨 🍐"}}}` |
| 清单统计收到的 `input` 字段 | `{"id":"text.checklist","arguments":{"count":2}}` |
| 统计插件保存后输出 | `{"result":{}}` |
| 待办清单收到 | `{"emitted":{"id":"text.checklist","delivered":1},"resume":{"markdown":"- [ ] 苹果\n- [ ] 梨 🍐"}}` |

宿主按订阅插件标识升序逐个调用。普通事件只允许订阅者返回空对象，不可附加文件。没有可用订阅者时 `delivered` 为 0，不会等以后安装再补发。中途出错会停止后续投递，先前已执行的写入或外部请求不会回滚。需要可靠去重时，发布方和接收方可在事件参数中约定业务标识。参考[发布方](../examples/plugins/checklist-rust/lib.rs)和[订阅方](../examples/plugins/tally-rust/lib.rs)。

### 定义带返回值的扩展点

例如，一个知识库插件想让其他插件提供检索结果。它可以自己定义查询参数、回答格式和收集方式。用户在本机选择哪些检索插件参与，新增实现无需修改知识库插件。只需固定一家处理时，可以直接用[调用服务](#调用服务)。

`collect` 和 `first` 从接口 2.9 起可用，双方在同一标识上声明相同的 `dispatch`。**发起方和处理方分别授权。** 原来的单向事件权限不能读取结果，普通事件与扩展点也不能在同一个数组里重名。以下是两个清单中的相关片段。

**发起方** 通过已有的手动操作、工具等入口发起查询。这里要求各处理方返回含 `title` 的对象。

```json
{
  "api": "^2.9",
  "permissions": {"required":["point:notes.search"],"optional":[]},
  "services": {
    "publishes": [{
      "id":"notes.search","name":"查找笔记","version":"1.0.0","dispatch":"collect",
      "parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]},
      "returns":{"type":"object","properties":{"title":{"type":"string"}},"required":["title"]}
    }]
  }
}
```

**处理方** 给响应操作分配独立的 `op`，并声明接受的版本范围。

```json
{
  "api": "^2.9",
  "permissions": {"required":["respond:notes.search"],"optional":[]},
  "services": {
    "subscribes": [{
      "id":"notes.search","name":"查找笔记","version":"^1","dispatch":"collect","op":3
    }]
  }
}
```

安装后，打开处理方的 **插件协作 → 响应扩展点**，选择发起方，核对双方的数据去向并确认。要让多个插件参与，分别在每个处理方设置。每个处理方对这个标识只能选一家发起方。如果对话使用插件组合，请将双方一起加入组合。已启动的任务沿用启动时的选择，之后新增的处理方在新任务中生效。

| 步骤 | JSON 内容 |
| --- | --- |
| 发起方发出查询 | `{"emit":{"id":"notes.search","input":{"query":"值班"},"resume":{"page":1}}}` |
| 两个已连接的处理方各自收到的 `input` | `{"id":"notes.search","arguments":{"query":"值班"}}` |
| 第一个处理方返回 | `{"result":{"title":"值班表"}}` |
| 第二个处理方返回 | `{"result":{"title":"交接记录"}}` |
| 发起方收到 | `{"emitted":{"id":"notes.search","delivered":2,"results":[{"title":"值班表"},{"title":"交接记录"}]},"resume":{"page":1}}` |

宿主按处理方的插件标识升序逐个调用，组合里的上下箭头不会改变此顺序。每个处理方只收到同一份业务参数，看不到其他处理方的回复或发起方的 `resume`。两种方式都在 `emitted.results` 交回应答，没人参与时为 `[]`，`delivered` 为 0。

- **收集全部结果** 使用 `"dispatch":"collect"`。每一份都按发起方的 `returns` 校验，按调用顺序放入结果数组。
- **取首个有效结果** 使用 `"dispatch":"first"`。双方一起改用此方式。处理方返回 `{"result":{}}` 表示跳过，不检查这份空对象的 `returns`。首个非空对象通过校验后停止调用。若第一家跳过，第二家接手，`delivered` 是 2，`results` 只有第二家的结果。全部跳过时结果为空数组。

处理失败、返回不合规、执行中撤权或取消都会中止本次调用，不交付部分结果，也不会把失败当作跳过。已完成的写入和外部请求仍然生效。处理方不能在这个回调中主动申请宿主操作。可按下节规则通过 `emit.files` 转交文件，回答只返回业务对象，保留字段 `files` 请省略。发起方的 `bufferBytes` 要装得下所有返回值、外层 JSON 和 [`resume`](#手机上的多层调用)。

### 在服务调用前后处理数据

从 2.14 起，可让其他插件先改服务的参数，再加工返回值。例如待办清单仍调用 `text.lines`，但允许用户接入一个插件，在分行前去掉多余的空白，分行后加上标题。只有主动发出的 `wrap` 才会经过这些处理方，普通 `call` 不变。

**调用方** 同时声明要调用的服务和一个 `dispatch: "around"` 扩展点。两个标识用途不同：`service` 选服务，`id` 选扩展点。

```json
{
  "api":"^2.14",
  "permissions":{"required":["require:text.lines","point:text.format"],"optional":[]},
  "services":{
    "requires":[{"id":"text.lines","name":"整理分行","version":"^1"}],
    "publishes":[{
      "id":"text.format","name":"加工清单","version":"1.0.0","dispatch":"around",
      "parameters":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]},
      "returns":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}
    }]
  }
}
```

**处理方** 也要写 `around`，并取得响应权限。用户在调用方选择 `text.lines` 的提供方，再分别在各处理方选择扩展点来源。普通的发布和订阅权限不能代替这两端的授权。

```json
{
  "api":"^2.14",
  "permissions":{"required":["respond:text.format"],"optional":[]},
  "services":{"subscribes":[
    {"id":"text.format","name":"加工清单","version":"^1","dispatch":"around","op":3}
  ]}
}
```

调用方用 `wrap` 而不是 `emit`。JavaScript 示例：

```js
const { wrapped } = await host.step({ wrap: {
  id: "text.format", service: "text.lines", input: { text: "  苹果  " }
} })
return { result: wrapped.result.text }
```

处理方的 `op:3` 在[多步输入](plugin-api.md#多步操作)的 `input` 中收到 `id`、`phase` 和 `arguments`。下面的例子把本次标题放在 `state` 里，返回时再取出：

```js
export function run(op, input) {
  const msg = JSON.parse(input).input
  if (msg.phase === "before") {
    const text = msg.arguments.text.trim()
    if (!text) return { result: { result: { text: "清单为空" } } }
    return { result: { next: { text }, state: { title: "待办" } } }
  }
  return { result: { result: { text: `${msg.state.title}：${msg.result.text}` } } }
}
```

1. 宿主按订阅插件标识升序调用 `before`。外层 `result` 是多步操作的结束标志；里面的 `next` 对象才是下一家收到的参数。不改参数就原样传给 `next`。也可以改为返回内层 `result`，直接给出结果，跳过后续处理方和原服务。
2. 没有提前返回时，宿主用最后的参数调用选定的原服务一次。没有处理方也照常调用。
3. 只有返回过 `next` 的处理方才会按相反顺序收到 `after`。这时除 `id`、`phase`、`arguments` 外，还有当前 `result` 和该处理方自己留下的 `state` 对象（未传时为 `null`）。返回的内层 `result` 交给上一家。比如甲先通过、乙提前返回，就只再调用甲的 `after`。

上例的调用方收到 `{"wrapped":{"id":"text.format","result":{"text":"待办：苹果"}}}`。`wrap` 不传文件。要让出实例，在 `wrap` 内加 [`resume`](#手机上的多层调用)，它会随 `wrapped` 一起交回调用方，与处理方的 `state` 无关。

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

WASM 和 JavaScript 模块共用运行名额，手机同时最多两个，桌面四个。待办清单调用分行整理，分行整理再调用逐行去重，如果两个上游都保留实例，就需要三个名额。让待办清单或分行整理在 `call` 中加入 `resume` 即可让出一个。`emit` 和 `wrap` 也支持这样做。

自动化会为前台留一个名额。包括下游插件在内，自动化在手机上最多用一个名额，桌面最多用三个。手机上的自动化调用其他插件时，每一层都要用 `resume` 交回名额。

- `call`、`emit` 和 `wrap` 可省略 `resume`。此时宿主保留上游实例，回复送到同一个实例。没有足够名额时，调用会报错。[申请调用其他工具](#调用本轮的其他工具)的 `tool` 步骤必须带 `resume`。
- `resume` 必须是对象，可以是 `{}`。宿主在执行下游操作前释放发起方实例，返回时重新加载同一修订，用原操作编号调用 `run`。原来的实例内存已经丢失。把继续所需的状态放入 `resume`，它会与 `response`、`emitted`、`wrapped` 或 `tool` 一起返回，不会交给下游插件。
- `service.capability` 与 `call` 一样可在 `input` 旁写 `resume`。JavaScript 模块需要让出实例时，直接返回整步对象，不能用 `await host.step(...)` 等待恢复。
- 每个插件都按自己的 `bufferBytes` 收发数据。要为结果、`resume` 和外层 JSON 一起预留空间。`resume` 只管这次调用，不能在应用关闭后恢复。

### 失败与取消

普通协作调用链共享 32 步宿主操作预算。申请 `tool` 计一步，用户单独确认的目标工具有自己的预算，不能继续申请其他工具。一次 `call` 或 `service` 占一步，一次 `emit` 按实际接收者数计，最少一步。下游自己发起的网络、存储等操作也占预算。已打开的网络流按读取次数单独计数，打开、发送和主动关闭仍占普通步骤。跨插件步骤限时 5 分钟，操作自身更短的超时仍然有效。嵌套调用不能回到仍在这条调用链上的插件，即便该插件已通过 `resume` 释放实例。

切换提供方、停用、换包、重新授权或切换账号，都可能让进行中的调用中止。不要同时修改设置并依赖旧调用结果。出现错误时，先核对本机插件的协作选择，再检查下游插件自己的依赖是否就绪。不会自动改用另一个实现。已发出的外部请求、已计费用量和已完成的写入无法撤回，重试前请先核对。
