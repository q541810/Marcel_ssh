"""Generate an entry for linux-runtime.json from the actual signed APK.

By default only stdout is written. Older protocols and other ABIs are kept.
Use --inspect to check a test APK locally without generating any download URL.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import urlsplit
from zipfile import ZipFile


def sdk_tools():
    root = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if not root:
        raise ValueError("Set ANDROID_HOME to the Android SDK")
    return max((p for p in (Path(root) / "build-tools").iterdir()
                if re.fullmatch(r"\d+(\.\d+)+", p.name)),
               key=lambda p: tuple(map(int, p.name.split("."))))


def run(*args):
    result = subprocess.run(args, check=True, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
    return result.stdout.decode("utf-8", errors="replace")


def inspect(apk, package, allow_debug=False):
    tools = sdk_tools()
    aapt = tools / ("aapt.exe" if os.name == "nt" else "aapt")
    info = run(aapt, "dump", "badging", apk)
    package_line = next(line for line in info.splitlines() if line.startswith("package:"))
    fields = dict(re.findall(r"(\w+)='([^']+)'", package_line))
    if fields.get("name") != package:
        raise ValueError(f"Expected {package}, received {fields.get('name')}")
    if not allow_debug and "application-debuggable" in info:
        raise ValueError("Debug APKs cannot be included in the release manifest")
    java = Path(os.environ["JAVA_HOME"]) / "bin/java" if "JAVA_HOME" in os.environ else "java"
    signer = run(java, "-Duser.language=en", "-Duser.country=US", "-jar", tools / "lib/apksigner.jar", "verify", "--print-certs", apk)
    fingerprints = set(re.findall(r"Signer(?: #\d+|:) certificate SHA-256 digest: ([0-9a-fA-F]{64})", signer))
    if not fingerprints:
        raise ValueError("Missing signing certificate")
    return fields, fingerprints


def digest(apk):
    sha = hashlib.sha256()
    with apk.open("rb") as stream:
        for data in iter(lambda: stream.read(1024 * 1024), b""):
            sha.update(data)
    return sha.hexdigest()


def metadata(apk, host, testing):
    fields, signer = inspect(apk, "com.marcel.ssh.linux", testing)
    if host:
        _, trusted = inspect(host, "com.marcel.ssh", testing)
        if signer != trusted:
            raise ValueError("The companion and Marcel SSH must have the same signer")
    with ZipFile(apk) as archive:
        names = set(archive.namelist())
        cpus = [name.split("/")[1] for name in names
                if re.fullmatch("lib/[^/]+/libmarcel_linux[.]so", name)]
        if len(cpus) != 1 or cpus[0] not in ("arm64-v8a", "x86_64"):
            raise ValueError("Build one supported CPU architecture per APK")
        abi = cpus[0]
        for lib in ["libproot", "libproot_loader", "libtalloc", "libandroid-shmem"]:
            archive.getinfo(f"lib/{abi}/{lib}.so")
        if archive.getinfo("assets/debian.img").compress_type != 0:
            raise ValueError("The Debian image must be stored uncompressed")
    aapt = sdk_tools() / ("aapt.exe" if os.name == "nt" else "aapt")
    xml = run(aapt, "dump", "xmltree", apk, "AndroidManifest.xml")
    bounds = dict(re.findall(r'="marcel\.linux\.(min|max)"[^\n]*\n\s*A: android:value[^\n]*?\(type 0x10\)(0x[0-9a-fA-F]+)', xml))
    lo, hi = int(bounds["min"], 16), int(bounds["max"], 16)
    code = int(fields["versionCode"])
    version = fields["versionName"]
    if not (0 < lo <= hi and code > 0 and re.fullmatch(r"\d+\.\d+\.\d+", version)):
        raise ValueError("Invalid protocol range or component version")
    return dict(abi=abi, version=version, code=code, minProtocol=lo, maxProtocol=hi,
                size=apk.stat().st_size, sha256=digest(apk))


def https(url):
    parsed = urlsplit(url)
    if parsed.scheme != "https" or not parsed.hostname or parsed.username is not None:
        raise ValueError("Use a public HTTPS APK URL without credentials")
    return url


def merge(current, package):
    if current.get("schema") != 1 or not isinstance(current.get("packages"), list):
        raise ValueError("Unsupported linux-runtime.json schema")
    entries = list(current["packages"])
    for existing in entries:
        if (existing["abi"], existing["code"]) == (package["abi"], package["code"]):
            if existing != package:
                raise ValueError("A published ABI/versionCode cannot be reused for another build")
            return current
    entries.append(package)
    return dict(current, packages=sorted(entries, key=lambda p: (p["abi"], p["code"])))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("--host", type=Path, help="Previously signed Marcel SSH APK for certificate comparison")
    parser.add_argument("--inspect", action="store_true")
    parser.add_argument("--url")
    parser.add_argument("--mirror", action="append", default=[])
    parser.add_argument("--base", type=Path, default=Path(__file__).resolve().parents[4] / "linux-runtime.json")
    args = parser.parse_args()
    if not args.inspect and not (args.url and args.host):
        parser.error("Generating a manifest requires both --host and --url")
    item = metadata(args.apk, args.host, args.inspect)
    if args.inspect:
        result = item
    else:
        item["installer_url"] = https(args.url)
        item["installer_mirrors"] = [https(u) for u in args.mirror]
        result = merge(json.loads(args.base.read_text(encoding="utf-8")), item)
    print(json.dumps(result, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
