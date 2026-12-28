---
name: release
description: Marcel SSH 发布与发布工作流。更新版本号、构建、打标签、创建 GitHub Release、上传安装包。当用户说 "release"、"publish"、"发版"、"打包"、"build release"、"调整版本号" 或提到 version bump（版本升级）时使用。
---

# Marcel SSH 发布流程

## Release 描述偏好

- Release notes 要按用户能感知到的最终能力写，不要机械复述 commit。
- 功能发布前的内部迭代不要单独列出来，应合并进最终功能描述。
- 不写低价值发布流程信息。例如“Windows 继续只发布 NSIS，不发布 MSI”如果不是本版本新增注意事项，就不要写。
- 描述要具体对应问题本质，避免泛泛而谈。例如不要只写“工具卡片预览优化”，应写清楚“在探索 N 次搜索卡片判定中加入 `search_files`、`list_directory`”。
- 修复类描述要写清楚触发原因。例如探索折叠应说明“不渲染的空 assistant 消息打断连续探索工具判定”，再说明增加数值变化动画。
- 优化类要突出体验或性能收益。例如窗口 resize 应写“优化窗口尺寸调整时的响应速度/布局响应/动画表现，减少卡顿与闪烁”。
- 多个 commit 服务于同一个最终功能时，应合并成一个条目，避免暴露实现演进。
- 分类按用户视角归类：新增能力放“新功能”，体验/性能/判定逻辑改善放“优化”，具体 bug 放“修复”。不要因为 commit 前缀是 `feat` 就一定写成独立新功能。
- Release notes 按平台分节：`##` 标题写平台范围（`## 桌面端` / `## 移动端` / `## 桌面端 + 移动端`），平台节内的 `###` 写分类（新功能 / 优化 / 修复），同一平台的多分类合并到该平台节下。禁止 `### 新功能（桌面端）` 这种平台嵌在分类标题里的写法。示例：

  ```
  ## 桌面端 + 移动端

  ### 新功能
  - ...

  ### 优化
  - ...

  ## 移动端

  ### 修复
  - ...
  ```
- 可以保留技术细节，但必须服务于用户问题。例如 `DOM selector 解析 li.b_algo` 可以解释搜索串栏修复；debug、临时诊断和实现过程不要写。
- 文风可以有作者口吻、吐槽和情绪，但事实必须准确。优先“具体问题 + 具体效果”，不要 AI 模板化堆条目。
- 应用内的更新提示（标题栏药丸、手机更新浮层、设置页「检查更新」）显示的是**最新一版**的说明，跨多个版本升级的用户看不到中间几版。仍然需要用户手动处理的事项（例如修复后要重新导入私钥），要在之后的每一版说明里继续写，直到不再适用。

## 从 commit 提炼描述（禁止复述）

Release notes 的素材是 commit，但不是 commit 的转述。写每一条之前，先回答一个问题：**这个改动之后，用户在界面上能做什么、体验到什么、不再遇到什么**——答案就是这条描述；答不出来，说明这条不该单独出现。

### 提炼流程（每一条都走一遍）

1. 不要只看 commit title。用 `git show --stat` / `git show <sha>` 读 diff，确认改动真正改变的用户行为。commit title 是写给开发者的，release 是写给用户的。
2. 按三个问题归类：
   - 用户现在能做什么以前不能做的事 → **新功能**
   - 用户的体验 / 性能有什么可感知的变化 → **优化**
   - 用户遇到的什么毛病或困惑消失了 → **修复**
3. 用一句话写出来，主语是“用户”，不是“代码”。写完做两个自检：
   - 是不是把 commit title 换了种说法抄了一遍？是 → 还没提炼，重写。
   - 这句话放到任何软件的更新日志里都成立（“修复若干问题”“提升稳定性”）？是 → 太泛，回到第 1 步找具体行为。
4. 内部重构、debug 过程、为功能铺路的 commit 没有用户可感知的变化，**不单独列**，并入它服务的最终功能条目。

### 复述 vs 提炼（示例）

