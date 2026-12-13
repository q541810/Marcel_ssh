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
internal class LinuxRuntimeClient(private val app: Context) {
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
        if (action == "verify") return verify(input.getString("path"))
        val status = describe(installed())
        if (action == "uninstall") {
            check(status.getString("state") !in listOf("missing", "untrusted", "unsupported"))
            val snapshot = request(JSONObject().put("action", "status"))
            check(!snapshot.optBoolean("busy")) { "请先停止所有环境，再卸载组件" }
            app.startActivity(Intent(Intent.ACTION_DELETE, Uri.parse("package:${Wire.PACKAGE}")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return snapshot
        }
        if (status.getString("state") != "ready") {
            check(action == "status") { "本机 Linux 组件未就绪，请在设置中检查版本和签名" }
            return status
        }
        return bound { binder ->
            val state = call(binder, JSONObject().put("action", "status"), null)
            val protocol = minOf(state.getInt("maxProtocol"), Wire.MAX)
            val features = state.getJSONArray("capabilities")
            val supported = (0 until features.length()).map { features.getString(it) }
            if (state.getInt("minProtocol") > protocol) status.put("state", "hostUpdate")
            else if (protocol < Wire.MIN || !supported.containsAll(Wire.REQUIRED)) status.put("state", "runtimeUpdate")
            status.put("protocol", protocol)
            if (action == "status") return@bound merge(status, state)
            check(status.optString("state") == "ready") { "版本不兼容，请前往设置检查更新" }
            input.put("protocol", protocol)
            if (action == "open") {
                val pair = ParcelFileDescriptor.createSocketPair()
                pair[0].use { client ->
                    pair[1].use { service -> call(binder, input, service) }
                    return@bound JSONObject().put("fd", client.detachFd())
                }
            }
            val file = if (action == "restore" || action == "backup") {
                val uri = Uri.parse(input.getString("uri"))
                require(uri.scheme == "content") { "请用系统文件选择器指定文件" }
                input.remove("uri")
                app.contentResolver.openFileDescriptor(uri, if (action == "backup") "wt" else "r")
                    ?: error("无法访问所选文件")
            } else null
            if (file != null && action == "backup" && Wire.DOCUMENT_ACK in supported) {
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

    private fun call(service: IBinder, input: JSONObject, file: ParcelFileDescriptor?, completion: IBinder? = null): JSONObject {
        val data = Parcel.obtain()
        val output = Parcel.obtain()
        try {
            data.writeInterfaceToken(Wire.TOKEN)
            data.writeString(input.toString())
            data.writeInt(if (file == null) 0 else 1)
            if (file != null) data.writeFileDescriptor(file.fileDescriptor)
            if (completion != null) data.writeStrongBinder(completion)
            check(service.transact(Wire.TRANSACTION, data, output, 0)) { "组件不支持本次请求，请检查更新" }
            output.readException()
            val response = JSONObject(checkNotNull(output.readString()))
            if (response.has("error")) error(response.getString("error"))
            return response
        } finally { data.recycle(); output.recycle() }
    }

    private fun bound(block: (IBinder) -> JSONObject): JSONObject {
        check(Looper.myLooper() != Looper.getMainLooper())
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
        val intent = Intent().setComponent(ComponentName(Wire.PACKAGE, Wire.SERVICE))
        check(app.bindService(intent, connection, Context.BIND_AUTO_CREATE)) { "暂时无法启动组件，请检查系统后台限制" }
        try {
            check(latch.await(10, TimeUnit.SECONDS)) { "组件连接超时，请检查系统自启动设置" }
            return block(binder ?: error("组件已关闭，请重试"))
        } finally { app.unbindService(connection) }
    }
}
