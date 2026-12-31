# 插件界面开发指南

从接口 **2.4** 起，一个插件包可以改动现有界面，也可以打开自己的工具页。先选用户会用到它的位置，再选呈现方式。表单和按钮可直接用宿主控件。需要自定义排版和交互时，可以在独立页面使用 HTML、CSS 和 JavaScript。

只做界面或在页面中处理数据，用 `runtime: "ui"` 就足够。需要 Go、Rust 手动操作或已授权的服务时，选择 `runtime: "wasm32-wasip1"`，在清单旁放入 `plugin.wasm`。两种包的清单都包含界面源码，最多 64 KiB。完整包格式见[本机插件接口](plugin-api.md#插件包)。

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

纯界面包至少提供一个 `ui` 入口，只申请 `ui:<id>` 权限。省略 `actions`、`services`、`modelProvider`、`bufferBytes` 和 `moduleSha256`。也可把上面的 `web` 换成 `"view": {"kind":"text","text":"你好"}`，完全不写脚本。更完整的双向换算示例见[时间戳换算](../examples/plugins/timestamp-ui/manifest.json)。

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
- 只做展示时可以省略 `actions`。按钮使用本插件已有的手动操作，不能借用别的插件的权限。修改权限、停用或换包对账号数据也有影响，详见[管理说明](plugin-development.md#更新回退与卸载)。

## 选择位置

| 要改哪里 | `slot` | 用法 | 可用的 `context` 字段 |
| --- | --- | --- | --- |
| 输入框左右 | `agent.input.left`、`agent.input.right` | 添加 | 无 |
| 模型选择器名称 | `agent.model.label` | 包裹或替换 | `model` 显示名 |
| 用户或助手消息 | `agent.message.after`、`agent.message.body` | 在末尾添加，或包裹、替换正文 | `role` |
| 工具卡 | `agent.tool.after`、`agent.tool.body` | 在卡片后添加，或包裹、替换成功结果的正文 | `tool` |
| 终端工具栏 | `terminal.toolbar` | 添加 | 无 |
| 终端标签栏、操作菜单 | `terminal.tab`、`terminal.menu` | 打开页面 | 无 |
| 文件菜单、预览 | `files.menu`、`files.preview` | 从菜单打开页面，或包裹、替换预览 | `extension`、`isDirectory`、可用时的 `size` 字节数 |
| 设置页 | `settings.page` | 打开页面 | 无 |
| 侧边栏、工作台、命令、浮动入口 | `app.sidebar`、`app.workspace`、`app.command`、`app.floating` | 打开页面 | 无 |
| 状态栏 | `app.status` | 添加 | 无 |
| 其他插件留出的子位置 | `plugin:<插件标识>:<子位置标识>` | 添加 | 无 |

只有消息、工具和文件位置支持按 `key` 精确匹配。省略时匹配该位置的所有类型。

- 消息填 `user` 或 `assistant`。工具填实际工具名，如 `web_search`。插件工具用稳定标识 `plugin:<插件标识>:<工具标识>`，不用猜宿主生成的名称。
- 文件填不带点的小写扩展名，如 `zip`，目录填 `folder`。图片预览位置是图片画布，其他文件或目录使用单项操作菜单中的信息卡。不会因此读入文件或接管编辑器。
- 搜索时宿主保留可定位的原文。工具审批、错误提示、附件和系统操作都由宿主保留。没有任何位置会把终端输出、会话凭据、文件名、路径或聊天草稿传给界面。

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

## 声明控件

`inline` 和 `view` 各自是一棵控件树，都从一个带 `kind` 的对象开始。每棵树独立保存表单值，表单字段的 `id` 不能重复。

| `kind` | 字段与行为 |
| --- | --- |
| `stack`、`row` | 垂直或水平排列，`children` 是非空节点数组 |
| `title`、`text`、`badge`、`code` | `text` 分别显示为标题、正文、短标签、代码 |
| `input` | `id`、`label`，可选 `placeholder`、`initial` 字符串和 `multiline` 布尔值。初值默认空文本 |
| `toggle` | `id`、`label`，可选布尔值 `initial`，默认关闭 |
| `select` | `id`、`label`、`options` 非空单行字符串数组，选项不重复。`initial` 须在选项中，默认首项 |
| `button` | `label`、`action` 和可选的 `input` 文本。仅供 WASM 包点击运行已声明的手动操作 |
| `open` | `label`，仅用于 `inline`，点击打开本入口的页面 |
| `output` | 显示最近一次操作返回的文本。省略时，宿主在这棵控件树末尾附上非空结果 |
| `progress` | `label` 和字符串 `value`，按 0 到 100 的百分比显示，如 `"{{result.percent}}"` |
| `content`、`source` | 分别显示包裹的原组件、宿主本地展示的正文或字段 |
| `slot` | `id` 为本树内唯一的子位置标识，供其他插件添加内容 |

### 让按钮处理输入

`text`、控件的 `label`、输入提示 `placeholder`、按钮的 `input` 和进度条的 `value` 可用双花括号插值。初值和下拉选项按原样显示。

- `{{values.size}}` 读取表单字段，`{{context.size}}` 读取当前位置提供的大小。两者的点号后面是完整字段名。
- `{{output}}` 是手动操作返回的原文。`{{result}}` 是将原文按 JSON 解析得到的值，解析失败时使用原文。`{{result.items.0.title}}` 可读第一项的标题，找不到字段时显示空文本。
- 省略 `button.input` 时传入 `{"context":{…},"values":{…}}` 对应的 JSON **字符串**。填 `""` 则传空字符串。自定义模板按文本替换，不会自动为字符串加 JSON 转义。声明了 `services` 时，这段字符串仍放在[多步操作](plugin-api.md#多步操作)首轮的 `input` 里。

表单输入修改后，宿主会标明当前显示的是上次的结果。操作失败或取消时保留上次成功结果，便于下一步继续引用。对话中滚动离开正在运行的插件行不会取消操作。表单和结果按消息和插件修订临时保留在当前视图，缓存容量有限，离开视图或换包后不保证恢复。

### 就地展示结果字段

只在 `agent.message.body`、`agent.tool.body` 的 `inline` 中，可用 `{"kind":"source","path":"/details/count","format":"badge"}` 显示 JSON 正文里的计数。`path` 用 JSON Pointer，`~0` 代表 `~`，`~1` 代表 `/`。省略或留空取全文，字段取不到时保留原内容。`format` 可选 `text`、`code` 或 `badge`。正文和字段仅由宿主就地渲染，不能插进模板或按钮参数，也不会交给脚本、WASM 和子位置。

例如[文本计数](../examples/plugins/text-meter-go/manifest.in.json)将 `key` 写成 `plugin:example.studio-rust:text-stats`。授权它的字词统计卡片后，展开[离线小工坊](../examples/plugins/studio-rust/README.md)的成功统计结果，即可看到新排版。点 **查看原内容** 可以核对原结果。

### 在自己的页面开放子位置

例如 `example.transfer-rust` 在页面底部放入 `{"kind":"slot","id":"tools"}`。另一个插件可以把入口的 `slot` 写成 `plugin:example.transfer-rust:tools`。两边分别安装、分别授权。父页面未显示时，子位置也不会出现。子插件拿不到父页面的表单、操作结果或授权。同一个根节点下，每个入口只展开一次，避免两个插件相互嵌套时反复显示。参考[权限换算](../examples/plugins/mode-rust/manifest.in.json)。

## 打开页面与快捷键

有页面才能指定 `presentation`。手机可用系统返回键退出。按钮在小屏上要留足点击空间，避免依赖鼠标悬停。

| `presentation` | Windows | Android | 省略时默认采用此方式的位置 |
| --- | --- | --- | --- |
| `page` | 全页 | 全屏 | `app.workspace`、`settings.page` |
| `panel` | 侧面板 | 全屏 | `app.sidebar` |
| `float` | 浮窗 | 底部抽屉 | `app.floating` |
| `dialog` | 对话框 | 底部抽屉 | 其他位置 |

`app.*` 的页面可声明桌面 `shortcut`，如 `Alt+J` 或 `Mod+Shift+Y`。按 `Mod+`、`Alt+`、`Shift+` 的顺序选用修饰键，至少包含 Mod 或 Alt，最后是一个大写英文字母或数字。Windows 的 Mod 是 Ctrl。编辑文字、使用终端、有弹窗、按键被保留或多个入口占用同一按键时，仍可用可见入口打开。手机也从该入口进入。

## 自定义 HTML 页面

参照[计数器](#只用一个清单做插件)，用 `web` 对象自定义页面。两种包都能使用 `data-event` 在本页处理点击。要用 `data-action` 调用手动操作，需要 WASM 包。

- `html` 必填，和可选的 `script` 至少一项有内容。支持常用布局、文字、表格和表单控件，样式写在 `css`。可用 `var(--color-fg)`、`var(--color-surface)` 等跟随应用主题。页面不能跳转或加载外部资源。请勿使用内联事件、`style` 属性和 `<script>` 标签。可用标签和属性见[控件列表](../src/components/plugins/pluginWebMarkup.tsx)。
- `script` 提供同步的 `render({html, context, values, result, output, event})`，返回 HTML 字符串。首次打开收到 `mount`，点击 `<button data-event="add">` 收到 `add`。每次手动操作成功时收到 `result`，即使结果和上次相同。脚本可以保留本页变量，关页后释放。
- 展示不可信文本时先做 HTML 转义，或用 `<output></output>` 显示纯文本结果。没有脚本也没有 `<output>` 的页面，宿主会在下方显示非空的操作结果。使用脚本时由 `render` 决定呈现方式。
- `input` 支持 `text`、`search`、`number`、`range` 和 `checkbox`，还支持 `textarea` 和显示为单选组的 `select`。字段按 `name` 识别，省略时用 `id`。字段名不能重复。复选框提供布尔值，其他字段提供字符串。
- 要调用前面的估算操作，在 `web` 中增加 `"actions": ["duration"]`，并在 HTML 中放 `<button data-action="duration" data-input="100 MiB 20 Mbps">估算</button>`。只有用户点击才会运行。一个按钮只选 `data-action` 或 `data-event`。`data-input` 支持与声明式按钮相同的模板，省略时同样传入 JSON 字符串。
- 脚本运行在独立的 QuickJS 环境，不提供 DOM、浏览器存储、网络、文件或宿主命令。启动和每次渲染各有 500 毫秒预算，堆上限 16 MiB，栈上限 512 KiB，单次返回最多 256 KiB 的 UTF-8 HTML。页面解析上限为 4096 个元素和 64 层嵌套。运算量较大时，让按钮调用 WASM 处理。参考[权限换算页面](../examples/plugins/mode-rust/)。
