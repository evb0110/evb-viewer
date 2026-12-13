package com.evbviewer.app.engine

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.webkit.RenderProcessGoneDetail
import android.webkit.ServiceWorkerClient
import android.webkit.ServiceWorkerController
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.evbviewer.app.ShellPolicy
import org.json.JSONArray
import java.io.ByteArrayInputStream
import java.io.OutputStream
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.CancellationException
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.atomic.AtomicReference

internal fun engineRuntime(context: Context): IEngineRuntime = WebViewJobRuntime(context)

// Keep Chromium's profile lock, OPFS, worker routing and renderer wholly
// separate from the workspace. Never use an active or staged OTA slot here.
private val engineProfile by lazy { WebView.setDataDirectorySuffix("evb-engine") }
private const val ORIGIN = ShellPolicy.ORIGIN
private const val INPUT_LIMIT = 64L * 1024 * 1024
private const val OUTPUT_LIMIT = 128L * 1024 * 1024

private class WebViewJobRuntime(private val context: Context) : IEngineRuntime {
    private val current = AtomicReference<Execution?>()
    override val supported = Kind.entries.toSet()

    override fun execute(job: Job, output: OutputStream, progress: (Int) -> Unit) {
        require(job.input.length() in 1..INPUT_LIMIT)
        val recipe = when (job.kind) {
            Kind.PAGE_OPS -> {
                require(job.options.length() == 1 && job.options.getString("operation") == "lossless-rewrite")
                null
            }
            Kind.SCAN_CLEANUP -> {
                require(job.options.length() == 1 && job.options.getString("operation") == "clean-pnm")
                null
            }
            Kind.OCR -> {
                val operation = job.options.getString("operation")
                require(job.options.length() == 2 && operation in setOf("pnm-to-hocr", "batch-pnm-to-hocr"))
                val recipes = context.assets.open("engine-recipes.json").bufferedReader().use { JSONArray(it.readText()) }
                recipes.getJSONObject(job.options.getInt("recipe")).put("batch", operation == "batch-pnm-to-hocr").toString()
            }
        }
        val run = Execution(context, job, recipe)
        check(current.compareAndSet(null, run))
        try {
            progress(0)
            run.execute(output, progress)
        } finally {
            current.compareAndSet(run, null)
        }
    }

    override fun cancel(id: String) {
        current.get()?.takeIf { it.job.id == id }?.abort()
    }
}

private class Execution(private val context: Context, val job: Job, private val recipe: String?) {
    private val main = Handler(Looper.getMainLooper())
    private val replies = ArrayBlockingQueue<Frame>(1)
    private var view: WebView? = null
    @Volatile private var closed = false

    private data class Frame(val text: String?, val data: ByteArray?, val reply: JavaScriptReplyProxy?)

    fun abort() {
        closed = true
        replies.offer(Frame(null, null, null))
    }

    // The binder and main threads never write PDF bytes. A single outstanding
    // chunk is acknowledged only after the service's staging write succeeds.
    fun execute(output: OutputStream, progress: (Int) -> Unit) {
        val deadline = SystemClock.elapsedRealtime() + 10 * 60_000
        var expected = 0L
        var written = 0L
        main.post {
            if (!closed) runCatching { start() }.onFailure { abort() }
        }
        try {
            while (!closed) {
                val frame = checkNotNull(replies.poll(deadline - SystemClock.elapsedRealtime(), MILLISECONDS))
                if (closed) break
                val bytes = frame.data
                val text = frame.text.orEmpty()
                when {
                    bytes != null -> {
                        require(bytes.size in 1..1_048_576 && written + bytes.size <= expected)
                        output.write(bytes)
                        written += bytes.size
                    }
                    text.startsWith("progress:") -> progress(text.substringAfter(':').toInt())
                    text.startsWith("pages:") -> {
                        require(text.matches(Regex("pages:[0-9]{1,6}(,[0-9]{1,6}){9}")))
                        android.util.Log.i("EvbEngineJob", "service cumulative worker ms $text")
                    }
                    text.startsWith("size:") -> {
                        require(expected == 0L)
                        expected = text.substringAfter(':').toLong()
                        require(expected in 1..OUTPUT_LIMIT)
                    }
                    text == "complete" -> {
                        check(expected > 0 && written == expected)
                        return
                    }
                    else -> error("Engine worker failed")
                }
                main.post { if (!closed) frame.reply?.postMessage("ok") }
            }
            throw CancellationException()
        } finally {
            closed = true
            main.post {
                view?.destroy()
                view = null
            }
        }
    }

