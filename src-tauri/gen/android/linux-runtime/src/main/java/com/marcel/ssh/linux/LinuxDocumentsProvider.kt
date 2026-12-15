package com.marcel.ssh.linux

import android.database.Cursor
import android.database.MatrixCursor
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.provider.DocumentsContract.Root
import android.provider.DocumentsProvider
import android.system.ErrnoException
import android.system.OsConstants.*
import android.system.StructStat
import android.util.Base64
import com.marcel.ssh.linux.DocumentSharing.AUTHORITY
import com.marcel.ssh.linux.DocumentSharing.Folder
import com.marcel.ssh.linux.DocumentSharing.Guest
import com.marcel.ssh.linux.DocumentSharing.ROOT
import java.io.FileNotFoundException

/** Android's system picker is the entry point. Listing a stopped guest never
 * starts LinuxService, a shell, an SSH session or the host application. */
class LinuxDocumentsProvider : DocumentsProvider() {
    private val app get() = checkNotNull(context)
    private val main = Handler(Looper.getMainLooper())

    private companion object {
        const val BASE64 = Base64.NO_WRAP or Base64.URL_SAFE or Base64.NO_PADDING
        const val VIRTUAL_FLAGS = Document.FLAG_DIR_BLOCKS_OPEN_DOCUMENT_TREE
        val ROOT_COLUMNS = arrayOf(Root.COLUMN_ROOT_ID, Root.COLUMN_DOCUMENT_ID, Root.COLUMN_TITLE,
            Root.COLUMN_FLAGS, Root.COLUMN_ICON, Root.COLUMN_MIME_TYPES)
        val DOC_COLUMNS = arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME,
            Document.COLUMN_FLAGS, Document.COLUMN_MIME_TYPE, Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED)
    }

    private data class Node(val guest: Guest, val folder: Folder, val relative: String, val info: StructStat) {
        val directory get() = S_ISDIR(info.st_mode)
        val base get() = relative.isEmpty()
        val name get() = if (base) folder.name else relative.substringAfterLast('/')
        val writable get() = folder.writable && !guest.readOnly
        val path get() = folder.path.removeSuffix("/") + "/" + relative
        val id get() = "${guest.id}:${folder.key}:${info.st_ino}:" +
            Base64.encodeToString(relative.toByteArray(), BASE64)

        fun openDir(): SharedFiles {
            if (!directory) throw FileNotFoundException()
            val handle = SharedFiles.at(guest.root, path.removeSuffix("/").ifEmpty { "/" })
            try {
                if (handle.stat.st_ino != info.st_ino) throw FileNotFoundException("目录已经更换")
                return handle
            } catch (e: Exception) {
                handle.close()
                throw e
            }
        }

        fun mountedChild(name: String) = guest.mounted(path.removeSuffix("/") + "/" + name)

        fun child(name: String, stat: StructStat) =
            Node(guest, folder, if (base) name else "$relative/$name", stat)

        fun checkWrite() {
            if (!writable) throw FileNotFoundException("文件夹为只读或环境正在备份")
        }
    }

    private fun node(guest: Guest, share: Folder, relative: String): Node {
        val path = share.path.removeSuffix("/") + "/" + relative
        if (guest.mounted(path)) throw FileNotFoundException("挂载目录不可共享")
        val info = if (relative.isEmpty()) SharedFiles.at(guest.root, share.path).use { it.stat }
            else SharedFiles.at(guest.root, path.substringBeforeLast('/').ifEmpty { "/" })
                .use { it.metadata(relative.substringAfterLast('/')) }
        return Node(guest, share, relative, info)
    }

    private fun resolve(id: String, guests: List<Guest> = DocumentSharing.index(app)): Node {
        val parts = id.split(':', limit = 4)
        if (parts.size != 4) throw FileNotFoundException()
        val guest = guests.find { it.id == parts[0] } ?: throw FileNotFoundException()
        val share = guest.folders.find { it.key == parts[1] } ?: throw FileNotFoundException("已停止共享")
        val relative = Base64.decode(parts[3], BASE64).decodeToString(throwOnInvalidSequence = true)
        if (relative.isNotEmpty()) SharedFiles.validate("/$relative")
        val result = node(guest, share, relative)
        if (result.id != id) throw FileNotFoundException("文件已被移动或替换")
        return result
    }

    private fun Node.parent(): Node {
        if (base) throw FileNotFoundException("请在 Marcel SSH 中管理共享目录")
        return node(guest, folder, relative.substringBeforeLast('/', ""))
    }

    // Translate expected filesystem failures without exposing host paths.
    private inline fun <T> checked(block: () -> T): T = try {
        block()
    } catch (e: FileNotFoundException) {
        throw e
    } catch (e: ErrnoException) {
        throw FileNotFoundException(when (e.errno) {
            EEXIST -> "同名文件已存在"
            ENOTEMPTY -> "请先清空文件夹"
            ENOSPC -> "手机存储空间不足"
            else -> "文件不可用，请刷新后重试"
        })
    } catch (_: IllegalArgumentException) {
        throw FileNotFoundException("文件名或位置无效")
    } catch (_: java.io.IOException) {
        throw FileNotFoundException("无法访问文件")
    }

    override fun onCreate() = true

    override fun queryRoots(projection: Array<out String>?): Cursor {
        val columns = projection ?: ROOT_COLUMNS
        val result = MatrixCursor(columns)
        if (DocumentSharing.index(app).isNotEmpty()) {
            result.addRow(columns.map {
                when (it) {
                    Root.COLUMN_ROOT_ID, Root.COLUMN_DOCUMENT_ID -> ROOT
                    Root.COLUMN_TITLE -> "Marcel Linux"
                    Root.COLUMN_FLAGS -> Root.FLAG_LOCAL_ONLY or Root.FLAG_SUPPORTS_IS_CHILD or Root.FLAG_SUPPORTS_CREATE
                    Root.COLUMN_ICON -> app.applicationInfo.icon
                    Root.COLUMN_MIME_TYPES -> "*/*"
                    else -> null
                }
            })
        }
        return result
    }

    private fun MatrixCursor.entry(id: String, title: String, file: Node? = null, view: ViewFiles.Info? = null) {
        val dir = view == null && file?.directory != false
        var flags = if (file == null && view == null) VIRTUAL_FLAGS else 0
        if (file?.writable == true) {
            flags = if (dir) Document.FLAG_DIR_SUPPORTS_CREATE else Document.FLAG_SUPPORTS_WRITE
            if (!file.base) {
                flags = flags or Document.FLAG_SUPPORTS_RENAME or Document.FLAG_SUPPORTS_DELETE
            }
        }
        addRow(columnNames.map {
            when (it) {
                Document.COLUMN_DOCUMENT_ID -> id
                Document.COLUMN_DISPLAY_NAME -> title
                Document.COLUMN_FLAGS -> flags
                Document.COLUMN_SIZE -> if (dir) null else view?.size ?: file?.info?.st_size
                Document.COLUMN_LAST_MODIFIED -> view?.modified ?: file?.info?.st_mtime?.times(1000L)
                Document.COLUMN_MIME_TYPE -> if (dir) Document.MIME_TYPE_DIR else view?.mime ?: ViewFiles.mime(title)
                else -> null
            }
        })
    }

    override fun queryDocument(documentId: String, projection: Array<out String>?): Cursor = checked {
        ViewFiles.info(documentId)?.let { view ->
            return@checked MatrixCursor(projection ?: DOC_COLUMNS).apply {
                entry(documentId, view.name, view = view)
            }
        }
        val guests = DocumentSharing.index(app)
        val env = guests.find { it.id == documentId }
        MatrixCursor(projection ?: DOC_COLUMNS).apply {
            when {
                documentId == ROOT -> entry(ROOT, "Marcel Linux")
                env != null -> entry(env.id, env.name)
                else -> resolve(documentId, guests).let { entry(it.id, it.name, it) }
            }
        }
    }

    override fun queryChildDocuments(parentDocumentId: String, projection: Array<out String>?, sortOrder: String?): Cursor = checked {
        val guests = DocumentSharing.index(app)
        val env = guests.find { it.id == parentDocumentId }
        MatrixCursor(projection ?: DOC_COLUMNS).apply {
            setNotificationUri(app.contentResolver, DocumentsContract.buildChildDocumentsUri(AUTHORITY, parentDocumentId))
            when {
                parentDocumentId == ROOT -> guests.forEach { entry(it.id, it.name) }
                env != null -> env.folders.forEach { folder ->
                    try {
                        val item = checked { node(env, folder, "") }
                        entry(item.id, item.name, item)
                    } catch (_: FileNotFoundException) { /* Moved outside this share. */ }
                }
                else -> {
                    val parent = resolve(parentDocumentId, guests)
                    parent.openDir().use { dir ->
                        for (name in dir.entries()) {
                            if (!SharedFiles.validName(name) || parent.mountedChild(name)) continue
                            val info = try { checked { dir.metadata(name) } }
                                catch (_: FileNotFoundException) { continue }
                            val item = parent.child(name, info)
                            entry(item.id, name, item)
                        }
                    }
                }
            }
        }
    }

    // No tree grant may span guests, virtual groups or different permissions
    // on overlapping folders. Enforce the boundary even on older Android.
    override fun isChildDocument(parentDocumentId: String, documentId: String): Boolean = try {
        checked {
            val guests = DocumentSharing.index(app)
            val parent = resolve(parentDocumentId, guests)
            val item = resolve(documentId, guests)
            parent.directory && parent.guest.id == item.guest.id && parent.folder.key == item.folder.key &&
                item.relative != parent.relative && (parent.base || item.relative.startsWith(parent.relative + "/"))
        }
    } catch (_: FileNotFoundException) { false }

    override fun openDocument(documentId: String, mode: String, signal: CancellationSignal?): ParcelFileDescriptor =
        synchronized(DocumentSharing) {
            checked {
                signal?.throwIfCanceled()
                ViewFiles.open(documentId, mode)?.let { return@checked it }
                val file = resolve(documentId)
                val parent = file.parent()
                val write = mode != "r"
                if (write) file.checkWrite()
                val handle = parent.openDir().use { dir ->
                    dir.open(file.name, file.info.st_ino, mode, main) {
                        DocumentSharing.complete(file.guest.id)
                        DocumentSharing.notifyChildren(app, parent.id)
                    }
                }
                if (write) DocumentSharing.track(file.guest.id)
                handle
            }
        }

    override fun createDocument(parentDocumentId: String, mimeType: String, displayName: String): String =
        synchronized(DocumentSharing) {
            checked {
                val parent = resolve(parentDocumentId)
                parent.checkWrite()
                if (parent.mountedChild(displayName)) throw FileNotFoundException("挂载目录不可修改")
                val id = parent.openDir().use { dir ->
                    dir.create(displayName, mimeType == Document.MIME_TYPE_DIR)
                    parent.child(displayName, dir.metadata(displayName)).id
                }
                DocumentSharing.notifyChildren(app, parent.id)
                id
            }
        }

    override fun deleteDocument(documentId: String) = synchronized(DocumentSharing) {
        checked {
            val file = resolve(documentId)
            file.checkWrite()
            val parent = file.parent()
            parent.openDir().use { it.delete(file.name, file.info.st_ino) }
            DocumentSharing.notifyChildren(app, parent.id)
        }
    }

    override fun renameDocument(documentId: String, displayName: String): String = synchronized(DocumentSharing) {
        checked {
            val file = resolve(documentId)
            file.checkWrite()
            val parent = file.parent()
            if (parent.mountedChild(displayName)) throw FileNotFoundException("挂载目录不可修改")
            val id = parent.openDir().use { dir ->
                dir.rename(file.name, file.info.st_ino, displayName)
                parent.child(displayName, dir.metadata(displayName)).id
            }
            DocumentSharing.notifyChildren(app, parent.id)
            id
        }
    }
}
