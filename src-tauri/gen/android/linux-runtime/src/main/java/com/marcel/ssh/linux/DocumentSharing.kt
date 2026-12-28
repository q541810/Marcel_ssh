package com.marcel.ssh.linux

import android.content.Context
import android.provider.DocumentsContract
import com.marcel.ssh.protocol.LinuxProtocol
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.UUID

/**
 * Only the signed service edits sharing policy, in the environment registry.
 * The system provider reads it without constructing LinuxEnvironments, whose
 * startup recovery belongs to the service and must never run on a file query.
 */
internal object DocumentSharing {
    const val AUTHORITY = LinuxProtocol.DOCUMENT_AUTHORITY
    const val ROOT = "marcel-linux"
    const val SHARED = "/root/Shared"
    private val writers = mutableMapOf<String, Int>()

    data class Folder(val key: String, val path: String, val name: String, val writable: Boolean)
    data class Guest(
        val id: String, val name: String, val root: File,
        val readOnly: Boolean, val folders: List<Folder>, val mounts: List<String>
    ) {
        fun mounted(path: String) = isMount(mounts, path)
    }

    fun mountAt(mounts: List<String>, path: String) =
        mounts.find { path == it || path.startsWith("$it/") }

    private fun isMount(mounts: List<String>, path: String) = mountAt(mounts, path) != null

    // The Android provider sees the underlying rootfs, never what PRoot binds
    // over it. Don't let a user edit an invisible mount point by mistake.
    fun mounts(env: JSONObject) = buildList {
        addAll(listOf("/dev", "/proc", "/sys"))
        if (env.optBoolean("phoneMounted")) add(PhoneMount.DESTINATION)
    }

    fun index(context: Context): List<Guest> {
        val prefs = context.getSharedPreferences(DataSourceId.REGISTRY.key, Context.MODE_PRIVATE)
        val items = JSONArray(prefs.getString("items", "[]") ?: "[]")
        return (0 until items.length()).mapNotNull { i ->
            val env = items.getJSONObject(i)
            val phase = env.getString("phase")
            if (phase !in listOf("stopped", "running", "interrupted", "backingUp", "stopping")) return@mapNotNull null
            val config = env.optJSONObject("sharing") ?: return@mapNotNull null
            if (!config.optBoolean("enabled")) return@mapNotNull null
            val id = env.getString("id")
            val root = DataSourceId.GUESTS.path(context.filesDir, id)
            val mounts = mounts(env)
            val folders = read(config).filterNot { isMount(mounts, it.path) }
            if (folders.isEmpty()) null else Guest(id, env.getString("name"), root,
                phase == "backingUp" || phase == "stopping", folders, mounts)
        }
    }

    fun notifyRoots(context: Context) {
        val resolver = context.contentResolver
        resolver.notifyChange(DocumentsContract.buildRootsUri(AUTHORITY), null)
        notifyChildren(context, ROOT)
    }

    fun notifyChildren(context: Context, parent: String) {
        context.contentResolver.notifyChange(DocumentsContract.buildChildDocumentsUri(AUTHORITY, parent), null)
    }

    fun checkIdle(id: String) {
        check(!writers.containsKey(id)) { "其他应用正在编辑这个环境的文件，请先保存并关闭文件" }
    }

    fun track(id: String) { writers[id] = (writers[id] ?: 0) + 1 }

    @Synchronized
    fun complete(id: String) {
        val count = (writers[id] ?: 1) - 1
        if (count <= 0) writers.remove(id) else writers[id] = count
    }

    private fun read(config: JSONObject): List<Folder> {
        val list = config.optJSONArray("folders") ?: return emptyList()
        return (0 until list.length()).map { i ->
            val item = list.getJSONObject(i)
            Folder(item.getString("key"), item.getString("path"), item.getString("name"), item.getBoolean("writable"))
        }
    }

    private fun config(enabled: Boolean, folders: List<Folder>): JSONObject {
        val items = JSONArray()
        for (folder in folders) {
            items.put(JSONObject().put("key", folder.key).put("path", folder.path)
                .put("name", folder.name).put("writable", folder.writable))
        }
        return JSONObject().put("enabled", enabled).put("folders", items)
    }

    private fun token() = UUID.randomUUID().toString()

    // Only a new empty directory in a freshly provisioned guest is shared by
    // default. Restores and pre-existing installations require an explicit opt-in.
    fun initial() = config(true, listOf(Folder(token(), SHARED, "共享文件夹", true)))

    fun describe(env: JSONObject): JSONObject {
        val public = JSONObject(env.toString()).put("mountPaths", JSONArray(mounts(env)))
        val sharing = public.optJSONObject("sharing") ?: return public
        val folders = sharing.getJSONArray("folders")
        for (i in 0 until folders.length()) folders.getJSONObject(i).remove("key")
        return public
    }

    fun change(env: JSONObject, root: File, request: JSONObject): JSONObject {
        val current = env.optJSONObject("sharing") ?: config(false, emptyList())
        val folders = read(current).toMutableList()
        if (request.getString("action") == "showDocuments") {
            val enabled = request.getBoolean("enabled")
            // A previous persistent URI must never come back to life on re-enable.
            if (enabled == current.getBoolean("enabled")) return current
            if (enabled && folders.isEmpty()) {
                ensureShared(root)
                return initial()
            }
            return config(enabled, folders.map { it.copy(key = token()) })
        }

        val path = SharedFiles.validate(request.getString("path"))
        val mode = request.getString("mode")
        require(mode in listOf("off", "read", "write"))
        val old = folders.find { it.path == path }
        if (mode == "off") {
            folders.removeAll { it.path == path }
            return config(folders.isNotEmpty() && current.optBoolean("enabled"), folders)
        }
        require(!isMount(mounts(env), path)) {
            "这是挂载目录，系统文件只能共享保存在 Debian 里的文件夹"
        }
        val name = request.getString("name").trim()
        require(SharedFiles.validName(name)) { "请输入有效的显示名称" }
        require(folders.none { it.path != path && it.name == name }) { "已有同名共享文件夹" }
        val write = mode == "write"
        if (path == SHARED) ensureShared(root)
        try {
            SharedFiles.at(root, path).close()
        } catch (_: Exception) {
            error("文件夹不可用，请选择实际存在的 Linux 目录，不能使用符号链接")
        }
        val updated = Folder(old?.takeIf { it.writable == write }?.key ?: token(), path, name, write)
        if (old == null) folders.add(updated) else folders[folders.indexOf(old)] = updated
        return config(true, folders)
    }

    private fun ensureShared(root: File) {
        try {
            SharedFiles.at(root, "/root").use { it.ensureDirectory("Shared") }
        } catch (_: Exception) {
            error("无法创建共享文件夹，请检查 /root/Shared 是否被文件或链接占用")
        }
    }
}
