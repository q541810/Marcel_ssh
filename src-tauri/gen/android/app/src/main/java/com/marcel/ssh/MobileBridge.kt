package com.marcel.ssh

import android.Manifest
import android.app.NotificationManager
import android.content.Intent
import android.net.Uri
import android.content.pm.PackageManager
import android.os.Build
import android.webkit.JavascriptInterface
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat

/**
 * 注入 WebView 的 Java/Kotlin 桥接对象（`window.AndroidBridge`）。
 *
 * 前端通过 `src/mobile/mobileBridge.ts` 封装后调用，所有方法都跑在 WebView 的 JS 线程，
 * 涉及 UI/权限的操作切回主线程执行。
 *
 * 设计权衡：用 `@JavascriptInterface` 而非 Tauri mobile plugin，避免独立 crate 工程量。
 * 安全注意：只暴露保活/通知相关方法，不暴露任意命令执行能力。
 */
class MobileBridge(private val activity: MainActivity) {
    /** 只把系统选择器已授予本应用读取权的文档交给用户选定的查看器。 */
    @JavascriptInterface
    fun viewDocument(value: String): Boolean {
        return try {
            val uri = Uri.parse(value)
            if (uri.scheme != "content" || uri.authority.isNullOrBlank() ||
                uri.authority == "${activity.packageName}.fileprovider" ||
                activity.checkUriPermission(uri, android.os.Process.myPid(), android.os.Process.myUid(),
                    Intent.FLAG_GRANT_READ_URI_PERMISSION) != PackageManager.PERMISSION_GRANTED) return false
            val view = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, activity.contentResolver.getType(uri) ?: "*/*")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            activity.startActivity(Intent.createChooser(view, "查看手机文件"))
            true
        } catch (_: Exception) { false }
    }


    // ---------- 前台保活服务 ----------

    /** 启动前台保活服务（幂等：已运行则更新通知）。 */
    @JavascriptInterface
    fun startForegroundService(title: String, body: String) {
        MarcelForegroundService.createChannels(activity)
        MarcelForegroundService.start(activity, title.ifBlank { "Marcel SSH" }, body.ifBlank { "运行中" })
    }

    /** Android 允许前台服务在通知关闭时继续运行；插件保活还须确认运行状态通知可用。 */
    @JavascriptInterface
    fun hasNotifiableForegroundService(): Boolean {
        if (!MarcelForegroundService.running || !isNotificationPermissionGranted()) return false
        val manager = activity.getSystemService(NotificationManager::class.java) ?: return false
        if (!manager.areNotificationsEnabled()) return false
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return true
        val channel = manager.getNotificationChannel(MarcelForegroundService.CHANNEL_SERVICE) ?: return false
        return channel.importance > NotificationManager.IMPORTANCE_NONE
    }

    /** 停止前台保活服务。 */
    @JavascriptInterface
    fun stopForegroundService() {
        MarcelForegroundService.stop(activity)
    }

    /** 更新常驻通知内容（服务必须已启动）。 */
    @JavascriptInterface
    fun updateForegroundNotification(title: String, body: String) {
        MarcelForegroundService.update(activity, title, body)
    }

    // ---------- Agent 事件通知 ----------

    /**
     * 发送 Agent 事件通知（审批/提问/任务完成/失败）。
     * @param id 通知 ID（同类型事件用相同 ID，后到的覆盖先到的）
     */
    @JavascriptInterface
    fun sendAgentNotification(id: Int, title: String, body: String) {
        if (!isNotificationPermissionGranted()) return
        MarcelForegroundService.notifyAgentEvent(activity.applicationContext, id, title, body)
    }

    // ---------- 实时活动（状态栏胶囊 / 灵动岛 / 超级岛） ----------

    /** 推一条实时活动内容（JSON）。系统不会提升时 LiveActivity 内部直接不发。 */
    @JavascriptInterface
    fun setLiveActivity(json: String) {
        LiveActivity.show(activity.applicationContext, json)
    }

    /** 撤掉实时活动。 */
    @JavascriptInterface
    fun clearLiveActivity() {
        LiveActivity.clear(activity.applicationContext)
    }

    /** "ready" / "needsEnable" / "unsupported"。 */
    @JavascriptInterface
    fun getLiveActivitySupport(): String = LiveActivity.support(activity.applicationContext)

    /** 跳到系统里放行本应用实时活动的页面。 */
    @JavascriptInterface
    fun openLiveActivitySettings() {
        activity.runOnUiThread { LiveActivity.openSettings(activity) }
    }

    // ---------- 系统栏 insets ----------

    /**
     * 键盘与导航栏底边距、状态栏与屏幕缺口的上边距，格式 "ime,nav,top"（CSS 长度）。
     * 保留原方法名及前两项顺序，旧页面只取前两项。
     * 页面（重）载入后主动拉一次：原生推送的值可能落在被丢弃的旧文档上。
     */
    @JavascriptInterface
    fun getInsetBottoms(): String =
        "${activity.imeBottomCss},${activity.navBottomCss},${activity.statusTopCss}"

    // ---------- 预见式返回 ----------

    /**
     * 网页层有没有可以消费返回手势的层（抽屉 / 子页 / 页内导航）。
     * 有 → 原生接管手势、把进度逐帧推给页面做预览；没有 → 交给系统播「返回桌面」动画。
     * 见 `src/mobile/backHandler.ts`，栈在空与非空之间切换时才会调一次。
     */
    @JavascriptInterface
    fun setBackIntercept(enabled: Boolean) {
        activity.runOnUiThread { activity.setBackInterceptEnabled(enabled) }
    }

    // ---------- 主题外框 ----------

    /**
     * 主题落定后同步外框：系统栏图标明暗 + 窗口 / WebView 底色（`#RRGGBB`），并记下供冷启动用。
     * 页面 `lib/uiTheme.ts` 每次应用主题都会推一次，所以浅色主题下状态栏图标不会再是白的。
     */
    @JavascriptInterface
    fun setSystemChrome(background: String, light: Boolean) {
        activity.runOnUiThread { activity.applySystemChrome(background, light) }
    }

    // ---------- 通知权限 ----------

    /** 检查 POST_NOTIFICATIONS 权限（API 33+ 需运行时权限，更低版本默认授予）。 */
    @JavascriptInterface
    fun isNotificationPermissionGranted(): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ContextCompat.checkSelfPermission(
                activity,
                Manifest.permission.POST_NOTIFICATIONS
            ) == PackageManager.PERMISSION_GRANTED
        } else {
            true
        }
    }

    /**
     * 请求 POST_NOTIFICATIONS 权限。异步：弹出系统权限对话框。
     * 结果通过 `window.__marcelNotificationPermissionResult(granted: boolean)` 回调通知前端。
     */
    @JavascriptInterface
    fun requestNotificationPermission() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            // 低版本无需请求，直接通知前端已授予
            activity.runOnUiThread {
                activity.notifyPermissionResult(true)
            }
            return
        }
        if (isNotificationPermissionGranted()) {
            activity.runOnUiThread { activity.notifyPermissionResult(true) }
            return
        }
        activity.runOnUiThread {
            ActivityCompat.requestPermissions(
                activity,
                arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                MainActivity.REQUEST_NOTIFICATION_PERMISSION
            )
        }
    }
}
