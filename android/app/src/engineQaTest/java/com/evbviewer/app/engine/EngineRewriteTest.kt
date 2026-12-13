package com.evbviewer.app.engine

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.graphics.Bitmap
import android.graphics.pdf.PdfDocument
import android.graphics.pdf.PdfRenderer
import android.net.Uri
import android.os.Build
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.MainActivity
import java.io.File
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit.SECONDS
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** Explicit qualification build only. No user input or foreground renderer needed after submission. */
class EngineRewriteTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val app = instrumentation.targetContext

    private fun <T> withEngine(action: (IEngine) -> T): T {
        val connection = CompletableFuture<IBinder>()
        val callback = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                connection.complete(binder)
            }
            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        assertTrue(app.bindService(Intent(app, EngineService::class.java), callback, Context.BIND_AUTO_CREATE))
        try {
            val binder = connection.get(15, SECONDS)
            assertNull(binder.queryLocalInterface(requireNotNull(binder.interfaceDescriptor)))
            return action(IEngine.Stub.asInterface(binder))
        } finally {
            app.unbindService(callback)
        }
    }

    private fun waitUntil(condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 60_000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Engine test timed out" }
            SystemClock.sleep(100)
        }
    }

    private fun shell(command: String) = instrumentation.uiAutomation.executeShellCommand(command)
    private fun key(command: String) {
        ParcelFileDescriptor.AutoCloseInputStream(shell(command)).use { it.readBytes() }
    }

    private fun pdfInput(file: File) {
        val pdf = PdfDocument()
        try {
            for (page in 1..3) {
                val sheet = pdf.startPage(PdfDocument.PageInfo.Builder(612, 792, page).create())
                sheet.canvas.drawText("Page $page", 25f, 50f, android.graphics.Paint())
                pdf.finishPage(sheet)
            }
            file.outputStream().use(pdf::writeTo)
        } finally {
            pdf.close()
        }
    }

    private fun assertRasterParity(file: File, descriptor: ParcelFileDescriptor) {
        // qpdf may refresh the document ID; compare every rendered pixel instead.
        PdfRenderer(ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)).use { original ->
            PdfRenderer(descriptor).use { result ->
                assertEquals(3, result.pageCount)
                for (index in 0 until result.pageCount) {
                    fun render(pdf: PdfRenderer) = pdf.openPage(index).use { page ->
                        Bitmap.createBitmap(page.width, page.height, Bitmap.Config.ARGB_8888).also {
                            page.render(it, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
                        }
                    }
                    assertTrue(render(original).sameAs(render(result)))
                }
            }
        }
    }

    private fun foreground(scenario: ActivityScenario<MainActivity>, kind: Kind, file: File, recipe: JSONObject?): String {
        fun script(js: String): String {
            val reply = CompletableFuture<String>()
            scenario.onActivity { it.bridge.webView.evaluateJavascript(js) { result -> reply.complete(result) } }
            return reply.get(10, SECONDS)
        }
        val source = app.assets.open("engineJob.js").bufferedReader().use { it.readText() }
        script("""
            (() => {
                $source
                window.__qa = null;
                window.addEventListener('message', async function receive(event) {
                    if (!(event.data instanceof ArrayBuffer)) return;
                    window.removeEventListener('message', receive);
                    try {
                        const bytes = await runEngineJob('$kind', '${workerPath(app, kind)}',
                            new Blob([event.data]), $recipe, async () => {}, async times => { window.__pages = times });
                        const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
                        window.__qa = Array.from(digest, b => b.toString(16).padStart(2, '0')).join('');
                    } catch (error) {
                        window.__qa = 'error: ' + error;
                    }
                });
            })()
        """)
        val message = WebMessageCompat(file.readBytes())
        scenario.onActivity { WebViewCompat.postWebMessage(it.bridge.webView, message, Uri.parse("https://localhost")) }
        var digest = ""
        waitUntil {
            digest = script("window.__qa").trim('"')
            check(!digest.startsWith("error:")) { digest }
            digest.matches(Regex("[a-f0-9]{64}"))
        }
        if (recipe?.optBoolean("batch") == true) {
            Log.i("EvbEngineJob", "foreground cumulative worker ms pages:" + script("window.__pages"))
        }
        return digest
    }

    private fun submit(engine: IEngine, kind: Kind, options: String, input: File): String {
        val id = UUID.randomUUID().toString()
        ParcelFileDescriptor.open(input, ParcelFileDescriptor.MODE_READ_ONLY).use { fd ->
            engine.submit(id, kind.name, options, fd)
        }
        assertTrue(JSONObject(engine.status(id)).getString("phase") in setOf("QUEUED", "RUNNING"))
        return id
    }

    private fun exercise(kind: Kind, index: Int = 0, batch: Boolean = false, cancelOnly: Boolean = false) {
        check(BuildConfig.ENGINE_QA && Build.HARDWARE.startsWith("ranchu")) { "Dedicated emulator required" }
        val power = requireNotNull(app.getSystemService(PowerManager::class.java))
        val input = File.createTempFile("engine-", ".input", app.cacheDir)
        val options = when (kind) {
            Kind.PAGE_OPS -> """{"operation":"lossless-rewrite"}"""
            Kind.SCAN_CLEANUP -> """{"operation":"clean-pnm"}"""
            Kind.OCR -> if (batch) """{"operation":"batch-pnm-to-hocr","recipe":$index}"""
                else """{"operation":"pnm-to-hocr","recipe":$index}"""
        }
        val recipe = if (kind != Kind.OCR) null else app.assets.open("engine-recipes.json").bufferedReader().use {
            JSONArray(it.readText()).getJSONObject(index).put("batch", batch)
        }
        try {
            if (kind == Kind.PAGE_OPS) pdfInput(input) else {
                input.outputStream().use { out ->
                    repeat(if (batch) 10 else 1) { page ->
                        val fixture = if (batch) page % 3 else index
                        instrumentation.context.assets.open("page-$fixture.ppm").use { it.copyTo(out) }
                    }
                }
            }
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                var healthy = false
                waitUntil {
                    scenario.onActivity { healthy = it.healthy }
                    healthy
                }
                withEngine { engine ->
                    engine.prune()
                    if (recipe != null) {
                        val models = recipe.getJSONArray("models")
                        for (i in 0 until models.length()) {
                            val code = models.getJSONObject(i).getString("code")
                            require(code == "eng" || code == "rus")
                            shell("cat /data/local/tmp/evb-engine-$code.traineddata").use { engine.importModel(code, it) }
                        }
                    }
                    if (batch && !cancelOnly) return@withEngine
                    val cancelId = submit(engine, kind, options, input)
                    waitUntil {
                        val status = JSONObject(engine.status(cancelId))
                        check(status.getString("phase") in setOf("QUEUED", "RUNNING")) { status.toString() }
                        status.getString("phase") == "RUNNING" && (!batch || status.getInt("percent") >= 34)
                    }
                    val before = SystemClock.elapsedRealtime()
                    assertTrue(engine.cancel(cancelId))
                    assertEquals("CANCELLED", JSONObject(engine.status(cancelId)).getString("phase"))
                    assertFalse(cancelId in engine.pendingOutputs())
                    waitUntil { engine.prune() == 1 }
                    val elapsed = SystemClock.elapsedRealtime() - before
                    Log.i("EvbEngineJob", "$kind/$index running cancellation and prune: $elapsed ms")
                    assertTrue(elapsed < 1_000)
                }
                if (cancelOnly) return
                val before = SystemClock.elapsedRealtime()
                val expected = if (kind == Kind.PAGE_OPS) null else foreground(scenario, kind, input, recipe)
                val start = SystemClock.elapsedRealtime()
                val id = withEngine { submit(it, kind, options, input) }
                scenario.onActivity { assertTrue(requireNotNull(it.bridge.webView.webViewRenderProcess).terminate()) }
                try {
                    key("input keyevent KEYCODE_SLEEP")
                    waitUntil { !power.isInteractive }
                    withEngine { engine ->
                        // Binding can win the race against onStartCommand.
                        waitUntil {
                            val state = JSONObject(engine.status(id))
                            check(state.getString("phase") in setOf("QUEUED", "RUNNING")) { state.toString() }
                            state.getString("phase") == "RUNNING"
                        }
                        waitUntil {
                            val state = JSONObject(engine.status(id))
                            check(state.getString("phase") !in setOf("FAILED", "CANCELLED")) { state.toString() }
                            state.getString("phase") == "COMPLETE"
                        }
                        val end = SystemClock.elapsedRealtime()
                        assertFalse(power.isInteractive)
                        assertTrue(id in engine.pendingOutputs())
                        val bytes = ParcelFileDescriptor.AutoCloseInputStream(engine.openOutput(id)).use { it.readBytes() }
                        assertFalse(bytes.contentEquals(input.readBytes()))
                        val digest = MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
                        when (kind) {
                            Kind.PAGE_OPS -> assertRasterParity(input, engine.openOutput(id))
                            Kind.OCR -> if (batch) {
                                val pages = JSONArray(bytes.decodeToString())
                                assertEquals(10, pages.length())
                                for (i in 0..9) assertTrue(pages.getString(i).contains("ocrx_word"))
                            } else assertTrue(bytes.decodeToString().contains("ocrx_word"))
                            Kind.SCAN_CLEANUP -> assertTrue(bytes.take(2).toByteArray().decodeToString() in setOf("P5", "P6"))
                        }
                        if (expected != null) assertEquals(expected, digest)
                        Log.i("EvbEngineJob", "$kind/$index renderer gone, screen off; ${input.length()} -> ${bytes.size} bytes, sha256=$digest, fg=${start-before} ms, bg=${end-start} ms")
                        engine.acknowledge(id)
                        assertFalse(id in engine.pendingOutputs())
                        engine.prune()
                    }
                } finally {
                    key("input keyevent KEYCODE_WAKEUP")
                    key("wm dismiss-keyguard")
                }
            }
        } finally {
            input.delete()
        }
    }

    @Test fun batch() = exercise(Kind.OCR, 2, batch = true)
    @Test fun cancelBatch() = exercise(Kind.OCR, 2, batch = true, cancelOnly = true)
    @Test fun rewrite() = exercise(Kind.PAGE_OPS)
    @Test fun cleanup() = exercise(Kind.SCAN_CLEANUP)
    @Test fun english() = exercise(Kind.OCR)
    @Test fun russian() = exercise(Kind.OCR, 1)
    @Test fun bilingual() = exercise(Kind.OCR, 2)
}
