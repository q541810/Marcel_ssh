# 本机插件示例

每个示例都能把同一份文件导入 Windows 和 Android。手机运行插件只需要 Marcel 和插件包。构建和单元测试都在本机完成。登录、获取在线模型列表和对话还需要相应服务可用。

| 示例 | 使用位置 | 需要联网吗 |
| --- | --- | --- |
| [Go 请求示例](model-go/main.go) | 本机插件 → 试运行 | 无需联网，只生成请求文本 |
| [Rust 临时记忆](memory-rust/lib.rs) | 本机插件 → 试运行 | 无需联网，检索当前实例里的笔记 |
| [Go 模型渠道](provider-go/main.go) | 模型 → 添加渠道 | 发送对话时由 Marcel 访问指定服务，可能计费 |
| [Go 账号与额度](accounts-go/main.go) | 本机插件 → 插件设置、试运行，以及模型 → 添加渠道 | 登录、列模型、查额度和对话访问本机模拟服务。读取上次结果无需联网 |
| [Rust 离线便签](notebook-rust/lib.rs) | 本机插件 → 插件设置、试运行 | 无需联网，重启 Marcel 后仍可读取本机便签 |
| [Rust 离线小工坊](studio-rust/README.md) | Agent 统计文字、手选文件生成报告、图片生成 | 本机程序按提示词绘制山湖图，不调用生成式模型 |
| [Rust 图片服务](image-service-rust/README.md) | 本机插件 → 插件设置、图片生成 | 由宿主向指定地址发送提示词，需自行配置可信服务和账号，调用可能计费 |
| [Rust 离线长期记忆](persistent-memory-rust/README.md) | 设置 → 记忆 → 默认记忆库 | 离线保存、检索和注入 |
| [Go 离线助手](automation-go/main.go) | 发送前处理、工具检查、任务完成、联网搜索和网页获取 | 仅查询内置示例资料，不请求外网 |
| [Rust 传输估算](transfer-rust/manifest.in.json) | 工作台、ZIP 文件信息预览 | 本机换算大小、速率和传输时间 |
| [Rust 权限换算](mode-rust/page.js) | 工作台、传输估算页、终端 | 本机点选权限位，不执行命令 |
| [Go 文本计数](text-meter-go/manifest.in.json) | Agent 输入框左侧、模型选择器、字词统计工具卡 | 本机统计手动粘贴的文字 |
| [时间戳换算](timestamp-ui/manifest.json) | 工作台 | 单文件离线页面，按 UTC 和 UTC+8 双向换算 |
| [随手记](quick-note-ui/manifest.json) | 用户或助手消息下方 | 纯界面插件，不自行联网。若使用第三方记忆库，先核对接收方 |
| [Rust 待办清单](checklist-rust/manifest.in.json) | Agent 输入框左侧、试运行 | 调用本机选定的分行服务，预览清单后可替换草稿 |
| [Rust 分行整理](lines-rust/lib.rs) | 插件协作、试运行 | 去掉空行和首尾空白，也可转给去重服务 |
| [Go 逐行去重](unique-go/main.go) | 插件协作、试运行 | 保留每一行首次出现的位置，也可直接提供分行服务 |
| [Rust 清单统计](tally-rust/lib.rs) | 工作台、试运行 | 订阅清单事件，只在本机存储次数和项数 |
| [Rust 换行检查](file-audit-rust/lib.rs) | 试运行、Agent 工具 | 将样本文本或手选文件交给选定的报告服务 |
| [Go 换行报告服务](line-endings-go/main.go) | 插件协作 | 检查文件开头的换行格式，生成 TXT 报告 |
| [JavaScript · Magpie 兼容示例](magpie-js/main.js) | 本机插件、模型渠道 | 构建和校验无需联网；向供应商发请求需另行授权，可能计费 |

## 构建

在仓库根目录执行。脚本只依赖 Python 3.9 以上的标准库。可单独构建任一示例，只需安装对应的工具链。

**单文件界面**

把 [时间戳换算](timestamp-ui/manifest.json) 或[随手记](quick-note-ui/manifest.json) 的 `manifest.json` 单独压缩为 ZIP 即可导入。打开压缩包应当直接看到这一个文件，不带外层目录。无需安装编译器或提供 WASM。也可以用下面的命令分别生成插件包并检查内容。

```sh
python examples/plugins/build.py timestamp-ui --test
python examples/plugins/build.py quick-note-ui --test
```