| commit | 复述（差） | 提炼（好） |
| --- | --- | --- |
| `fix: 探索折叠改为数值变化动画，修复空 assistant 消息打断连续探索判定` | 探索折叠改为数值变化动画，修复空 assistant 消息打断连续探索判定 | 修复 Agent 探索时卡片偶发无法连续展开/折叠的问题，并为折叠过程增加平滑过渡动画 |
| `refactor: 抽取 ssh 会话管理器，统一连接生命周期` | 抽取 ssh 会话管理器，统一连接生命周期 | （无用户可感知变化，不单独列；若带动连接稳定性提升，并入对应条目） |

技术细节（函数名、DOM selector、缓存策略）只有在解释“用户为什么之前会踩坑、现在为什么好了”时才保留，例如用 `DOM selector 解析 li.b_algo` 解释搜索串栏修复。

## 前置检查

- [ ] 所有代码已合入 `main` 分支
- [ ] 自测通过（`cargo test` + `pnpm tsc --noEmit`）
- [ ] **注意**：`pnpm tsc --noEmit` 会扫描 `*.test.ts` 文件。如果测试夹具的类型定义落后于 `src/lib/types.ts`，构建会失败。必须先修正测试文件的类型错误，不要跳过类型检查。
- [ ] **跑无感更新的自动门控**：`cargo test --lib updater::update_gate`。
      它真起本地 HTTP 服务，走真实下载器 + 真实 sha256/签名把关 + 真实 pending 落库，
      每条都成对断言「返回结果 + 磁盘残留」：内容对不上 sha256（传输损坏 / 中途被换包）、
      下不完整、签名不是我们的、字段缺失 —— 必须被拒，且不留成品包、不留 pending
      （pending 留着会被下次启动的清理当成「上次没装上」捡起来）；好包必须
      就绪，且落库字段与 latest.json 一致。**这是「更新包码对不对」唯一的自动关卡**，
      签名那几条只在 Windows 跑，其余平台跑 sha256 与落库那几条。
      门控本身被注入实测过（2026-10-02，逐条改坏生产代码看它变不变红）：去掉 sha256 把关 /
      把关恒拒 / 跳过验签 / 校验通过却不写 pending / 判出 sha 不符却不拦 —— 分别变红
      2/2/2/1/2 条；**后两种旧用例一条都不红**，那一跳（校验之后到底怎么落库、失败怎么收尾）
      就是它补的。主案（内容与声明的 sha256 不符）在 Windows 上特意带一个**对该文件有效**的
      签名，好让「被拦下」只能归因于 sha256 关卡 —— 否则签名先报错会让它假绿。
      生产代码删 `.part` 本来就是尽力而为（`let _ = remove_file(..)`），门控不把「必须当场消失」
      当契约（那等于给门控埋一条可能误报的断言），改为断言「不留成品包与 pending」
      +「启动清理能把残留扫掉」。
      门控自己会不会变假，用 `pnpm run verify:update-gate`（`scripts/update-gate-inject.mjs`）
      复验：它逐条改坏生产代码，要求每种改坏法都被门控抓到（跑完把源码写回，并校验 md5 未留痕）。
      改过 updater / 这组门控之后跑一次；它中途会改写工作区文件，别和别的构建或提交并行跑。
- [ ] 发布桌面时：**自动门控绿了之后**，若要连 UI 一起看（药丸进度、就绪浮层、退出静默安装），
      再用本地测试源把无感链路跑一遍，别拿正式 release 当第一次真机验证 ——
      `node scripts/update-test-source.mjs`（或双击 `scripts/update_test.cmd`）会起一个假更新源，
      配合 `MARCEL_LATEST_JSON_URL` 让客户端以为有新版；加 `--no-assets` 测「仅提示跳浏览器」降级、
      `--break-hash` 测校验失败提示、`--payload <真exe>` 测真实静默安装。
      **该钩子只在 debug 构建里编译进去**：客户端要用 `pnpm tauri dev`（桌面）/
      `pnpm tauri android dev`（安卓，且 `--android` 必须指向与已装客户端同一签名
      —— 即 debug keystore —— 签出的 APK，否则系统安装器会因签名不一致拒绝）。
      脚本会把客户端启动命令和观察点直接打出来。

