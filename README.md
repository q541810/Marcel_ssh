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

![桌面工作台。左侧是服务器列表，中间是 SSH 终端，右侧的 Agent 正在修复 API 的 502 错误](image/工作台截图.jpg)

> 帮我排查 502，修好后验证服务。

Marcel SSH 是一款开源的 **AI 原生 SSH 客户端**，把终端、文件管理和 AI 助手（Agent）放在同一个工作台。

在上图的演示中，Agent 发现 Nginx 把请求转到了 3000 端口，而应用监听的是 8080。它修正配置、检查语法、重载服务，再逐个验证节点。你可以展开每一步查看命令和结果，也可以在旁边的终端里亲自操作。

## 快速开始

1. 在[最新发布页](https://github.com/q541810/Marcel_ssh/releases/latest)下载并安装 Marcel SSH。目前正式支持 Windows x64（`…x64-setup.exe`）和 Android ARM64（`…arm64.apk`）。
2. 选择 **新建连接**，填写主机地址、端口和用户名，选择密码或私钥认证。连接后就能用终端和 SFTP 文件管理，**无需配置模型**。
3. 想用内置 Agent，可以在首次引导或 **设置 → 模型** 中添加渠道和模型。连接服务器后，在对话里试试这句话。

   > 查一下各分区还剩多少空间，列出当前目录下最占空间的三个子目录。只检查，不删除文件。

Marcel SSH 免费使用。你可以接入 DeepSeek、Qwen 等兼容 OpenAI 接口的模型服务，使用自己的 API 或订阅，费用由提供商收取。

已经在用 Claude Code、zcode 或 DeepSeek Harness？[通过 MCP 复用已保存的连接](docs/mcp-server.md)，无需把 SSH 密码或私钥写进提示词。

## 用 Agent 管理服务器

### 修复之后，502 还在出现吗？

> 按分钟统计最近一小时的 502 次数，画出趋势图，标出重载 Nginx 的时间。

![对话里的趋势图演示。14 点 38 分重载 Nginx 后，接下来 22 分钟内没有新的 502 错误](image/错误趋势.png)

这是对话中交互式图表的截图，使用演示数据。在电脑和手机上都能查看各时间点的数值。需要核对报错或配置写法时，还可以开启联网搜索查阅文档。

### 部署还在跑，又想到一项检查

> 把新版本部署到测试机。等服务启动后，检查首页和登录接口，列出没通过的项目。

Agent 可以把复杂任务拆成计划，等后台命令结束后继续处理结果。部署期间想到「也检查一下另一台机器」，可以直接排进发送队列，等这一轮完成后自动发送。

- **多台机器一起查。** 选定任务涉及的服务器，可以让子 Agent 分头检查 Web 和 API 节点，也能在同一个对话里安排服务迁移。每条命令都会标明目标机器。
- **找回早先的线索。** 长对话会自动压缩，Agent 需要时可以检索此前的原文，找回最初的报错和命令输出。
- **换个思路重试。** 从任意一轮分出新对话，原对话和排查记录都保留。
- **按任务选模型。** 可以为子 Agent 单独选模型，按会话切换模型和思考强度，查看上下文占用和 token 用量。

### 换个对话，还记得项目放在哪

开启长期记忆后，告诉 Marcel「记住这台机器的项目在 `/srv/api`，日志在 `/srv/api/logs`」。下次连上这台机器，开新对话也不用再交代路径。通用偏好可以全局保存，多台机器共用的约定可以按分组保存。

记忆卡片可以直接修改或撤销。开启后台复盘后，Agent 还会在对话结束时整理值得记住的内容。

## 安全与隐私

**内置 Agent 什么时候会先问你？** 在对话里切换模式，在 **设置 → Agent** 调整命令规则和各工具的审批方式。

| 模式 | 执行与审批 |
| --- | --- |
| **Plan** | 先调研、制定计划。可运行命令，默认不弹审批。文件写入、编辑、插件和 MCP 工具不可用 |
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
  <a href="image/手机助手.png"><img src="image/手机助手.png" width="32%" alt="Android Agent，查看 502 排查过程和执行计划" /></a>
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

- **管理多台服务器。** 连接可以分组、排序和置顶。桌面支持多标签，还能查看进程和网络连接。
- **编辑远程文件。** 用 SFTP 浏览目录、批量操作、上传下载、压缩和解压文件。桌面支持拖拽上传，进度集中在传输中心。
- **访问内网服务。** 用 SSH 端口转发，在当前设备的 `127.0.0.1` 访问远端服务。主动关闭 SSH 会话时，转发随之停止。
- **定制终端。** 保存快捷命令，使用内置 Nerd Font，自定义主题和终端配色。桌面可用 Ctrl + 滚轮缩放字号。

## MCP、技能与插件

| 功能 | Windows | Android |
| --- | --- | --- |
| 对外提供 MCP 服务 | [stdio 或 HTTP](docs/mcp-server.md) | [仅 HTTP](docs/mcp-server.md#android-上怎么用) |
| 接入外部 MCP | HTTP | HTTP |
| Agent 本机工具 | 支持 | 不提供 |
| 插件市场 | 支持 | 不提供 |

给内置 Agent 接入外部工具时，Windows 打开侧栏的 **自定义 MCP**，Android 打开 **设置 → 工具与扩展 → 外部 MCP**。

Windows 的本机工具让 Agent 在电脑上执行命令、读写文件和上传下载。Android 仍可手动用 SFTP 传文件。

两端都可以从 GitHub 导入 **Skills**，把常用的部署流程、检查清单交给 Agent 按需使用。Windows 插件还可以提供新工具、侧边面板、小组件、桌宠和独立窗口。

[插件开发指南](docs/plugin-development.md) · [插件 API 参考](docs/plugin-api.md) · [提交插件到市场](https://github.com/q541810/marcel-ssh-plugins)

## 交流与反馈

**QQ 交流群 1101255501** · [提交 GitHub Issue](https://github.com/q541810/Marcel_ssh/issues)

反馈问题时，请附上系统、应用版本、复现步骤和相关日志。发送前请移除密码、密钥和其他敏感信息。

## 开发与贡献

Marcel SSH 使用 Tauri 2、Rust、React 和 TypeScript 构建。

[本地开发与 Android 编译](CONTRIBUTING.md) · [评测 Agent 表现](evals/README.md) · [GPL v3 或更高版本](LICENSE) · [第三方许可](THIRD_PARTY_NOTICES.md)

感谢 [heibaiya-dev](https://github.com/heibaiya-dev) 对项目的贡献，感谢 wisdom-ssh 带来的灵感。
