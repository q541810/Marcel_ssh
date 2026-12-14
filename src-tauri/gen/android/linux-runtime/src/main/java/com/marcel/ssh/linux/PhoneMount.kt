package com.marcel.ssh.linux

import android.content.Context
import android.os.Environment
import android.system.ErrnoException
import android.system.OsConstants
import java.io.File

/**
 * PRoot can bind real paths only. SAF tree grants do not become POSIX
 * permissions. This single app-owned external directory is the only host path
 * the user can opt into, never an arbitrary path supplied by the WebView.
 */
internal object PhoneMount {
    const val DESTINATION = "/mnt/phone"

    // OpenSSH implements a non-overwriting rename of regular files using
    // link/unlink. The phone volume denies hard links even for its owner.
    // Use the same fd-relative NOREPLACE as the documents provider.
    fun rename(context: Context, from: String, to: String) {
        fun relative(path: String): String {
            require(path.startsWith("$DESTINATION/")) { "仅支持手机互传目录内的重命名" }
            return SharedFiles.validate(path.removePrefix(DESTINATION)).also { require(it != "/") }
        }
        val origin = relative(from)
        val target = relative(to)
        val root = folder(context)
        try {
            SharedFiles.at(root, origin.substringBeforeLast('/').ifEmpty { "/" }).use { source ->
                SharedFiles.at(root, target.substringBeforeLast('/').ifEmpty { "/" }).use { destination ->
                    val name = origin.substringAfterLast('/')
                    val item = source.metadata(name)
                    if (origin != target) source.renameOnPhone(name, item, target.substringAfterLast('/'), destination)
                }
            }
        } catch (error: ErrnoException) {
            throw IllegalStateException(when (error.errno) {
                OsConstants.EEXIST -> "手机互传目录已有同名文件，请改个名字"
                OsConstants.ENOENT -> "手机互传目录中的原文件或目标文件夹不存在"
                else -> "手机存储无法安全地重命名文件，请换一个位置"
            }, error)
        }
    }

    @Suppress("DEPRECATION")
    fun folder(context: Context): File {
        val media = context.externalMediaDirs.firstOrNull()
            ?: error("手机共享存储暂时不可用")
        check(Environment.getExternalStorageState(media) == Environment.MEDIA_MOUNTED) {
            "手机共享存储不可写，请检查存储状态"
        }
        val dir = DataSourceId.EXCHANGE.directory(media)
        check(dir.canonicalFile == dir.absoluteFile && ':' !in dir.path &&
            (dir.isDirectory || dir.mkdir()) && dir.canRead() && dir.canWrite() && dir.canExecute()) {
            "无法使用手机互传目录，请检查存储状态或关闭挂载"
        }
        return dir
    }

    fun prepare(context: Context, root: File): String {
        try {
            SharedFiles.at(root, "/").use { it.ensureDirectory("mnt") }
            SharedFiles.at(root, "/mnt").use { it.ensureDirectory("phone") }
            SharedFiles.at(root, DESTINATION).use {
                check(it.entries().isEmpty()) { "$DESTINATION 已有文件，请先移走文件或关闭挂载" }
            }
        } catch (e: IllegalStateException) {
            throw e
        } catch (_: Exception) {
            error("无法使用 $DESTINATION，请确认它是实际目录或关闭挂载")
        }
        return folder(context).absolutePath
    }
}