## 步骤

### 1. 检查最新版本

```bash
gh release list
```

### 2. 确认本版发布平台（桌面 / 安卓 / 两者）

先确认本版发布哪些平台，后续步骤全部按此执行：

- 桌面有变更 → 构建并上传 Windows 安装包，更新 `latest.json` **顶层**字段
- 安卓有变更 → 构建并上传 APK，更新 `latest.json` 的 **`android`** 字段
- 未发布的平台：**不构建、不上传、不更新 `latest.json` 对应字段**

### 3. 更新版本号

桌面和安卓**主应用共享一个版本号**，每次发布 bump 一次，与本次发布几个平台无关（例如只发安卓也 bump 一次，下版桌面从 `0.8.1` 直接到 `0.8.3` 是正常现象）。本机 Linux 组件独立计版，见第 5.1 步。

| 文件                          | 字段                          |
| --------------------------- | --------------------------- |
| `src-tauri/tauri.conf.json` | `version`                   |
| `src-tauri/Cargo.toml`      | `version` (package section) |
| `package.json`              | `version`                   |
| `latest.json`               | 见下方“latest.json 更新规则”  |

> 改完 `Cargo.toml` 后 `Cargo.lock` 会自动更新，这是预期行为，一并提交。

#### latest.json 更新规则（谁发布谁写，没发的平台字段保持不动）

```json
{
  "version": "1.5.0",
  "release_url": "https://github.com/q541810/Marcel_ssh/releases/tag/v1.5.0",
  "installer_url": "https://github.com/q541810/Marcel_ssh/releases/download/v1.5.0/Marcel+SSH_1.5.0_x64-setup.exe",
  "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkuLi4=",
  "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "size": 15467892,
  "notes": "## 桌面端 + 移动端\n\n### 新功能\n- …",
  "android": {
    "version": "1.5.0",
    "release_url": "https://github.com/q541810/Marcel_ssh/releases/tag/v1.5.0",
    "installer_url": "https://github.com/q541810/Marcel_ssh/releases/download/v1.5.0/Marcel-SSH_1.5.0_arm64.apk",
    "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    "size": 45678901,
    "notes": "## 桌面端 + 移动端\n\n### 新功能\n- …"
  }
}
```

- 顶层 `version` / `release_url` = **桌面**平台最新发布版本
- `android.version` / `android.release_url` = **安卓**平台最新发布版本
- 发布桌面 → 只改顶层；发布安卓 → 只改 `android`；两端都发 → 都改
- **不要顺手把未发布平台的字段也改成新版本**——那会让该平台用户收到“有更新”提示但实际没有新包
- 客户端检查逻辑：桌面只对比顶层，安卓只对比 `android` 字段（`src-tauri/src/commands/update.rs` 的 `pick_latest`）；`android` 字段缺失时安卓回退读顶层（旧结构兼容，历史版本都是两端同步发布的）
- 首次引入 `android` 字段时（平台分离后的第一次发布），其值写当前已发布的最新安卓版本即可，不必两端同发
- **桌面无感更新扩展字段（写在顶层，仅发布桌面时更新）**：
  - `installer_url`：GitHub release 资产直链。注意资产文件名里的空格要转成 `+`（`Marcel SSH_1.5.0_x64-setup.exe` → `Marcel+SSH_1.5.0_x64-setup.exe`），浏览器地址栏复制到的就是转义后的形式
  - `signature`：第 4.5 步签名产出的 `.sig` 文件**完整内容**（一整行 base64）
  - `sha256`：`(Get-FileHash -Algorithm SHA256 "<exe>").Hash`（转小写或原样均可，客户端大小写不敏感）
  - `size`：`(Get-Item "<exe>").Length`
  - 这四个字段齐全时客户端才会走「后台静默下载 → 退出时自动安装」；任一缺失自动降级为旧的「提示跳浏览器」路径，旧版本客户端完全不受影响
  - `installer_mirrors`（可选数组）填写与 `installer_url` 字节完全一致的安装包镜像直链，发版时同步更新对应平台的所有链接。客户端并发试读直链和镜像，优先使用先完成试读的分段源。慢分段可切换到实测更快的源，保留已写入的数据。整包仍需校验 SHA-256 和平台签名。
