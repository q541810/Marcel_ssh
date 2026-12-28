package com.marcel.ssh.linux

import android.app.Activity
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.system.Os
import android.webkit.MimeTypeMap
import android.widget.Toast
import org.json.JSONObject
import java.io.File
import java.io.FileNotFoundException
import java.util.UUID

/** A one-file view is independent of persistent folder sharing. Pin the actual
 * file before displaying the chooser. Never reopen a path supplied by a viewer. */
internal object ViewFiles {
    private const val PREFIX = "view:"
    private val main = Handler(Looper.getMainLooper())
    private val tickets = mutableMapOf<String, Ticket>()
    data class Info(val name: String, val mime: String, val size: Long, val modified: Long)
    private class Ticket(val name: String, val file: ParcelFileDescriptor, var claimed: Boolean = false)

    fun mime(name: String): String {
        val ext = name.substringAfterLast('.', "").lowercase()
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: when (ext) {
            "log", "md", "ini", "conf", "yaml", "yml", "toml", "sh", "py", "rs", "js", "ts" -> "text/plain"
            else -> "application/octet-stream"
        }
    }

    fun prepare(context: Context, guest: JSONObject, root: File, path: String): String {
        SharedFiles.validate(path)
        val mounts = DocumentSharing.mounts(guest)
        val mount = DocumentSharing.mountAt(mounts, path)
        require(mount == null || mount == PhoneMount.DESTINATION) { "系统虚拟目录中的文件无法用其他应用打开" }
        val base = if (mount == null) root else PhoneMount.folder(context)
        val relative = if (mount == null) path else path.removePrefix(mount)
        val name = relative.substringAfterLast('/')
        val descriptor = try {
            SharedFiles.at(base, relative.substringBeforeLast('/').ifEmpty { "/" }).use { dir ->
                dir.openForView(name, root.takeIf { mount == null }, mounts)
            }
        } catch (_: Exception) {
            error("无法读取这个文件，请检查文件是否仍然存在，或从实际目录打开普通文件")
        }
        val id = PREFIX + UUID.randomUUID()
        synchronized(this) { tickets[id] = Ticket(name, descriptor) }
        // If the system blocks the hand-off there is no Activity to own the fd.
        main.postDelayed({ discardUnclaimed(id) }, 60_000)
        return id
    }

    @Synchronized private fun discardUnclaimed(id: String) {
        if (tickets[id]?.claimed == false) release(id)
    }

    @Synchronized fun release(id: String) {
        tickets.remove(id)?.file?.close()
    }

    @Synchronized fun claim(id: String) {
        val ticket = tickets[id] ?: throw FileNotFoundException()
        check(!ticket.claimed)
        ticket.claimed = true
    }

    private fun ticket(id: String) = tickets[id]?.takeIf { it.claimed } ?: throw FileNotFoundException()

    @Synchronized fun info(id: String): Info? {
        if (!id.startsWith(PREFIX)) return null
        val ticket = ticket(id)
        val stat = Os.fstat(ticket.file.fileDescriptor)
        return Info(ticket.name, mime(ticket.name), stat.st_size, stat.st_mtime * 1000L)
    }

    @Synchronized fun open(id: String, mode: String): ParcelFileDescriptor? {
        if (!id.startsWith(PREFIX)) return null
        if (mode != "r") throw FileNotFoundException("只能读取此文件")
        // Reopening the pinned descriptor gives independent seek positions to
        // the preview, metadata reader and selected application.
        return ParcelFileDescriptor.open(File("/proc/self/fd/${ticket(id).file.fd}"),
            ParcelFileDescriptor.MODE_READ_ONLY)
    }

    fun viewIntent(id: String): Intent {
        val file = info(id) ?: throw FileNotFoundException()
        val uri = DocumentsContract.buildDocumentUri(DocumentSharing.AUTHORITY, id)
        return Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, file.mime.takeUnless { it == "application/octet-stream" } ?: "*/*")
            clipData = ClipData.newRawUri(file.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
    }
}

/** The companion owns the provider, so the temporary read grant goes straight
 * to the chosen viewer. No persistent URI grant is made to the host app. */
class ViewFileActivity : Activity() {
    private var active: String? = null

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        try {
            val id = checkNotNull(intent.getStringExtra("ticket"))
            if (state != null) {
                checkNotNull(ViewFiles.info(id))
                active = id
                return
            }
            ViewFiles.claim(id)
            active = id
            startActivityForResult(Intent.createChooser(ViewFiles.viewIntent(id), "用其他应用打开"), 1)
        } catch (_: Exception) {
            Toast.makeText(this, "无法打开这个文件，请返回 Marcel SSH 重试", Toast.LENGTH_SHORT).show()
            finish()
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        finish()
    }

    override fun onDestroy() {
        if (!isChangingConfigurations) active?.let(ViewFiles::release)
        super.onDestroy()
    }
}
