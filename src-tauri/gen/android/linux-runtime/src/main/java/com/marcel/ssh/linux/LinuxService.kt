package com.marcel.ssh.linux

import android.app.*
import android.content.Intent
import android.content.pm.PackageManager
import android.os.*
import com.marcel.ssh.protocol.LinuxProtocol as Wire
import org.json.JSONObject
import java.io.File
import java.util.concurrent.Executors

class LinuxService : Service() {
    private lateinit var guests: LinuxEnvironments
    private val disk = Executors.newSingleThreadExecutor()
    private var foreground = false
    private val measuring = mutableSetOf<String>()

    override fun onCreate() {
        super.onCreate()
        System.loadLibrary("marcel_linux")
        guests = LinuxEnvironments(this)
    }

    override fun onBind(intent: Intent) = endpoint
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int) = START_NOT_STICKY
    override fun onDestroy() {
        disk.shutdown()
        super.onDestroy()
    }

    private val endpoint = object : Binder() {
        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code != Wire.TRANSACTION || reply == null) return super.onTransact(code, data, reply, flags)
            data.enforceInterface(Wire.TOKEN)
            val uid = getCallingUid()
            if (Wire.HOST !in packageManager.getPackagesForUid(uid).orEmpty() ||
                packageManager.checkSignatures(uid, Process.myUid()) != PackageManager.SIGNATURE_MATCH) {
                throw SecurityException("仅接受同签名的 Marcel SSH")
            }
            val identity = clearCallingIdentity()
            val result = try {
                val request = JSONObject(data.readString() ?: error("请求为空"))
                val file = if (data.readInt() == 1) data.readFileDescriptor() else null
                file.use {
                    val completion = if (data.dataAvail() > 0) data.readStrongBinder() else null
                    transactGuest(request, it, completion)
                }
            } catch (e: Exception) {
                JSONObject().put("error", e.message ?: "无法访问本机环境").toString()
            } finally {
                restoreCallingIdentity(identity)
            }
            reply.writeNoException()
            reply.writeString(result)
            return true
        }
    }

    @Synchronized
    private fun transactGuest(request: JSONObject, file: ParcelFileDescriptor?, completion: IBinder?): String {
        val action = request.getString("action")
        if (action == "status") return snapshot().toString()
        require(request.optInt("protocol") in Wire.MIN..Wire.MAX) { "请更新需要升级的一方后重试" }
        val id = if (action in listOf("create", "restore")) guests.new(request) else request.getString("id")
        val guest = guests.item(id)
        val phase = guest.getString("phase")
        val root = guests.root(id)
        val temp = guests.temp(id)
        when (action) {
            "open" -> {
                check(guests.ready(id) && root.isDirectory) { "环境还未就绪" }
                checkNotNull(file)
                check(temp.isDirectory || temp.mkdirs()) { "无法创建临时目录" }
                if (phase != "running") guests.configureDns(root)
                guests.phase(id, "running")
                try {
                    updateForeground()
                    val timezone = java.util.TimeZone.getDefault().id
                    checkNative(nativeOpen(root.path, temp.path, applicationInfo.nativeLibraryDir, timezone, file.detachFd()))
                } catch (e: Exception) {
                    guests.phase(id, phase)
                    updateForeground()
                    throw e
                }
            }
            "stop" -> {
                check(phase == "running") { "环境尚未运行" }
                guests.phase(id, "stopping")
                try {
                    checkNative(nativeStop(root.path))
                    guests.phase(id, "stopped")
                    // The last byte count may predate a transfer or package install.
                    runCatching { measure(id, guest, root) }
                } catch (e: Exception) {
                    guests.phase(id, "running")
                    throw e
                } finally { updateForeground() }
            }
            "rename" -> guests.rename(id, request.getString("name"))
            "default" -> guests.select(id)
            "measure" -> measure(id, guest, root)
            "create", "restore", "backup", "delete" -> {
                if (action == "delete" || action == "backup") {
                    check(phase in listOf("stopped", "interrupted") || (action == "delete" && phase == "failed")) {
                        "请先停止环境，等待正在进行的操作完成"
                    }
                }
                val descriptor = file?.dup()
                val pending = when (action) {
                    "restore" -> "restoring"
                    "backup" -> "backingUp"
                    "delete" -> "deleting"
                    else -> "creating"
                }
                guests.phase(id, pending)
                try {
                    updateForeground()
                    disk.execute {
                        try {
                            descriptor.use { operate(id, action, it) }
                        } finally {
                            if (completion != null) acknowledge(completion)
                        }
                    }
                } catch (e: Exception) {
                    descriptor?.close()
                    guests.phase(id, if (action in listOf("delete", "backup")) phase else "failed", e.message.orEmpty())
                    updateForeground()
                    throw e
                }
            }
            else -> error("此版本不支持该操作")
        }
        return snapshot().put("changedId", id).toString()
    }

    private fun measure(id: String, guest: JSONObject, root: File) {
        if (!measuring.add(id)) return
        try {
            updateForeground()
            disk.execute {
                val size = runCatching { nativeSize(root.path) }.getOrNull()
                synchronized(this) {
                    measuring.remove(id)
                    try {
                        if (size != null && size >= 0) guest.put("bytes", size)
                        guests.persist()
                    } finally {
                        updateForeground()
                    }
                }
            }
        } catch (e: Exception) {
            measuring.remove(id)
            updateForeground()
            throw e
        }
    }

    private fun snapshot() = guests.snapshot()
        .put("measuring", org.json.JSONArray(measuring))
        .put("busy", guests.busy() || measuring.isNotEmpty())

    private fun acknowledge(completion: IBinder) {
        val request = Parcel.obtain()
        try {
            request.writeInterfaceToken(Wire.TOKEN)
            completion.transact(Wire.DOCUMENT_FINISHED, request, null, IBinder.FLAG_ONEWAY)
        } catch (_: RemoteException) {
            // The other process already closed its descriptors on exit.
        } finally { request.recycle() }
    }

    private fun operate(id: String, action: String, descriptor: ParcelFileDescriptor?) {
        val root = guests.root(id)
        val staging = File(root.parentFile, "$id.partial")
        val ready = action == "backup"
        try {
            when (action) {
                "delete" -> {
                    remove(root)
                    remove(staging)
                    remove(guests.temp(id))
                }
                "backup" -> checkNative(nativeImage(action, root.path, checkNotNull(descriptor).detachFd(), 0L, 0L))
                else -> {
                    check(root.parentFile!!.isDirectory || root.parentFile!!.mkdirs()) { "无法创建环境目录" }
                    if (action == "create") {
                        assets.openFd("debian.img").use {
                            val fd = ParcelFileDescriptor.dup(it.fileDescriptor).detachFd()
                            checkNative(nativeImage(action, staging.path, fd, it.startOffset, it.length))
                        }
                        guests.configureDns(staging, initial = true)
                    } else {
                        checkNative(nativeImage(action, staging.path, checkNotNull(descriptor).detachFd(), 0L, 0L))
                    }
                    check(staging.renameTo(root)) { "无法保存已解压的环境" }
                }
            }
            val size = if (action != "delete") nativeSize(root.path) else 0L
            synchronized(this) {
                if (action == "delete") guests.remove(id)
                else {
                    guests.item(id).put("bytes", size)
                    guests.phase(id, "stopped", if (ready) "备份已导出" else "")
                }
            }
        } catch (e: Exception) {
            if (action == "create" || action == "restore") runCatching { remove(staging) }
            synchronized(this) {
                guests.phase(id, if (ready) "stopped" else "failed", e.message ?: "操作未完成，请检查可用空间")
            }
        } finally {
            synchronized(this) { updateForeground() }
        }
    }

    private fun remove(root: File) = checkNative(nativeImage("delete", root.path, -1, 0L, 0L))
    private fun checkNative(error: String) { check(error.isEmpty()) { error } }

    @Suppress("DEPRECATION")
    private fun updateForeground() {
        if ((guests.busy() || measuring.isNotEmpty()) == foreground) return
        if (!foreground) {
            val manager = getSystemService(NotificationManager::class.java)
            val channel = "linux"
            val builder = if (Build.VERSION.SDK_INT >= 26) {
                manager.createNotificationChannel(NotificationChannel(channel, "本机 Linux", NotificationManager.IMPORTANCE_LOW))
                Notification.Builder(this, channel)
            } else Notification.Builder(this)
            packageManager.getLaunchIntentForPackage(Wire.HOST)?.let {
                builder.setContentIntent(PendingIntent.getActivity(this, 1, it, PendingIntent.FLAG_IMMUTABLE))
            }
            startService(Intent(this, LinuxService::class.java))
            startForeground(710, builder.setSmallIcon(android.R.drawable.stat_notify_sync_noanim)
                .setContentTitle("Marcel Linux 正在运行").setContentText("在 Marcel SSH 的本机 Linux 设置中管理或停止环境")
                .setOngoing(true).build())
            foreground = true
        } else {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            foreground = false
        }
    }

    private external fun nativeOpen(root: String, tmp: String, lib: String, timezone: String, fd: Int): String
    private external fun nativeStop(root: String): String
    private external fun nativeImage(action: String, root: String, fd: Int, offset: Long, length: Long): String
    private external fun nativeSize(root: String): Long
}
