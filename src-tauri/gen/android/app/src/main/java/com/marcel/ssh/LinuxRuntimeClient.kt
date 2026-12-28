package com.marcel.ssh

import android.content.*
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.*
import com.marcel.ssh.protocol.LinuxProtocol as Wire
import org.json.JSONObject
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.zip.ZipFile

/** Only called on a Rust worker thread. No JavaScript interface, no implicit
 * intents to third-party Linux apps, and no descriptors returned to WebView. */
@Suppress("DEPRECATION")
internal class LinuxRuntimeClient(
    private val app: Context,
    private val foreground: LinuxForegroundLink,
    private val phoneFolders: PhoneFolders,
    private val launch: (Intent) -> Unit,
) {
    private companion object {
        // Activity recreation must not stop a guest while the host process is alive.
        val processOwner = Binder()
    }

    private val pm = app.packageManager
    private val flags = PackageManager.GET_META_DATA or if (Build.VERSION.SDK_INT >= 28)
        PackageManager.GET_SIGNING_CERTIFICATES else PackageManager.GET_SIGNATURES

    // Listen only for the companion's package. A broadcast is just a hint to
    // refresh from PackageManager. It never supplies identity or installation data.
    fun watchPackage(onChange: () -> Unit): () -> Unit {
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_PACKAGE_ADDED)
            addAction(Intent.ACTION_PACKAGE_REMOVED)
            addAction(Intent.ACTION_PACKAGE_CHANGED)
            addDataScheme("package")
            addDataSchemeSpecificPart(Wire.PACKAGE, PatternMatcher.PATTERN_LITERAL)
        }
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (intent.data?.schemeSpecificPart != Wire.PACKAGE) return
                if (intent.action == Intent.ACTION_PACKAGE_REMOVED && intent.getBooleanExtra(Intent.EXTRA_REPLACING, false)) return
                onChange()
            }
        }
        androidx.core.content.ContextCompat.registerReceiver(
            app, receiver, filter, androidx.core.content.ContextCompat.RECEIVER_EXPORTED
        )
        return { app.unregisterReceiver(receiver) }
    }

    private fun installed(): PackageInfo? = try {
        pm.getPackageInfo(Wire.PACKAGE, flags)
    } catch (_: PackageManager.NameNotFoundException) { null }

    private fun certificates(info: PackageInfo): Set<android.content.pm.Signature> =
        if (Build.VERSION.SDK_INT >= 28) info.signingInfo?.apkContentsSigners.orEmpty().toSet()
        else info.signatures.orEmpty().toSet()

    private fun trusted(info: PackageInfo): Boolean {
        if (info.packageName != Wire.PACKAGE) return false
        val signing = certificates(info)
        return signing.isNotEmpty() && signing == certificates(pm.getPackageInfo(Wire.HOST, flags))
    }

    private fun abi() = Build.SUPPORTED_ABIS.firstOrNull { it == "arm64-v8a" || it == "x86_64" }
    private fun describe(info: PackageInfo?): JSONObject {
        val status = JSONObject().put("abi", abi() ?: "unsupported")
            .put("hostMin", Wire.MIN).put("hostMax", Wire.MAX)
        if (info == null) return status.put("state", if (abi() == null) "unsupported" else "missing")
        status.put("version", info.versionName).put("code", info.versionCode)
        if (!trusted(info)) return status.put("state", "untrusted")
        val meta = info.applicationInfo?.metaData
        val min = meta?.getInt("marcel.linux.min") ?: 0
        val max = meta?.getInt("marcel.linux.max") ?: 0
        return status.put("state", when {
            min > Wire.MAX -> "hostUpdate"
            max < Wire.MIN -> "runtimeUpdate"
            else -> "ready"
        })
    }

    fun verify(path: String): JSONObject {
        val info = pm.getPackageArchiveInfo(path, flags) ?: error("安装包无法识别或签名损坏")
        val status = describe(info)
        when (status.getString("state")) {
            "ready" -> Unit
            "hostUpdate" -> error("此组件需要新版 Marcel SSH，请先更新主应用")
            "runtimeUpdate" -> error("组件过旧，请下载新版运行组件")
            else -> error("安装包名称或签名与 Marcel SSH 不匹配，已阻止安装")
        }
        ZipFile(path).use { zip ->
            check(zip.getEntry("lib/${abi()}/libmarcel_linux.so") != null &&
                zip.getEntry("assets/debian.img") != null) { "此安装包不适用于本机，请选择 ${abi()} 版" }
        }
        installed()?.let {
            check(trusted(it)) { "已安装同名但签名不同的组件，请检查来源" }
            check(info.versionCode >= it.versionCode) { "已有更新的组件，无法直接降级" }
        }
        return status
    }

    fun request(input: JSONObject): JSONObject {
        val action = input.getString("action")
        val result = execute(input, action)
        // Only the final handshake tells us whether the guest is usable. Host
        // grants can still be revoked after a failed bind or protocol mismatch.
        if ((action == "status" || action == "activate") &&
            result.optString("state") != "ready" && phoneFolders.hasGrants()) {
            result.put("hasPhoneFolders", true)
        }
        return result
    }

    private fun execute(input: JSONObject, action: String): JSONObject {
        if (action == "verify") return verify(input.getString("path"))
        val status = describe(installed())
        if (action == "phoneFolders") {
            // Phone grants are held only by the host. Do not open a guest or
            // forward document names/URIs to the other APK.
            check(status.getString("state") == "ready" || input.optString("op") in listOf("list", "forget")) {
                "请先安装可用的 Marcel Linux 组件"
            }
            return phoneFolders.request(input)
        }
        if (action == "uninstall") {
            check(status.getString("state") !in listOf("missing", "untrusted", "unsupported"))
            val snapshot = request(JSONObject().put("action", "status"))
            check(snapshot.optString("state") != "unreachable" && !snapshot.optBoolean("busy")) {
                "请先连接组件并停止所有环境，再卸载组件"
            }
            app.startActivity(Intent(Intent.ACTION_DELETE, Uri.parse("package:${Wire.PACKAGE}")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return snapshot
        }
        if (status.getString("state") != "ready") {
            check(action == "status" || action == Wire.STORAGE_USAGE) { "本机 Linux 组件未就绪，请在设置中检查版本和签名" }
            return status
        }
        if (action == "activate") {
            check(foreground.supported()) { "请先覆盖安装支持前台连接的 Marcel Linux 组件" }
            check(app.checkSelfPermission(Wire.PERMISSION) == PackageManager.PERMISSION_GRANTED) {
                "系统未授予组件连接权限。请先安装组件，再覆盖安装同签名的 Marcel SSH。"
            }
            foreground.connect()
        }
        return try {
            bound { binder -> exchange(binder, status, input, action) }
        } catch (failure: ConnectionFailure) {
            if (action != "status") throw failure
            // Preserve package identity without advertising any usable guest or
            // treating an unknown work state as safe to update or uninstall.
            val canActivate = failure.recoverable && foreground.supported()
            val issue = if (failure.recoverable && !canActivate) {
                "当前组件无法在后台连接。请用系统安装器覆盖安装新版 Marcel Linux，再回来点「打开并连接」。"
            } else failure.message
            status.put("state", "unreachable").put("busy", true)
                .put("issue", issue).put("canActivate", canActivate)
        }
    }

    private fun exchange(binder: IBinder, status: JSONObject, input: JSONObject, action: String): JSONObject {
        val state = try {
            call(binder, JSONObject().put("action", "status"), null)
        } catch (_: RemoteException) {
            throw ConnectionFailure("Marcel Linux 在连接时退出。")
        }
        val protocol = minOf(state.getInt("maxProtocol"), Wire.MAX)
        val features = state.getJSONArray("capabilities")
        val supported = (0 until features.length()).map { features.getString(it) }
        if (state.getInt("minProtocol") > protocol) status.put("state", "hostUpdate")
        else if (protocol < Wire.MIN || !supported.containsAll(Wire.REQUIRED)) status.put("state", "runtimeUpdate")
        status.put("protocol", protocol)
        if (action == "status" || action == "activate") return merge(status, state)
        if (action == Wire.STORAGE_USAGE) {
            if (status.getString("state") != "ready" || Wire.STORAGE_USAGE !in supported) {
                return merge(status, state)
            }
            return call(binder, input.put("protocol", protocol), null)
        }
        check(status.optString("state") == "ready") { "版本不兼容，请前往设置检查更新" }
        if (action == "showDocuments" || action == "shareFolder") {
            check(Wire.DOCUMENTS in supported) { "请先更新 Marcel Linux 组件，再设置文件共享" }
        }
        if (action == "phoneMount" || action == "renamePhone") {
            check(Wire.PHONE_MOUNT in supported) { "请先更新 Marcel Linux 组件，再设置手机互传目录" }
        }
        input.put("protocol", protocol)
        if (action == Wire.VIEW_FILE) {
            check(Wire.VIEW_FILE in supported) { "请先覆盖安装新版 Marcel Linux 组件，再用其他应用打开文件" }
            val ticket = call(binder, input, null).getString("ticket")
            // Only the signed companion can redeem this opaque, single-file ticket.
            // Never hand a guest path or a temporary document URI to the WebView.
            try {
                launch(Intent().setClassName(Wire.PACKAGE, Wire.VIEWER).putExtra("ticket", ticket))
            } catch (_: Exception) {
                error("系统未能打开 Marcel Linux，请检查是否允许应用间跳转")
            }
            return merge(status, state)
        }
        if (action == "open") {
            val pair = ParcelFileDescriptor.createSocketPair()
            pair[0].use { client ->
                val opened = pair[1].use { service -> call(binder, input, service, processOwner) }
                return JSONObject().put("phoneSession", opened.opt("phoneSession"))
                    .put("fd", client.detachFd())
            }
        }
        if (action == "renamePhone") return call(binder, input, null)
        val file = if (action == "restore" || action == "backup") {
            val uri = Uri.parse(input.getString("uri"))
            require(uri.scheme == "content") { "请用系统文件选择器指定文件" }
            require(action != "backup" || uri.authority != Wire.DOCUMENT_AUTHORITY) {
                "备份不能保存在组件内部，请选择手机或其他存储位置"
            }
            input.remove("uri")
            app.contentResolver.openFileDescriptor(uri, if (action == "backup") "wt" else "r")
                ?: error("无法访问所选文件")
        } else null
        return if (file != null && action == "backup" && Wire.DOCUMENT_ACK in supported) {
            // SAF uses close on the original descriptor to publish the size.
            // The service owns a duplicate, so let it acknowledge the last write.
            val completion = DocumentCompletion(binder, file)
            try {
                binder.linkToDeath(completion, 0)
                merge(status, call(binder, input, file, completion))
            } catch (e: Exception) {
                completion.release()
                throw e
            }
        } else file.use { merge(status, call(binder, input, it)) }
    }

    private fun merge(target: JSONObject, source: JSONObject): JSONObject {
        // Negotiated state and device facts are owned by the host.
        for (key in listOf("environments", "defaultId", "busy", "capabilities", "changedId", "measuring")) {
            if (source.has(key)) target.put(key, source.get(key))
        }
        return target
    }

    private class DocumentCompletion(
        private val service: IBinder, private val descriptor: ParcelFileDescriptor
    ) : Binder(), IBinder.DeathRecipient {
        private var closed = false

        @Synchronized fun release() {
            if (closed) return
            closed = true
            runCatching { service.unlinkToDeath(this, 0) }
            runCatching { descriptor.close() }
        }

        override fun binderDied() = release()
        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code != Wire.DOCUMENT_FINISHED) return super.onTransact(code, data, reply, flags)
            data.enforceInterface(Wire.TOKEN)
            release()
            return true
        }
    }

    private fun call(service: IBinder, input: JSONObject, file: ParcelFileDescriptor?, callback: IBinder? = null): JSONObject {
        val data = Parcel.obtain()
        val output = Parcel.obtain()
        try {
            data.writeInterfaceToken(Wire.TOKEN)
            data.writeString(input.toString())
            data.writeInt(if (file == null) 0 else 1)
            if (file != null) data.writeFileDescriptor(file.fileDescriptor)
            if (callback != null) data.writeStrongBinder(callback)
            check(service.transact(Wire.TRANSACTION, data, output, 0)) { "组件不支持本次请求，请检查更新" }
            output.readException()
            val response = JSONObject(checkNotNull(output.readString()))
            if (response.has("error")) error(response.getString("error"))
            return response
        } finally { data.recycle(); output.recycle() }
    }

    private class ConnectionFailure(message: String, val recoverable: Boolean = true) : Exception(message)

    private fun connectionFailure(name: ComponentName): ConnectionFailure {
        val info = try {
            pm.getServiceInfo(name, PackageManager.MATCH_DISABLED_COMPONENTS)
        } catch (_: PackageManager.NameNotFoundException) {
            return ConnectionFailure("未找到 Marcel Linux 的服务，请覆盖安装最新运行组件。", false)
        }
        if (!info.enabled || !info.applicationInfo.enabled || !info.exported) {
            return ConnectionFailure("Marcel Linux 服务已停用，请在系统应用管理中启用组件。", false)
        }
        if (info.permission != Wire.PERMISSION ||
            app.checkSelfPermission(Wire.PERMISSION) != PackageManager.PERMISSION_GRANTED) {
            return ConnectionFailure("系统未授予组件连接权限。请保留组件并覆盖安装同签名的 Marcel SSH。", false)
        }
        return ConnectionFailure("系统没有建立到 Marcel Linux 的后台连接。")
    }

    private fun bound(block: (IBinder) -> JSONObject): JSONObject {
        check(Looper.myLooper() != Looper.getMainLooper())
        foreground.current()?.let { return block(it) }
        val latch = CountDownLatch(1)
        var binder: IBinder? = null
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
                binder = service
                latch.countDown()
            }
            override fun onServiceDisconnected(name: ComponentName?) { latch.countDown() }
            override fun onNullBinding(name: ComponentName?) { latch.countDown() }
            override fun onBindingDied(name: ComponentName?) { latch.countDown() }
        }
        val name = ComponentName(Wire.PACKAGE, Wire.SERVICE)
        val intent = Intent().setComponent(name)
        try {
            val accepted = try {
                app.bindService(intent, connection, Context.BIND_AUTO_CREATE)
            } catch (_: SecurityException) {
                throw connectionFailure(name)
            }
            if (!accepted) throw connectionFailure(name)
            if (!latch.await(10, TimeUnit.SECONDS)) throw ConnectionFailure("等待 Marcel Linux 连接超时。")
            return block(binder ?: throw ConnectionFailure("Marcel Linux 在连接时退出。"))
        } finally {
            // Android registers the dispatcher even when bindService returns false.
            try { app.unbindService(connection) } catch (_: IllegalArgumentException) { }
        }
    }
}
