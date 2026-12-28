package com.marcel.ssh.linux

import android.os.Handler
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants.*
import android.system.StructStat
import java.io.Closeable
import java.io.File
import java.io.FileNotFoundException

/**
 * A guest can rename files and replace a directory with a link while a phone
 * app is using it. Pin every directory, then open the next *single* component
 * relative to that fd. Never check canonicalPath and reopen the original path.
 */
internal class SharedFiles private constructor(private val dir: ParcelFileDescriptor) : Closeable {
    private val pinned = File("/proc/self/fd/${dir.fd}")
    val stat: StructStat get() = Os.fstat(dir.fileDescriptor)
    override fun close() = dir.close()

    companion object {
        private val safeOpen = O_CLOEXEC or O_NOFOLLOW or O_NONBLOCK
        private val prootMarker = Regex("""\.l2s\.[^/]+[0-9]{4}""")

        fun validName(s: String) = s.isNotBlank() && s != "." && s != ".." &&
            '/' !in s && '\u0000' !in s && !s.startsWith(".l2s.") && s.toByteArray().decodeToString() == s

        fun validate(path: String): String {
            require(path == "/" || (path.startsWith('/') && path.drop(1).split('/').all(::validName))) {
                "请选择 Linux 中的实际文件夹，不能包含路径跳转"
            }
            return path
        }

        private fun directory(file: File): SharedFiles {
            val fd = Os.open(file.path, O_RDONLY or safeOpen, 0)
            try {
                if (!S_ISDIR(Os.fstat(fd).st_mode)) throw FileNotFoundException("目标不是可共享的目录")
                return SharedFiles(ParcelFileDescriptor.dup(fd))
            } finally {
                Os.close(fd)
            }
        }

        fun at(root: File, path: String): SharedFiles {
            validate(path)
            var current = directory(root)
            try {
                if (path != "/") for (part in path.drop(1).split('/')) {
                    current = current.use { directory(it.child(part)) }
                }
                return current
            } catch (e: Exception) {
                current.close()
                throw e
            }
        }

        private fun singleFile(info: StructStat) = S_ISREG(info.st_mode) && info.st_nlink == 1L

        fun transferable(info: StructStat) = S_ISDIR(info.st_mode) || singleFile(info)
    }

    private fun child(name: String): File {
        require(validName(name)) { "文件名无效" }
        return File(pinned, name)
    }

    fun metadata(name: String): StructStat {
        val info = Os.lstat(child(name).path)
        if (!transferable(info)) throw FileNotFoundException("系统文件仅支持普通文件和实际目录")
        return info
    }

    fun entries(): Array<String> = pinned.list() ?: throw FileNotFoundException("无法读取文件夹")

    fun ensureDirectory(name: String) {
        try {
            Os.mkdir(child(name).path, 0x1c0) // 0700
        } catch (e: ErrnoException) {
            if (e.errno != EEXIST || !S_ISDIR(metadata(name).st_mode)) throw e
        }
    }

    fun create(name: String, directory: Boolean) {
        val file = child(name)
        if (directory) Os.mkdir(file.path, 0x1c0)
        else Os.close(Os.open(file.path, O_WRONLY or O_CREAT or O_EXCL or safeOpen, 0x180))
    }

    fun delete(name: String, inode: Long) {
        val item = metadata(name)
        if (item.st_ino != inode) throw FileNotFoundException("原文件已更换")
        // remove(3) never follows a final symlink or recursively erases a directory.
        Os.remove(child(name).path)
    }

    fun rename(name: String, inode: Long, target: String, destination: SharedFiles = this) {
        if (metadata(name).st_ino != inode) throw FileNotFoundException("原文件已更换")
        require(validName(target)) { "请输入有效的文件名" }
        if (target == name && destination === this) return
        // File.renameTo / Os.rename can overwrite a concurrently created file.
        System.loadLibrary("marcel_linux")
        val error = renameExclusive(dir.fd, name, destination.dir.fd, target)
        if (error != 0) throw ErrnoException("rename", error)
    }

    private external fun renameExclusive(source: Int, oldName: String, destination: Int, newName: String): Int

