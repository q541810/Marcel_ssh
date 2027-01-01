# JavaScript 兼容指南

如果已有代码使用目录、`Buffer`、`fetch` 或异步文件接口，可以从插件接口 2.9 起在 [JavaScript 后端模块](plugin-api.md#javascript-模块)中开启 `js.compat`。Windows 和 Android 使用相同的内嵌运行环境。手机可以独立运行，设备上无需安装 Node.js、Bun 或额外 APK。联网功能仍需连接获准的服务。

在[清单](plugin-api.md#清单示例)中设置以下字段。只适配手机时，`platforms` 可以只填 `["android"]`。仅需原有同目录 `.js` 模块时，可以省略 `runtimeFeatures`，并按实际用到的能力保留较早的 `api` 范围。

```json
{
  "api": "^2.9",
  "runtime": "javascript",
  "runtimeFeatures": ["js.compat"],
  "platforms": ["windows", "android"]
}
```

**先核对依赖。** 下方列出的接口提供常用功能。依赖 `require`、`process`、原生扩展、同步系统文件访问或其他 Node.js 模块的代码需要调整。打包前把第三方代码编译为包内 ES 模块。宿主不会下载 npm 依赖、启动外部进程或连接电脑代为运行。自定义页面的 `web.script` 使用[独立的界面环境](plugin-ui.md#自定义-html-页面)。

## 打包与摘要

把清单和入口放在 ZIP 根目录。以下结构中，`plugin.js` 可写 `import { parse } from "./lib/parse.mjs"`，而 `lib/parse.mjs` 可写 `import { trim } from "../text.js"`。

```text
manifest.json
plugin.js
lib/parse.mjs
text.js
```

- 入口固定为 `plugin.js`，导出命名函数 `run(op, input, host)`。其他模块可用 `.js` 或 `.mjs`。源码使用不含空字节的 UTF-8。
- 包内路径用 `/` 分隔，区分大小写。每段只用 ASCII 字母、数字、点、短横线和下划线，不能留空或以点开头。ZIP 中不要放外层目录、隐藏文件、源码映射或 `package.json`。
- 静态导入要写全扩展名。相对路径从当前模块开始解析，`../` 不能越出包根。也可以直接导入[内置兼容模块](#兼容接口速查)。不支持动态 `import()`、网址导入或循环依赖。单条依赖链最多 64 层，含入口。

**计算 `moduleSha256`** 时只取最终写入 ZIP 的全部脚本，包含未引用的脚本，排除清单、目录条目和宿主内置模块。输出为 64 位小写十六进制。

- **单文件**　只有 `plugin.js` 时，直接对它的原始字节求 SHA-256。
- **多文件**　按完整包内路径的 ASCII 升序排列。上例的顺序为 `lib/parse.mjs`、`plugin.js`、`text.js`。每个脚本按「路径字节数、路径、源码字节数、源码」拼接，两个长度都用 4 字节小端无符号整数。对所有脚本拼成的整段字节求一次 SHA-256。含路径和长度在内的总输入不能超过 16 MiB。

在 Windows 上打包也要使用正斜杠，计算后不要再转换换行符。导入预览会编译包内全部脚本、检查静态依赖路径，不运行待安装包的顶层代码。确认启用时才核对具名导出、执行初始化并检查 `run`，所以通过预览后仍可能遇到缺少导出或初始化失败。

## 运行插件自己管理的代码

如果只想拆分包内文件，用静态 `import` 即可。想让用户在你的插件里选择、启用或更换处理脚本，从 2.14 起可用 `host.module`。外层仍是普通 JavaScript 插件，清单要有 `services`、`js.external` 和必需权限 `code.execute`。以下片段可合并到现有手动操作的清单中：

```json
{
  "api": "^2.14",
  "runtime": "javascript",
  "runtimeFeatures": ["js.external"],
  "permissions": {"required":["code.execute"],"optional":[]},
  "services": {}
}
```

下面把示例源码直接写在 `plugin.js` 中，便于离线试用。输入 `  苹果  `，手动操作返回 `待办：苹果`。

```js
const source = `
  export default async function (context, api) {
    const text = context.text.trim()
    return await api.label({ text })
  }
`

export async function run(op, input, host) {
  const context = { text: JSON.parse(input).input }
  const api = {
    async label({ text }) { return { text: "待办：" + text } }
  }
  const output = await host.module(source, context, api)
  return { result: output.text }
}
```

- `source` 是源码字符串，不是路径或网址。用 `export default async function (context, api) { … }` 接收外层传入的 JSON 数据和具名回调。先核对传入的数据，再使用返回值。
- 模块调用和回调都要逐个 `await`，不能并行发起或留到返回后再执行。参数和返回值必须能编码为 JSON；异步回调只做写入时也要显式 `return null`，否则写入可能已成功，调用方却收到失败。源码、上下文、回调参数和结果分别受 `bufferBytes` 限制。
- 内层代码默认拿不到外层的 `host` 和授权。需要查数据时，给它一个用途明确的回调，只交付所需字段；不要把整个 `host.step`、登录信息或未核对的请求直接转交。回调由外层执行，仍受外层插件的权限约束。
- 脚本来自哪里、启用哪个版本、何时更新，都由外层插件决定。Marcel 不会把它另装成一个独立插件，也不会替它安装依赖或自动热重载。要在插件间单独授权和选择实现，请用[插件协作](plugin-composition.md#声明服务和事件)。

## 通过授权路由请求

地址固定时使用下面的 `fetch`。要自己处理登录或在运行时选择地址，用 [`host.step({ network: … })`](plugin-api.md#按需申请联网) 单独申请；`code.execute` 不包含联网权，`network.request` 也不会把 `fetch` 变成任意网址访问接口。

`fetch` 使用[多步操作](plugin-api.md#多步操作)。以下清单片段为已有的手动操作声明一条固定路由和一个可选的本机缓存。示意地址仅供离线测试，实际服务需提供返回 `{"title":"条目标题"}` 这类 JSON 的接口。

```json
{
  "permissions": {
    "required": ["network:lookup"],
    "optional": ["storage.local"]
  },
  "services": {
    "routes": [{
      "id": "lookup",
      "name": "查询条目",
      "method": "GET",
      "endpoint": "https://example.invalid/items",
      "pathKeys": ["item"],
      "queryKeys": ["lang"]
    }]
  }
}
```

手动操作的 `run` 可以这样读取一条记录，并在用户允许时保存公开标题。

```js
export async function run(op, input, host) {
  const query = new URLSearchParams({ lang: "zh-CN" })
  const response = await fetch(`route:lookup/42?${query}`)
  const item = await response.json()
  const title = String(item.title)
  if (host.fs) await host.fs.writeFile("cache/title.txt", title)
  return { result: title }
}
```

- 推荐用 `route:<id>`。也可传入与清单地址匹配的完整网址，同一请求方法只能匹配一条路由。路径段按 `pathKeys` 顺序提供，查询键需在 `queryKeys` 内，不能重复。地址不能含片段。每次请求都由宿主检查授权。
- 默认使用 GET，不带请求体。POST 需显式写 `method: "POST"`，根据路由用 `JSON.stringify(data)`、`new URLSearchParams(fields)` 或 `Uint8Array` 作为 `body`，分别对应默认 JSON、`bodyFormat: "form"`、`bodyFormat: "binary"`。不支持流式上传。
- 额外元数据请求头须在 `headerKeys` 中声明。建议让宿主选择内容类型。账号鉴权和 Cookie 交给宿主，勿在脚本里拼接凭据。详见[路由规则](plugin-api.md#扩展路由和流式连接)。
- 普通路由只交付成功的 JSON 响应。可读取 `status` 和 `ok`，用 `json()`、`text()`、`bytes()` 或 `arrayBuffer()` 读取一次正文。正文由宿主校验后的 JSON 重新生成，原始排版和服务端响应头不保留。204、205 无正文。宿主拒绝授权或收到非 2xx 状态时会中止调用，不能依赖 `response.status` 处理 401。
- 只有当前入口能用 `host.step` 时才能发请求或读写缓存。离线转换和模型的 `eventOp` 没有这些能力。按顺序 `await` 每次操作，同一实例不能用 `Promise.all` 同时发起多次宿主请求。
- 接口 2.11 可用 `await host.step({store:{op:"get",key:"stats"}})` 读取[已授权的结构化状态](plugin-api.md#结构化状态)。[申请调用本轮工具](plugin-api.md#申请调用本轮工具)时，直接从 `run` 返回 `{tool:{name:"job_list",arguments:{},resume:{}}}`。这一步会释放整个实例，不能交给 `host.step`。再次进入 `run` 时先执行 `const msg = JSON.parse(input)`，从 `msg.tool` 和 `msg.resume` 继续。

## 读取流和取消

在 GET 路由 `feed` 上声明 `stream: "http"` 并授权 `network:feed` 后，可以在异步操作里按需读取 UTF-8 文本。以下片段找到第一行就停止读取。

```js
const response = await fetch("route:feed")
const decoder = new TextDecoder()
let firstLine = ""
for await (const part of response.body) {
  firstLine += decoder.decode(part, { stream: true })
  if (firstLine.includes("\n")) break
}
firstLine = (firstLine + decoder.decode()).split("\n", 1)[0].trimEnd()
```

每次得到 `Uint8Array`，一个块可含多行。提前离开循环会关闭流。手动使用 `response.body.getReader()` 时，不再读取应先 `await reader.cancel()`，再 `reader.releaseLock()`。同一条流只允许一个读者，不能克隆。手机上处理长响应建议边读边处理，`text()` 等方法会汇总整份正文。

`fetch(url, { signal: controller.signal })` 支持 `AbortController`。插件调用 `controller.abort()` 后，在宿主步骤前后及下一次读取时检查取消状态。用户在 Marcel 点停止可中断正在等待的请求。已经发出的请求和已完成的写入无法撤回。每次多步操作同时只能打开一条流。WebSocket 继续使用[原生流式步骤](plugin-api.md#扩展路由和流式连接)。

## 保存本机数据

要使用 `host.fs`，请声明 `services`（仅需缓存可填 `{}`）和 `storage.local`。未授权或入口不支持宿主步骤时，`host.fs` 为 `null`。用 `node:fs/promises` 导入的异步函数受相同限制。虚拟文件只在当前设备、插件包和账号的存储中可见。切换账号后会使用另一份数据。

```js
if (host.fs && await host.fs.exists("cache/title.txt")) {
  const title = await host.fs.readFile("cache/title.txt", "utf8")
  return { result: title }
}
```

- 用 `cache/title.txt` 这样的相对路径，路径是存储键，无需创建目录。禁止系统绝对路径、盘符、反斜杠和越出根目录。不能通过这些函数读取手机相册、电脑文件或 SSH 主机。
- `readFile` 不填编码时返回 `Buffer`。文件不存在时错误码为 `ENOENT`。删除不存在的缓存可用 `await host.fs.rm(name, { force: true })`。
- 文件由 `js.fs:` 前缀的键和 Base64 编码的值保存。不要在普通存储中占用该前缀。数据会占用插件原有的 4 MiB 共享额度，单步编码后还要放得下 `bufferBytes`。每次读取和写入各占一步，常规删除需要先查再删。普通存储不适合保存密钥。清理与更新规则见[多步操作](plugin-api.md#多步操作)。

## 兼容接口速查

| 静态导入 | 可用范围 |
| --- | --- |
| `node:buffer` | `Buffer`、`atob`、`btoa`。支持 `Buffer.from`、`alloc`、`concat`、`byteLength`、`toString` 等常用操作，可用 UTF-8、UTF-16LE、ASCII、Latin-1、Hex、Base64 和 Base64URL |
| `node:util` | `TextEncoder` 和 `TextDecoder` 使用 UTF-8，支持 `encodeInto`、流式解码、`fatal`、`ignoreBOM` |
| `node:url` | `URL`、`URLSearchParams`。可解析相对网址和编辑查询参数，解析本身不联网。单条网址解析前后均不超过 1 MiB |
| `node:stream/web` | `ReadableStream`，支持默认读者和异步迭代 |
| `node:fs/promises` | `readFile`、`writeFile`、`exists`、`access`、`unlink`、`rm`、`constants`。与 `host.fs` 共用授权和存储 |
| `node:fs` | `promises` 和 `constants`，没有 `readFileSync` 等同步方法 |
| `node:path` | 与 `host.path` 一样提供 `join`、`normalize`、`dirname`、`basename`、`extname`、`isAbsolute`、`sep`、`delimiter`，两端都按 POSIX 文本路径处理 |
| `node:os` | `platform()` 和 `arch()` 需要 `host.info` 授权。也可以通过 `host.os` 调用。平台名如 `win32`、`android`，架构名如 `x64`、`arm64` |
| `node:zlib` | 与 `host.zlib` 一样提供 `gzipSync` / `gunzipSync`、`deflateSync` / `inflateSync`、`deflateRawSync` / `inflateRawSync`，返回 `Buffer`。支持 `level` 和 `maxOutputLength`，单次输入和输出各不超过 4 MiB |

前四行的接口也可直接用全局名称。网络相关的全局对象包括 `fetch`、`Headers`、`Request`、`Response`、`AbortSignal` 和 `AbortController`。兼容模块沿用 JavaScript 的[执行预算](plugin-api.md#javascript-模块)。调试时可先参考[离线检查](plugin-development.md#离线检查插件)，在应用内试运行会使用实际获准的服务。
