package com.marcel.ssh.linux

import android.content.Context
import android.net.ConnectivityManager
import com.marcel.ssh.protocol.LinuxProtocol
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.UUID

// Private to the companion UID. Only explicit document exports leave it.
internal enum class DataSourceId(val key: String) {
    REGISTRY("linux-environments"), GUESTS("guests"), TEMP("proot");

    fun path(base: File, id: String): File {
        require(UUID.fromString(id).toString() == id)
        return File(File(base, key), id)
    }
}

internal class LinuxEnvironments(private val context: Context) {
    private val prefs = context.getSharedPreferences(DataSourceId.REGISTRY.key, Context.MODE_PRIVATE)
    private val entries = linkedMapOf<String, JSONObject>()
    private var selected = prefs.getString("default", "") ?: ""

    fun root(id: String) = DataSourceId.GUESTS.path(context.filesDir, id)
    fun temp(id: String) = DataSourceId.TEMP.path(context.cacheDir, id)
    fun item(id: String) = entries[id] ?: error("环境已被移除，请刷新后重试")
    fun ready(id: String) = item(id).getString("phase") in listOf("stopped", "running", "interrupted")
    fun busy() = entries.values.any { it.getString("phase") !in listOf("stopped", "failed", "interrupted") }

    init {
        val list = JSONArray(prefs.getString("items", "[]") ?: "[]")
        for (i in 0 until list.length()) {
            val env = list.getJSONObject(i)
            val id = env.getString("id")
            entries[id] = env
            when (env.getString("phase")) {
                "running", "stopping" -> env.put("phase", "interrupted")
                "creating", "restoring" -> {
                    if (root(id).isDirectory) env.put("phase", "stopped")
                    else env.put("phase", "failed").put("message", "上次准备环境时被中断，请重试")
                }
                "backingUp" -> env.put("phase", "stopped").put("message", "上次备份被中断，请重新导出")
                "deleting" -> env.put("phase", "failed").put("message", "删除被中断，请重新删除")
            }
        }
        persist()
    }

    fun persist() {
        if (!entries.containsKey(selected) || item(selected).getString("phase") == "failed") {
            selected = entries.keys.firstOrNull { ready(it) } ?: ""
        }
        check(prefs.edit().putString("default", selected)
            .putString("items", JSONArray(entries.values).toString()).commit()) { "无法保存环境信息，请检查剩余空间" }
    }

    fun snapshot() = JSONObject()
        .put("minProtocol", LinuxProtocol.MIN).put("maxProtocol", LinuxProtocol.MAX)
        .put("capabilities", JSONArray(LinuxProtocol.REQUIRED + listOf("backup", "multiEnvironment", LinuxProtocol.DOCUMENT_ACK)))
        .put("environments", JSONArray(entries.values)).put("defaultId", selected)
        .put("busy", busy())

    fun new(request: JSONObject): String {
        val id = UUID.randomUUID().toString()
        val names = entries.values.map { it.getString("name") }.toSet()
        var n = 1
        var name = request.optString("name").trim().ifEmpty { "Debian" }
        val base = name
        while (names.contains(name)) { n++; name = "$base $n" }
        entries[id] = JSONObject().put("id", id).put("name", name).put("phase", "creating")
        persist()
        return id
    }

    fun select(id: String) { check(ready(id)); selected = id; persist() }
    fun remove(id: String) { entries.remove(id); persist() }
    fun phase(id: String, state: String, message: String = "") {
        item(id).put("phase", state).put("message", message)
        persist()
    }

    fun rename(id: String, requested: String) {
        val name = requested.trim()
        require(name.isNotEmpty()) { "请填写环境名称" }
        require(entries.none { (key, env) -> key != id && env.getString("name") == name }) {
            "已有名为「$name」的环境，请换一个名称"
        }
        item(id).put("name", name)
        persist()
    }

    // File and marker survive a backup. Any manual edit opts out of future changes.
    private fun managedDns(body: String): String {
        val digest = java.security.MessageDigest.getInstance("SHA-256").digest(body.toByteArray())
        val tag = android.util.Base64.encodeToString(digest, android.util.Base64.NO_WRAP)
        return "# Marcel SSH DNS $tag\n$body"
    }

    fun configureDns(root: File, initial: Boolean = false) {
        // A guest may have removed resolver files or replaced them with symlinks.
        // Android may also have no active network. Neither prevents offline startup.
        runCatching {
            val file = File(root, "etc/resolv.conf")
            if (file.canonicalFile != file.absoluteFile || !file.isFile || file.length() > 8192) return
            if (!initial) {
                val previous = file.readText()
                if (previous != managedDns(previous.substringAfter('\n'))) return
            }
            val net = context.getSystemService(ConnectivityManager::class.java)
            val dns = net.getLinkProperties(net.activeNetwork)?.dnsServers.orEmpty()
                .mapNotNull { it.hostAddress?.substringBefore('%') }
            if (dns.isEmpty() && !initial) return
            val body = dns.joinToString("") { "nameserver $it\n" }
            val temp = File.createTempFile(".resolv", ".tmp", file.parentFile)
            try {
                temp.writeText(managedDns(body))
                temp.renameTo(file)
            } finally { temp.delete() }
        }
    }
}