    // Only for the app-owned Android/media volume. Some FUSE implementations
    // reject RENAME_NOREPLACE with EINVAL even for a same-directory rename.
    // Reserve the name with O_EXCL (or mkdir) before replacing our own empty
    // placeholder. Never fall back to a mere exists() check. Keep the fd open
    // to prevent inode reuse while verifying the reservation and on cleanup.
    fun renameOnPhone(name: String, item: StructStat, target: String, destination: SharedFiles) {
        try {
            rename(name, item.st_ino, target, destination)
            return
        } catch (e: ErrnoException) {
            if (e.errno != EINVAL && e.errno != EOPNOTSUPP && e.errno != ENOSYS) throw e
        }
        val directory = S_ISDIR(item.st_mode)
        val to = destination.child(target).path
        val fd = if (directory) {
            Os.mkdir(to, 0x1c0)
            Os.open(to, O_RDONLY or safeOpen, 0)
        } else Os.open(to, O_WRONLY or O_CREAT or O_EXCL or safeOpen, 0x180)
        try {
            val reserved = Os.fstat(fd)
            fun untouched(): Boolean {
                val current = destination.metadata(target)
                return current.st_dev == reserved.st_dev && current.st_ino == reserved.st_ino &&
                    (directory || current.st_size == 0L)
            }
            try {
                if (metadata(name).st_ino != item.st_ino || !untouched()) throw FileNotFoundException("文件已经更换")
                Os.rename(child(name).path, to)
            } catch (e: Exception) {
                runCatching { if (untouched()) Os.remove(to) }
                throw e
            }
        } finally {
            Os.close(fd)
        }
    }

    // OpenSSH commits an upload with link + unlink. PRoot still represents the
    // remaining name as file -> .l2s.<stem>NNNN -> .l2s.<stem>NNNN.0001.
    // Decode only this single-link layout for one-off guest views. Never follow
    // either link, or expose its backing names through persistent folder grants.
    fun openForView(name: String, guestRoot: File?, mounts: List<String>): ParcelFileDescriptor {
        val file = child(name)
        val info = Os.lstat(file.path)
        if (guestRoot == null || !S_ISLNK(info.st_mode)) return openRegular(file, info, O_RDONLY)

        val link = Os.readlink(file.path)
        require(link.startsWith("${guestRoot.path}/"))
        val marker = link.substringAfterLast('/')
        require(prootMarker.matches(marker))
        // Moving the visible name doesn't move the backing pair. Walk its
        // directory from the same guest root, pinning each component again.
        val parent = link.removePrefix(guestRoot.path).substringBeforeLast('/').ifEmpty { "/" }
        require(DocumentSharing.mountAt(mounts, parent) == null)
        return at(guestRoot, parent).use { dir ->
            require(Os.readlink(File(dir.pinned, marker).path) == "$link.0001")
            val data = File(dir.pinned, "$marker.0001")
            openRegular(data, Os.lstat(data.path), O_RDONLY)
        }
    }

    fun open(name: String, inode: Long, mode: String, handler: Handler, closed: () -> Unit): ParcelFileDescriptor {
        val flags = when (mode) {
            "r" -> O_RDONLY
            "w", "wt", "wa" -> O_WRONLY
            "rw", "rwt" -> O_RDWR
            else -> throw FileNotFoundException("不支持的文件打开方式")
        }
        val file = child(name)
        val before = Os.lstat(file.path)
        if (before.st_ino != inode) throw FileNotFoundException("原文件已更换")
        val opened = openRegular(file, before, flags)
        if (mode == "r") return opened
        // Truncate only after validating the opened fd, never the path.
        return opened.use {
            ParcelFileDescriptor.open(File("/proc/self/fd/${it.fd}"),
                ParcelFileDescriptor.parseMode(mode), handler) { closed() }
        }
    }

    private fun openRegular(file: File, before: StructStat, flags: Int): ParcelFileDescriptor {
        if (!singleFile(before)) throw FileNotFoundException("目标不是普通文件")
        val fd = Os.open(file.path, flags or safeOpen, 0)
        try {
            val actual = Os.fstat(fd)
            if (actual.st_dev != before.st_dev || actual.st_ino != before.st_ino ||
                !singleFile(actual)) throw FileNotFoundException("原文件已更换")
            return ParcelFileDescriptor.dup(fd)
        } finally {
            Os.close(fd)
        }
    }
}
