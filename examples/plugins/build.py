"""从示例源码生成本地插件包，编译文件和包只放在仓库的 scratch 下。"""

import argparse
import hashlib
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
        with TemporaryDirectory(dir=OUT) as directory:
            binary = Path(directory) / ("tests.exe" if os.name == "nt" else "tests")
            subprocess.run([*rustc, "--test", "-o", binary], cwd=source, check=True)
            subprocess.run([binary], check=True)
    subprocess.run(
        [*rustc, "--crate-type=cdylib", "--target=wasm32-wasip1",
         "-Copt-level=s", "-Cpanic=abort", "-Cstrip=symbols", "-o", target],
        cwd=source, check=True,
    )


def build_notebook(source, target, test):
    artifacts = target.parent / "notebook-target"
    flags = ["--locked", "--target-dir", artifacts, "--jobs", "2"]
    if test:
        subprocess.run(["cargo", "test", *flags], cwd=source, check=True)
    subprocess.run(
        ["cargo", "build", *flags, "--release", "--target", "wasm32-wasip1"],
        cwd=source, check=True,
    )
    copyfile(artifacts / "wasm32-wasip1" / "release" / "notebook_rust.wasm", target)


def package(manifest, wasm, output):
    manifest = dict(manifest, moduleSha256=hashlib.sha256(wasm).hexdigest())
    metadata = json.dumps(manifest, ensure_ascii=False, indent=2).encode("utf-8")
    # 固定 ZIP 时间戳，同一组输入重复打包不会仅因构建时间不同而改变摘要。
    with ZipFile(output, "w") as archive:
        archive.writestr(ZipInfo("manifest.json"), metadata, compress_type=ZIP_DEFLATED)
        archive.writestr(ZipInfo("plugin.wasm"), wasm, compress_type=ZIP_DEFLATED)
    print(output)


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
        "notebook-rust": (build_notebook, SCRATCH / "v2-p3"),
    }
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("example", choices=builders, nargs="?")
    parser.add_argument("--test", action="store_true", help="打包前运行本机单元测试")
    parser.add_argument("--endpoint", type=endpoint, help="provider-go 的完整对话请求地址")
    parser.add_argument("--auth", choices=["bearer", "none"], help="provider-go 的鉴权方式")
    parser.add_argument("--model", help="provider-go 在本机列出的模型名称")
    args = parser.parse_args()
    custom = any(v is not None for v in (args.endpoint, args.auth, args.model))
    if custom and args.example != "provider-go":
        parser.error("自定义模型选项仅用于 provider-go 示例")
    if args.model is not None and (
        not args.model.strip() or args.model != args.model.strip() or not args.model.isprintable()
    ):
        parser.error("请填写非空的模型名称，不含首尾空白或控制字符")
    for name in [args.example] if args.example else builders:
        directory = ROOT / name
        build, output = builders[name]
        output.mkdir(parents=True, exist_ok=True)
        stem = name + ("-custom" if custom else "")
        module = output / f"{stem}.wasm"
        template = json.loads((directory / "manifest.in.json").read_text(encoding="utf-8"))
        if custom:
            if args.endpoint:
                template["modelProvider"]["endpoint"] = args.endpoint
            if args.auth:
                template["modelProvider"]["auth"] = args.auth
            build_go(directory, module, args.test, args.model)
        else:
            build(directory, module, args.test)
        package(template, module.read_bytes(), output / f"{stem}.marcel-plugin")
