"""Build one independent, offline Linux companion. Never run by the SSH app build."""
import gzip
import hashlib
import io
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import urllib.request

BASE = Path(__file__).resolve().parent
CACHE = Path(os.environ.get("MARCEL_LINUX_CACHE", BASE / "build" / "downloads"))
TERMUX = "https://packages.termux.dev/apt/termux-main/pool/main/"
ROOT = "https://github.com/termux/proot-distro/releases/download/v4.29.0/"
SFTP = "https://deb.debian.org/debian/pool/main/o/openssh/"
# Each hash pins the entire upstream artifact, including the Debian ar header.
SOURCES = {
    "arm64-v8a": (
        "aarch64", "arm64",
        "3834a11cbc6496935760bdc20cca7e2c25724d0cd8f5e4926da8fd5ca1857918",
        "da329490a50b9708d3be17357013cb3cd1c20b84c1849b51d437cb19ea2b1439",
        "556591f43bb773ad8777e1a29522640866a55f95dab71914418b94a8c58ad5a7",
        "0da3a24d558b93c92bcf8d611e0826a99ff96e396b148e6cdf33b47c47c57ff6",
        "c949831340f9af9e70a6dab740fc9cdff6dd0b249bf9d7d640f6486036476e05",
    ),
    "x86_64": (
        "x86_64", "amd64",
        "4b8f33b80a10d734ff935e5934588572f860c0c38a68bf91db59af0580370716",
        "34ffe5451db21351365202c4932b0713d668628c34aad4a04046fe2dacc9e388",
        "b8c6d95f20075dc1f9ec6573575b2444e8d526e48e0d8d6d5cf4e071e6e06530",
        "ffa9e4c87467b158b148d0ff92dda796aa038276c2075af3269cdcdb06f25797",
        "28a82485438fafc8d6a7552ab61cac827338c16f39e3790d6ebcc146d452e542",
    ),
}


def source(url, sha):
    CACHE.mkdir(parents=True, exist_ok=True)
    target = CACHE / url.rsplit("/", 1)[1]
    part = target.with_suffix(".part")
    candidate = target
    if not target.exists():
        with urllib.request.urlopen(url, timeout=90) as response, part.open("wb") as output:
            shutil.copyfileobj(response, output)
        candidate = part
    if hashlib.sha256(candidate.read_bytes()).hexdigest() != sha:
        raise ValueError(f"SHA-256 mismatch for {target.name}")
    if candidate != target:
        candidate.replace(target)
    return target


def deb(url, sha, suffix):
    with source(url, sha).open("rb") as f:
        if f.read(8) != b"!<arch>\n":
            raise ValueError("Bad Debian archive")
        while header := f.read(60):
            length = int(header[48:58])
            data = f.read(length)
            f.read(length % 2)
            if not header.startswith(b"data.tar."):
                continue
            with tarfile.open(fileobj=io.BytesIO(data)) as archive:
                for entry in archive:
                    if not entry.name.endswith(suffix):
                        continue
                    if entry.isfile():
                        return archive.extractfile(entry).read()
                    if suffix.endswith("/copyright") and entry.issym():
                        # Termux uses a shared directory which is not on the
                        # phone. Map only these known texts to Debian's copies.
                        return {
                            "../../LICENSES/GPL-2.0.txt": "usr/share/common-licenses/GPL-2",
                            "../../LICENSES/GPL-3.0.txt": "usr/share/common-licenses/GPL-3",
                        }[entry.linkname]
    raise ValueError(f"Missing {suffix} in {url}")


def rootfs(target, debian, sftp, notices):
    # No extraction on the build machine. Strip only the distribution prefix.
    with tarfile.open(debian, "r|xz") as image, target.open("wb") as out, \
            gzip.GzipFile(fileobj=out, mode="wb", compresslevel=5, mtime=0) as gz, \
            tarfile.open(fileobj=gz, mode="w|") as payload:
        shared = {ref: None for ref in notices.values() if isinstance(ref, str)}
        for entry in image:
            entry.name = entry.name.partition("/")[2]
            if not entry.name or not (entry.isdir() or entry.issym() or entry.isfile()):
                continue
            entry.pax_headers.clear()
            if entry.name in shared and entry.isfile():
                shared[entry.name] = image.extractfile(entry).read()
                payload.addfile(entry, io.BytesIO(shared[entry.name]))
            else:
                payload.addfile(entry, image.extractfile(entry) if entry.isfile() else None)
        for name in ("root/Downloads", "usr/lib/openssh"):
            folder = tarfile.TarInfo(name)
            folder.type, folder.mode = tarfile.DIRTYPE, 0o755
            payload.addfile(folder)
        def add_file(name, data, mode):
            entry = tarfile.TarInfo(name)
            entry.size, entry.mode = len(data), mode
            payload.addfile(entry, io.BytesIO(data))

        add_file("usr/lib/openssh/sftp-server", sftp, 0o755)
        for package, text in notices.items():
            if isinstance(text, str):
                text = shared[text]
            if not text:
                raise ValueError(f"No copyright text found for {package}")
            add_file(f"usr/share/doc/marcel-linux/{package}/copyright", text, 0o644)