- **安卓无感更新扩展字段（写在 `android` 对象内，仅发布安卓时更新）**：
  - 字段：`installer_url`（APK 直链，同样把空格转成 `+`）、`sha256`、`size`，可选 `installer_mirrors`
  - **必须写在 `android` 对象内，不要写到顶层**：顶层的资产字段只属于桌面 NSIS 包。客户端严格按平台取（安卓只读 `android` 对象内的资产字段，绝不回退顶层），写错位置只会让安卓用户拿不到自动更新——不会装错包，但也修不好
  - **安卓不需要 `signature`**：系统安装器强制校验「新 APK 签名 == 已装版本签名」，签名不符根本装不上，比自校验更硬；`sha256` 只负责下载完整性
  - 三个字段（`installer_url`/`sha256`/`size`）齐全时才走「后台下载 → 一键安装」；缺任一自动降级为「提示跳浏览器」
  - 客户端只在**非计量网络**（Wi-Fi/以太网）下自动后台下载；移动数据下不自动下载（用户可在提示里点「后台下载」主动走流量）
- **更新说明 `notes`**（Markdown 原文，与本版 GitHub Release 描述一致）：顶层 `notes` 属于桌面那一版，`android.notes` 属于安卓那一版——和版本号放在同一个对象里，哪个平台发版就写哪个。客户端在「发现新版本 / 已下载就绪 / 设置页检查更新」里显示它，缺失时只提示版本号（旧版清单完全兼容）。**不要手改 JSON**（多行文字的转义极易写错），用第 7 步的脚本写入；漏写会被 `cargo test --lib commands::update` 里读仓库 `latest.json` 的那条测试拦下
- **检查源**包括 GitHub raw 和 jsDelivr 的多个入口。客户端并发请求各源，收到本平台第 3 份有效版本或距首份有效版本满 1 秒就停止等待，取已收到的最高版本。若只有较慢的源已同步新版，本轮可能查不到。jsDelivr 对 main 分支有数小时缓存，发布 latest.json 后可主动刷新缓存：`curl https://purge.jsdelivr.net/gh/q541810/Marcel_ssh@main/latest.json`

#### 版本号规则（语义化版本）

- **主版本 (MAJOR)**：不兼容的 API/功能变更（如 Agent 架构大改、SSH 协议变更）
- **次版本 (MINOR)**：向后兼容的功能新增（如新工具、新设置项）
- **修订号 (PATCH)**：向后兼容的 bug 修复（如 UI 修复、内存泄漏修复）
- 必须是标准三段式（如 `0.8.1`）。更新检查用 semver 严格解析，非标准版本号（如 `0.8.0.1`）会静默视为无更新，等于该平台用户永远收不到提示

### 4. 构建 Windows 安装包（仅本版发布桌面时执行）

```bash
$env:MARCEL_ZCODE_SYNC_REQUIRED = "1"
pnpm tauri build
```

产物路径：

- `src-tauri/target/release/bundle/nsis/Marcel SSH_{version}_x64-setup.exe`

> Windows 默认只发布 NSIS 安装包，不发布 MSI，以控制安装包体积。

### 4.5 签名 Windows 安装包（仅本版发布桌面时执行；无感更新必需）

桌面无感更新要求安装包带 minisign 签名：客户端后台下载后先验签再静默安装，验签不过的包直接丢弃并降级为手动下载。

```powershell
# 密码必须用 --password= 显式传空串：PowerShell 里 $env:XXX="" 等于「删掉这个环境变量」，
# CLI 会当成没给密码，对加密密钥转去读控制台做交互输入（rpassword 读的是 CONIN$，管道与
# 重定向都喂不进去）→ 非交互 shell 里会静默卡死：只打印 "Signing without password." 之后
# 长时间无输出、CPU 也不动，看起来像签名挂了。所以别写 $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""。
$env:TAURI_SIGNING_PRIVATE_KEY_PATH="$env:USERPROFILE\.tauri\marcel-update.key"
pnpm tauri signer sign --password= "src-tauri\target\release\bundle\nsis\Marcel SSH_{version}_x64-setup.exe"
```

