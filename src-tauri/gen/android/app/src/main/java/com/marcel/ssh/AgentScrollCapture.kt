package com.marcel.ssh

import android.annotation.TargetApi
import android.graphics.Color
import android.graphics.PorterDuff
import android.graphics.Rect
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import android.view.ScrollCaptureCallback
import android.view.ScrollCaptureSession
import android.view.Window
import android.webkit.WebView
import org.json.JSONObject
import java.util.function.Consumer

/**
 * Android 12+。额外登记窗口级目标，保留 WebView 自带的其他页面行为。
 * 只传递矩形、会话序号和实际滚动量。每块直接绘到系统提供的 Surface，不读写图片文件。
 */
@TargetApi(31)
internal class AgentScrollCapture(private val web: WebView, private val xiaomi: XiaomiScrollCapture? = null) : ScrollCaptureCallback {
    private val main = Handler(Looper.getMainLooper())
    private var target = 0L
    private var sequence = 0L
    private var session: ScrollCaptureSession? = null
    private var disposed = false

    fun install(window: Window): () -> Unit {
        window.registerScrollCaptureCallback(this)
        return {
            disposed = true
            finish()
            runCatching { window.unregisterScrollCaptureCallback(this) }
        }
    }

    // WebView 重载、挂起或销毁时不能让系统一直等回调。
    private fun evaluate(call: String, done: (String?) -> Unit) {
        var pending = true
        fun complete(value: String?) {
            if (!pending) return
            pending = false
            done(value)
        }
        val timeout = Runnable { complete(null) }
        main.postDelayed(timeout, 800)
        try {
            web.evaluateJavascript("window.__marcelAgentCapture?.$call") {
                main.removeCallbacks(timeout)
                complete(it)
            }
        } catch (_: RuntimeException) {
            main.removeCallbacks(timeout)
            complete(null)
        }
    }

    private fun parse(value: String?) = runCatching { JSONObject(value ?: "") }.getOrNull()

    private fun bounds(data: JSONObject?): Rect {
        if (data == null || !web.isShown || !web.isAttachedToWindow) return Rect()
        val rect = Rect(data.optInt("left"), data.optInt("top"), data.optInt("right"), data.optInt("bottom"))
        // 分数密度下 WebView 对 CSS 视口向上取整，右边缘可能比实际屏幕多 1px。
        if (!rect.intersect(0, 0, web.width, web.height)) return Rect()
        val offset = IntArray(2)
        web.getLocationInWindow(offset)
        rect.offset(offset[0], offset[1])
        return rect
    }

    override fun onScrollCaptureSearch(signal: CancellationSignal, onReady: Consumer<Rect>) {
        if (disposed || session != null || !web.isShown) return onReady.accept(Rect())
        evaluate("search()") { result ->
            if (signal.isCanceled) return@evaluate
            if (disposed || session != null) return@evaluate onReady.accept(Rect())
            val data = parse(result)
            target = data?.optLong("target") ?: 0
            if (target != 0L) xiaomi?.queried()
            onReady.accept(bounds(data))
        }
    }

    override fun onScrollCaptureStart(
        session: ScrollCaptureSession, signal: CancellationSignal, onReady: Runnable,
    ) {
        if (disposed || target == 0L || this.session != null) return onReady.run()
        this.session = session
        val id = ++sequence
        signal.setOnCancelListener { main.post { if (this.session === session) finish() } }
        evaluate("start($target,$id)") { result ->
            if (signal.isCanceled) return@evaluate
            if (this.session !== session) return@evaluate onReady.run()
            if (bounds(parse(result)) != session.scrollBounds) finish(onReady) else onReady.run()
        }
    }

    override fun onScrollCaptureImageRequest(
        session: ScrollCaptureSession, signal: CancellationSignal, captureArea: Rect, onComplete: Consumer<Rect>,
    ) {
        if (this.session !== session || captureArea.isEmpty) return onComplete.accept(Rect())
        val id = sequence
        var pending = true
        fun live() = pending && !signal.isCanceled && this.session === session
        val timeout = Runnable {
            if (live()) {
                pending = false
                onComplete.accept(Rect())
            }
        }
        fun complete(rect: Rect = Rect()) {
            main.removeCallbacks(timeout)
            if (!live()) return
            pending = false
            onComplete.accept(rect)
        }
        main.postDelayed(timeout, 1200)

        val area = session.scrollBounds
        fun readDelta(done: (Int) -> Unit) {
            if (!live()) return
            evaluate("read($id)") { result ->
                if (!live()) return@evaluate
                val data = parse(result)
                // 页面被遮挡或换了对话时，不再截取其背后的消息。
                if (data == null || bounds(data) != area) complete() else done(data.optInt("delta"))
            }
        }
        fun capture(retries: Int) {
            // 先移动真实的 HTML 消息区，留两帧给虚拟列表的挂载和行高修正。
            evaluate("move($id,${captureArea.top},${captureArea.bottom})") { moved ->
                if (!live() || moved != "true") return@evaluate complete()
                web.postOnAnimation {
                    web.postOnAnimation {
                        readDelta { delta ->
                            val available = Rect(captureArea)
                            if (!available.intersect(0, delta, area.width(), delta + area.height())) {
                                return@readDelta complete()
                            }
                            val source = Rect(available).apply { offset(area.left, area.top - delta) }
                            afterDraw(id) {
                                readDelta { current ->
                                    // 图片加载或列表重测改变了位置时，重定位这一块，别让系统误判到底。
                                    when {
                                        current != delta && retries > 0 -> capture(retries - 1)
                                        current == delta && drawTile(session, source) -> complete(available)
                                        else -> complete()
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        capture(2)
    }

    // 等 Chromium 提交这一帧，避免连着取到上一屏。
    private fun afterDraw(id: Long, ready: () -> Unit) {
        web.postVisualStateCallback(id, object : WebView.VisualStateCallback() {
            override fun onComplete(requestId: Long) = ready()
        })
        web.invalidate()
    }

    private fun drawTile(session: ScrollCaptureSession, source: Rect): Boolean {
        if (!web.isShown || !web.isAttachedToWindow || !session.surface.isValid) return false
        return try {
            val surface = session.surface
            val root = web.rootView
            val origin = IntArray(2)
            root.getLocationInWindow(origin)
            val canvas = surface.lockHardwareCanvas()
            try {
                canvas.drawColor(Color.TRANSPARENT, PorterDuff.Mode.CLEAR)
                canvas.clipRect(0, 0, source.width(), source.height())
                canvas.translate((origin[0] - source.left).toFloat(), (origin[1] - source.top).toFloat())
                root.draw(canvas)
            } finally {
                surface.unlockCanvasAndPost(canvas)
            }
            true
        } catch (_: RuntimeException) {
            false
        }
    }

    override fun onScrollCaptureEnd(onReady: Runnable) = finish(onReady)

    private fun finish(onReady: Runnable? = null) {
        if (session == null) {
            onReady?.run()
            return
        }
        session = null
        evaluate("end($sequence)") { onReady?.run() }
    }
}