def prepare(abi, dest):
    arch, deb_arch, deb_sha, proot_sha, talloc_sha, shm_sha, server_sha = SOURCES[abi]
    libs = dest / "jniLibs" / abi
    assets = dest / "assets"
    for folder in (assets, libs):
        folder.mkdir(exist_ok=True, parents=True)
    proot = TERMUX + f"p/proot/proot_5.1.107.105_{arch}.deb"
    talloc = TERMUX + f"libt/libtalloc/libtalloc_2.5.0_{arch}.deb"
    shmem = TERMUX + f"liba/libandroid-shmem/libandroid-shmem_0.7_{arch}.deb"
    # Android only extracts lib*.so. Keep the dynamic string table offsets
    # unchanged when removing the Debian soname version suffix.
    for name, data in (
        ("libproot", deb(proot, proot_sha, "/bin/proot")),
        ("libproot_loader", deb(proot, proot_sha, "/proot/loader")),
        ("libtalloc", deb(talloc, talloc_sha, "/libtalloc.so.2.5.0")),
        ("libandroid-shmem", deb(shmem, shm_sha, "/libandroid-shmem.so")),
    ):
        data = data.replace(b"libtalloc.so.2\0", b"libtalloc.so\0\0\0")
        (libs / (name + ".so")).write_bytes(data)
    debian = source(ROOT + f"debian-trixie-{arch}-pd-v4.29.0.tar.xz", deb_sha)
    server = deb(SFTP + f"openssh-sftp-server_10.0p1-7+deb13u4_{deb_arch}.deb",
                 server_sha, "/openssh/sftp-server")
    # The SFTP package links its copyright to openssh-client, which isn't
    # part of the minimal image. Use the exact corresponding Debian source.
    openssh = source(SFTP + "openssh_10.0p1-7+deb13u4.debian.tar.xz",
                     "102e1065030c6002acabd7f896eeba1462bf54b4d7393bac34b0308312868ec6")
    with tarfile.open(openssh) as archive:
        notices = {"openssh-sftp-server": archive.extractfile("debian/copyright").read()}
    for package, url, sha in (
        ("proot", proot, proot_sha),
        ("libandroid-shmem", shmem, shm_sha),
        ("libtalloc", talloc, talloc_sha),
    ):
        notices[package] = deb(url, sha, f"/share/doc/{package}/copyright")
    rootfs(assets / "debian.img", debian, server, notices)
    ndk = Path(os.environ["NDK_HOME"])
    host = {"Windows": "windows", "Darwin": "darwin", "Linux": "linux"}[platform.system()]
    target = arch + "-linux-android"
    tools = ndk / "toolchains" / "llvm" / "prebuilt" / (host + "-x86_64") / "bin"
    cc = target + "24-clang" + (".cmd" if host == "windows" else "")
    key = target.replace("-", "_")
    env = dict(os.environ)
    env["PATH"] = str(tools) + os.pathsep + env["PATH"]
    env["CC_" + key], env["AR_" + key] = cc, "llvm-ar"
    env["CARGO_TARGET_" + key.upper() + "_LINKER"] = cc
    env["CARGO_TARGET_DIR"] = str(BASE / "target")
    env["CARGO_TARGET_" + key.upper() + "_RUSTFLAGS"] = "-C link-arg=-Wl,-z,max-page-size=16384"
    subprocess.run(["cargo", "build", "--target", target, "--locked", "--release"],
                   cwd=BASE, env=env, check=True)
    shutil.copy2(BASE / "target" / target / "release" / "libmarcel_linux.so", libs)


if __name__ == "__main__":
    prepare(sys.argv[1], Path(sys.argv[2]))
