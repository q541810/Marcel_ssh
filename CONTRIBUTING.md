# 参与 Marcel SSH 开发

Marcel SSH 基于 Tauri 2，前端使用 React 和 TypeScript，后端使用 Rust。只想安装使用，可以直接[下载最新版本](https://github.com/q541810/Marcel_ssh/releases/latest)。

## 在 Windows 上运行

准备好 Node.js（项目 CI 使用 24）和 pnpm。要运行完整应用，还需要 Rust、适用于 C++ 的 Visual Studio 构建工具、Windows SDK 和 WebView2。

在项目根目录运行 `scripts\install.cmd` 安装前端依赖。脚本在找不到 pnpm 时会先通过 npm 安装它。之后按需选择启动方式。

| 目标 | 在项目根目录运行 | 可以验证什么 |
| --- | --- | --- |
| 运行完整桌面应用 | `scripts\dev.cmd` | 编译 Rust 后自动打开应用，能使用 SSH、SFTP 和 Agent |
| 预览桌面界面 | `scripts\dev-frontend.cmd` | 打开 `http://localhost:1420`，只看前端，无法连接服务器或调用 Agent |
| 预览手机界面 | `pnpm dev:mobile` | 在浏览器中查看手机布局，同样只运行前端 |
| 用桌面后端调试手机界面 | `scripts\mobile_dev.cmd` | 在 Tauri 窗口中运行手机界面，Android 系统功能仍需在设备上验证 |

首次编译 Rust 需要一些时间。要跟进尚未发布的改动，可以在工作区干净时运行 `git pull`，再启动开发模式。

## 自行编译 Android

在上述环境的基础上准备 JDK、Android SDK 和 NDK 27。在项目根目录打开 PowerShell，按本机安装位置调整下面的路径。

```powershell
$env:ANDROID_HOME = "$env:LOCALAPPDATA\Android\Sdk"
$env:NDK_HOME = "$env:ANDROID_HOME\ndk\27.0.12077973"

rustup target add aarch64-linux-android
pnpm tauri android build --apk --target aarch64
```

APK 位于 `src-tauri/gen/android/app/build/outputs/apk/universal/release/`。

签名配置由 `src-tauri/gen/android/app/key.properties` 指向仓库外的 keystore。未配置时会生成未签名的 APK，安装测试前请自行签名。**不要提交 `key.properties`、`*.keystore` 或 `*.jks`。**

## 测试改动

- 前端测试用 `pnpm test`。只检查文档里的过期措辞时，可以运行 `pnpm exec vitest run src/lib/docFreshness.test.ts`。
- 后端测试用 `cargo test --manifest-path src-tauri/Cargo.toml`。
- 修改提示词或 Agent 能力后，可以用同一批任务比较两版的通过率、耗时、token 用量和费用。

### 评测 Agent 表现

安装 Docker Desktop 后，双击 `scripts\eval.cmd`。脚本会按需启动 Docker Desktop，并打开评测台网页。也可以在 Docker 就绪后运行 `pnpm eval`。

评测台让 Marcel Agent 在全新的 Docker 测试环境中完成任务并自动判卷。评测会调用你配置的模型，可能产生费用。配置模型、比较两轮结果和编写新题的方法见[评测台使用教程](evals/README.md)。

## 开发插件

从[插件开发指南](docs/plugin-development.md)开始，接口和字段见[插件 API 参考](docs/plugin-api.md)。要分享插件，请前往[插件市场仓库](https://github.com/q541810/marcel-ssh-plugins)。

## 使用 AI 工具发布版本

版本号、构建、打标签和上传安装包的流程见 `release` skill。发布前，请确认所用工具已加载对应文件。

- [OpenCode](.opencode/skills/release/SKILL.md)
- [Claude Code](.claude/skills/release/SKILL.md)
- [Trae](.trae/skills/release/SKILL.md)

其他工具可以手动加载其中一份。修改 skill 时请同步以上三份，使用 DeepSeek Harness 的开发者还需同步本地的 `.agents/skills/release/SKILL.md`。
