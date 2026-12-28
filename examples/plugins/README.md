# 本机插件示例

这两个示例用同一份插件包在 Windows 和 Android 上试运行。手机只需要 Marcel 和插件包。示例不访问网络、真实账号或 SSH 会话。

## 构建

在仓库根目录执行。脚本只依赖 Python 3.9 以上的标准库。可单独构建任一示例，只需安装对应的工具链。

**Go 1.24 及以上**

```sh
python examples/plugins/build.py model-go --test
```

**Rust 稳定版**

```sh
rustup target add wasm32-wasip1
python examples/plugins/build.py memory-rust --test
```

两个工具链都已安装时，运行 `python examples/plugins/build.py --test` 即可构建全部示例。`--test` 会先执行对应的本机单元测试。若系统使用 `python3` 命令，请相应替换。

在 `scratch/v2-p1/samples/` 中找到 `model-go.marcel-plugin` 或 `memory-rust.marcel-plugin`。把需要的文件复制到手机即可。若文件选择器只显示 ZIP，可以将后缀改成 `.zip`，无需解压。

## 在 Marcel 中试运行

打开「设置 → 工具与扩展 → 本机插件」，点「导入插件」，核对来源、名称与权限后点「安装并启用」。点插件旁的「试运行」，选取操作并点击「运行」。请只用示例文本。

| 示例 | 操作         | 输入          | 预期结果                                             |
| ---- | ------------ | ------------- | ---------------------------------------------------- |
| Go   | 生成对话请求 | 你好，世界 🌏 | 包含输入原文和 `"stream":true` 的 JSON，未发出请求   |
| Go   | 列出模型     | 留空          | 列出 `example-local`                                 |
| Rust | 写入临时记忆 | 会议改到周三  | 显示已记住                                           |
| Rust | 按关键词检索 | 周三          | 找到刚才写入的内容                                   |
| Rust | 查看运行环境 | 留空          | 拒绝可选权限时提示未授权，允许后返回平台、架构及版本 |

Rust 示例把笔记保存在当前 WASM 实例中。请在写入后立即检索，空关键词会列出全部笔记。修改授权、停用、重启或回收实例会清空这些临时数据。写入和检索均无需授予 `host.info`。

在 Windows 上构建完两个示例后，还可以用 Marcel 的实际运行环境自动检查两份包的安装、调用、中文传递、授权和状态清理。测试使用临时目录，不会改动已安装的插件。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib real_wasi_examples_through_plugin_manager -- --ignored
```

## 修改示例

- 修改 `manifest.in.json` 中的插件标识、版本、操作或平台列表。只支持手机时，可将 `platforms` 改为 `["android"]`。分发自己的插件请使用独立的标识。
- 修改代码时保持操作编号和缓冲区字节数与清单一致。每次运行都从同一缓冲区读取输入、写回结果，返回 UTF-8 字节长度。负数表示调用失败。
- 重新运行脚本。脚本把实际模块的 SHA-256 写入清单，再把 `manifest.json` 和 `plugin.wasm` 放到 ZIP 根目录。摘要用于检查内容是否一致，不证明发布者身份。

详见 [插件接口](../../docs/plugin-api.md) 和 [开发说明](../../docs/plugin-development.md)。