- 同目录产出 `Marcel SSH_{version}_x64-setup.exe.sig`，其完整内容写入 `latest.json` 的 `signature` 字段（签名不改动 exe 本体，上传资产时仍是同一个 exe）
- 签名密钥 `~/.tauri/marcel-update.key`（空密码）**必须备份**：丢失后无法再签出可被现有客户端接受的更新，只能换公钥发新版
- 公钥硬编码在 `src-tauri/src/updater/mod.rs` 的 `UPDATE_PUBKEY_B64`；换密钥就必须换公钥并发布带新公钥的版本
- 密钥本机也不存在时，先 `pnpm tauri signer generate -w "$env:USERPROFILE\.tauri\marcel-update.key" --password "" --ci` 生成，并把 `.pub` 的 base64 内容更新进 `UPDATE_PUBKEY_B64`（换钥发版场景：公钥要等下一次带新公钥的版本普及后才能启用对应私钥）
- 抄公钥时别抄错：`cargo test --lib updater::` 里的 `production_pubkey_parses` 会解析内置公钥，抄错直接测试失败（比线上全员静默更新失败好得多）

### 5. 构建 Android APK（仅本版发布安卓时执行）

```powershell
$env:ANDROID_HOME="$env:LOCALAPPDATA\Android\Sdk"
$env:NDK_HOME="$env:LOCALAPPDATA\Android\Sdk\ndk\27.0.12077973"
$env:MARCEL_ZCODE_SYNC_REQUIRED = "1"
pnpm tauri android build --apk --target aarch64
```

产物路径：

- `src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk`（**已自动用正式 keystore 签名**）

构建完先核对 R8 没把 JNI 入口点裁掉（release 开着 `isMinifyEnabled`，这个问题只有 release 产物看得见）：

```powershell
$m = "src-tauri\gen\android\app\build\outputs\mapping\universalRelease\mapping.txt"
Select-String -Path $m -Pattern "installUpdateApk|networkMetered" | % { $_.Line.Trim() }
```

期望打出两行方法名；**输出为空 = 方法被 R8 删了**，这种包发出去点「立即安装」只会报 `Java exception was thrown`（v1.4.1 踩过）。保留规则在 `src-tauri/gen/android/app/proguard-rules.pro`。

写入 `latest.json` 的安卓资产字段：

```powershell
$apk = "src-tauri\gen\android\app\build\outputs\apk\universal\release\app-universal-release.apk"
(Get-FileHash -Algorithm SHA256 $apk).Hash   # → android.sha256
(Get-Item $apk).Length                       # → android.size
```

签名说明：

- keystore 在 `~/.android/marcel-ssh-release.keystore`（仓库外），密码在 `src-tauri/gen/android/app/key.properties`（已 gitignore）。两个文件都必须备份，丢了无法再对同一 app 签发更新。
- Gradle 侧 signingConfig 读 `key.properties`；文件缺失时 release 构建退化为未签名 APK，方便 CI 或新机器先跑通。
- 首次构建前需 `pnpm tauri android init` 生成 `gen/android` 工程（已提交进仓库，无需重复跑）。
- Gradle wrapper 走腾讯镜像（`gradle-wrapper.properties`），避免官方源证书问题。
- Android 的 versionName/versionCode（`tauri.properties`）由 tauri CLI 从 `tauri.conf.json` 的 `version` 自动生成，版本号递增保证 versionCode 单调递增，侧载升级不受影响。**顺序必须是先 bump 再构建**：v1.4.1 那次是先构建后 bump，同一份 APK 就当 1.4.1 发出去了，包内其实还是 versionName 1.4.0 / versionCode 1004000（核对 `app/build/outputs/apk/universal/release/output-metadata.json`）。
- 应用内更新依赖 manifest 里的 `REQUEST_INSTALL_PACKAGES`（已在 `gen/android/app/src/main/AndroidManifest.xml` 声明）与 `FileProvider`（`cache-path "."` 覆盖 cacheDir，更新包就落在 `cacheDir/update/`）。**不要删这两项**：删了系统连「安装未知应用」开关都不会列出来，应用内安装直接失败。
- 还有一条 keep 规则不能删：`MainActivity.installUpdateApk` / `networkMetered` 是被 Rust 用 JNI 按「名字 + 签名」反射调用的，靠 `gen/android/app/proguard-rules.pro` 里的 `-keep` 规则保留。release 构建会把没有 keep 规则的非 native 方法整个删掉（不是改名）：release 包点「立即安装」直接失败、Wi-Fi 下也不再自动后台下载，而 debug 包复现不出来——本步构建后那条 `mapping.txt` 检查就是查它。
- 用户在系统安装界面确认安装时，系统会顺手校验「签名一致 + versionCode 递增」，这两个前提由上面的 keystore 与版本号规则共同保证。

