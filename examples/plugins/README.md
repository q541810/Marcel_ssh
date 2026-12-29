# 本机插件示例

每个示例都能把同一份文件导入 Windows 和 Android。手机只需要 Marcel 和插件包。构建、单元测试和列出示例模型都在本机完成。

| 示例 | 使用位置 | 需要联网吗 |
| --- | --- | --- |
| [Go 请求示例](model-go/main.go) | 本机插件 → 试运行 | 无需联网，只生成请求文本 |
| [Rust 临时记忆](memory-rust/lib.rs) | 本机插件 → 试运行 | 无需联网，检索当前实例里的笔记 |
| [Go 模型渠道](provider-go/main.go) | 模型 → 添加渠道 | 发送对话时由 Marcel 访问指定服务，可能计费 |

## 构建

在仓库根目录执行。脚本只依赖 Python 3.9 以上的标准库。可单独构建任一示例，只需安装对应的工具链。

**Go 1.24 及以上**

```sh
python examples/plugins/build.py model-go --test
python examples/plugins/build.py provider-go --test
```

**Rust 稳定版**

```sh
rustup target add wasm32-wasip1
python examples/plugins/build.py memory-rust --test
```

两个工具链都已安装时，运行 `python examples/plugins/build.py --test` 即可构建全部示例。`--test` 会先执行对应的本机单元测试。若系统使用 `python3` 命令，请相应替换。

`model-go` 和 `memory-rust` 输出到 `scratch/v2-p1/samples/`，`provider-go` 输出到 `scratch/v2-p2/`。把需要的 `.marcel-plugin` 文件复制到手机即可。若文件选择器只显示 ZIP，可以将后缀改成 `.zip`，无需解压。

## 离线试运行

打开「设置 → 工具与扩展 → 本机插件」，点「导入插件」，核对来源、名称与权限后点「安装并启用」。点插件旁的「试运行」，选取操作并点击「运行」。请只用示例文本。

| 示例 | 操作         | 输入          | 预期结果                                             |
| ---- | ------------ | ------------- | ---------------------------------------------------- |
| Go   | 生成对话请求 | 你好，世界 🌏 | 包含输入原文和 `"stream":true` 的 JSON，未发出请求   |
| Go   | 列出模型     | 留空          | 列出 `example-local`                                 |
| Rust | 写入临时记忆 | 会议改到周三  | 显示已记住                                           |
| Rust | 按关键词检索 | 周三          | 找到刚才写入的内容                                   |
| Rust | 查看运行环境 | 留空          | 拒绝可选权限时提示未授权，允许后返回平台、架构及版本 |

Rust 示例把笔记保存在当前 WASM 实例中。请在写入后立即检索，空关键词会列出全部笔记。修改授权、停用、重启或回收实例会清空这些临时数据。写入和检索均无需授予 `host.info`。

在 Windows 上构建完两个离线示例后，还可以用 Marcel 的实际运行环境自动检查这两份包的安装、调用、中文传递、授权和状态清理。测试使用临时目录，不会改动已安装的插件。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib real_wasi_examples_through_plugin_manager -- --ignored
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

## 修改示例

- 修改 `manifest.in.json` 中的插件标识、版本、操作或平台列表。只支持手机时，可将 `platforms` 改为 `["android"]`。分发自己的插件请使用独立的标识。
- 修改代码时保持操作编号和缓冲区字节数与清单一致。每次运行都从同一缓冲区读取输入、写回结果，返回 UTF-8 字节长度。负数表示调用失败。
- 重新运行脚本。脚本把实际模块的 SHA-256 写入清单，再把 `manifest.json` 和 `plugin.wasm` 放到 ZIP 根目录。摘要用于检查内容是否一致，不证明发布者身份。

详见 [插件接口](../../docs/plugin-api.md) 和 [开发说明](../../docs/plugin-development.md)。