    private fun start() {
        engineProfile
        check(WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER) &&
            WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER))
        val app = context.applicationContext
        ServiceWorkerController.getInstance().setServiceWorkerClient(object : ServiceWorkerClient() {
            override fun shouldInterceptRequest(request: WebResourceRequest) = immutableAsset(app, request)
        })
        val worker = workerPath(app, job.kind)
        val html = """<!doctype html><script src="/engineJob.js"></script>
            <script src="/engine.js" data-worker="$worker" data-kind="${job.kind.name}"></script>"""
        val browser = WebView(app)
        view = browser
        browser.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowContentAccess = false
            allowFileAccess = false
            blockNetworkLoads = true
        }
        browser.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_IMPORTANT, false)
        browser.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = true

            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse {
                if (closed || request.method != "GET") return denied()
                return when (request.url.toString()) {
                    "$ORIGIN/" -> response("text/html", html.byteInputStream())
                    "$ORIGIN/engine.js" -> response("text/javascript", app.assets.open("engine.js"))
                    "$ORIGIN/engineJob.js" -> response("text/javascript", app.assets.open("engineJob.js"))
                    "$ORIGIN/input" -> response("application/octet-stream", job.input.inputStream())
                    "$ORIGIN/recipe" -> recipe?.let { response("application/json", it.byteInputStream()) } ?: denied()
                    "$ORIGIN/_evb/models/eng.traineddata", "$ORIGIN/_evb/models/rus.traineddata" ->
                        if (recipe != null) EngineRoutes.intercept(app, request) ?: denied() else denied()
                    else -> immutableAsset(app, request)
                }
            }

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                abort()
                return true
            }
        }
        WebViewCompat.addWebMessageListener(browser, "EvbEngineOutput", setOf(ORIGIN)) { _, message, origin, mainFrame, reply ->
            if (closed || !mainFrame || origin.toString() != ORIGIN) return@addWebMessageListener
            val frame = if (message.type == WebMessageCompat.TYPE_ARRAY_BUFFER) Frame(null, message.arrayBuffer, reply)
                else Frame(message.data, null, reply)
            if (!replies.offer(frame)) abort()
        }
        browser.loadUrl("$ORIGIN/")
    }
}

private fun immutableAsset(context: Context, request: WebResourceRequest): WebResourceResponse {
    if (!ShellPolicy.isWorkerAsset(request.method, request.url.toString())) return denied()
    val path = request.url.path ?: return denied()
    return try {
        response(if (path.endsWith(".wasm")) "application/wasm" else "text/javascript", context.assets.open("public$path"))
    } catch (_: java.io.IOException) {
        denied()
    }
}

private fun denied() = WebResourceResponse("text/plain", "UTF-8", 403, "Blocked", emptyMap(), ByteArrayInputStream(byteArrayOf()))

private fun response(type: String, stream: java.io.InputStream) = WebResourceResponse(
    type, null, 200, "OK", mapOf(
        "Cache-Control" to "no-store",
        "Content-Security-Policy" to "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; worker-src 'self'; frame-ancestors 'none'; base-uri 'none'",
    ), stream
)

internal fun workerPath(context: Context, kind: Kind): String {
    val engine = when (kind) {
        Kind.PAGE_OPS -> "QpdfEngine"
        Kind.OCR -> "OcrEngine"
        Kind.SCAN_CLEANUP -> "OcrPreprocess"
    }
    val file = context.assets.list("public/assets").orEmpty().single {
        it.matches(Regex("""browser$engine[.]worker-[a-zA-Z0-9_-]+[.]js"""))
    }
    return "/assets/$file"
}