### 5.1 核对 Android 本机 Linux 组件（仅发布新组件时构建）

主应用从仓库根目录的 `linux-runtime.json` 选择独立组件 `com.marcel.ssh.linux`。先按目标架构核对已有条目和主应用的协议范围。

- **组件没变且仍兼容**时保留原清单、原下载地址和旧 Release 资产，跳过本节构建和第 9.1 步。主应用换 tag 不需要重发组件。
- **首次发布或组件有变**时，先在 `src-tauri/gen/android/linux-runtime/` 中设置 `Cargo.toml` 的三段式包版本（即 `versionName`）和 `build.gradle.kts` 的 `versionCode`。升级时两者都要递增，`versionCode` 必须高于该架构所有已发布的 `code`。协议不再兼容时也要发布兼容新主应用的组件，并保留旧版下载项。
- 同一 `abi` 和 `code` 只能复用完全相同的条目。即使只换下载地址或镜像，`manifest.py` 也会拒绝合并。需迁移地址时优先恢复原链接，确需换址则按组件升级流程发新包。

构建使用 `cargo build --locked`。先同步组件自己的 `Cargo.lock`，第 7 步一起提交。组件和主 APK 必须使用同一正式签名。

```powershell
$runtime = "src-tauri\gen\android\linux-runtime"
cargo metadata --manifest-path "$runtime\Cargo.toml" --format-version 1 | Out-Null
if ($LASTEXITCODE -ne 0) { throw "组件依赖检查失败" }
$env:ANDROID_HOME="$env:LOCALAPPDATA\Android\Sdk"
$env:NDK_HOME="$env:LOCALAPPDATA\Android\Sdk\ndk\27.0.12077973"
& src-tauri\gen\android\gradlew.bat --project-dir src-tauri\gen\android `
  "-PmarcelLinuxAbi=arm64-v8a" :linux-runtime:assembleRelease
