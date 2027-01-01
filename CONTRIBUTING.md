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

默认调试构建使用独立的 `com.marcel.ssh.dev` 配置和密钥存储，首次启动看不到正式版的渠道属于正常情况。测试凭据和跨端同步时，请使用临时目录、模拟账户和内存存储。Rust 库单元测试只编入内存凭据后端。用独立客户端做验证时须使用独立的应用标识，仅更换配置目录仍会共用同一套系统凭据。

## 自行编译 Android

在上述环境的基础上准备 JDK、Android SDK、NDK 27 和构建机用的 libclang。QuickJS 的 Android 绑定通过 NDK 头文件生成，手机上不需要另装依赖。Windows 开发机可使用 LLVM 的 `bin` 目录，也可用 `python -m pip install libclang==18.1.1` 安装后，将 `LIBCLANG_PATH` 设为该包中含 `libclang.dll` 的 `clang\native` 目录。`scripts/build.cmd` 会尝试自动查找这两个位置。在项目根目录打开 PowerShell，按本机安装位置调整下面的路径。

```powershell
$env:ANDROID_HOME = "$env:LOCALAPPDATA\Android\Sdk"
$env:NDK_HOME = "$env:ANDROID_HOME\ndk\27.0.12077973"
$env:PATH = "$env:NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\bin;$env:PATH"
$env:LIBCLANG_PATH = "$env:ProgramFiles\LLVM\bin"  # 使用 Python 包时改成其 DLL 目录

rustup target add aarch64-linux-android
pnpm tauri android build --apk --target aarch64
```

APK 位于 `src-tauri/gen/android/app/build/outputs/apk/universal/release/`。

签名配置由 `src-tauri/gen/android/app/key.properties` 指向仓库外的 keystore。未配置时会生成未签名的 APK，安装测试前请自行签名。**不要提交 `key.properties`、`*.keystore` 或 `*.jks`。**

### 可选的本机 Linux 组件

普通 SSH 构建不会下载或打入 PRoot 和 Debian。只在开发手机 Linux 时构建独立 APK。先按上面的步骤配置 SDK、NDK、JDK，准备 Python 3.10 或更新版本（含 lzma），用同一台开发机的调试签名安装一对 APK。

```powershell
rustup target add aarch64-linux-android
pnpm tauri android build --debug --apk --target aarch64 --split-per-abi
& src-tauri/gen/android/gradlew.bat --project-dir src-tauri/gen/android "-PmarcelLinuxAbi=arm64-v8a" :linux-runtime:assembleDebug
```

组件位于 `src-tauri/gen/android/linux-runtime/build/arm64-v8a/outputs/apk/debug/linux-runtime-debug.apk`。64 位 x86 模拟器改用 `x86_64-linux-android`、`--target x86_64` 和 `-PmarcelLinuxAbi=x86_64`。主应用与组件使用不同包名，证书必须相同。不要用调试包覆盖正式安装。

- 构建脚本 `linux-runtime/assemble.py` 按架构下载固定版本的依赖并校验 SHA-256。默认缓存在该模块的 `build/downloads`。可用 `MARCEL_LINUX_CACHE` 指向已校验的缓存目录。变更依赖时同步核对[第三方来源](THIRD_PARTY_NOTICES.md)与镜像中的版权说明。
- 组件版本来自模块的 `Cargo.toml`，递增安装版本号在模块 `build.gradle.kts` 的 `versionCode`。协议范围和能力名由两端共同编译 `linux-protocol/LinuxProtocol.kt`。变更协议须分别验证旧版主应用和旧版组件，保留兼容版本的下载项。
- 主应用读取仓库根目录的 `linux-runtime.json`。没有发布组件时保留空列表。可以用 `python src-tauri/gen/android/linux-runtime/manifest.py --inspect <组件APK> --host <主应用APK>` 在本地检查两包。制作正式清单时将 `--inspect` 换为 `--url <组件HTTPS地址>`，镜像地址用可重复的 `--mirror`。工具只把合并结果输出到终端，不上传文件。核对结果后再更新清单。
- 调试包不能进入下载清单。更新时用同一证书签名的更高版本号验证覆盖安装，先导出测试环境备份，检查更新前后的环境名称、默认选择和文件内容。

## 测试改动

- 前端测试用 `pnpm test`。只检查文档里的过期措辞时，可以运行 `pnpm exec vitest run src/lib/docFreshness.test.ts`。
- 后端测试用 `cargo test --manifest-path src-tauri/Cargo.toml`。
- 修改提示词或 Agent 能力后，可以用同一批任务比较两版的通过率、耗时、token 用量和费用。

### 评测 Agent 表现

安装 Docker Desktop 后，双击 `scripts\eval.cmd`。脚本会按需启动 Docker Desktop，并打开评测台网页。也可以在 Docker 就绪后运行 `pnpm eval`。

评测台让 Marcel Agent 在全新的 Docker 测试环境中完成任务并自动判卷。评测会调用你配置的模型，可能产生费用。配置模型、比较两轮结果和编写新题的方法见[评测台使用教程](evals/README.md)。

## 使用 AI 工具发布版本

版本号、构建、打标签和上传安装包的流程见 `release` skill。发布前，请确认所用工具已加载对应文件。

- [OpenCode](.opencode/skills/release/SKILL.md)
- [Claude Code](.claude/skills/release/SKILL.md)
- [Trae](.trae/skills/release/SKILL.md)

其他工具可以手动加载其中一份。修改 skill 时请同步以上三份，使用 DeepSeek Harness 的开发者还需同步本地的 `.agents/skills/release/SKILL.md`。
