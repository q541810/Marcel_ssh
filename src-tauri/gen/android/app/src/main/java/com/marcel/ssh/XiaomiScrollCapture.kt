package com.marcel.ssh

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.SystemClock
import android.view.MotionEvent
import android.webkit.WebView
import androidx.core.content.ContextCompat

/**
 * 部分 MIUI / HyperOS 版本直接给 WebView 派发模拟拖动，不走 Android 12 的取图回调。
 * 只旁观系统长截图的信号，绝不消费手势、伪造滚动或接管无障碍操作。
 */
internal class XiaomiScrollCapture(private val web: WebView) {
    private var screenshotAt = -1L
    private var pulsed = false

    fun queried() {
        screenshotAt = SystemClock.uptimeMillis()
    }

    private fun pulse() {
        pulsed = true
        web.evaluateJavascript("window.__marcelAgentCapture?.xiaomi()", null)
    }

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (!web.isShown) return
            when (intent.action) {
                // 普通截屏只能作为线索，单独收到绝不改变页面。
                SCREENSHOT -> queried()
                LONG_SCREENSHOT -> pulse()
            }
        }
    }

    fun install(): () -> Unit {
        val filter = IntentFilter(SCREENSHOT).apply { addAction(LONG_SCREENSHOT) }
        // 旧 MIUI 的长截屏分段回执由应用进程内的系统框架发出。无需开放给其他应用。
        val registered = runCatching {
            ContextCompat.registerReceiver(web.context, receiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        }.isSuccess
        web.setOnTouchListener { _, event ->
            if (event.actionMasked == MotionEvent.ACTION_DOWN) {
                if (event.deviceId > 0) {
                    screenshotAt = -1
                    if (pulsed) {
                        pulsed = false
                        web.evaluateJavascript("window.__marcelAgentCapture?.finishXiaomi()", null)
                    }
                } else if (isCaptureDrag(
                    screenshotAt >= 0 && SystemClock.uptimeMillis() - screenshotAt < 6000,
                    web.hasWindowFocus(),
                    event.getToolType(0) == MotionEvent.TOOL_TYPE_UNKNOWN,
                ) { Throwable().stackTrace.any { it.className.contains("LongScreenshot", ignoreCase = true) } }) {
                    pulse()
                }
            }
            false
        }
        return {
            web.setOnTouchListener(null)
            if (registered) runCatching { web.context.unregisterReceiver(receiver) }
        }
    }

    companion object {
        private const val SCREENSHOT = "miui.intent.TAKE_SCREENSHOT"
        private const val LONG_SCREENSHOT = "com.miui.util.LongScreenshotUtils.LongScreenshot"

        // 仅 deviceId <= 0 的虚拟设备进入这里。普通触摸不查调用栈。
        internal fun isCaptureDrag(
            recentScreenshot: Boolean, focused: Boolean, unknownTool: Boolean, fromLongScreenshot: () -> Boolean,
        ) = (recentScreenshot && (!focused || unknownTool)) || fromLongScreenshot()
    }
}
