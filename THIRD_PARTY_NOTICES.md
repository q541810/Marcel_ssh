# Third-Party Notices

## Optional Marcel Linux component for Android

The separate `com.marcel.ssh.linux` APK includes the following upstream components.
The SSH application does not bundle the Linux image. The [build script](src-tauri/gen/android/linux-runtime/assemble.py)
records the per-architecture inputs, checksums and packaging changes, including the
Android library names and the adjustment of the libtalloc soname.

| Component | Source and build information |
| --- | --- |
| Debian trixie root filesystem | [Termux proot-distro v4.29.0](https://github.com/termux/proot-distro/releases/tag/v4.29.0) and [Debian Sources](https://sources.debian.org/) |
| PRoot 5.1.107.105 and loader | [Termux PRoot](https://github.com/termux/proot) and [Termux packaging](https://github.com/termux/termux-packages/tree/master/packages/proot) |
| libtalloc 2.5.0 | [Samba talloc](https://www.samba.org/ftp/talloc/) and [Termux packaging](https://github.com/termux/termux-packages/tree/master/packages/libtalloc) |
| libandroid-shmem 0.7 | [Termux libandroid-shmem](https://github.com/termux/libandroid-shmem) |
| OpenSSH SFTP server 10.0p1-7+deb13u4 | [Debian package](https://packages.debian.org/trixie/openssh-sftp-server) and [corresponding source package](https://deb.debian.org/debian/pool/main/o/openssh/openssh_10.0p1-7+deb13u4.dsc) |

In a newly created environment, see `/usr/share/doc/marcel-linux/<package>/copyright`
for the bundled PRoot, libtalloc, libandroid-shmem and openssh-sftp-server notices.
The distribution includes its other package notices in `/usr/share/doc` and
shared license texts in `/usr/share/common-licenses`. The Rust dependencies
are recorded separately in the [component lockfile](src-tauri/gen/android/linux-runtime/Cargo.lock).

## Local JavaScript plugin runtime

Marcel uses [rquickjs](https://github.com/DelSkayn/rquickjs) 0.15.0 and the
[QuickJS-NG](https://github.com/quickjs-ng/quickjs) engine bundled with rquickjs-sys.

MIT License

Copyright (c) 2020 Mees Delzenne
Copyright (c) 2025 Rquickjs Contributors
Copyright (c) 2017-2026 Fabrice Bellard
Copyright (c) 2017-2024 Charlie Gordon
Copyright (c) 2023-2026 Ben Noordhuis
Copyright (c) 2023-2026 Saúl Ibarra Corretgé

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.

## dsh-visualize

Portions of the built-in `Visualize` skill, including its design guidance,
charting guidance, and worked HTML examples, are adapted from
[`Nagi-ovo/dsh-visualize`](https://github.com/Nagi-ovo/dsh-visualize).

BSD 3-Clause License

Copyright (c) 2026 Jesse Zhang

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.
3. Neither the name of the copyright holder nor the names of its contributors
   may be used to endorse or promote products derived from this software
   without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
