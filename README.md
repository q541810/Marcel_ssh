<p align="center">
  <img src="image/软件图标.png" alt="玛瑟尔" width="88" />
</p>

<h1 align="center">Marcel SSH</h1>

<p align="center">
  <strong>服务器上的事，交给 Marcel。</strong><br />
  用 AI 管理服务器，随时接手终端。
</p>

<p align="center">
  <a href="https://github.com/q541810/Marcel_ssh/releases/latest"><img src="https://img.shields.io/github/v/release/q541810/Marcel_ssh?label=release" alt="最新版本" /></a>
  <a href="#快速开始"><img src="https://img.shields.io/badge/Windows%20%7C%20Android-555" alt="支持 Windows 和 Android" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/GPLv3%2B-326b91" alt="GPL v3 或更高版本" /></a>
</p>

<p align="center">
  <strong><a href="https://github.com/q541810/Marcel_ssh/releases/latest">下载</a></strong> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#在手机上管理服务器">手机版</a> ·
  <a href="docs/mcp-server.md">MCP</a> ·
  <a href="#交流与反馈">交流群</a>
</p>

![Marcel SSH 桌面工作台，左侧是服务器列表，中间是 SSH 终端，右侧是 Agent 的操作记录和执行计划（演示数据）](image/工作台截图.jpg)

Marcel SSH 是一款免费开源的 **AI 原生 SSH 客户端**。你可以自己敲命令、用 SFTP 管理文件，也可以让内置 AI 助手（Agent）直接在服务器上执行命令、修改配置并验证结果。每一步都能展开查看，随时可以接手终端。

## 快速开始

