package com.marcel.ssh

import android.app.Activity
import android.content.Intent
import android.content.UriPermission
import android.net.Uri
import android.os.Build
import android.os.Looper
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.util.Base64
import android.webkit.MimeTypeMap
import androidx.activity.result.contract.ActivityResultContracts
import com.marcel.ssh.protocol.LinuxProtocol
import org.json.JSONArray
import org.json.JSONObject
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch

/**
 * Persisted directory grants belong to the phone app only. Never send a tree
 * URI, a storage path or a provider token to a guest, a conversation or a model.
 * Android owns the bookmark list, so removal also releases the actual grant.
 */
internal class PhoneFolders(private val activity: MainActivity) {
    private val resolver get() = activity.contentResolver
    private val read = Intent.FLAG_GRANT_READ_URI_PERMISSION
    private val write = Intent.FLAG_GRANT_WRITE_URI_PERMISSION
    private val columns = arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME,
        Document.COLUMN_MIME_TYPE, Document.COLUMN_FLAGS, Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED)

    private class Pending {
        val done = CountDownLatch(1)
        var data: Intent? = null
        var error: String? = null
    }

    private var pending: Pending? = null
    private var destroyed = false
    private val launcher = activity.registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        val waiting = pending ?: return@registerForActivityResult
        pending = null
        if (result.resultCode == Activity.RESULT_OK) waiting.data = result.data
        waiting.done.countDown()
    }

    fun close() {
        destroyed = true
        pending?.done?.countDown()
        pending = null
    }

    private fun launch(intent: Intent): Intent? {
        check(Looper.myLooper() != Looper.getMainLooper())
        val waiting = Pending()
        activity.runOnUiThread {
            if (pending != null || destroyed || activity.isFinishing) {
                waiting.error = "请先完成当前文件选择"
                waiting.done.countDown()
            } else try {
                pending = waiting
                launcher.launch(intent)
            } catch (_: Exception) {
                pending = null
                waiting.error = "无法打开系统文件选择器"
                waiting.done.countDown()
            }
        }
        waiting.done.await()
        waiting.error?.let { error(it) }
        return waiting.data
    }

    private fun grants() = resolver.persistedUriPermissions.filter {
        it.isReadPermission && DocumentsContract.isTreeUri(it.uri) && it.uri.pathSegments.size == 2 &&
            it.uri.authority != LinuxProtocol.DOCUMENT_AUTHORITY
    }

    fun hasGrants() = grants().isNotEmpty()

    private fun key(grant: UriPermission): String {
        val bytes = MessageDigest.getInstance("SHA-256").digest(grant.uri.toString().toByteArray())
        return Base64.encodeToString(bytes, Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING)
    }

    private fun doc(grant: UriPermission, id: String = DocumentsContract.getTreeDocumentId(grant.uri)): Uri =
        DocumentsContract.buildDocumentUriUsingTree(grant.uri, id)

    private data class Entry(
        val id: String, val name: String, val type: String, val flags: Int, val size: Long?, val mtime: Long?,
    ) {
        val directory get() = type == Document.MIME_TYPE_DIR
        val canCreate get() = directory && flags and Document.FLAG_DIR_SUPPORTS_CREATE != 0
        fun json() = JSONObject().put("id", id).put("name", name).put("directory", directory)
            .put("canCreate", canCreate).put("size", size).put("mtime", mtime)
    }

    private fun entries(uri: Uri): List<Entry> {
        val results = mutableListOf<Entry>()
        val cursor = resolver.query(uri, columns, null, null, null) ?: error("无法读取手机文件夹")
        cursor.use {
            val modified = it.getColumnIndex(Document.COLUMN_LAST_MODIFIED)
            while (it.moveToNext()) {
                val id = it.getString(0) ?: continue
                val name = it.getString(1) ?: continue
                val type = it.getString(2) ?: "application/octet-stream"
                val mtime = if (modified < 0 || it.isNull(modified)) null else it.getLong(modified)
                results.add(Entry(id, name, type, it.getInt(3), if (it.isNull(4)) null else it.getLong(4), mtime))
            }
        }
        return results
    }

    private fun info(grant: UriPermission): JSONObject {
        val entry = runCatching { entries(doc(grant)).singleOrNull() }.getOrNull()?.takeIf { it.directory }
        return JSONObject().put("id", key(grant)).put("name", entry?.name ?: "已失效的手机文件夹")
            .put("available", entry != null).put("writable", grant.isWritePermission)
    }

    private fun pin(writable: Boolean): JSONObject {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).addFlags(
            read or (if (writable) write else 0) or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
        val selected = launch(intent) ?: return JSONObject().put("cancelled", true)
        val tree = selected.data ?: error("没有选中文件夹")
        check(tree.scheme == "content" && DocumentsContract.isTreeUri(tree) &&
            tree.authority != LinuxProtocol.DOCUMENT_AUTHORITY) { "请选择手机上的文件夹，Linux 目录请从本机环境打开" }
        val flags = selected.flags and (read or write)
        check(flags and read != 0) { "无法读取这个文件夹" }
        val requested = if (writable) flags else read
        resolver.takePersistableUriPermission(tree, requested)
        if (requested and write == 0 && grants().any { it.uri == tree && it.isWritePermission }) {
            resolver.releasePersistableUriPermission(tree, write)
        }
        val grant = grants().find { it.uri == tree } ?: error("这个位置不支持保留授权")
        return JSONObject().put("folder", info(grant))
    }

    // Only the Agent's user_pick branch uses this. A folder name is a hint to
    // Android's chooser. The user must still pick a specific document.
    private fun pick(input: JSONObject): JSONObject {
        val name = input.getString("folder")
        val found = grants().filter { info(it).let { f -> f.getBoolean("available") && f.getString("name") == name } }
        check(found.size == 1) { "找不到唯一的同名手机文件夹，请让用户直接选择手机文件" }
        val grant = found.single()
        val save = input.optString("save")
        check(save.isEmpty() || grant.isWritePermission) { "此手机文件夹只允许读取" }
        val intent = documentIntent(save)
        if (Build.VERSION.SDK_INT >= 26) intent.putExtra(DocumentsContract.EXTRA_INITIAL_URI, doc(grant))
        val selected = launch(intent)?.data ?: return JSONObject().put("cancelled", true)
        check(selected.scheme == "content") { "手机文件不可用" }
        return JSONObject().put("uri", selected.toString())
    }

    // 仅供宿主的 JNI 调用。不接受书签、路径、URI 或任意 Intent，也不持久保存授权。
    fun pickPluginDocument(save: String): String {
        val result = launch(documentIntent(save)) ?: return "cancelled"
        val uri = result.data ?: return "invalid"
        val access = if (save.isEmpty()) read else write
        if (uri.scheme != "content" || uri.authority.isNullOrBlank() ||
            uri.authority == "${activity.packageName}.fileprovider" ||
            result.flags and access == 0) return "invalid"
        return uri.toString()
    }

    private fun documentIntent(save: String): Intent {
        val intent = Intent(if (save.isEmpty()) Intent.ACTION_OPEN_DOCUMENT else Intent.ACTION_CREATE_DOCUMENT)
        intent.addCategory(Intent.CATEGORY_OPENABLE)
        intent.type = if (save.isEmpty()) "*/*" else mime(save)
        if (save.isNotEmpty()) intent.putExtra(Intent.EXTRA_TITLE, save)
        return intent
    }

    private fun mime(name: String): String = MimeTypeMap.getSingleton()
        .getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase()) ?: "application/octet-stream"

    fun request(input: JSONObject): JSONObject = try {
        execute(input)
    } catch (e: IllegalStateException) {
        throw e
    } catch (_: SecurityException) {
        error("手机文件夹没有相应权限，请重新授权")
    } catch (_: Exception) {
        error("手机文件夹不可用，请检查文件是否被移走或重新授权")
    }

    private fun execute(input: JSONObject): JSONObject {
        val op = input.getString("op")
        when (op) {
            "list" -> return JSONObject().put("folders", JSONArray(grants().map(::info)))
            "add" -> return pin(input.getBoolean("writable"))
            "pick" -> return pick(input)
        }
        val grant = grants().find { key(it) == input.getString("id") } ?: error("文件夹授权已失效，请重新添加")
        if (op == "forget") {
            resolver.releasePersistableUriPermission(grant.uri, if (grant.isWritePermission) read or write else read)
            return JSONObject()
        }
        val rootId = DocumentsContract.getTreeDocumentId(grant.uri)
        val id = if (input.isNull("entry")) rootId else input.getString("entry")
        val uri = doc(grant, id)
        // The provider must accept this ID as a child of the selected tree.
        // Do not infer membership from a file name or a path prefix.
        if (id != rootId) check(DocumentsContract.isChildDocument(resolver, doc(grant), uri)) {
            "选择的文件已不在授权目录内"
        }
        val entry = entries(uri).singleOrNull() ?: error("原文件已被移动，请刷新目录")
        if (op == "select" || op == "view") {
            check(!entry.directory) { "请选择普通文件" }
            if (op == "view") {
                val intent = Intent(Intent.ACTION_VIEW).setDataAndType(uri, entry.type).addFlags(read)
                activity.startActivity(Intent.createChooser(intent, "打开手机文件"))
                return JSONObject()
            }
            return JSONObject().put("uri", uri.toString()).put("name", entry.name)
        }
        check(entry.directory) { "请选择文件夹" }
        val children = DocumentsContract.buildChildDocumentsUriUsingTree(grant.uri, id)
        val writable = grant.isWritePermission && entry.canCreate
        if (op == "children") {
            return JSONObject().put("writable", writable).put("entries", JSONArray(entries(children).map { it.json() }))
        }
        check(op == "create" && writable) { "此手机文件夹不允许新建文件" }
        val name = input.getString("name")
        require(name.isNotBlank() && '/' !in name && '\\' !in name && '\u0000' !in name && name != "." && name != "..")
        check(entries(children).none { it.name == name }) { "已有同名文件，请更换名称" }
        val created = DocumentsContract.createDocument(resolver, uri, mime(name), name)
            ?: error("无法在手机文件夹中创建文件")
        check(created.authority == grant.uri.authority && DocumentsContract.isChildDocument(resolver, doc(grant), created)) {
            "无法确认新建文件的位置，请重新选择"
        }
        return JSONObject().put("uri", created.toString()).put("name", entries(created).single().name)
    }
}
