"""从示例源码生成本地插件包，编译文件和包只放在仓库的 scratch 下。"""

import argparse
import hashlib
from io import BytesIO
import ipaddress
import json
import os
from pathlib import Path
from shutil import copyfile
import subprocess
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


ROOT = Path(__file__).resolve().parent
SCRATCH = ROOT.parents[1] / "scratch"
OUT = SCRATCH / "v2-p1" / "samples"
UI_PACKAGES = SCRATCH / "v2-p5" / "packages"
EXCHANGE_PACKAGES = SCRATCH / "v2-p6" / "packages"
JS_PACKAGES = SCRATCH / "plugins" / "packages"
MAX_PACKAGE_BYTES = 16 * 1024 * 1024


def build_go(source, target, test, model=None):
    env = dict(os.environ, GOWORK="off")
    flags = "-ldflags=-s -w"
    if model is not None:
        # -X 覆盖模块内的本地列表。JSON 转义后再保护 Go 链接器的单引号边界。
        models = json.dumps({"data": [{"id": model}]}, separators=(",", ":"))
        flags += " -X 'main.modelsJSON=" + models.replace("'", r"\u0027") + "'"
    if test:
        subprocess.run(["go", "test", flags, "."], cwd=source, env=env, check=True)
    env.update(GOOS="wasip1", GOARCH="wasm", CGO_ENABLED="0")
    subprocess.run(
        ["go", "build", "-buildmode=c-shared", "-buildvcs=false", "-trimpath",
         flags, "-o", target, "."],
        cwd=source, env=env, check=True,
    )


def build_rust(source, target, test):
    rustc = ["rustc", "--edition=2021", "lib.rs"]
    if test:
        with TemporaryDirectory(dir=target.parent) as directory:
            binary = Path(directory) / ("tests.exe" if os.name == "nt" else "tests")
            subprocess.run([*rustc, "--test", "-o", binary], cwd=source, check=True)
            subprocess.run([binary], check=True)
    subprocess.run(
        [*rustc, "--crate-type=cdylib", "--target=wasm32-wasip1",
         "-Copt-level=s", "-Cpanic=abort", "-Cstrip=symbols", "-o", target],
        cwd=source, check=True,
    )


def build_cargo(source, target, test):
    artifacts = target.parent / (source.name.removesuffix("-rust") + "-target")
    flags = ["--locked", "--target-dir", artifacts, "--jobs", "2"]
    if test:
        subprocess.run(["cargo", "test", *flags], cwd=source, check=True)
    subprocess.run(
        ["cargo", "build", *flags, "--release", "--target", "wasm32-wasip1"],
        cwd=source, check=True,
    )
    copyfile(artifacts / "wasm32-wasip1" / "release" / (source.name.replace("-", "_") + ".wasm"), target)


def write_archive(files, output, test=False):
    if len(files["manifest.json"]) > 64 * 1024:
        raise ValueError("清单超过 64 KiB，请精简声明或页面资源")
    # 固定 ZIP 时间戳，同一组输入重复打包不会仅因构建时间不同而改变摘要。
    data = BytesIO()
    with ZipFile(data, "w") as archive:
        for name, content in files.items():
            archive.writestr(ZipInfo(name), content, compress_type=ZIP_DEFLATED)
    if data.tell() > MAX_PACKAGE_BYTES:
        raise ValueError("插件包超过 16 MiB")
    output.write_bytes(data.getvalue())
    if test:
        with ZipFile(output) as archive:
            if archive.namelist() != list(files) or any(
                archive.read(name) != content for name, content in files.items()
            ):
                raise ValueError("插件包的文件列表或内容与打包输入不一致")
    print(output)


def package(manifest, module, output, entry="plugin.wasm", test=False):
    if len(module) > MAX_PACKAGE_BYTES:
        raise ValueError("插件模块超过 16 MiB")
    manifest = dict(manifest, moduleSha256=hashlib.sha256(module).hexdigest())
    metadata = json.dumps(manifest, ensure_ascii=False, indent=2).encode("utf-8")
    write_archive({"manifest.json": metadata, entry: module}, output, test)


def package_ui(source, output, test):
    # 只复制作者的原始清单。用系统 ZIP 工具压缩该文件也能得到相同的包结构。
    metadata = (source / "manifest.json").read_bytes()
    if json.loads(metadata.decode("utf-8")).get("runtime") != "ui":
        raise ValueError("单文件示例需要声明 runtime 为 ui")
    write_archive({"manifest.json": metadata}, output, test)


def package_js(source, output, test):
    manifest = json.loads((source / "manifest.json").read_text(encoding="utf-8"))
    if manifest.get("runtime") != "javascript":
        raise ValueError("JavaScript 示例需要声明 runtime 为 javascript")
    # 只收录入口，不扫描测试或外部脚本。校验编码时保留原始换行和摘要字节。
    code = (source / "main.js").read_bytes()
    if not code or "\0" in code.decode("utf-8"):
        raise ValueError("main.js 须为非空且不含空字节的 UTF-8 源码")
    package(manifest, code, output, entry="plugin.js", test=test)


