# 在线图片生成

在 Windows 或 Android 上，让 Agent 调用自己选择的图片服务，取回一张 PNG。手机可直接安装同一个插件包，生成时需要联网访问图片服务。每台设备都要单独添加账号、授权和选择提供方。

**只填写你信任的服务地址。** Marcel 会把账号密钥加入发给该地址的请求头。服务方也会收到图片描述、模型名和可选尺寸，可能按次收费。取消或超时后，服务方仍可能继续生成并扣费，重试前请先查看服务方的记录。

## 构建和使用

在仓库根目录用稳定版 Rust 和 Python 3.9 以上版本运行以下命令。默认的 `example.invalid` 是无法连接真实服务的占位域名，适合验证构建。实际使用前，把 `--endpoint` 换成可信服务完整的 HTTPS 生成地址，把 `--model` 换成它支持的模型名。不要把密钥放在命令、地址或代码里。

```sh
rustup target add wasm32-wasip1
python examples/plugins/build.py image-service-rust --test --endpoint https://example.invalid/v1/images/generations --model image-model
```

1. 在 **设置 → 工具与扩展 → 本机插件** 导入 `scratch/v2-p4/image-service-rust-custom.marcel-plugin`。核对固定的服务地址和权限后启用。更换地址需要重新构建和导入。
2. 在 **插件设置** 添加账号。只在专用密钥框填写密钥本身，Marcel 会自动加上 `Bearer ` 前缀。确认已选中该账号，填好图片模型名。如果服务要求显式指定返回格式，打开 **显式请求 Base64 图片**。
3. 在 **服务提供方 → 图片生成** 选中 **在线图片生成**。用支持工具调用的模型在普通 Agent 对话中发送“请调用 generate_image 生成一张雨后街头的图片，尺寸 1024x1024”。出现审批时请核对描述与服务地址。插件没有单独的试运行入口。
4. 在回复的附件卡中查看或另存 `generated.png`。更换插件包后，请重新核对授权、账号和提供方。

## 服务格式

服务需接受一次 POST，在 **30 秒**内建立连接，并在请求开始后 **5 分钟**内返回完整的 JSON 响应。请求体示例如下，未指定尺寸时会省略 `size`。默认不传 `response_format`，打开上述开关才会添加 `"response_format":"b64_json"`。

```json
{"model":"image-model","prompt":"雨后的街头","size":"1024x1024"}
```

响应应将第一张 PNG 的标准 Base64 字符串放在 `/data/0/b64_json`，不带 `data:` 前缀。解压后的整份 JSON 最多 **16 MiB**。下面用省略号示意图片内容。

```json
{"data":[{"b64_json":"iVBORw0KGgo…"}]}
```

如果服务只返回图片网址、任务编号或其他图片格式，这个示例无法直接使用。地址必须是最终接口，宿主不跟随重定向。

[插件入口](lib.rs) 通过 [清单](manifest.in.json) 中授权的 `generate` 路由请求一次 `transfer`。账号鉴权、下载、解码和文件校验均由宿主处理。WASM 只用本次文件标识交付图片，模型不会收到密钥、图片字节或服务原始响应。协议见[插件接口](../../../docs/plugin-api.md)。
