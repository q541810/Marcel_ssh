package com.marcel.ssh

import android.app.Activity
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.os.*
import androidx.activity.result.contract.ActivityResultContracts
import com.marcel.ssh.protocol.LinuxProtocol as Wire
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** Explicit user action only. The verified companion connects its own service
 * while visible, then hands back the same authenticated endpoint as bindService. */
internal class LinuxForegroundLink(private val activity: MainActivity) {
    private val target = ComponentName(Wire.PACKAGE, Wire.CONNECT)
    private class Attempt {
        val owner = Binder()
        val done = CountDownLatch(1)
        var error: String? = null
    }
    private class Link(val owner: Binder, val service: IBinder, val lease: IBinder)

    @Volatile private var link: Link? = null
    private var pending: Attempt? = null
    private var destroyed = false

    fun supported(): Boolean = try {
        val info = activity.packageManager.getActivityInfo(target, 0)
        info.enabled && info.exported && info.permission == Wire.PERMISSION
    } catch (_: PackageManager.NameNotFoundException) { false }

    private val launcher = activity.registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        val attempt = pending
        val extras = result.data?.extras
        val service = extras?.getBinder(Wire.ENDPOINT)
        val lease = extras?.getBinder(Wire.LEASE)
        val owner = extras?.getBinder(Wire.OWNER)
        if (attempt == null || destroyed || (owner != null && owner !== attempt.owner)) {
            lease?.let(::release)
            return@registerForActivityResult
        }
        pending = null
        if (result.resultCode == Activity.RESULT_OK && owner === attempt.owner &&
            service?.isBinderAlive == true && lease != null) {
            link?.let { release(it.lease) }
            link = Link(attempt.owner, service, lease)
        } else {
            lease?.let(::release)
            attempt.error = extras?.getString(Wire.FAILURE) ?: "未连接 Marcel Linux，请确认系统允许打开组件后重试。"
        }
        attempt.done.countDown()
    }

    fun current(): IBinder? = link?.service?.takeIf { it.isBinderAlive }

    fun connect() {
        check(Looper.myLooper() != Looper.getMainLooper())
        val attempt = Attempt()
        activity.runOnUiThread {
            if (destroyed || activity.isFinishing || pending != null) {
                attempt.error = "请回到 Marcel SSH 后重试"
                attempt.done.countDown()
                return@runOnUiThread
            }
            pending = attempt
            try {
                launcher.launch(Intent().setComponent(target).putExtras(Bundle().apply {
                    putBinder(Wire.OWNER, attempt.owner)
                }))
            } catch (_: Exception) {
                pending = null
                attempt.error = "无法打开 Marcel Linux。请在系统设置中确认组件已启用，并允许应用间启动。"
                attempt.done.countDown()
            }
        }
        if (!attempt.done.await(45, TimeUnit.SECONDS)) {
            activity.runOnUiThread { if (pending === attempt) pending = null }
            error("打开 Marcel Linux 超时，请回到应用重试")
        }
        attempt.error?.let { error(it) }
    }

    fun close() {
        destroyed = true
        pending?.let {
            it.error = "应用已关闭"
            it.done.countDown()
        }
        pending = null
        link?.let { release(it.lease) }
        link = null
    }

    private fun release(lease: IBinder) {
        val data = Parcel.obtain()
        try {
            data.writeInterfaceToken(Wire.TOKEN)
            lease.transact(Wire.RELEASE, data, null, IBinder.FLAG_ONEWAY)
        } catch (_: RemoteException) {
            // The component process and its application binding already ended.
        } finally { data.recycle() }
    }
}