**JavaScript · Magpie 兼容示例**

```sh
python examples/plugins/build.py magpie-js --test
```

只需 Python。把 `scratch/plugins/packages/magpie-js.marcel-plugin` 通过「设置 → 工具与扩展 → 本机插件 → 导入插件」安装到设备。核对[清单](magpie-js/manifest.json)中的标识 `example.magpie` 和权限。所用能力从接口 2.16 起提供，建议用 2.17 或更新的宿主：旧版可能把动态分配的[操作编号](../../docs/plugin-api.md#javascript-模块)传成负数，导致获取模型或对话失败。

接下来按[供应商接入步骤](#用-magpie-风格的供应商脚本接入模型)导入可信的单文件脚本。示例只支持部分钩子，不安装 npm 依赖。设备上不需要另装 Node.js 或 Bun。

脚本把 [main.js](magpie-js/main.js) 原样写成 ZIP 根目录的 `plugin.js`，按其原始字节计算 SHA-256，填入包内的 `manifest.json`，不改动源清单。`--test` 只检查包内文件名和内容，不执行 JavaScript，也不验证供应商能否登录或调用模型。

**Go 1.24 及以上**

```sh
python examples/plugins/build.py model-go --test
python examples/plugins/build.py provider-go --test
python examples/plugins/build.py accounts-go --test
python examples/plugins/build.py automation-go --test
python examples/plugins/build.py text-meter-go --test
python examples/plugins/build.py unique-go --test
python examples/plugins/build.py line-endings-go --test
```

**Rust 稳定版**

```sh
rustup target add wasm32-wasip1
python examples/plugins/build.py memory-rust --test
python examples/plugins/build.py notebook-rust --test
python examples/plugins/build.py studio-rust --test
python examples/plugins/build.py persistent-memory-rust --test
python examples/plugins/build.py image-service-rust --test
python examples/plugins/build.py transfer-rust --test
python examples/plugins/build.py mode-rust --test
python examples/plugins/build.py checklist-rust --test
python examples/plugins/build.py lines-rust --test
python examples/plugins/build.py tally-rust --test
python examples/plugins/build.py file-audit-rust --test
```

`memory-rust`、`transfer-rust`、`mode-rust` 直接用 rustc 编译。其余 Rust 示例都使用 Cargo 和各自的 Cargo.lock 构建，首次构建可能需要下载 `serde_json` 等依赖。运行插件时无需安装 Rust。离线示例无需外部服务。

两个工具链都已安装时，运行 `python examples/plugins/build.py --test` 即可构建全部示例。`--test` 会运行 Go 和 Rust 的本机单元测试，纯界面和 JavaScript 示例只校验打包结果。若系统使用 `python3` 命令，请相应替换。

`model-go` 和 `memory-rust` 输出到 `scratch/v2-p1/samples/`，`provider-go` 输出到 `scratch/v2-p2/`，`accounts-go` 和 `notebook-rust` 输出到 `scratch/v2-p3/`。`studio-rust`、`image-service-rust`、`persistent-memory-rust` 和 `automation-go` 输出到 `scratch/v2-p4/`。把需要的 `.marcel-plugin` 文件复制到手机即可。若文件选择器只显示 ZIP，可以将后缀改成 `.zip`，无需解压。

## 用 Magpie 风格的供应商脚本接入模型

[构建并安装](#构建)后，打开「插件工作台 → Magpie 供应商」。这是一个普通 Marcel 插件；每个别名对应一份供应商源码和一个本机账号，手机与电脑分别绑定，不需要电脑中转。

1. 只想看流程时，点「导入 Acme 示例」即可核对虚构地址。它不是可用服务，不要填真实密钥，不要向它发送对话。使用自己的服务时，填写账号别名，粘贴不含密钥的、已审阅的单文件 JavaScript，点「导入并检查」。
2. 核对供应商和完整 API 基地址后，在这张表单中填写 API Key，点「保存密钥并申请启用」。保存不代表服务已验证密钥。**这是插件表单，不是系统密码框**，外层插件能读到明文并通过 `credentials.local` 保存到本机密钥链。不要在「试运行」、普通设置或源码中填密钥。内层脚本只收到替身值，但能读写模型请求内容，请只用可信源码。
3. 在「本机插件」选择「查看待确认更新」，核对后点「确认更新」。再到「设置 → 模型」添加「本机插件」渠道，选对应别名，获取模型列表。获取列表、查询用量和发起对话需要网络授权；发起对话会把消息发送到所选服务，可能计费。只导入、没有登录并确认目录时，不会提供新渠道。
4. 点「管理账号」可重新登录或「停用并移除密钥」。重新导入同名账号会删除原密钥，即使是相同源码也要重新绑定。换源后重新选择新渠道。停用后还要确认目录更新，才能移除设置里列出的旧渠道。丢弃了申请，可在「管理」中用「刷新能力」重新核对；要中止已交给宿主的请求，撤销网络授权或停用外层插件。

**兼容范围**：参考 [Magpie 的 Acme 示例](https://usemagpie.ai/docs/zh/plugins)，支持单一具名工厂、默认工厂或默认 `{server}`，使用 `config`、`auth.provider`、简单的 `api` 登录、`auth.loader` 和可选的 `provider.models`、`auth.usage`。没有动态列表钩子时取配置中的静态模型。可在 `loader` 设基地址、请求头或提供单次转发的 `fetch`；支持同一基地址的 `GET /models`、`GET /usage` 和 `POST /chat/completions`。后者由宿主发送一次，直接解析 OpenAI 兼容的 SSE。不支持 OAuth、依赖安装、额外登录提示、自定义签名、任意路径或改写响应流。内层模块只共享外层已获准的能力，不拥有单独的 Marcel 身份。

不支持逐模型换地址或协议、完整断网回退和账号故障切换。获取列表时会过滤不支持的模型；手动填写模型 ID 时，只能核对脚本的静态声明，不能把动态列表当作访问控制。GET 和 POST 分别审批；同一来源和方法的会话许可可能被多个别名共用。脚本能接触完整对话和授权查询的结果，请核对来源。详见[运行插件自己管理的代码](../../docs/plugin-javascript.md#运行插件自己管理的代码)。

**离线验收**：`node --experimental-vm-modules --test examples/plugins/magpie-js/main.test.mjs` 运行模拟宿主的脚本测试；在 `src-tauri` 下运行 `cargo test --offline --locked --lib -- plugins::tests::magpie_example --test-threads=1`，在支持的平台用实际 QuickJS 宿主和模拟网络、测试密钥链完成安装、目录确认、请求与撤权检查。两者都不需要真实账号。

## 在消息下随手记

导入 `scratch/v2-p6/packages/quick-note-ui.marcel-plugin`，需要接口 2.5。只授予必需权限就能手动写笔记并添加记忆。读取消息、插入草稿和引用原文可以分别授权。

1. 在已连接的主对话中，点一条用户或助手消息下方的 **随手记**。打开页面不会自动读取正文。
2. 在 **笔记** 里直接写要点，或点 **读取当前消息**，确认后用这条消息的正文填入笔记，再自行编辑。重新读取会替换刚才的编辑。
3. 要留给以后使用，先开启记忆。点 **添加记忆**，核对接收的记忆库和文字，再确认写入当前机器范围。选择第三方记忆库时，文字会交给相应插件。
4. 要继续讨论，点 **插入草稿** 放入编辑后的笔记，或点 **引用消息到草稿** 附上原消息。引用无需先读取正文。两项操作都不会替你发送消息。

## 在本机组合插件

以下六个示例需要插件接口 2.5。插件包在 `scratch/v2-p6/packages/`，只需将要用的 `.marcel-plugin` 文件导入设备。手机和电脑分别授权、分别选择服务，两个设备可以选不同实现。六个示例都不请求联网权限。若换用其他作者的服务，请核对会接收数据的插件和它能访问的站点。

### 把多行草稿整理成待办清单

1. 导入 **分行整理** 和 **待办清单**。想直接读写草稿，在待办清单中允许读取、替换草稿。只用必需权限也可以粘贴内容并预览。
2. 在 **本机插件 → 待办清单 → 插件协作**，将 **整理分行** 选为 **分行整理**，核对后点 **确认选择**。未选服务时无法生成清单。
3. 在 Agent 输入框左侧点 **清单**，点 **读取当前草稿** 或粘贴下方文字。点 **生成清单** 后预览三条待办，空行会被去掉。也可在待办清单的 **试运行** 里直接输入文字。

```text
苹果

苹果
梨 🍐
```

4. 想合并重复项，导入 **逐行去重**，允许分行整理调用 **逐行去重**。在分行整理的 **插件协作** 中选定它。再生成一次，预览中应当只剩两项。检查后点 **替换当前草稿**，消息仍待你手动发送。

```markdown
- [ ] 苹果
- [ ] 梨 🍐
```

5. 想统计用量，允许待办清单发布 **已生成清单**，再导入 **清单统计** 并授权订阅该事件。在清单统计的 **插件协作** 里选 **待办清单** 作为来源。如果改过权限，请重新核对之前的选择。再生成一次上面的清单，在 **插件工作台 → 清单统计 → 查看统计** 中确认首次记录为「已整理 1 次，共 2 项」。只生成预览也会计数，事件中只有项数。

可以让 **逐行去重** 直接接手分行服务。授权它提供 **整理分行并去重** 后，在 **待办清单** 里更换 **整理分行** 的提供方。停用被选中的插件后，需手动改选可用实现。

两种分行服务都接收和返回 `{"text":"…"}`。待办清单调用 `text.lines`，分行整理按本次可用的服务决定是否继续调用 `text.unique`。待办清单用 `resume` 让出当前实例，手机可以在有限的运行名额里完成三层协作。发布 `text.checklist` 时只传 `{"count":2}`，原清单留在发起方的续接状态里。

### 检查脚本文件的换行

1. 导入 **换行报告服务** 和 **换行检查**。在换行检查的 **插件协作** 里选 **换行报告服务**。
2. 点换行检查的 **试运行**，输入留空，用内置的混合换行样本。结果应为「换行混用 · LF 1 · CRLF 1 · CR 1」。也可输入自己的文本。手动操作只展示统计。
3. 要检查设备上的文件，另行允许 **检查文件换行** 工具，重新核对服务选择。让 Agent 调用该工具，从系统选择器里选一份 UTF-8 文本。文件交给选中的服务，工具将统计写入回复并附上 `line-endings.txt`。Agent 对话仍需可用的模型。

工具通过 `files` 转交本次文件的句柄。示例服务仅统计前 64 KiB 内开始的换行，边界处会多读一个字节来判断是否为 CRLF。大文件的结果会标识取样范围，报告不包含文件正文。自行更换服务时请注意，获得句柄的服务可以读取文件其余内容。

单独复制这四个 Rust 协作示例的源码时，记得一并复制上级目录的 [exchange_wasm.rs](exchange_wasm.rs)，其中只有共用的缓冲区和 WASM 调用入口。使用编译好的插件无需复制源码。

## 在界面上使用插件

这四个示例使用插件接口 2.4，输出到 `scratch/v2-p5/packages/`。在「设置 → 工具与扩展 → 本机插件」导入同名的 `.marcel-plugin` 文件。只给必需权限就能单独使用，每个可选入口可以分开授权。

1. **传输估算**　打开工作台中的「传输估算」。保留默认的 100 MiB 与 20 Mbps，点「估算用时」得到「约 42 秒」。将大小单位改为 MB 后重新估算，结果是「约 40 秒」。桌面也可以用 `Alt+J` 打开。表单把四个值拼成文本传给 [Rust 函数](transfer-rust/lib.rs)，管理页试运行可以直接输入 `100 MiB 20 Mbps`。
2. **权限换算**　从工作台打开，默认显示 `644`。点「所有者」一行的「执行」格，变成 `744`。点「解释权限」查看 `rwxr--r--` 及三组权限的文字说明。点击 `600`、`644` 或 `755` 可直接切换常用组合。只换算普通文件的低九位权限。
3. **文本计数**　打开 Agent 输入框左侧的「字数」，粘贴 `你好 🌏`，点「统计」得到 4 个字符、3 个非空白字符、11 字节和 1 行。无需发送消息。字符按 Unicode 码点计数，结果不能直接用来估算模型费用。
4. **时间戳换算**　从工作台打开，保留默认的 `1704067200` 秒，点「换算时间」。UTC 显示 `2024-01-01 00:00:00`，UTC+8 显示当天 `08:00:00`。将后一个日期时间按 UTC+8 输入，点「换算时间戳」得到 `1704067200` 秒和 `1704067200000` 毫秒。两个时区按固定偏移计算，设备所在时区不影响结果。

| 可选入口 | 体验 |
| --- | --- |
| 传输估算 → ZIP 传输时间 | 桌面右键 ZIP 文件，或在手机点文件行尾的更多操作。信息卡改为 ZIP 大小和「按 20 Mbps 估算」按钮。插件只用字节数，不读文件内容和路径 |
| 权限换算 → 传输估算页的子位置 | 同时启用两个插件，在「传输估算」下方点「权限换算」。停用传输估算后，权限换算仍可从工作台进入 |
| 权限换算 → 终端 | Windows 在终端右键菜单打开浮窗，Android 从终端工具栏打开。安装时只选本机对应的入口 |
| 文本计数 → 在当前模型名前加标签 | 模型名称旁出现「AI」标记。原名称仍保留，点击照常选择模型 |
| 文本计数 → 离线小工坊的字词统计卡片 | 启用「离线小工坊」后让 Agent 用它统计字词。展开成功的工具卡即可看到「字词与阅读时长」和换行显示的原结果。宿主用 `source` 在本地渲染，结果不会传给计数插件的 WASM |

开发时可以对照 [传输估算清单](transfer-rust/manifest.in.json) 和 [权限换算清单](mode-rust/manifest.in.json)。前一个在表单中留出 `tools`，后一个用 `plugin:example.transfer-rust:tools` 加入此处。两者不共享输入和结果。自由页的 [布局](mode-rust/page.html)、[样式](mode-rust/page.css) 和 [交互](mode-rust/page.js) 在构建时写进清单的 `web`。点选权限位只更新页面，点「解释权限」才调用 [WASM](mode-rust/lib.rs)。

## 离线试运行

打开「设置 → 工具与扩展 → 本机插件」，点「导入插件」，核对来源、名称与权限后点「安装并启用」。点插件旁的「试运行」，选取操作并点击「运行」。请只用示例文本。

| 示例 | 操作         | 输入          | 预期结果                                             |
| ---- | ------------ | ------------- | ---------------------------------------------------- |
| Go   | 生成对话请求 | 你好，世界 🌏 | 包含输入原文和 `"stream":true` 的 JSON，未发出请求   |
| Go   | 列出模型     | 留空          | 列出 `example-local`                                 |
| Rust | 写入临时记忆 | 会议改到周三  | 显示已记住                                           |
| Rust | 按关键词检索 | 周三          | 找到刚才写入的内容                                   |
| Rust | 查看运行环境 | 留空          | 拒绝可选权限时提示未授权，允许后返回平台、架构及版本 |

`memory-rust` 把笔记保存在当前 WASM 实例中。请在写入后立即检索，空关键词会列出全部笔记。修改授权、停用、重启或回收实例会清空这些临时数据。写入和检索均无需授予 `host.info`。

在 Windows 上构建完 `model-go` 和 `memory-rust` 后，还可以用 Marcel 的实际运行环境自动检查这两份包的安装、调用、中文传递、授权和状态清理。测试使用临时目录，不会改动已安装的插件。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib real_wasi_examples_through_plugin_manager -- --ignored
```

## 分页保存离线便签

需要支持插件接口 2.2 的 Marcel。导入 `scratch/v2-p3/notebook-rust.marcel-plugin`，只需授权本机存储。每页保存一张便签，只在这台设备上使用。请勿填入密码或其他机密。

1. 打开「离线便签 → 插件设置」，选择「工作」，标题可填「本周安排」，点「保存设置」。
2. 在下方的「插件操作」里选择「写入便签（覆盖本页）」，输入两行正文，例如「周三开会 📅」和「带上会议记录」，点「运行」。再次写入会替换本页原有内容，空白输入不会覆盖。
3. 把便签页切换到「生活」，清空标题并保存设置。选择「读取本页便签」，留空运行，首次会提示暂无便签。可在这里写入购物清单。
4. 重启 Marcel，切回「工作」并保存设置，再读本页。应显示写入时的标题与两行正文。标题设置影响之后的写入，修改它不会改动已有便签。
5. 「删除本页便签」只清空已保存设置中选中的页。「插件设置 → 清除数据」或卸载会清空全部便签。更换插件包后，数据按包的文件摘要隔离。

在 Windows 上构建示例后，可以让 Marcel 在临时目录实际安装插件并验证换页、重启读取、删除和停用。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib notebook_rust_over_restart -- --ignored
```

## 接入模型渠道

需要支持插件接口 2.1 的 Marcel。默认的 `provider-go.marcel-plugin` 使用[清单](provider-go/manifest.in.json)里的 `https://api.openai.com/v1/chat/completions`。示例在本机列出 `gpt-4o-mini`，请按实际服务和账号权限选择模型。

1. 在「设置 → 工具与扩展 → 本机插件」导入模型渠道包。核对完整服务地址和权限后再安装。选用此渠道时，插件将收到提交给模型的消息，可能包括历史、系统提示、工具输出、图片、摘要或审批材料。
2. 需要 Bearer 鉴权时，在本机插件的「管理」中单独配置密钥。密钥由 Marcel 添加到请求头。请勿将密钥写入源码、命令行、服务地址或插件包。
3. 在「设置 → 模型」添加渠道，选择「本机插件」和「Go 模型渠道示例」，获取模型列表或手动填写模型名称，再保存设置。此插件只提供模型服务，不提供手动试运行操作。
4. 确认服务地址、账号与费用后再从对话中选择该模型发送消息。只想验证本地转换时，运行上面的 `--test` 即可。

### 改用自己的兼容服务

下面的例子需要设备本机已有测试服务。手机上的 `127.0.0.1` 指手机自身。普通网络服务使用 HTTPS，只有回环 IP 可用明文 HTTP。

```sh
python examples/plugins/build.py provider-go --endpoint http://127.0.0.1:18189/v1/chat/completions --auth bearer --model marcel-test --test
```

自定义包输出到 `scratch/v2-p2/provider-go-custom.marcel-plugin`。服务不需要凭据时可用 `--auth none`。默认包和自定义包的标识相同，导入时会提示替换。替换后请重新确认授权，必要时重新配置密钥。

在 Windows 上按上面的参数构建自定义包后，可以用下面的集成测试验证完整调用。测试需要本机 18189 端口空闲。它会临时启动一个仅限本机的模拟服务，使用内存中的测试密钥，校验模型列表、中文流式回复、工具参数、计量、意外断流、并发取消与停用。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib model_channel_go_plugin_over_loopback -- --ignored
```

示例保留消息、模型名和工具定义，开启 `stream` 与 `stream_options.include_usage`。服务应发送 Chat Completions 格式的 SSE 增量，再用 `data: [DONE]` 收尾。插件会保留工具参数片段与最后的用量帧。仅收到 `finish_reason` 就断开仍视为未完成。单个请求或事件连同转换结果各自须能放入 1 MiB 缓冲区。

## 登录账号、查询额度与保存结果

`accounts-go` 需要支持插件接口 2.2 的 Marcel。[清单](accounts-go/manifest.in.json)默认只访问设备自身的 `127.0.0.1:18189`。包里没有服务端，请勿在测试页面输入真实账号信息。没有启动模拟服务时，登录会失败。普通网络服务请使用 HTTPS 地址。

只想验证示例时，在 Windows 构建示例后运行下面的集成测试。测试会临时占用本机 18189 端口，结束后释放。

```sh
python examples/plugins/build.py accounts-go --test
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib accounts_go_over_loopback -- --ignored --test-threads=1
```

如果已有兼容的测试服务，也可手动体验。

1. 导入 `accounts-go.marcel-plugin` 并核对账号授权页、令牌地址、模型目录、对话地址与可选的查询余额地址。要试完整流程，请同时允许查询余额与本机存储。
2. 从本机插件的「插件设置」添加账号，填写本机别名，并在浏览器中授权。Marcel 使用授权码和 PKCE 登录，向资源接口添加 `X-Api-Key` 头。插件只接收本机账号标识。换账号后，下一次查询和对话使用新账号。
3. 在「试运行」选择「查看余额」，输入框留空即可。切换区域会改变下次查询的参数，昵称和显示详情只影响本机结果。拒绝查询余额权限后不会请求此接口。拒绝本机存储时仍可查额度，但无法查看历史。
4. 重启 Marcel，运行「上次查询结果」。该操作只读取当前账号上次的额度、区域与累计查询次数。切到没有查询过的账号，会提示无记录。
5. 在「设置 → 模型」添加本机插件渠道，选择「Go 账号与额度示例」并获取模型。选择测试模型后保存，再从 Agent 中发送消息。

### 对接自己的服务

| 接口 | 示例约定 |
| --- | --- |
| `/authorize`、`/token` | OAuth 公共客户端 `marcel-public`，作用域 `models`，支持 PKCE S256 和动态回环地址 `http://127.0.0.1:<端口>/oauth/callback` |
| `GET /models` | 返回 `{"data":[{"id":"marcel-test"}]}`，插件仅保留模型标识 |
| `POST /quota` | 请求 `{"region":"east"}` 或 `{"region":"west"}`，返回 `{"remaining":42}`。示例只使用非负整数额度 |
| `POST /v1/chat/completions` | 使用上面的流式 Chat Completions 约定 |

替换清单中的地址、客户端标识、作用域和鉴权头后重新构建。请勿填入客户端机密或用户凭据。查看[查询实现](accounts-go/quota.go)可了解如何用同一操作接收 HTTP 与存储结果。账号示例的模型服务兼容 Chat Completions，准备请求时返回 `{"useOriginalRequest":true}`，由 Marcel 复用原请求。需要改写请求体时可参考[独立模型示例](provider-go/main.go)并将转换好的对象放入 `result`。两个示例复用[流式事件转换](provider-go/chat/chat.go)。单独复制账号示例源码时，请保留相邻的 `provider-go` 目录，或修改 [go.mod](accounts-go/go.mod) 的本地路径。分发时只需一个插件包。

## 在对话里试用工具和服务

离线小工坊和 Go 离线助手需要插件接口 2.3，当前的离线长期记忆示例需要 2.5。在「本机插件」中分别导入希望试用的包。下面三个示例本身可以离线工作。让 Agent 调用示例工具仍需要可用的模型和会话。模型会自行选择工具，建议新开一轮并明确要求使用指定工具。

1. **离线小工坊**　允许统计文字，要求 Agent 统计一段中文。授权文件读写和文件报告工具后，可要求它给出手选文件的大小报告。要体验生图，请允许图片生成、文件写入，并将「图片生成」切到该插件。
2. **离线长期记忆**　选择该插件，开启记忆。让 Agent 记住一个测试偏好，在同一范围的新会话中确认。管理、后台复盘和外部访问可按需授权，详见[记忆示例](persistent-memory-rust/README.md)。切回内置可以重新看到原有记忆。示例数据由插件管理，卸载前请先保留需要的内容。
3. **Go 离线助手**　只授权「发送前」对应的事件，发送 `DEMO-PRIVATE`，检查正文是否改为 `[已隐藏]`。这条规则只用于演示。再分别授权和选择联网搜索、网页获取，搜索「插件」和读取 `https://example.com/marcel/plugins`，结果来自包里的演示资料。

### 接入自己的图片服务

[图片服务示例](image-service-rust/README.md) 演示单独实现同一个图片生成接口。它把提示词和可选尺寸交给你指定的服务，生成的 PNG 作为本机附件交付。默认地址仅占位。请先核对服务支持的格式及费用，构建时换成可信地址和模型，密钥在安装后通过「插件设置」填写。

```sh
python examples/plugins/build.py image-service-rust --test --endpoint https://example.invalid/v1/images/generations --model image-model
```

将生成的 `scratch/v2-p4/image-service-rust-custom.marcel-plugin` 导入任一支持的设备，在「服务提供方」切换「图片生成」。切换后，原来小工坊提供的文字统计和文件报告仍然可用。

## 修改示例

- 在 WASM 示例的 `manifest.in.json` 或纯界面、JavaScript 示例的 `manifest.json` 中修改插件标识、版本、操作或平台列表。只支持手机时，可将 `platforms` 改为 `["android"]`，并去掉不再适用的入口和权限。分发自己的插件请使用独立的标识。
- 纯界面示例只需重新压缩清单。JavaScript 示例修改后请重新运行构建脚本；它只收录一个 `main.js`，不扫描其他脚本。需要多个 ES 模块时，按[打包与摘要](../../docs/plugin-javascript.md#打包与摘要)组织文件和计算摘要。
- 修改 WASM 代码时保持操作编号和缓冲区字节数与清单一致。每次运行都从同一缓冲区读取输入、写回结果，返回 UTF-8 字节长度。负数表示调用失败。
- 对带有 WASM 的示例重新运行脚本。脚本把实际模块的 SHA-256 写入清单，再把 `manifest.json` 和 `plugin.wasm` 放到 ZIP 根目录。摘要用于检查内容是否一致，不证明发布者身份。

详见 [插件接口](../../docs/plugin-api.md) 和 [开发说明](../../docs/plugin-development.md)。
