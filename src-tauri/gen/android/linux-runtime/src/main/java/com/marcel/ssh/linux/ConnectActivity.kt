package com.marcel.ssh.linux

import android.app.Activity
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.*
import android.view.Gravity
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import com.marcel.ssh.protocol.LinuxProtocol as Wire

/** User-initiated entry for devices that decline a cold cross-app service bind.
 * Only the signed host may launch this activity. No terminal command or file
 * descriptor ever travels through an activity intent. */
class ConnectActivity : Activity() {
    private var pending: LocalLink? = null
    private val main = Handler(Looper.getMainLooper())
    private val expired = Runnable { fail("组件启动超时。请检查系统是否允许 Marcel Linux 运行。") }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        if (callingPackage != Wire.HOST ||
            packageManager.checkSignatures(Wire.HOST, packageName) != PackageManager.SIGNATURE_MATCH
        ) {
            finish()
            return
        }
        val owner = intent.extras?.getBinder(Wire.OWNER) ?: return finish()
        setResult(RESULT_CANCELED, response())
        val hostUid = packageManager.getApplicationInfo(Wire.HOST, 0).uid
        val padding = (24 * resources.displayMetrics.density).toInt()
        setContentView(LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(padding, padding, padding, padding)
            addView(ProgressBar(context), padding, padding)
            addView(TextView(context).apply {
                setPadding(padding / 2, 0, 0, 0)
                text = "正在连接 Marcel Linux…"
            })
        })
        val link = LocalLink(applicationContext, owner, hostUid)
        pending = link
        main.postDelayed(expired, 10000)
        link.connect { service ->
            if (isFinishing || isDestroyed) return@connect
            if (service == null) {
                fail("Marcel Linux 无法在前台启动服务。请检查组件是否已停用。")
            } else {
                main.removeCallbacks(expired)
                pending = null
                setResult(RESULT_OK, response().putExtras(Bundle().apply {
                    putBinder(Wire.ENDPOINT, service)
                    putBinder(Wire.LEASE, link)
                }))
                finish()
            }
        }
    }

    private fun response() = Intent().putExtras(Bundle().apply {
        putBinder(Wire.OWNER, intent.extras?.getBinder(Wire.OWNER))
    })

    private fun fail(message: String) {
        setResult(RESULT_CANCELED, response().putExtra(Wire.FAILURE, message))
        finish()
    }

    override fun onDestroy() {
        main.removeCallbacks(expired)
        pending?.close()
        super.onDestroy()
    }
}

// The application binding lives only as long as the requesting client. The
// service still verifies the original caller on every single transaction.
private class LocalLink(
    private val app: Context,
    private val owner: IBinder,
    private val hostUid: Int,
) : Binder(), ServiceConnection, IBinder.DeathRecipient {
    private val main = Handler(Looper.getMainLooper())
    private var callback: ((IBinder?) -> Unit)? = null
    private var endpoint: LinuxService.Endpoint? = null
    private var closed = false

    fun connect(result: (IBinder?) -> Unit) {
        callback = result
        val accepted = try {
            owner.linkToDeath(this, 0)
            app.bindService(Intent(app, LinuxService::class.java), this, Context.BIND_AUTO_CREATE)
        } catch (_: RemoteException) {
            false
        } catch (_: SecurityException) {
            false
        }
        if (!accepted) close()
    }

    override fun onServiceConnected(name: ComponentName, service: IBinder) {
        val deliver = callback ?: return
        val local = service as? LinuxService.Endpoint ?: return close()
        try {
            local.attach(owner)
        } catch (_: Exception) {
            return close()
        }
        endpoint = local
        callback = null
        deliver(service)
    }

    override fun onServiceDisconnected(name: ComponentName) = close()
    override fun onBindingDied(name: ComponentName) = close()
    override fun onNullBinding(name: ComponentName) = close()
    override fun binderDied() { main.post { close() } }

    override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
        if (code != Wire.RELEASE) return super.onTransact(code, data, reply, flags)
        data.enforceInterface(Wire.TOKEN)
        if (getCallingUid() != hostUid) throw SecurityException("仅允许原应用断开连接")
        main.post { close() }
        return true
    }

    fun close() {
        if (closed) return
        closed = true
        runCatching { owner.unlinkToDeath(this, 0) }
        endpoint?.detach(owner)
        endpoint = null
        runCatching { app.unbindService(this) }
        val deliver = callback
        callback = null
        deliver?.invoke(null)
    }
}
