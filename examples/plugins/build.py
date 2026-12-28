"""从示例源码生成本地插件包，编译文件和包只放在仓库的 scratch 下。"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


ROOT = Path(__file__).resolve().parent
OUT = ROOT.parents[1] / "scratch" / "v2-p1" / "samples"


def build_go(source, target, test):
    env = dict(os.environ, GOWORK="off")
    if test:
        subprocess.run(["go", "test", "."], cwd=source, env=env, check=True)
    env.update(GOOS="wasip1", GOARCH="wasm", CGO_ENABLED="0")
    subprocess.run(
        ["go", "build", "-buildmode=c-shared", "-buildvcs=false", "-trimpath",
         "-ldflags=-s -w", "-o", target, "."],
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


def package(manifest, wasm, output):
    manifest = dict(manifest, moduleSha256=hashlib.sha256(wasm).hexdigest())
    metadata = json.dumps(manifest, ensure_ascii=False, indent=2).encode("utf-8")
    # 固定 ZIP 时间戳，同一组输入重复打包不会仅因构建时间不同而改变摘要。
    with ZipFile(output, "w") as archive:
        archive.writestr(ZipInfo("manifest.json"), metadata, compress_type=ZIP_DEFLATED)
        archive.writestr(ZipInfo("plugin.wasm"), wasm, compress_type=ZIP_DEFLATED)
    print(output)


if __name__ == "__main__":
    builders = {"model-go": build_go, "memory-rust": build_rust}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("example", choices=builders, nargs="?")
    parser.add_argument("--test", action="store_true", help="打包前运行本机单元测试")
    args = parser.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    for name in [args.example] if args.example else builders:
        directory = ROOT / name
        module = OUT / f"{name}.wasm"
        builders[name](directory, module, args.test)
        template = json.loads((directory / "manifest.in.json").read_text(encoding="utf-8"))
        package(template, module.read_bytes(), OUT / f"{name}.marcel-plugin")
