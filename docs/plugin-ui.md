# 插件界面开发指南

从接口 **2.4** 起，一个插件包可以改动现有界面，也可以打开自己的工具页。先选用户会用到它的位置，再选呈现方式。表单和按钮可直接用宿主控件。需要自定义排版和交互时，可以在独立页面使用 HTML、CSS 和 JavaScript。

只做界面或在页面中处理数据，用 `runtime: "ui"` 就足够。从接口 **2.5** 起，纯界面包也能通过[宿主操作按钮](#宿主操作按钮)让用户选择草稿、引用消息或申请文件传输。从 **2.7** 起，还能[调整主界面和对话布局](#调整主界面和对话布局)、[实时显示状态](#实时显示状态)、[提供配色和入口图标](#配色和入口图标)，也能打开独立面板和设置分类。**2.9** 可以[重排消息正文](#重排消息正文)和[在工作区嵌入面板](#在工作区嵌入面板)。**2.10** 可以[跨入口共享选项](#跨入口共享选项)。从 **2.11** 起，带 WASM 或 JavaScript 模块的插件还能[展示结构化状态](#展示结构化状态)。从 **2.17** 起，纯界面包和带模块的包都能[调整主导航布局](#调整主导航布局)。

需要声明自己的手动操作、网络路由或[跨插件调用](plugin-composition.md)时，可用 Go、Rust 等编译的 `wasm32-wasip1` 包，或从 2.7 起使用 `javascript` 包。静态界面声明放在 `manifest.json`，清单最多 64 KiB。带模块的插件还可[动态注册界面](#动态注册界面)。完整包格式见[本机插件接口](plugin-api.md#插件包)。

## 可复用界面组件

从 2.12 起，纯界面包也能作为组件库，不需要 `services` 或后端操作。已有 `slot` 是给其他插件主动添加入口的位置；`component` 则由使用方主动选择、传参，可以在同一个页面创建多个实例。

下面是放进 `ui` 数组的一个定义。声明 `ui:summary` 并授权后即可包内使用。`version` 是组件自己的完整语义版本，不是包版本。

```json
{
  "id":"summary", "label":"摘要", "slot":"ui.component", "version":"1.0.0",
  "parameters":{"type":"object","properties":{"title":{"type":"string"}},"required":["title"]},
  "events":{"pick":{"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}},
  "view":{"kind":"stack","children":[
    {"kind":"title","text":"{{props.title}}"},
    {"kind":"outlet","id":"extra","fallback":{"kind":"text","text":"暂无详情"}},
    {"kind":"emit","label":"选用","event":"pick","value":{"value":"summary"}}
  ]}
}
```

在另一入口的 `view` 里使用，`selected` 是使用方自己的非共享输入字段。`slots` 只替换对应 `outlet`，不改组件定义。`path` 是 JSON Pointer。需要局部联动时，可在组件内为输入、开关或选择控件指定 `emit` 事件名，修改时发送 `{"value":…}`。每次挂载都有独立表单。

```json
{"kind":"stack","children":[
  {"kind":"input","id":"selected","label":"当前选择"},
  {"kind":"component","id":"summary","props":{"title":"本周"},
   "on":{"pick":{"field":"selected","path":"/value"}},
   "slots":{"extra":{"kind":"text","text":"点击下方按钮选择"}}}
]}
```

- **跨包**：提供方同时授权 `ui:summary` 与 `component.share:summary`；使用方在引用节点加 `"version":"^1"`，申请 `component.use:summary`。同包内所有同名导入使用一致的版本范围。双方授权后由用户在「插件协作」选择提供方。没有 `version` 的引用只查本包。可选组件缺失时可用 `fallback` 展示替代内容，不会静默切换提供方。必需的 `component.use:<id>` 未连接时，宿主提示前往「插件协作」，并停用提交其返回字段的按钮；无关操作仍可用。
- **数据**：`parameters` 与 `events` 的每一项都使用对象 Schema。参数、事件值可嵌套数组与对象；只有符合声明的结果才能回填。`props` 显式传入数据，不会继承父页面、账号、审批或命令权限。组件可继续嵌套组件，不允许递归。需要持续显示状态时，在调用节点指定已授权的 `store` 和可选 `path`，供组件的原生数据控件只读展示，不交给脚本或通过事件带出。
- **边界**：`slots` 和 `fallback` 只能放展示控件或显式引用的组件。组件定义不能调用宿主操作或写入来源数据。每个入口只接收它当前实际引用且已确认的外部绑定，不会看到完整的插件连接表。
- **布局**：声明式 `view` 可另配 `narrow`，实际容器宽度小于 480 像素时使用窄布局。也可改用独立的 `web`，二者不能同时存在。脚本仍在隔离环境执行，不能声明 `actions` 或访问宿主 DOM。定义不是独立页面，停用或撤权后不再挂载。

### 组件中的自定义绘图与事件

`web.script` 中同步的 `render({html, props, values, event})` 返回 HTML 字符串。`event` 在首次加载时表示 `mount`，参数变化时表示 `props`。`<button data-event="next">` 仅改变当前实例。`<button data-emit="pick" data-value='{"value":"east"}'>选择</button>` 由用户点击后才向使用方发送对象；省略 `data-value` 会提交组件自己的具名控件值。不要与 `data-event` 或 `data-action` 混用，渲染不能自动发事件。

组件 HTML 可使用 `<svg viewBox="0 0 100 40">`，也可用数值宽高。支持直属 `line`、`circle`、`ellipse`、`rect`、`polyline`、`polygon`、`path`、`text`，路径使用 `M L H V C S Q T A Z` 或对应小写。颜色限 `none`、`currentColor`、3/4/6/8 位十六进制，线宽和透明度使用数值。宿主只重建支持的图形，不加载外部资源、链接或事件属性。CSS 媒体查询按组件实际宽度计算。

## 只用一个清单做插件

把下面的完整内容保存为 UTF-8 的 `manifest.json`，选中这一个文件压缩成 ZIP，打开压缩包就应看到清单。无需编译，无需安装额外工具。按[本机导入步骤](plugin-development.md#先在设备上试一次)安装，授权后打开 **插件工作台 → 计数器**，每点一次 **增加**，计数就加一。关闭页面后再打开会从零开始。

```json
{
  "formatVersion": 1,
  "id": "example.counter-ui",
  "name": "计数器",
  "version": "1.0.0",
  "api": "^2.4",
  "runtime": "ui",
  "platforms": ["windows", "android"],
  "permissions": { "required": ["ui:counter"], "optional": [] },
  "ui": [{
    "id": "counter",
    "slot": "app.workspace",
    "label": "计数器",
    "web": {
      "html": "<button data-event='add'>增加</button><p>共 COUNT 次</p>",
      "css": "button { padding: 0.75rem 1rem }",
      "script": "let n = 0; function render({html,event}) { if (event === 'add') n++; return html.replace('COUNT', String(n)); }"
    }
  }]
}
```

纯界面包至少提供一个 `ui` 入口，申请对应的 `ui:<id>` 权限。宿主操作按钮另需 `host:<operation>`，实时状态另需 `state:<signal>`。省略 `actions`、`services`、`modelProvider`、`bufferBytes` 和 `moduleSha256`。也可把上面的 `web` 换成 `"view": {"kind":"text","text":"你好"}`，完全不写脚本。更完整的双向换算示例见[时间戳换算](../examples/plugins/timestamp-ui/manifest.json)。

## 给已有操作加一个页面

以[传输估算](../examples/plugins/transfer-rust/manifest.in.json)这个 WASM 包为例。保留原有的 `duration` 手动操作，用下面的片段替换清单同名字段，即可得到只输入文件大小的简版。安装后在工作台点 **传输估算**，输入 `100`，点 **估算用时**。此时宿主才会把 `100 MiB 20 Mbps` 交给 WASM，并在按钮下方显示结果。

```json
{
  "api": "^2.4",
  "platforms": ["windows", "android"],
  "permissions": { "required": ["ui:estimate"], "optional": [] },
  "ui": [{
    "id": "estimate",
    "slot": "app.workspace",
    "label": "传输估算",
    "presentation": "panel",
    "view": {
      "kind": "stack",
      "children": [
        { "kind": "input", "id": "size", "label": "文件大小（MiB）" },
        { "kind": "button", "label": "估算用时", "action": "duration", "input": "{{values.size}} MiB 20 Mbps" },
        { "kind": "output" }
      ]
    }
  }]
}
```

### 权限和平台

- 每个入口都要有包内唯一的 `id`、单行名称 `label`、位置 `slot`，并对应一项 `ui:<id>` 权限。标识沿用[插件标识规则](plugin-api.md#清单示例)。不支持 `ui:*`。可选字段不用时省略，不填 `null`。
- **只做一端** 时，顶层 `platforms` 填 `["windows"]` 或 `["android"]`。**同包两端通用** 时，顶层填两端，入口默认继承。宿主负责窗口、触摸和返回操作。
- **同包分端显示** 时，给不同入口分配不同 `id`，分别填写入口的 `platforms`，取顶层平台的非空子集。例如[权限换算](../examples/plugins/mode-rust/manifest.in.json)把同一工具放在 Windows 终端右键菜单和 Android 终端工具栏。单端入口一般放在 `permissions.optional`。如果一个 Windows 专用入口是必需权限，Android 会拒绝整包。只有界面的包，在本机至少要支持一个入口。
- 新增 2.7 的位置、`native`、`state`、`theme` 或 `icon` 时，建议写 `"api":"^2.7"`。即使清单写了更宽的范围，宿主仍按**整个包**使用的功能检查最低接口版本。可选权限能让同版本的另一端跳过不适用的入口，不能让旧宿主理解新声明。
- 只做展示时可以省略 `actions`。按钮使用本插件已有的手动操作，不能借用别的插件的权限。同一包保存可选权限会保留账号。停用或换包会清除原账号及其数据，详见[管理说明](plugin-development.md#更新回退与卸载)。

## 动态注册界面

例如，插件可以根据当前账号提供不同的工具页。WASM 或 JavaScript 包先在 `services.catalog` 声明独立的 `op`，并申请 `catalog.publish`。把入口放进[动态目录](plugin-api.md#动态注册与发现)的 `ui` 数组，不改写安装包。普通页面可以用声明式控件、表单或无脚本的 `web`。`button` 和 `web.actions` 只能调用原包已声明的手动操作。`app.command` 是打开页面的入口，不是执行终端命令的权限。

| 原包中的 `services.catalog` | 如何更新 | 界面限制 |
| --- | --- | --- |
| `{"op":20}`（2.7 起） | 用户在 **本机插件 → 管理 → 动态能力** 点 **刷新能力**，运行该操作 | 不能定义或引用组件。可复用原包已支持、用户已授权的[宿主操作按钮](#宿主操作按钮) |
| `{"op":20,"live":true}`（2.15 起） | 仍可手动刷新，插件也可在运行中提出更新 | 可以定义和引用组件。无论哪种更新方式，都不能添加 `host` 按钮，即使原包已有同一操作的授权 |

两种目录都不能添加 `web.script`、带 `shared` 的表单字段、只读 `shared` 节点、结构化状态控件或组件的 `store` 绑定，也不能新增手动操作、宿主命令或启用原包预留的未知权限。要兼容 2.14，请省略 `live`，不要写 `false`。开启 `live` 时请写 `"api":"^2.15"`。

**动态组件。** 可在同一份目录里定义 `ui.component` 并在页面中引用，也可引用本包的静态组件。仍按[组件规则](#可复用界面组件)传参、声明事件、提供 `narrow` 或替换局部内容。跨包只能复用原包已有的导入标识、版本范围和 `component.use:<id>` 授权，仍需用户选择提供方。不能动态新增导入权限，也不能用 `component.share:<id>` 把新组件开放给其他包。

例如，原包已声明并启用[摘要组件](#可复用界面组件)时，下列 JavaScript 步骤只需提出一个工作台入口。**每次提交的是完整目录**，如果已有动态工具、服务、模型或其他入口，也要一并列出，否则确认后会移除它们。

```js
const { catalog } = await host.step({ catalog: { ui: [{
  id: 'overview', slot: 'app.workspace', label: '概览',
  view: { kind: 'component', id: 'summary', props: { title: '今日概览' } }
}] } })
```

`catalog.pending` 为 `true` 只表示等待用户确认。在 **本机插件** 点 **查看待确认更新** 不会再次运行插件。勾选 `ui:overview`，点 **确认更新** 才能使用；关闭预览会丢弃这次提议。若组件也在目录中提交，需分别启用组件和页面的 `ui:<id>` 权限。新增或改过定义的入口需要重新勾选。

## 选择位置

| 要改哪里 | `slot` | 用法 | 可用的 `context` 字段 |
| --- | --- | --- | --- |
| 输入框左右 | `agent.input.left`、`agent.input.right` | 添加 | 无 |
| 整个对话输入区、消息流 | `agent.composer`、`agent.timeline` | 包裹或替换，可重排宿主控件。需 2.7 | 无 |
| 空白对话 | `agent.empty` | 包裹或替换可交互的空白区，保留断线与只读提示。需 2.6 | 无 |
| 模型选择器名称 | `agent.model.label` | 包裹或替换 | `model` 显示名 |
| 用户或助手消息 | `agent.message.after`、`agent.message.body` | 在末尾添加，或包裹、替换正文 | `role` |
| 工具卡 | `agent.tool.after`、`agent.tool.body` | 在卡片后添加，或包裹、替换成功结果的正文 | `tool` |
| [插件会话卡片](#插件会话卡片) | `agent.card` | 包裹或替换本插件工具交付的卡片正文，`key` 必填。需 2.8 | `cardType`、可选的 `cardRef` |
| 终端工具栏 | `terminal.toolbar` | 添加 | 无 |
| 终端标签栏、操作菜单 | `terminal.tab`、`terminal.menu` | 打开页面 | 无 |
| 文件菜单、预览 | `files.menu`、`files.preview` | 从菜单打开页面，或包裹、替换预览 | `extension`、`isDirectory`、可用时的 `size` 字节数 |
| 设置页 | `settings.page` | 打开页面 | 无 |
| 独立设置分类 | `settings.category` | 从设置的「插件设置」分组打开，桌面可搜索。需 2.7 | 无 |
| 应用标题栏、侧边栏内容、主工作区 | `app.header`、`app.sidebar.body`、`app.workspace.body` | 包裹或替换。需 2.7 | 无 |
| [主导航](#调整主导航布局) | `app.navigation` | 包裹或替换。需 2.17 | 无 |
| 右侧面板、底部面板 | `app.panel.right`、`app.panel.bottom` | 从插件工作台打开。需 2.7 | 无 |
| 应用配色 | `app.theme` | 提供用户可选的 `theme`，不挂载页面。需 2.7 | 无 |
| 侧边栏、工作台、命令、浮动入口 | `app.sidebar`、`app.workspace`、`app.command`、`app.floating` | 打开页面 | 无 |
| 侧栏、设置内嵌区 | `app.sidebar.inline`、`settings.inline` | 添加。手机侧栏入口在工作台抽屉，设置入口在本机插件页末尾。需 2.6 | 无 |
| 工作区标签页 | `app.workspace.tab` | 从工作台打开 `view` 或 `web`，固定以标签展示，省略 `presentation`。需 2.6 | 无 |
| 状态栏 | `app.status` | 添加 | 无 |
| 其他插件留出的子位置 | `plugin:<插件标识>:<子位置标识>` | 添加 | 无 |

消息、工具和文件位置可以用 `key` 精确匹配，省略时匹配该位置的所有类型。会话卡片必须填写本插件声明的卡片类型。

- 消息填 `user` 或 `assistant`。工具填实际工具名，如 `web_search`。插件工具用稳定标识 `plugin:<插件标识>:<工具标识>`，不用猜宿主生成的名称。
- 文件填不带点的小写扩展名，如 `zip`，目录填 `folder`。图片预览位置是图片画布，其他文件或目录使用单项操作菜单中的信息卡。不会因此读入文件或接管编辑器。
- 搜索时宿主保留可定位的原文。工具审批、错误提示、附件和系统操作都由宿主管理。`context` 不包含终端输出、会话凭据、文件名、路径或聊天草稿。要取一条消息、当前草稿、终端选区或所选文件名，需用户在对应位置点击并确认[宿主操作](#宿主操作按钮)。

### 添加、包裹和替换

| 方式 | 写法 |
| --- | --- |
| 打开页面 | 默认 `mode: "add"`。用 `view` 声明控件，或用 `web` 提供自定义页面，二选一。宿主显示入口，不填 `inline` |
| 添加 | 同样使用 `add`。可只提供页面，也可以用 `inline` 直接放控件。同时提供 `inline` 和页面时，在 `inline` 内放一个 `open` 按钮 |
| 包裹 | `mode: "wrap"`。在 `inline` 中用恰好一个 `{"kind":"content"}` 指明原内容放在哪里 |
| 替换 | `mode: "replace"`。用 `inline` 提供替代内容，不能包含 `content`。只改变显示，原数据仍由宿主管理 |

例如下面这项放在 `ui` 数组里，另授予 `ui:model-tag`。点击后仍由 Marcel 打开模型选择器。模型名称区域只支持布局、文字和 `content`，不能在原按钮里再塞按钮。手机上标签和模型名共用一行，建议使用简短标记，给模型名留出空间。

```json
{
  "id": "model-tag",
  "slot": "agent.model.label",
  "label": "标注当前模型",
  "mode": "wrap",
  "inline": { "kind": "row", "children": [
    { "kind": "badge", "text": "AI" },
    { "kind": "content" }
  ] }
}
```

`order` 是有符号 32 位整数，默认 0。添加项按从小到大排列，同序按插件标识、入口标识依次排序。同一位置有多项替换时只采用 `order` 最大的一项，同序取标识排序最靠前的一项。包裹项从外到内按升序排列，共同包住当前替换项或宿主原内容。撤销授权后会重新选择仍可用的项，全部撤销后显示宿主原内容。

### 调整主界面和对话布局

下表各位置都能用 `wrap` 保留整块原内容，也能用 `replace` 重新安排该区域。主导航从 2.17 起可用，其余位置从 2.7 起可用。只想在原有内容前后加一行时，用 `wrap` 配合一个 `content` 即可。

| 位置 | Windows | Android |
| --- | --- | --- |
| `app.header` | 标题栏中的应用名称和配色切换区，窗口控制、更新和同步入口保留 | 底部插件栏的应用名称区 |
| `app.navigation` | 桌面主导航 | 手机底部导航 |
| `app.sidebar.body` | 侧栏的主要内容，`app.sidebar.inline` 仍单独显示 | 插件工作台抽屉内的入口列表，内嵌区仍单独显示 |
| `app.workspace.body` | 主工作区，保留导航、设置、审批和宿主固定栏 | 主业务区，保留底部导航、设置和审批 |
| `agent.composer` | 可交互主对话的输入区 | 同左，软键盘和发送操作由宿主处理 |
| `agent.timeline` | 可交互主对话的消息流，含空白对话和任务状态 | 同左，保留滚动和消息定位 |

在 `replace` 的 `inline` 中，用 `native` 选择要保留的原生部件。每个 `id` 在该入口只能出现一次，不能跨位置使用。它们沿用原本的草稿和操作逻辑，不会变成插件的表单字段。

| 位置 | 可用的 `native.id` |
| --- | --- |
| `agent.composer` | `editor` 是原草稿区，包含输入框左右的插件入口。`tools` 包含附件、模式和模型选择等控件 |
| `agent.timeline` | `messages` 是原消息列表和空白对话。`status` 是任务运行条，省略时宿主仍会补回 |
| `agent.message.body` | `body` 是原消息气泡或 Markdown 正文，`author` 显示我或助手，`time` 显示消息的本地时间。需 2.9 |
| `app.workspace.body` | `main` 是原主区，保留已打开的会话和编辑状态。需 2.9 |
| `app.navigation` | `content` 是整块内置导航。需 2.17 |

例如，把工具栏放到草稿上方，在 `ui` 数组中加入下面一项并申请 `ui:compose`。

```json
{
  "id": "compose", "label": "上置工具栏", "slot": "agent.composer", "mode": "replace",
  "inline": {"kind":"stack","children":[
    {"kind":"native","id":"tools"},
    {"kind":"native","id":"editor"}
  ]}
}
```

发送、排队、停止和取消压缩仍由宿主处理。省略 `editor` 时不会发出隐藏的草稿。需要显示斜杠菜单、定位搜索结果或显示错误时，宿主可恢复被隐藏的原控件。`native` 不能写在 `view`、`web` 或插件子位置中。重排控件不会把草稿或历史消息交给插件，读取仍须使用相应的[对话操作](#对话操作)。

**如何恢复**　标题栏、主导航、侧栏、主区、输入区和消息流都可点 **恢复内置布局**，再点 **使用插件布局** 切回。多个区域同时被改动时，到 **设置 → 工具与扩展 → 本机插件** 打开 **本次使用内置布局**，可暂时恢复这些区域。关闭开关或重启应用后恢复插件布局。开关只作用于本机，不改变授权，也不关闭单独选用的配色。单条消息的替换可点 **查看原内容** 核对。

### 调整主导航布局

从 2.17 起，使用 `app.navigation` 可以在 Windows 主导航或 Android 底部导航旁添加内容，无需替换主工作区。它是 `content` 类型的位置，不使用 `mode: "add"`。例如，下面的清单片段在导航旁加一枚标记：

```json
{
  "api": "^2.17",
  "permissions": {"required":["ui:nav"],"optional":[]},
  "ui": [{
    "id":"nav", "label":"导航标记", "slot":"app.navigation", "mode":"wrap",
    "inline":{"kind":"row","children":[
      {"kind":"badge","text":"工作"},
      {"kind":"content"}
    ]}
  }]
}
```

- **包裹**：`wrap` 中恰好放一个 `{"kind":"content"}`，这里显示当前生效的导航内容，包括其他插件已生效的替换。
- **替换**：把 `mode` 改成 `"replace"`。若要保留内置导航，把示例中的 `{"kind":"content"}` 换成 `{"kind":"native","id":"content"}`，只能放一次。这里的 `content` 是原生部件的标识，不是包裹用的节点类型。

主导航的授权只改变这个区域的布局。恢复内置布局的入口、设置和审批仍由宿主管理，不能被插件接管。

### 重排消息正文

从 2.9 起，可把时间和署名放在正文之前，仍让 Marcel 处理 Markdown、代码块和用户气泡。下面这项加到 `ui` 后申请 `ui:message`。省略 `key` 时也会匹配用户消息。

```json
{
  "id": "message", "label": "对话记录", "slot": "agent.message.body", "key": "assistant",
  "mode": "replace", "inline": {"kind":"stack","children":[
    {"kind":"row","children":[{"kind":"native","id":"author"},{"kind":"native","id":"time"}]},
    {"kind":"native","id":"body"}
  ]}
}
```

时间和正文只由宿主显示。传给入口的 `context` 仍只有 `role`。附件、推理、系统提示和撤回等操作保留在原处。搜索命中时显示带高亮的原文。

### 在工作区嵌入面板

从 2.9 起，可在 `app.workspace.body` 的 `inline` 中用 `pane` 引用本插件的 `app.panel.right` 或 `app.panel.bottom` 入口。用 `row` 左右排，`stack` 上下排。要和其他布局叠加，使用 `wrap` 和一个 `content`。要自己排列原主区，使用 `replace` 和 `native` 的 `main`。下例把笔记放在主区左侧，分别申请 `ui:desk` 和 `ui:note`。

```json
[
  {
    "id":"desk","label":"并排笔记","slot":"app.workspace.body","mode":"replace",
    "inline":{"kind":"row","children":[{"kind":"pane","id":"note"},{"kind":"native","id":"main"}]}
  },
  {
    "id":"note","label":"笔记","slot":"app.panel.right",
    "view":{"kind":"input","id":"text","label":"临时记录","multiline":true}
  }
]
```

- **电脑** 在主区内显示面板的 `view`。可用空间变窄时自动收成按钮，点开后在原处继续编辑。收起会取消在途操作并保留表单。从工作台另开的停靠面板和嵌入面板各有自己的表单。
- **手机** 显示面板按钮，点开后按[面板类型](#固定展示方式)进入全屏页或底部抽屉，返回时回到主区。两端的 `web` 页面都只显示按钮，用户主动打开后才会加载。
- **独立授权** 同一布局不能重复嵌入同一入口。面板和布局至少要有一个共同平台。可选面板未授权或不适用当前平台时跳过，只含面板的替换若无可用项则显示原主区。面板只使用自己的操作和表单，拿不到主区的会话、终端内容和外层表单。恢复内置布局会释放嵌入的表单。

## 声明控件

`inline` 和 `view` 各自是一棵控件树，都从一个带 `kind` 的对象开始。各棵树默认独立保存表单值，同一棵树内表单字段的 `id` 不能重复。输入框、开关和下拉框可用 `shared` [跨入口共享选项](#跨入口共享选项)。

| `kind` | 字段与行为 |
| --- | --- |
| `stack`、`row` | 垂直或水平排列，`children` 是非空节点数组 |
| `title`、`text`、`badge`、`code` | `text` 分别显示为标题、正文、短标签、代码 |
| `input` | `id`、`label`，可选 `placeholder`、`initial` 字符串和 `multiline` 布尔值。初值默认空文本 |
| `toggle` | `id`、`label`，可选布尔值 `initial`，默认关闭 |
| `select` | `id`、`label`、`options` 非空单行字符串数组，选项不重复。`initial` 须在选项中，默认首项 |
| `shared` | 用 `key` 选择本插件共享的文本、开关或下拉选项，用 `label` 标明含义。只读显示，需 2.10 |
| `store` | 以 `key` 选择[结构化状态](#展示结构化状态)，`label` 说明含义，可用 `path` 选取 JSON 中的值。只读显示，需 2.11 |
| `button` | `label`、`action` 和可选的 `input` 文本。点击运行 WASM 或 JavaScript 包中已声明的手动操作。从 2.8 起可用 `publish` 让其他入口显示结果 |
| `reset` | `label`。把本表单恢复到默认值，清空本地结果和提示，保留已发布的结果。需 2.8 |
| `list`、`table`、`tree`、`chart` | 列表、表格、折叠树和图表。需 2.8，可显示固定数据、操作结果、同一插件的共享结果或原位置上的数组。2.11 起还可显示结构化状态中的数组。见[展示数据和联动](#展示数据和联动) |
| `host` | `label`、`operation`，可选 `input` 和 `field`。用户点击后由 Marcel 处理，[操作列表](#宿主操作按钮)适用于各类插件 |
| `state` | `signal` 指定要[实时显示的状态](#实时显示状态)，需 2.7 |
| `native` | `id` 选择[布局](#调整主界面和对话布局)中要保留的宿主控件。对话输入区与消息流需 2.7，单条消息与主区需 2.9，主导航需 2.17 |
| `pane` | 用面板入口的 `id` [在工作区嵌入面板](#在工作区嵌入面板)，需 2.9 |
| `open` | `label`，仅用于 `inline`，点击打开本入口的页面 |
| `output` | 显示最近一次操作返回的文本。未放置 `output` 和显示本表单操作结果的数据控件时，宿主在这棵控件树末尾附上非空结果 |
| `progress` | `label` 和字符串 `value`，按 0 到 100 的百分比显示，如 `"{{result.percent}}"` |
| `content`、`source` | 分别显示包裹的原组件、宿主本地展示的正文或字段 |
| `slot` | `id` 为本树内唯一的子位置标识，供其他插件添加内容 |

### 让按钮处理输入

`text`、控件的 `label`、输入提示 `placeholder`、按钮的 `input` 和进度条的 `value` 可用双花括号插值。初值和下拉选项按原样显示。

- `{{values.size}}` 读取表单字段，`{{context.size}}` 读取当前位置提供的大小。两者的点号后面是完整字段名。
- `{{output}}` 是最近写入结果区的文本。`{{result}}` 是将原文按 JSON 解析得到的值，解析失败时使用原文。`{{result.items.0.title}}` 可读第一项的标题，找不到字段时显示空文本。
- 省略 `button.input` 时，传入包含位置数据和表单值的 JSON **字符串**，例如 `{"context":{},"values":{"size":"100"}}`。填 `""` 则传空字符串。自定义模板按文本替换，不会自动为字符串加 JSON 转义。声明了 `services` 时，这段字符串仍放在[多步操作](plugin-api.md#多步操作)首轮的 `input` 里。

表单输入修改后，宿主会标明当前显示的是上次的结果。操作失败或取消时保留上次成功结果，方便核对。对话中滚动离开正在运行的插件行不会取消操作。表单和结果按消息和插件修订临时保留在当前视图，缓存容量有限，离开视图或换包后不保证恢复。

### 展示数据和联动

在 `api: "^2.8"` 的包中给数据控件填写 `label`，再选择数据来源。

- 给 `data` 填固定数组。纯界面插件也能用。此时不填写 `path` 或 `channel`。
- 省略 `data`、`channel` 和 `from` 时，读取本表单最近一次成功的 JSON 操作结果。结果本身可以是数组，也可以用 `path` 指定数组所在的字段，例如 `"/items"`。路径遵循 JSON Pointer，`~0` 表示 `~`，`~1` 表示 `/`。
- 填写 `channel` 时，改为显示本机同一插件、同一修订的手动按钮用 `publish` 发布的结果。仍可用 `path` 取数组。共享结果只供原生控件显示，不进入模板、脚本、表单值或子插件。频道按插件隔离，不能读取其他插件的同名频道。
- 使用 `from: "store"` 和 `store` 时，从[结构化状态](#展示结构化状态)取数组。需接口 2.11。
- 只在 `agent.message.body`、`agent.tool.body`、`agent.card` 的 `inline` 中，可用 `from: "source"` 从原内容选择数组。例如 `{"kind":"chart","label":"延迟","variant":"line","from":"source","path":"/fields/latency"}`。宿主就地绘制，原文不进入模板、按钮参数或共享结果。此时不可填写 `data`、`channel`、`field` 或 `selectKey`。找不到数组或无法解析 JSON 时保留原内容。

| 控件 | 数组中的每一项 | 操作 |
| --- | --- | --- |
| `list` | 字符串或带 `label` 的对象，可加 `detail`、`value` | 可用 `field` 指向本表单未声明 `shared` 的文本输入框。点 **填入** 写入该项的 `value`，省略时写入名称 |
| `tree` | 同列表，对象还可嵌套 `children` 数组 | 点有子项的行展开，再点收起。可用 `field` |
| `table` | 对象。另在控件上声明非空 `columns` 数组。每列用 `key` 选一个不重复的字段，用 `label` 写列名 | 要回填时同时设置 `field` 和 `selectKey`，后者须为已显示的列 |
| `chart` | 数字或 `{"label":"上午","value":12}` 这样的数据点 | 在控件上选 `variant: "line"` 或 `"bar"`。密集数据按段保留峰谷，展开 **查看数据** 可逐页核对所有读数 |

例如，下面的页面让用户刷新设备列表和负载曲线。手动操作 `refresh` 返回 `{"devices":[{"name":"节点 A"}],"load":[12,30,18]}` 的 JSON 文本。点 **填入** 只修改输入框，提交仍需另点操作按钮。

```json
{
  "kind":"stack",
  "children":[
    {"kind":"input","id":"target","label":"设备"},
    {"kind":"button","label":"刷新","action":"refresh","publish":"metrics"},
    {"kind":"table","label":"设备列表","path":"/devices","columns":[{"key":"name","label":"名称"}],"field":"target","selectKey":"name"},
    {"kind":"chart","label":"负载","path":"/load","variant":"line"},
    {"kind":"reset","label":"重置"}
  ]
}
```

在同一插件的另一个入口放上 `{"kind":"chart","label":"负载","channel":"metrics","path":"/load","variant":"line"}`，成功刷新时两处一起更新。状态栏等单行位置先显示摘要，点按后电脑弹窗、手机底部抽屉展示详情。没有自动请求。失败或取消保留上一份成功结果。频道仅临时保存在内存，入口授权变化、换包、退出或缓存回收后可能清空。

同一棵控件树含会话、终端或文件操作时不能使用 `publish`，避免把用户只授权本表单读取的内容转交其他入口。通知、菜单和打开本插件页面仍可与发布按钮放在一起。订阅频道的控件不能使用 `field`。需要跨插件协作时请用[插件间调用](plugin-composition.md#调用服务)。

### 跨入口共享选项

例如，在工作台输入关键词、切换任务视图，状态栏会同步显示筛选条件。在电脑上关闭再打开面板，或在手机上返回后重新打开页面，仍可沿用刚才的输入。

用 `api: "^2.10"`，为下列两个入口分别声明 `ui:tasks`、`ui:summary` 权限，把这两项放入清单的 `ui` 数组。

```json
[
  {
    "id":"tasks","slot":"app.workspace","label":"任务视图",
    "view":{"kind":"stack","children":[
      {"kind":"input","id":"query","shared":"tasks.query","label":"查找任务"},
      {"kind":"select","id":"filter","shared":"tasks.filter","label":"显示","options":["全部","进行中","已完成"]},
      {"kind":"toggle","id":"compact","shared":"tasks.compact","label":"紧凑排列"},
      {"kind":"reset","label":"恢复默认"}
    ]}
  },
  {
    "id":"summary","slot":"app.status","label":"当前视图",
    "inline":{"kind":"row","children":[
      {"kind":"shared","key":"tasks.query","label":"关键词"},
      {"kind":"shared","key":"tasks.filter","label":"任务"}
    ]}
  }
]
```

- **键入即共享**　输入框中的文字会立即出现在同一范围内的其他已授权入口。可编辑的共享字段也会进入各自的表单，提交时可以随其他输入一起发给插件，例如上面的 `{{values.query}}`。**请勿在共享输入框中输入密码、密钥等敏感内容。**
- **双向联动**　在另一个入口也放 `input`、`select` 或 `toggle` 并填写相同的 `shared` 标识，改动任一处就能更新其他位置。各表单的 `id` 可以不同，同一标识的控件类型、选项及顺序、实际初值必须一致。共享文本默认空串，单行初值不能包含换行。多行输入请在每个同名输入框中都写 `"multiline":true`。重置会同时还原本表单里可编辑的共享字段。
- **只读显示**　`kind: "shared"` 的 `key` 要对应本包中的共享字段。若当前范围内没有获准使用的对应控件，会显示 **未设置**。只读节点不会在表单里增加字段。模型名称位置不支持这类节点。
- **生效范围**　只在本窗口中同一插件的同一修订内共享。应用与设置入口互通，对话、终端和文件入口按各自目标隔离。目标不可用时保留本地表单。子位置不继承父入口的选项。选项保存在内存里，更新插件、变更授权、关闭窗口或手机系统回收进程后可能丢失，不会同步到其他设备。
- **放置控件**　请让写入和显示控件在目标平台上处于同一范围。例如，在工作台中输入的查询词不会出现在对话卡片里，文件菜单和独立预览也可能对应不同目标。
- **数据边界**　共享字段只能在安装包中静态声明。键入和选择本身不会调用插件。宿主原文、操作结果、脚本以及列表、树、表格的回填都不能写入共享字段。要公开展示按钮结果，请用[共享结果频道](#展示数据和联动)。

### 展示结构化状态

例如，插件把任务进度写成 `{"status":"运行中","samples":[22,37,54]}`。状态栏可以只显示“运行中”，工作台同时用曲线展示进度。两处读取同一份数据，打开页面不需要再运行任务。

把以下字段合并到带 WASM 或 JavaScript 模块的插件清单中，保留原有操作和权限。再让模块按[结构化状态协议](plugin-api.md#结构化状态)写入 `jobs`。示例把状态权限列为可选，使用时需要授予。

```json
{
  "api":"^2.11",
  "permissions":{"required":["ui:summary","ui:history"],"optional":["store:jobs"]},
  "services":{"stores":[{"id":"jobs","name":"任务进度"}]},
  "ui":[
    {
      "id":"summary","slot":"app.status","label":"任务状态",
      "inline":{"kind":"store","label":"任务","key":"jobs","path":"/status"}
    },
    {
      "id":"history","slot":"app.workspace","label":"任务详情",
      "view":{"kind":"chart","label":"进度","variant":"line","from":"store","store":"jobs","path":"/samples"}
    }
  ]
}
```

- **读一个值**　`kind: "store"` 用 `key` 指定标识。文字直接显示，对象和数组按 JSON 显示。`path` 使用 JSON Pointer，省略或填 `""` 读取整个值。尚无记录时显示 **未设置**，找不到指定路径时显示 **未找到字段**。
- **读一组数据**　给列表、表格、树或图表同时填写 `from: "store"` 和 `store`。所选值必须是符合[控件格式](#展示数据和联动)的数组。空数组显示 **暂无数据**。不能同时填写 `data`、`channel`、`field` 或 `selectKey`。
- **授权**　标识来自本包的 `services.stores` 或 `services.storeImports`。本插件需要 `store:<id>`，持久化另需 `storage.local`。要[在插件之间共享状态](plugin-composition.md#在插件之间共享状态)，还需发送方授权共享，接收方授权 `require:<id>`、`store.read:<id>` 并在本机选定服务。权限不足或连接失效时，请检查[本机授权和连接](plugin-development.md#在本机共享插件状态)。
- **只读范围**　安装包须静态声明控件，动态目录、模型名称和 HTML 页面不能添加。显示的值不会进入界面模板、脚本、按钮参数、表单或子位置，也不会把原消息、工具输出等宿主内容自动写入状态。

## 实时显示状态

例如，想让用户在状态栏看到当前连接数，可在 `ui` 数组中加入下面一项，申请入口权限 `ui:online` 和状态权限 `state:connections`。连接、断开时数字会自动更新，无需脚本、定时器或网络请求。

```json
{
  "id": "online", "label": "在线会话", "slot": "app.status",
  "inline": {"kind":"state","signal":"connections"}
}
```

| `signal` | 申请的权限 | 用户看到的内容 |
| --- | --- | --- |
| `platform` | `state:platform` | 本机操作系统，如 Windows、Android |
| `theme` | `state:theme` | 当前界面的浅色或深色 |
| `connections` | `state:connections` | 已连接的会话数，正在连接和已断开的会话不计入 |
| `tasks` | `state:tasks` | 运行中任务总数，含等待审批的任务 |
| `currentTask` | `state:currentTask` | 当前任务的状态，如空闲、运行中、等待审批或正在停止 |

`state` 可放在支持该控件的 `inline` 或 `view` 中，不能放在模型名称或 HTML 页面中。把非必需的状态权限放在 `permissions.optional`，用户未授权时控件显示 **未授权**，其他控件仍能用。同一状态的多个控件共用一项权限。每个入口单独检查，子位置不会沿用父入口的授权。

状态只由 Marcel 显示，不进入 `context`、`values`、模板、脚本或手动操作。插件得不到会话标识、主机地址、任务内容或原始设置。若需要用户主动获取任务进度再参与计算，使用 `host:task.status` 和对应的[操作按钮](#对话操作)。

## 配色和入口图标

一个 `app.theme` 入口提供一套配色。下面这项只需申请 `ui:night`。用户授权后，在电脑或手机的 **设置 → 外观与终端 → 应用主题 → 插件配色** 选中 **静夜** 才会换色。选 **恢复原配色** 可退回之前的设置。

```json
{
  "id": "night", "slot": "app.theme", "label": "静夜", "icon": "palette",
  "theme": {"bg":"#101020","card":"#202030","textHeading":"#fefefe","accent":"#7389fa"}
}
```

- 四种颜色分别是外框、卡片、标题和主色，全部使用 `#RRGGBB`。标题须同时比两种底色更亮或更暗，与两者的对比度均至少为 4.5∶1。Marcel 自动生成其余中性色和终端配色，不接受自定义 CSS、图片或脚本。
- 配色入口不填 `inline`、`view`、`web`、`key`、`presentation` 或 `shortcut`。提供多套配色时分别声明入口。选择只记在本机，绑定到这次安装的修订。停用、修改权限、卸载或换包后恢复原配色，重新授权后需再次选用。
- `icon` 也可以加到页面入口，例如给工具页填 `"icon":"wrench"`。工作台、标签、菜单、独立设置分类等位置使用宿主的[内置图标名](../src/lib/pluginUiAssets.json)，不接受网址或 SVG。图标随入口一起授权，不能改变宿主的审批、恢复和来源标记。

## 宿主操作按钮

例如做一个草稿编辑器。连接成功后，在对话输入区点 **修改草稿**，确认读取后编辑文字，确认替换后仍由用户决定是否发送。下面是可独立压缩安装的 `manifest.json`。

```json
{
  "formatVersion": 1,
  "id": "example.draft-ui",
  "name": "草稿编辑器",
  "version": "1.0.0",
  "api": "^2.5",
  "runtime": "ui",
  "platforms": ["windows", "android"],
  "permissions": {
    "required": ["ui:edit", "host:draft.read", "host:draft.replace"],
    "optional": []
  },
  "ui": [{
    "id": "edit",
    "slot": "agent.input.left",
    "label": "修改草稿",
    "view": {
      "kind": "stack",
      "children": [
        {"kind":"host","operation":"draft.read","label":"读取当前草稿","field":"body"},
        {"kind":"input","id":"body","label":"编辑内容","multiline":true},
        {"kind":"host","operation":"draft.replace","label":"替换当前草稿","input":"{{values.body}}"}
      ]
    }
  }]
}
```

### 参数、授权和返回值

- 每个 `operation` 对应一项 `host:<operation>`，多个按钮可共用同一权限。还须授予所在入口的 `ui:<id>`。只在一端出现的操作通常放在 `permissions.optional`，以免另一端无法安装。
- 必需操作在本机至少要有一个能提供操作对象的入口。例如电脑把 `draft.read` 放在输入区，手机只放在工作台，手机就不能安装该版本。若改为可选，手机仍可安装，读取草稿的开关和按钮不可用。暂时没有终端选区、任务或连接不影响安装。
- `host` 可放在允许按钮的 `inline` 或 `view` 中。用户亲自点击后，Marcel 展示实际操作，需要确认时还会显示操作对象或参数。取消确认不会改写表单。按钮不可用时，请核对授权、所在位置及连接状态。切换会话、目录或文件后，应从新位置重新打开。
- 从 2.6 起，未常驻授权的可选操作可以在用户点击后申请一次性授权。在有明确宿主目标的入口，可把选择保留到本次会话结束。仅限该入口、操作、目标和安装修订。用户随时可撤销。敏感内容、远端操作和可能计费的请求仍逐次核对。临时确认不会加入插件的 `grants`，也不能由脚本自行取得。
- `input` 是传给宿主的**字符串**，默认空串。可使用上面的[模板](#让按钮处理输入)。引用 `{{output}}` 或 `{{result.*}}` 时先得到有效结果，修改输入后须重新计算。
- 结果默认进入 `output`。指定 `field` 时，只写入当前控件树内该 `id` 且未声明 `shared` 的文本输入框，可再用 `{{values.body}}` 传给手动操作。表中注明 JSON 的结果也是文本，写到 `output` 后可用 `{{result.name}}` 等读取字段。无特别标注的写操作返回状态提示。
- 写操作使用 `{{output}}` 或 `{{result.*}}` 时，不能再次把自身刚返回的状态提示当作输入。比如用整理结果替换草稿后，先生成新结果，再次点击才会替换。
- 脚本、WASM 和子位置都不能代替用户触发按钮。打开其他页面也不会把当前的会话、文件、表单或操作权限传过去。需要传给另一个插件时，按[插件协作](plugin-composition.md)明确声明数据去向。

### 对话操作

在已连接且可交互的主对话中，可从 `agent.input.left`、`agent.input.right`、`agent.message.body` 或 `agent.message.after` 使用。从 2.7 起，`agent.composer` 和 `agent.timeline` 也能使用对话操作。只有单条消息的两个位置支持 `chat.read` 和 `chat.quote`。

| `operation` | `input` | 用途和结果 |
| --- | --- | --- |
| `draft.read` | 留空 | 返回当前草稿纯文本，不含附件或技能 |
| `draft.insert` | 非空文本 | 在光标处插入文字，有选区时插到末端，不删除已选文字 |
| `draft.replace` | 文本 | 替换草稿正文，保留附件和技能 |
| `draft.attach` | 留空 | 打开系统选择器，把所选附件加入草稿。插件得不到文件名、路径或内容 |
| `chat.read` | 留空 | 只限消息位置。确认后返回这一条用户或助手正文，不含附件、技能、思考和工具输出 |
| `chat.quote` | 留空 | 只限消息位置。将这条消息引用到草稿，正文不回传 |
| `chat.send` | 非空纯文本 | 在已建对话提交这段文字，不附带当前草稿。排队时使用出队时的模型和模式，提交成功不代表收到了回复 |
| `task.status` | 留空 | 返回 JSON，如 `{"status":"executing","stopping":false,"completed":1,"total":3}`。后两项是已完成计划数和总计划数，无计划时均为零 |
| `task.cancel` | 留空 | 请求停止点击时的主任务，不会改为停止后来启动的任务 |
| `model.list` | 留空 | 已建对话可用。返回本机已启用渠道的模型列表，如 `[{"name":"示例模型","current":true}]`，不联网，不含地址和凭据 |
| `model.ask` | 非空纯文本 | 已建对话可用。用当前模型单独询问，返回公开回复，不附对话历史、附件、工具或用户配置的 `extra_body`。可能产生费用 |
| `memory.search` | 非空关键词 | 已建对话可用。在当前记忆库的全局、分组和机器范围查询，返回文本 |
| `memory.add` | 记忆正文 | 已建对话可用。写入当前机器范围，首行前 60 字作为标题。超过 600 字仅注入标题，正文最多 2000 字 |

读取或写入记忆前，请在确认窗口核对当前对话使用的记忆库。切换组合、记忆插件或账号后，先前的确认失效，需要重新发起操作。当前记忆库不可用时，Marcel 不会把内容改发给其他记忆库。

### 终端和文件操作

终端操作从在线终端的 `terminal.toolbar`、`terminal.tab`、`terminal.menu` 使用。SFTP 操作从当前所选项的 `files.menu`、`files.preview` 使用。文件操作不接受主机或路径参数。

| `operation` | `input` | 用途和结果 |
| --- | --- | --- |
| `terminal.selection` | 留空 | 确认后只返回当前选中的终端文字 |
| `terminal.insert` | 命令文本 | 打开宿主编辑框供核对和复制，返回复制状态。不会把命令写进交互终端，也不会将修改内容交给插件。执行命令须单独使用 `terminal.execute` 按钮 |
| `terminal.execute` | 命令文本 | 经命令风险规则检查，直接拒绝的命令不能执行，其他命令均须用户确认。返回执行状态或退出码，不回传命令输出 |
| `terminal.inspect` | 含 `command` 和 `fields` 的 JSON 文本 | 2.6 起。核对命令及指标名后执行，再由用户决定是否分享结果，如 `{"exitCode":0,"values":{"load":0.42,"ready":true}}` |
| `files.selection` | 留空 | 返回单项信息，如 `{"name":"a.txt","extension":"txt","isDirectory":false,"size":120}`。目录省略大小，不含路径 |
| `files.preview` | 留空 | 按现有打开规则显示图片或文本编辑器，不把内容交给插件 |
| `files.upload` | 留空 | 用户选择本机文件，上传到所选目录。选中普通文件时上传到其所在目录 |
| `files.download` | 留空 | 下载选中的普通文件，由用户选择保存位置 |
| `files.list` | 留空 | 2.6 起。核对后列出手选目录的直接子项，返回 JSON 数组。各项含 `name`、`isDirectory`、`isSymlink`，普通文件可含 `size`。不会读正文，结果超过 1 MiB 会报错 |
| `files.mkdir` | 一个新名称 | 2.6 起。在手选远程目录下新建子目录，目标已存在则失败 |
| `files.rename` | 一个新名称 | 2.6 起。在同一远程目录内改名。不能移动、覆盖、改根目录名或跟随符号链接 |

`terminal.inspect` 的 `fields` 为非空数组，名称只用英文字母、数字、点、短横线和下划线，不能重复。标准输出须为不超过 64 KiB 的单个 JSON 对象。只采集指定的顶层数字或布尔值。缺少指定字段、重名、无效类型或命令收到终止信号时不交付。标准错误、其他字段和命令原文输出都不会交给插件。拒绝分享不会撤销先前的命令。

文件操作只接受本次选中的对象。新名称不能含路径或控制字符。写入前会核对当前连接、选择和授权，取消等待后请刷新目录确认结果。

运行命令会使用独立 SSH 通道，不继承当前终端的工作目录和环境，也不会代填 sudo 密码。命令可以包含换行和制表符，不能含其他控制字符或双向控制符。上传下载返回是否进入队列，完成情况在**传输中心**查看。取消等待无法撤回已提交的远端操作。

### 页面和菜单

以下三项可放在任何支持按钮的位置。工作台、设置、工具卡片和插件发布的子位置只支持这三项宿主操作，不会继承其他入口的对话、终端或文件。

| `operation` | `input` | 用途和结果 |
| --- | --- | --- |
| `ui.open` | 同插件的另一个入口 `id` | 打开本机已授权且有页面的入口，不能跳到 `plugin:` 子位置。不改变结果和表单 |
| `ui.menu` | 非空 JSON 数组文本，如 `["今天",{"label":"明天","value":"tomorrow"}]` | 每项可为非空字符串或含 `label` 和 `value` 的对象。选中时返回该字符串或 `value`，不会自动执行下一步 |
| `ui.notify` | 非空文本 | 显示应用内通知，不改变结果和表单 |

## 就地展示结果字段

在 `agent.message.body`、`agent.tool.body` 和 `agent.card` 的 `inline` 中，可用 `{"kind":"source","path":"/details/count","format":"badge"}` 显示 JSON 正文里的计数。`path` 用 JSON Pointer，`~0` 代表 `~`，`~1` 代表 `/`。省略或留空取全文，字段取不到时保留原内容。`format` 可选 `text`、`code` 或 `badge`。`source` 只在原位置展示内容，不能将它插进模板或按钮参数，也不会交给脚本、WASM 和子位置。要将某条普通消息正文填入表单，须另行使用 `chat.read`，由用户确认。工具输出没有这个操作。

例如[文本计数](../examples/plugins/text-meter-go/manifest.in.json)将 `key` 写成 `plugin:example.studio-rust:text-stats`。授权它的字词统计卡片后，展开[离线小工坊](../examples/plugins/studio-rust/README.md)的成功统计结果，即可看到新排版。点 **查看原内容** 可以核对原结果。

### 插件会话卡片

从 2.8 起，本插件的 [Agent 工具](plugin-api.md#声明工具)可以在结果中附一张卡片。桌面和手机都会将它留在折叠的工具步骤外。重新打开或分叉对话仍能看到当时的报告，打开历史不会重新执行工具。

例如，已有工具的插件可在 `ui` 数组加入以下入口，声明并取得 `ui:report` 权限，另在 `actions` 中声明 `refresh`。只希望显示报告时可省略按钮和手动操作。

```json
{
  "id": "report", "slot": "agent.card", "key": "weekly", "label": "每周巡检",
  "mode": "replace",
  "inline": {
    "kind": "stack",
    "children": [
      {"kind":"source","path":"/fields/status","format":"badge"},
      {"kind":"chart","label":"每日延迟（毫秒）","variant":"line","from":"source","path":"/fields/latency"},
      {"kind":"button","label":"再检查","action":"refresh","input":"{{context.cardRef}}"}
    ]
  }
}
```

工具的最后一步可以这样返回。

```json
{
  "result": {
    "text": "巡检完成，服务正常。",
    "card": {
      "type": "weekly", "ref": "week-3", "title": "第三周巡检",
      "text": "服务正常，最近三天的延迟为 32、25、28 毫秒。",
      "fields": {"status":"正常","latency":[32,25,28]}
    }
  }
}
```

- 外层 `text` 是工具正文。卡片可和工具附件一同交付，卡片本身不发给模型，也不会自动分享给结果处理插件。只返回卡片且没有工具正文或文件时，宿主会拒绝结果。
- `card.type` 必须匹配本机已授权入口的 `key`。只有该插件当前安装修订的入口可以渲染卡片。没有授权时请直接返回普通结果。用可选入口兼容单端界面时，另一端同样如此。
- `title` 是单行标题，`text` 是可独立阅读的纯文字，两者必填。宿主始终显示标题和插件标识。搜索原文、停用、卸载、修订变化或同步到没有匹配入口的设备时，仍保留静态正文。支持卡片之前的版本仍可阅读普通工具正文。
- 可选的 `ref` 用于区分同类型卡片。类型、引用和字段名都采用插件标识符格式。上例点击按钮只发送 `week-3`，返回内容显示在本卡内，不改写存档。省略按钮的 `input` 时，位置数据仅含 `cardType` 和可选的 `cardRef`。引用是公开标识，不能拿来证明访问权限。
- `source` 只能读取 `/type`、`/title`、`/text` 及可选的 `/fields`。展示字段支持字符串、数字、布尔值、数组与对象。宿主拒绝自填插件来源、操作、路径、文件句柄、附件字节及可识别的凭据等内容。卡片会随对话保存和同步，请只填适合公开展示的内容。

## 在自己的页面开放子位置

例如 `example.transfer-rust` 在页面底部放入 `{"kind":"slot","id":"tools"}`。另一个插件可以把入口的 `slot` 写成 `plugin:example.transfer-rust:tools`。两边分别安装、分别授权。父页面未显示时，子位置也不会出现。子插件拿不到父页面的表单、操作结果或授权。同一个根节点下，每个入口只展开一次，避免两个插件相互嵌套时反复显示。参考[权限换算](../examples/plugins/mode-rust/manifest.in.json)。

## 打开页面与快捷键

### 固定展示方式

以下入口只填 `view` 或 `web`，省略 `inline` 和 `presentation`。同一个入口可直接用于两端，宿主会选择合适的展示方式。

| 位置 | Windows | Android |
| --- | --- | --- |
| `app.workspace.tab` | 工作台 → 工作区标签页 | 工作台 → 工作区标签页，返回键先退出当前控件，再收起工作区 |
| `app.panel.right` | 工作台 → 右侧面板，停靠在主区右侧 | 工作台 → 全屏面板，以全屏页打开 |
| `app.panel.bottom` | 工作台 → 底部面板，停靠在主区下方 | 工作台 → 底部面板，以底部抽屉打开 |
| `settings.category` | 设置侧栏 → 插件设置，可按入口名称、插件名或标识搜索 | 设置首页 → 插件设置，系统返回键退出 |

例如，在 `ui` 数组中添加 `{"id":"notes","slot":"app.panel.right","label":"笔记","icon":"book","view":{"kind":"input","id":"memo","label":"内容","multiline":true}}`，再申请 `ui:notes`。电脑上可以边看主区边记笔记，手机上点同一项会打开全屏编辑区。

工作区标签和电脑上的两组停靠面板各自保留已打开的标签。切换标签或收起工作区时，会取消该页进行中的操作，保留表单和已显示的结果。关闭标签、撤权或换包会释放对应页面。标签只保留到退出应用，不同步。手机的全屏面板和底部抽屉在返回关闭后释放。打开独立设置分类不会提交或丢弃尚未保存的应用设置。

### 自选展示方式

有页面才能指定 `presentation`。手机可用系统返回键退出。按钮在小屏上要留足点击空间，避免依赖鼠标悬停。

| `presentation` | Windows | Android | 省略时默认采用此方式的位置 |
| --- | --- | --- | --- |
| `page` | 全页 | 全屏 | `app.workspace`、`settings.page` |
| `panel` | 侧面板 | 全屏 | `app.sidebar` |
| `float` | 浮窗 | 底部抽屉 | `app.floating` |
| `dialog` | 对话框 | 底部抽屉 | 其他位置 |

`app.*` 的页面可声明桌面 `shortcut`，如 `Alt+J` 或 `Mod+Shift+Y`。按 `Mod+`、`Alt+`、`Shift+` 的顺序选用修饰键，至少包含 Mod 或 Alt，最后是一个大写英文字母或数字。Windows 的 Mod 是 Ctrl。编辑文字、使用终端、有弹窗、按键被保留或多个入口占用同一按键时，仍可用可见入口打开。手机也从该入口进入。

## 自定义 HTML 页面

参照[计数器](#只用一个清单做插件)，用 `web` 对象自定义页面。各类插件都能使用 `data-event` 在本页处理点击。`data-action` 可调用 WASM 或 JavaScript 包声明的手动操作。`web.script` 必须随安装包提供，只控制当前页面，和 `javascript` 包的 `plugin.js` 分开运行。

- `html` 必填，和可选的 `script` 至少一项有内容。支持常用布局、文字、表格和表单控件，样式写在 `css`。可用 `var(--color-fg)`、`var(--color-surface)` 等跟随应用主题。页面不能跳转或加载外部资源。请勿使用内联事件、`style` 属性和 `<script>` 标签。可用标签和属性见[控件列表](../src/components/plugins/pluginWebMarkup.tsx)。
- `script` 提供同步的 `render({html, context, values, result, output, event})`，返回 HTML 字符串。首次打开收到 `mount`，点击 `<button data-event="add">` 收到 `add`。每次手动操作成功时收到 `result`，即使结果和上次相同。脚本可以保留本页变量，关页后释放。
- 展示不可信文本时先做 HTML 转义，或用 `<output></output>` 显示纯文本结果。没有脚本也没有 `<output>` 的页面，宿主会在下方显示非空的操作结果。使用脚本时由 `render` 决定呈现方式。
- `input` 支持 `text`、`search`、`number`、`range` 和 `checkbox`，还支持 `textarea` 和显示为单选组的 `select`。字段按 `name` 识别，省略时用 `id`。字段名不能重复。复选框提供布尔值，其他字段提供字符串。
- 要调用前面的估算操作，在 `web` 中增加 `"actions": ["duration"]`，并在 HTML 中放 `<button data-action="duration" data-input="100 MiB 20 Mbps">估算</button>`。只有用户点击才会运行。一个按钮只选 `data-action` 或 `data-event`。`data-input` 支持与声明式按钮相同的模板，省略时同样传入 JSON 字符串。
- 脚本运行在独立的 QuickJS 环境，不提供 DOM、浏览器存储、网络、文件或宿主命令。启动和每次渲染各有 500 毫秒预算，堆上限 16 MiB，栈上限 512 KiB，单次返回最多 256 KiB 的 UTF-8 HTML。页面解析上限为 4096 个元素和 64 层嵌套。运算量较大时，让按钮调用 WASM 处理。参考[权限换算页面](../examples/plugins/mode-rust/)。