在[最新发布页](https://github.com/q541810/Marcel_ssh/releases/latest)下载 Windows x64 安装包（`…x64-setup.exe`）或 Android ARM64 安装包（`…arm64.apk`）。如果只用终端和 SFTP，可以跳过首次引导里的模型配置。

点击 **新建连接**，填写主机地址、端口和用户名，选择密码或私钥认证。连上服务器后，就能打开终端和文件管理器。

### 为内置 Agent 配置模型

支持 DeepSeek、Qwen 等兼容 OpenAI 接口的模型服务。模型费用由你选择的提供商收取。

1. 在 **设置 → 模型 → 添加渠道** 中，填入渠道名称、服务商提供的 `Base URL` 和 `API Key`。
2. 点击 **获取模型列表**（手机上叫 **获取列表**），选好模型后保存渠道。如果服务商不提供列表，可以手动添加模型。
3. 连接服务器，在 Agent 对话里选择模型。第一次可以切到 **Plan** 模式，先让它检查磁盘占用。

   > 列出各分区的剩余空间，找出当前目录下最占空间的三个子目录。只检查，不删除文件。

选择 **Responses** 协议后，Agent 会自动尝试通过 WebSocket 续传。长对话中，历史未变时只上传新增消息和工具结果。同一渠道的不同模型各自保留连接，切回来时仍可续传。

握手失败会自动改用 HTTP。如果 New API 在开始回复前明确告知当前模型没有可用的 WebSocket 渠道，Agent 会用 HTTP 发送一次完整请求。服务端接受后，这个对话里的该模型会先用 5 分钟 HTTP，其他模型不受影响。

渠道的 **高级设置** 里还有两项默认关闭的选项。确认服务商和中转站都支持后再开启。

- **Lite 工具增量声明** 会复用已发送的工具定义。不兼容时模型可能看不到工具。
- **连接预热** 会在长任务更换连接时提前上传上下文。如果渠道忽略只预热、不生成回复的要求，可能额外计费。

### 在 Claude Code 等工具里使用已有连接

在 **设置 → 工具与扩展** 中，Windows 找到「让外部 Agent 接入 Marcel SSH」，Android 开启「MCP 服务（对外）」。把页面上的配置复制到 Claude Code、zcode 或 DeepSeek Harness，调用 `list_connections` 验证连接列表。

无需把 SSH 密码或私钥写进提示词。外部 Agent 的命令由外部客户端负责审批。详见 [MCP 接入指南](docs/mcp-server.md)。

## 用 Agent 管理服务器

### 在一个对话里对比多台服务器

上线前想确认测试和生产环境是否一致，可以先连接测试机，点击 Agent 顶栏的机器名，在 **可跨机目标** 中勾选已保存的生产机。

> 对比测试机和生产机的 Node.js 版本、应用启动命令和监听端口。用表格列出差异，指出哪些可能影响上线。先不要修改配置。

当前机器始终可用。**跨机选择会保留到下次使用**，临时检查结束后，可以取消勾选生产机。

### 从对话直接打开远程文件

服务器在线时，点击对话里的远程文本文件链接就能打开编辑器。桌面右键点击链接，手机长按链接，还可以选择 **在文件管理中显示** 或 **在终端中进入所在目录**，省去复制路径、逐层找文件的步骤。

### 保存每台机器的部署约定

在 **设置 → 记忆** 开启长期记忆后，可以让 Agent 记住这台机器的项目目录、日志位置和部署步骤。新对话会带入相关记忆。整组服务器共用的约定可以按分组保存，个人偏好可以全局保存。

<details>
<summary>执行计划、后台任务和其他 Agent 能力</summary>

- **长任务**可以拆成计划。耗时命令转到后台后，Agent 会在命令结束时继续处理结果。运行中点「排队」会等整轮结束再发。点「插入」会等当前输出或已开始的工具执行完，下一步先读这条消息。已排队的消息也可以单独插入。等待时点「强制插入」会停止当前任务及其子任务，收尾后发送选中的消息。
- **子 Agent** 可以并行排查不同问题。你可以在模型设置里指定候选模型，让主 Agent 按任务难度选择。
- **长对话**会自动压缩，Agent 可以检索历史原文。想换个方案时，可以从任意一轮分出新对话，保留原有记录。
- **联网搜索与交互式图表**可用于查阅文档、核对报错、比较多台机器的资源占用。
- **记忆卡片**可以直接修改或撤销。开启后台复盘后，Agent 还会在对话结束时整理值得记住的内容。

</details>

## 安全与隐私

**内置 Agent 什么时候会先问你？** 在对话里切换模式，在 **设置 → Agent** 调整命令规则和各工具的审批方式。

| 模式 | 执行与审批 |
| --- | --- |
| **Plan** | 先调研、制定计划。可运行命令，默认不弹审批。文件写入、编辑和 MCP 工具不可用 |
| **Agent** | 按规则确认命令和工具调用，修改文件前可预览改动 |
| **Auto** | 默认不请求确认。可单独要求「强制审批」类操作仍先问你 |

三种模式都会检查命令。默认规则会直接拒绝格式化磁盘、删除系统目录等命令。你可以调整规则，或开启「执行前模型审批」，让模型再检查一次。**命令检查不提供环境隔离**，请只在有权管理的机器上使用。

> [!IMPORTANT]
> **外部 Agent 通过 Marcel 的 MCP 服务执行命令时，不经过上述风险评估和审批。** 请只接入可信客户端，在客户端设置审批规则。

SSH 认证在本机完成。使用 AI 时，命令、文件内容和工具输出可能会发送给你选择的模型提供商。

<details>
<summary>密码、私钥和 API Key 如何保存？</summary>

- SSH 密码和模型 API Key 由系统凭据存储保护。Android 使用 Android Keystore 加密保存。
- 导入的 SSH 私钥用 AES-256-GCM 加密保存，主密钥由系统凭据存储保管。带口令的私钥保留原有的密码保护。
- 连接时由本机后端读取和解密私钥。只有单独开启「机密」同步后，保存的凭据才会参与跨设备同步。

</details>

## 在手机上管理服务器

<p align="center">
  <a href="image/手机终端.png"><img src="image/手机终端.png" width="32%" alt="Android 终端，查看服务状态并检查健康接口" /></a>
  <a href="image/手机助手.png"><img src="image/手机助手.png" width="32%" alt="Android Agent，查看工具调用和执行计划" /></a>
  <a href="image/手机文件.png"><img src="image/手机文件.png" width="32%" alt="Android 文件管理，浏览服务器上的 /srv/api 目录" /></a>
</p>
<p align="center"><sub>终端 · Agent · 文件管理（演示数据，点图放大）</sub></p>

手机终端有辅助键和快捷命令栏，双指捏合就能调字号。开启后台保活后，切到其他应用时 Marcel 会尽量维持连接。允许通知后，需要审批、回答问题或任务结束时，手机会提醒你。

**换设备不用重新添加服务器。** 在 **设置 → 同步与会话** 选择自己的 WebDAV 网盘或 SFTP 服务器。数据在设备上加密后直接上传，手机可以扫码加入。对话、记忆和机密默认不同步。同步码和恢复密钥都能解密数据，请妥善保管。

<details>
<summary>同步哪些内容？多久能看到更新？</summary>

- **普通配置**包括连接、设置、快捷命令、技能、MCP 服务和已信任的主机指纹。两台设备修改不同字段时会自动合并。
- 每台设备都能单独开启 **「对话与记忆」和「机密」**。开启时可取消上传本机已有内容，之后新增或修改的内容仍会同步。
- **机密**包括密码、私钥和 API Key。首次按默认方式合并时，同一个 Key 的值不同会采用云端值。关闭同步不会收回已传到其他设备的内容。
- **SFTP** 可通过 SSH 临时运行监听程序，需要 Linux、Python 3 和执行命令的权限。显示「SSH 监听中」时，收到通知就会尽快检查更新，无需安装服务。
- **使用 WebDAV 或 SSH 监听不可用时**，空闲时约每分钟检查一次，回到前台也会检查。需要马上更新可点「立即同步」。

</details>

## SSH 终端与文件管理

- **管理多台服务器。** 连接可以分组、排序和置顶。Windows 和 Android 都能同时打开多个会话，也能给同一台服务器开多个终端。手机点顶部的数字切换会话，长按拖动排序。桌面还能查看进程和网络连接。
- **在手机上使用 Linux。** Android 可按需安装独立的 PRoot 运行组件，在本机打开 Debian 终端、文件和 Agent。只用 SSH 无需安装。详见[手机多会话和本机 Linux](docs/android-linux.md)。
- **编辑远程文件。** 用 SFTP 浏览目录、批量操作、上传下载、压缩和解压文件。桌面支持拖拽上传，进度集中在传输中心。
- **访问服务器上的内部网页。** 例如管理面板只监听服务器的 `127.0.0.1:3000`，打开 **端口转发**，输入 `3000`，点击 **转发 → 打开**，就能在当前设备上浏览。主动关闭 SSH 会话时，转发随之停止。
- **定制终端。** 保存快捷命令，使用内置 Nerd Font，自定义主题和终端配色。桌面可用 Ctrl + 滚轮缩放字号。

## MCP 与技能

| 功能 | Windows | Android |
| --- | --- | --- |
| 对外提供 MCP 服务 | [stdio 或 HTTP](docs/mcp-server.md) | [仅 HTTP](docs/mcp-server.md#android-上怎么用) |
| 接入外部 MCP | HTTP | HTTP |
| Agent 本机工具 | 支持 | [安装运行组件并创建环境后可用](docs/android-linux.md) |

给内置 Agent 接入外部工具时，Windows 打开侧栏的 **自定义 MCP**，Android 打开 **设置 → 工具与扩展 → 外部 MCP**。

Windows 的本机工具操作电脑。Android 的本机工具操作手机上的 Debian。与手机共享存储交换文件时，由你在系统文件选择器里指定文件或保存位置。手动使用 SFTP 不依赖 Linux 组件。

两端都可以从 GitHub 导入 **Skills**，把常用的部署流程、检查清单交给 Agent 按需使用。

## 本机插件

在 Windows 和 Android 的 **设置 → 工具与扩展 → 本机插件** 里导入 `.marcel-plugin` 或 `.zip` 文件。核对来源和权限后，点击 **安装并启用 → 试运行**。手机直接运行插件，无需另装 APK、Linux 环境或连接电脑。

当前可以手动运行文本操作，使用 [Go 和 Rust 示例](examples/plugins/README.md) 验证请求转换、临时记忆和本机授权。插件包与授权留在当前设备。此入口尚未接入真实模型、长期记忆或 SSH。只安装可信文件，试运行时请勿输入密码、令牌或私钥。

[开发说明](docs/plugin-development.md) · [插件接口与兼容性](docs/plugin-api.md)

## 交流与反馈

**QQ 交流群 1101255501** · [提交 GitHub Issue](https://github.com/q541810/Marcel_ssh/issues)

反馈问题时，请附上系统、应用版本、复现步骤和相关日志。发送前请移除密码、密钥和其他敏感信息。

## 开发与贡献

Marcel SSH 使用 Tauri 2、Rust、React 和 TypeScript 构建。

[本地开发与 Android 编译](CONTRIBUTING.md) · [评测 Agent 表现](evals/README.md) · [GPL v3 或更高版本](LICENSE) · [第三方许可](THIRD_PARTY_NOTICES.md)

感谢 [heibaiya-dev](https://github.com/heibaiya-dev) 对项目的贡献，感谢 wisdom-ssh 带来的灵感。