def endpoint(value):
    # 构建前先拦下明显含凭据或使用公网明文 HTTP 的地址。安装时由 Marcel 再完整校验。
    try:
        parts = urlsplit(value)
        if parts.hostname and parts.username is None and parts.port != 0 and not any(
            c.isspace() or not c.isprintable() or c in "?#\\" for c in value
        ):
            if parts.scheme == "https" or (
                parts.scheme == "http" and ipaddress.ip_address(parts.hostname).is_loopback
            ):
                return value
    except ValueError:
        pass
    raise argparse.ArgumentTypeError("请使用 HTTPS 或回环 IP 的 HTTP 地址，不含账号、查询或片段")


if __name__ == "__main__":
    builders = {
        "model-go": (build_go, OUT),
        "memory-rust": (build_rust, OUT),
        "provider-go": (build_go, SCRATCH / "v2-p2"),
        "accounts-go": (build_go, SCRATCH / "v2-p3"),
        "notebook-rust": (build_cargo, SCRATCH / "v2-p3"),
        "studio-rust": (build_cargo, SCRATCH / "v2-p4"),
        "persistent-memory-rust": (build_cargo, SCRATCH / "v2-p4"),
        "automation-go": (build_go, SCRATCH / "v2-p4"),
        "image-service-rust": (build_cargo, SCRATCH / "v2-p4"),
        "transfer-rust": (build_rust, UI_PACKAGES),
        "mode-rust": (build_rust, UI_PACKAGES),
        "text-meter-go": (build_go, UI_PACKAGES),
        "timestamp-ui": (package_ui, UI_PACKAGES),
        "quick-note-ui": (package_ui, EXCHANGE_PACKAGES),
        "checklist-rust": (build_cargo, EXCHANGE_PACKAGES),
        "lines-rust": (build_cargo, EXCHANGE_PACKAGES),
        "unique-go": (build_go, EXCHANGE_PACKAGES),
        "tally-rust": (build_cargo, EXCHANGE_PACKAGES),
        "file-audit-rust": (build_cargo, EXCHANGE_PACKAGES),
        "line-endings-go": (build_go, EXCHANGE_PACKAGES),
        "magpie-js": (package_js, JS_PACKAGES),
    }
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("example", choices=builders, nargs="?")
    parser.add_argument("--test", action="store_true", help="运行 Go/Rust 本机单元测试，或仅校验界面和 JavaScript 包内容")
    parser.add_argument("--endpoint", type=endpoint, help="完整的对话请求地址（provider-go）或图片生成地址（image-service-rust）")
    parser.add_argument("--auth", choices=["bearer", "none"], help="provider-go 的鉴权方式")
    parser.add_argument("--model", help="provider-go 列出的模型或 image-service-rust 的默认图片模型")
    args = parser.parse_args()
    custom = any(v is not None for v in (args.endpoint, args.auth, args.model))
    if custom and args.example not in ("provider-go", "image-service-rust"):
        parser.error("自定义服务选项仅用于 provider-go 和 image-service-rust 示例")
    if args.auth is not None and args.example != "provider-go":
        parser.error("--auth 仅适用于 provider-go。图片服务使用宿主管理的账号")
    if args.model is not None and (
        not args.model.strip() or args.model != args.model.strip() or not args.model.isprintable()
    ):
        parser.error("请填写非空的模型名称，不含首尾空白或控制字符")
    for name in [args.example] if args.example else builders:
        directory = ROOT / name
        build, output = builders[name]
        output.mkdir(parents=True, exist_ok=True)
        stem = name + ("-custom" if custom else "")
        archive = output / f"{stem}.marcel-plugin"
        if build in (package_ui, package_js):
            build(directory, archive, args.test)
            continue
        # 组合示例可以把整个 packages 目录复制到手机，编译产物单独保存。
        build_dir = output.parent / "build" if output == EXCHANGE_PACKAGES else output
        build_dir.mkdir(parents=True, exist_ok=True)
        module = build_dir / f"{stem}.wasm"
        template = json.loads((directory / "manifest.in.json").read_text(encoding="utf-8"))
        if (directory / "page.html").is_file():
            # 同一份本地页面用于工作台、终端和另一插件发布的子位置。
            # 资源在构建时嵌入清单，安装包中无需额外文件或网页服务。
            page = {
                field: (directory / f"page.{suffix}").read_text(encoding="utf-8")
                for field, suffix in (("html", "html"), ("css", "css"), ("script", "js"))
                if (directory / f"page.{suffix}").is_file()
            }
            for entry in template.get("ui", []):
                if "web" in entry and not entry["web"].get("html"):
                    entry["web"].update(page)
        if custom and name == "image-service-rust":
            services = template["services"]
            if args.endpoint:
                route = next(r for r in services["routes"] if r["id"] == "generate")
                route["endpoint"] = args.endpoint
            if args.model:
                model = next(s for s in services["settings"] if s["id"] == "model")
                model["default"] = args.model
        if custom and name == "provider-go":
            if args.endpoint:
                template["modelProvider"]["endpoint"] = args.endpoint
            if args.auth:
                template["modelProvider"]["auth"] = args.auth
            build_go(directory, module, args.test, args.model)
        else:
            build(directory, module, args.test)
        package(template, module.read_bytes(), archive)