if ($LASTEXITCODE -ne 0) { throw "组件构建失败" }
```

在仓库根目录检查两个 APK 并按组件实际版本复制产物。`--inspect` 只做本地检查，正式清单等第 8 步创建 Release、第 9.1 步上传并核对资产后再生成。

```powershell
$runtime = "src-tauri\gen\android\linux-runtime"
$apkDir = "$runtime\build\arm64-v8a\outputs\apk\release"
$hostApk = "src-tauri\gen\android\app\build\outputs\apk\universal\release\app-universal-release.apk"
$info = python "$runtime\manifest.py" "$apkDir\linux-runtime-release.apk" --inspect --host $hostApk
if ($LASTEXITCODE -ne 0) { throw "组件检查失败" }
$info = $info | ConvertFrom-Json -ErrorAction Stop
$base = Get-Content -LiteralPath linux-runtime.json -Raw -Encoding UTF8 | ConvertFrom-Json -ErrorAction Stop
if ($info.abi -ne "arm64-v8a" -or ($base.packages | Where-Object { $_.abi -eq $info.abi -and $_.code -ge $info.code })) {
  throw "请核对组件架构和 versionCode，未变的组件直接复用原清单"
}
$assetName = "Marcel-Linux_$($info.version)_arm64.apk"
$component = Join-Path $apkDir $assetName
Copy-Item -LiteralPath "$apkDir\linux-runtime-release.apk" -Destination $component -ErrorAction Stop
```

### 6. 拟定release描述

按「从 commit 提炼描述」一节执行：先 `git log --oneline` 列出本版 commit，再对每个 commit `git show` 读 diff，逐条回答“用户得到什么”并归类到平台 + 新功能/优化/修复，合并同类项后按「Release 描述偏好」的格式与风格成文，最后再查看 release 记录、模仿之前的 release 描述风格，将定稿告知用户。

写完后自检：是否还有条目读起来像 commit title 的转述？有就重写。

如果本版只发布单一平台，描述第一行注明平台范围，并写明另一平台的去向，例如：

> 本版本无安卓更新内容，最新 APK 请前往旧 release 寻找。

（反向场景同样处理：只发安卓时注明桌面用户无需更新。）

### 7. 提交并打 tag

在用户确认6中你告知他的release描述后，提交并打 tag。

提交前，把定稿的发布说明写进 `latest.json`——应用内的更新提示显示的就是这份。先把说明存成仓库根目录的 `release-notes.md`（UTF-8，写法见第 8 步；创建 GitHub Release 时还要用它），再执行：

```bash
# 本版发布桌面 → 写顶层 notes；发布安卓 → 写 android.notes；两端都发就两个参数一起给
node scripts/set-release-notes.mjs --desktop release-notes.md --android release-notes.md
```

```bash
git add -A
git commit -m "chore: bump version to {version}"
git tag v{version}
git push origin main
git push origin v{version}
```

### 8. 创建 GitHub Release

先将 release 描述写入临时文件，**必须用 UTF-8 编码**（`Set-Content` 默认 UTF-16LE 会导致中文乱码）：

```powershell
# PowerShell：用 WriteAllText + UTF8 编码，不要用 Set-Content
[System.IO.File]::WriteAllText("release-notes.md", @"
<changelog>
"@, [System.Text.Encoding]::UTF8)
```

```bash
gh release create v{version} --title "v{version}" --notes-file release-notes.md
```

创建完成后删除临时文件：

```bash
Remove-Item -LiteralPath release-notes.md
```

### 9. 上传安装包到 Release Assets

按第 2 步确认的发布平台上传资产。发布桌面时：

```bash
gh release upload v{version} "src-tauri\target\release\bundle\nsis\Marcel SSH_{version}_x64-setup.exe" --clobber
```

发布安卓时一并上传 Android APK（重命名带架构，避免和 Windows 安装包混淆）：

```bash
gh release upload v{version} "src-tauri\gen\android\app\build\outputs\apk\universal\release\app-universal-release.apk#Marcel-SSH_{version}_arm64.apk" --clobber
```

未发布平台的资产**不要上传**（与 `latest.json` 字段保持一致，避免用户跳转到该 release 却找不到对应平台的包）。

> **先上传、再填 `latest.json` 的资产字段**（顺序反了就得像 v1.6.0 那次一样补一个 commit 改 URL）。**上传后必须核对真实资产名**：`gh release upload` 的 `路径#目标名` 重命名在部分 shell 下**不会生效**（实测 PowerShell 里会静默按原文件名上传，APK 就叫 `app-universal-release.apk`）。上传完立刻 `gh release view v{version} --json assets` 看实际名字，`latest.json` 的 `installer_url` **按核对后的真实文件名**拼；名字对不上 = 客户端下载 404、更新直接失败。Windows 安装包经 gh 上传后空格会变成点（`Marcel.SSH_{version}_x64-setup.exe`），照实写进 URL 即可；要保留 `Marcel-SSH_...apk` 这种名字，就先把文件本地复制成目标名再上传。

### 9.1 上传新 Linux 组件并更新清单（仅第 5.1 步构建了新组件时）

在同一个 PowerShell 会话中执行以下两段命令。若已换终端，先设置 `ANDROID_HOME` 并重跑第 5.1 步的 APK 检查和复制命令，恢复变量。把 `{version}` 换成第 8 步的主应用发布版本。上传失败时先检查已有资产，不要覆盖已发布的组件。

```powershell
$tag = "v{version}"
gh release upload $tag $component
if ($LASTEXITCODE -ne 0) { throw "组件上传失败" }
gh release view $tag --json assets
```

核对真实资产名与 `$assetName` 一致，直链返回 HTTP 200，下载文件的 SHA-256 和字节数与本地组件一致，再生成清单。去掉不可用的镜像。正式生成时不要带 `--inspect`，脚本会拒绝调试包并比对两个 APK 的证书。

```powershell
$url = "https://github.com/q541810/Marcel_ssh/releases/download/$tag/$assetName"
$manifest = python "$runtime\manifest.py" $component --host $hostApk --url $url `
  --mirror "https://fastgit.cc/$url" --mirror "https://ghfast.top/$url" --mirror "https://gh-proxy.com/$url"
if ($LASTEXITCODE -ne 0 -or !$manifest) { throw "清单生成失败，保留原文件" }
$json = ($manifest -join "`n") + "`n"
$null = $json | ConvertFrom-Json -ErrorAction Stop
[IO.File]::WriteAllText((Resolve-Path -LiteralPath linux-runtime.json).Path, $json, [Text.UTF8Encoding]::new($false))
git diff -- linux-runtime.json
```

脚本需要先读取原清单，不能用 `> linux-runtime.json` 直接重定向。核对新增条目的架构、版本、安装版本号、协议范围、校验值、大小和下载地址，保留其他架构和旧协议的条目。将核对后的 `linux-runtime.json` 提交并推送到 `main`，沿用第 7 步的 tag。

### 10. 发布后强制验证

发布完成后必须逐项核对，防止平台字段与资产不一致：

- [ ] `gh release view v{version}`：资产清单只包含本版实际发布的平台产物
- [ ] `gh release list`：最新 release 的 tag 与 `latest.json` 各字段对应
- [ ] `latest.json` 已 push 到 main 且内容正确：发布桌面的版本顶层字段 = 新版本；发布安卓的 `android.version` = 新版本；**未发布平台的字段保持原值，未被顺手改动**
- [ ] `latest.json` 带上了本版的更新说明：发布桌面 → 顶层 `notes`；发布安卓 → `android.notes`；内容与 GitHub Release 描述一致，未发布平台的 `notes` 未被改动（`node scripts/update-test-source.mjs` 起本地假更新源，可在开发版里看一眼应用内的显示效果）
- [ ] 发布桌面时：`installer_url` 可直接下载（HTTP 200），`sha256` 与实际 exe 的 `Get-FileHash` 一致，`size` 与 exe 字节数一致
- [ ] 发布安卓时：`android.installer_url` 可直接下载（HTTP 200），`android.sha256` / `android.size` 与 APK 一致；**不是**写到了顶层
- [ ] 安卓支持本机 Linux 时，在未安装组件的兼容设备上确认能下载正确版本。发布新组件时再从旧版验证升级，复用组件时确认原链接可用且已装最新版的设备不会重复提示。
- [ ] 发布桌面时：真机验证无感链路——上一个版本客户端等检查（或设置页手动「检查更新」→「后台下载」）→ 标题栏药丸出现并显示进度 → 下载完成后正常退出应用 → 安装器静默运行（**自然退出不自动重启应用**，手动打开后版本号 = 新版本）；再验证药丸气泡「立即安装」→ 退出安装后**自动重启**到新版本；顺带确认药丸「稍后」文案说明了「退出时仍会自动安装」
- [ ] 发布安卓时：真机验证无感链路——上一个版本客户端在 Wi-Fi 下等自动检查（或设置页「检查更新」→「后台下载」）→ 顶部出现细进度条 → 下载完成后弹出「新版本已就绪」浮层 → 点「立即安装」→ 系统安装界面确认 → 重启后版本号 = 新版本；再验证移动数据下**不**自动下载、点「后台下载」可以手动下载；首次安装前应出现「安装未知应用」授权引导
- [ ] 在桌面端和安卓真机上分别验证：各手动点一次“检查更新”，确认只有发布了新版的平台提示有更新
