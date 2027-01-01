package com.evbviewer.app.engine

import android.Manifest
import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.ServiceConnection
import android.graphics.pdf.PdfRenderer
import android.os.Build
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Log
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.evbviewer.app.ENGINE_ALERT
import com.evbviewer.app.MainActivity
import com.evbviewer.app.R
import com.evbviewer.app.UPDATE_ALERT
import com.evbviewer.app.UPDATE_ROUTE
import com.evbviewer.app.postAlert
import java.io.File
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.TimeUnit.SECONDS
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class EngineServiceTest {
    private val instrumentation get() = InstrumentationRegistry.getInstrumentation()
    private val app get() = instrumentation.targetContext

    @Before
    fun prepareEnvironment() {
        if (Build.VERSION.SDK_INT >= 33) {
            instrumentation.uiAutomation.grantRuntimePermission(
                app.packageName,
                Manifest.permission.POST_NOTIFICATIONS,
            )
        }
        app.getSystemService(NotificationManager::class.java)?.cancel(ENGINE_ALERT)
    }

    @Test
    fun returningWithoutTappingClearsBothAlertsAndVisibleJobsStayQuiet() {
        val manager = requireNotNull(app.getSystemService(NotificationManager::class.java))
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.moveToState(Lifecycle.State.CREATED)
            app.postAlert(R.string.engine_paused)
            app.postAlert(R.string.update_ready, UPDATE_ROUTE)
            awaitAlertNotification(manager)
            awaitAlertNotification(manager, UPDATE_ALERT)
            scenario.moveToState(Lifecycle.State.RESUMED)
            awaitCleared(manager)
            app.postAlert(R.string.engine_failed)
            app.postAlert(R.string.update_failed, UPDATE_ROUTE)
            assertQuiet(manager)
        }
    }

    private fun awaitCleared(manager: NotificationManager) {
        val deadline = SystemClock.elapsedRealtime() + 3_000
        while (SystemClock.elapsedRealtime() < deadline) {
            if (manager.activeNotifications.none { it.id in setOf(ENGINE_ALERT, UPDATE_ALERT, EngineService.NOTIFICATION) }) return
            SystemClock.sleep(50)
        }
        fail("A document or update notice survived return to the app")
    }

    private fun assertQuiet(manager: NotificationManager) {
        val deadline = SystemClock.elapsedRealtime() + 500
        while (SystemClock.elapsedRealtime() < deadline) {
            assertTrue(manager.activeNotifications.none { it.id == ENGINE_ALERT || it.id == UPDATE_ALERT })
            SystemClock.sleep(25)
        }
    }

    @Test
    fun remoteEngineAssemblesPngAndRetainsPdfUntilAcknowledged() {
        runEngineJob(
            kind = "images-to-pdf",
            options = JSONObject().put("names", JSONArray().put("page.png")),
            inputs = listOf(EngineTestFixtures.pngBytes()),
            runInBackground = false,
            timeoutMs = 15_000,
        ) { _, result, output ->
            val file = requireNotNull(output)
            assertEquals(1, result.getJSONObject("report").getInt("pageCount"))
            openPdf(file) { assertEquals(1, it.pageCount) }
            val digest = EngineTestFixtures.sha256Hex(file.readBytes())
            Log.i("EvbEngine", "images-to-pdf SHA-256 $digest")
            // evb-engine run, same PNG and options, no host metadata.
            assertEquals(EngineTestFixtures.PNG_DESKTOP_SHA256, digest)
        }
    }

    @Test
    fun remoteEngineOptimizesPdfInBackgroundAndServesOutput() {
        val input = EngineTestFixtures.generateOptimizablePdf(pageCount = 2)
        runEngineJob(
            kind = "optimize",
            options = JSONObject().put("preset", "smallScanned"),
            inputs = listOf(input),
            runInBackground = true,
            timeoutMs = 45_000,
        ) { _, result, output ->
            val file = requireNotNull(output)
            val report = result.getJSONObject("report")
            assertEquals(report.toString(), "ready", report.getString("outcome"))
            assertEquals("smallScanned", report.getString("preset"))
            assertEquals(2, report.getInt("pageCount"))
            assertEquals(input.size.toLong(), report.getLong("originalBytes"))
            val optimizedBytes = report.getLong("optimizedBytes")
            assertTrue("Expected optimizedBytes < originalBytes: $report", optimizedBytes in 1 until input.size.toLong())
            assertTrue("Expected at least one optimized page: $report", report.getInt("optimizedPages") >= 1)
            assertEquals(optimizedBytes, file.length())
            openPdf(file) { assertEquals(2, it.pageCount) }
            Log.i("EvbEngine", "optimize bytes ${input.size} -> $optimizedBytes")
        }
    }

    @Test
    fun remoteEngineDetectsAndConvertsScanCleanupInBackground() {
        val input = EngineTestFixtures.resolveOptionalStagedInput(app, "scan.pdf")
            ?: EngineTestFixtures.generateScannedBookPdf(pageCount = 2)
        val expectedPages = openPdfBytes(input) { it.pageCount }
        val settings = JSONObject(
            """{
                "layoutMode":"auto",
                "outputMode":"auto",
                "crop":true,
                "matchPageSize":true,
                "pageAlignment":"ink",
                "marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},
                "pageOverrides":{}
            }""",
        )

        var detectionBytes: ByteArray? = null
        runEngineJob(
            kind = "scan-detect",
            options = JSONObject().put("settings", settings),
            inputs = listOf(input),
            runInBackground = true,
            timeoutMs = 60_000,
            expectPdfHeader = false,
        ) { _, result, output ->
            val file = requireNotNull(output)
            val report = result.getJSONObject("report")
            assertEquals(expectedPages, report.getInt("pageCount"))
            assertEquals(2, report.getJSONObject("placementAnchorSummary").getInt("schemaVersion"))
            val records = EngineTestFixtures.parseScanDetectRecords(file, expectedPages)
            assertEquals(expectedPages, records.size)
            records.forEachIndexed { index, record ->
                assertEquals(index + 1, record.getInt("pageNumber"))
                assertTrue(record.optString("classification").isNotEmpty())
                assertTrue(record.optString("recommendedOutputMode").isNotEmpty())
            }
            detectionBytes = file.readBytes()
            Log.i("EvbEngine", "scan-detect pages=$expectedPages recordBytes=${file.length()}")
        }

        val recordsInput = requireNotNull(detectionBytes)
        runEngineJob(
            kind = "scan-convert",
            options = JSONObject().put("settings", settings).put("detection", true),
            inputs = listOf(input, recordsInput),
            runInBackground = true,
            timeoutMs = 60_000,
        ) { _, result, output ->
            val file = requireNotNull(output)
            val report = result.getJSONObject("report")
            val summary = report.getJSONObject("summary")
            assertEquals(expectedPages, summary.getInt("inputPages"))
            val outputPages = summary.getInt("outputPages")
            assertTrue("Expected at least one cleaned output page: $summary", outputPages >= 1)
            assertEquals(outputPages, report.getJSONArray("outputMappings").length())
            openPdf(file) { assertEquals(outputPages, it.pageCount) }
            Log.i("EvbEngine", "scan-convert pages $expectedPages -> $outputPages bytes=${file.length()}")
        }
    }

    @Test
    fun remoteEngineConvertsDjvuToPdfInBackgroundAndSupportsPauseResume() {
        val djvu = EngineTestFixtures.djvuSearchableMixedDpiBytes()
        runEngineJob(
            kind = "djvu-to-pdf",
            options = JSONObject()
                .put("components", JSONArray())
                .put("pdfStrategy", "direct")
                .put("subsample", 1)
                .put("preserveBookmarks", true)
                .put("reportSourceText", true),
            inputs = listOf(djvu),
            runInBackground = true,
            timeoutMs = 30_000,
            beforeStart = { engine, id ->
                engine.pause(id)
                val paused = JSONObject(engine.status())
                assertEquals(paused.toString(), "paused", paused.optString("phase"))
                assertEquals("visibility", paused.optString("reason"))
                engine.resume(id)
                val resumed = JSONObject(engine.status())
                assertEquals(resumed.toString(), "queued", resumed.optString("phase"))
                assertFalse(resumed.has("reason"))
            },
        ) { _, result, output ->
            val file = requireNotNull(output)
            val report = result.getJSONObject("report")
            assertEquals(2, report.getInt("pageCount"))
            assertEquals("direct", report.getString("strategy"))
            assertFalse(report.getBoolean("sourceTextNotPreserved"))
            openPdf(file) { renderer ->
                assertEquals(2, renderer.pageCount)
                renderer.openPage(0).use { first ->
                    assertTrue("Expected landscape page 1 (${first.width}x${first.height})", first.width > first.height)
                }
                renderer.openPage(1).use { second ->
                    assertEquals("Expected square page 2 (${second.width}x${second.height})", second.width, second.height)
                }
            }
            Log.i("EvbEngine", "djvu-to-pdf pages=2 bytes=${file.length()}")
        }
    }

    @Test
    fun remoteEngineRunsOcrPreflightWithoutModels() {
        val input = EngineTestFixtures.generateOcrPdf()
        runEngineJob(
            kind = "ocr",
            options = JSONObject()
                .put("pages", JSONObject().put("kind", "all").put("languages", JSONArray().put("eng")))
                .put("models", JSONArray())
                .put("supersessionPolicy", "missing-only")
                .put("selectOnly", true),
            inputs = listOf(input),
            runInBackground = false,
            timeoutMs = 20_000,
            expectOutput = false,
        ) { state, result, output ->
            assertNull(output)
            assertEquals(0L, state.getLong("size"))
            val report = result.getJSONObject("report")
            assertEquals(report.toString(), "selected", report.getString("outcome"))
            assertEquals(1, report.getInt("pageCount"))
            assertEquals(1, report.getInt("requestedPages"))
            val needed = report.getJSONArray("neededModels")
            assertEquals(1, needed.length())
            assertEquals("eng", needed.getString(0))
        }
    }

    @Test
    fun remoteEngineRunsOcrInBackgroundWithVerifiedModelAndAppendsTextLayer() {
        val requireModel = InstrumentationRegistry.getArguments().getString("requireOcrModel") == "true"
        val model = EngineTestFixtures.resolveOrInstallOcrModel(app, "eng")
        if (model == null) {
            val message = "Stage resources/tesseract/tessdata/eng.traineddata into " +
                "files/ocr-models/eng.traineddata or externalFilesDir/ocr-models/eng.traineddata"
            if (requireModel) fail(message) else assumeTrue(message, false)
        }
        val input = EngineTestFixtures.resolveOptionalStagedInput(app, "ocr.pdf")
            ?: EngineTestFixtures.generateOcrPdf()
        val expectedPages = openPdfBytes(input) { it.pageCount }

        var searchablePdf: ByteArray? = null
        runEngineJob(
            kind = "ocr",
            options = JSONObject()
                .put("pages", JSONObject().put("kind", "all").put("pageCount", expectedPages).put("languages", JSONArray().put("eng")))
                .put("models", JSONArray().put("eng"))
                .put("qualityProfile", "balanced")
                .put("preprocessingMode", "off")
                .put("supersessionPolicy", "missing-only"),
            inputs = listOf(input),
            runInBackground = true,
            timeoutMs = 90_000,
        ) { _, result, output ->
            val file = requireNotNull(output)
            val report = result.getJSONObject("report")
            assertEquals(report.toString(), "written", report.getString("outcome"))
            assertEquals(expectedPages, report.getInt("pageCount"))
            assertEquals(expectedPages, report.getInt("requestedPages"))
            assertEquals(expectedPages, report.getInt("recognizedPages"))
            assertEquals(0, report.getJSONArray("errors").length())
            val bytes = file.readBytes()
            assertTrue("Expected appended OCR PDF to grow (${bytes.size} <= ${input.size})", bytes.size > input.size)
            assertEquals(report.getString("resultSha256"), EngineTestFixtures.sha256Hex(bytes))
            openPdf(file) { assertEquals(expectedPages, it.pageCount) }
            // Verify the model route remains readable through EngineRoutes.
            val modelRoute = requireNotNull(
                EngineRoutes.intercept(app, EngineTestFixtures.engineRouteRequest("/_evb/models/eng.traineddata", "bytes=0-15")),
            )
            assertEquals(206, modelRoute.statusCode)
            assertEquals(16, modelRoute.data.use { it.readBytes().size })
            searchablePdf = bytes
            Log.i("EvbEngine", "ocr written pages=$expectedPages bytes=${input.size}->${bytes.size}")
        }

        // Acknowledging the OCR job must leave the verified model intact for reuse.
        assertTrue(app.models().verified("eng").isFile)

        // Re-running preflight with missing-only must skip the newly written EVB OCR text layer.
        runEngineJob(
            kind = "ocr",
            options = JSONObject()
                .put("pages", JSONObject().put("kind", "all").put("languages", JSONArray().put("eng")))
                .put("models", JSONArray())
                .put("supersessionPolicy", "missing-only")
                .put("selectOnly", true),
            inputs = listOf(requireNotNull(searchablePdf)),
            runInBackground = false,
            timeoutMs = 20_000,
            expectOutput = false,
        ) { state, result, _ ->
            assertEquals(0L, state.getLong("size"))
            val report = result.getJSONObject("report")
            assertEquals(report.toString(), "no-pages-to-process", report.getString("outcome"))
            val diagnostics = report.getJSONArray("diagnostics")
            val hasSkipped = (0 until diagnostics.length()).any {
                diagnostics.getJSONObject(it).optString("code") == "OCR_EXISTING_TEXT_SKIPPED"
            }
            assertTrue("Expected OCR_EXISTING_TEXT_SKIPPED diagnostic: $report", hasSkipped)
        }
    }

    private class BoundEngine(
        private val context: Context,
        val engine: IEngine,
        private val connection: ServiceConnection,
    ) : AutoCloseable {
        private var closed = false
        override fun close() {
            if (!closed) {
                closed = true
                context.unbindService(connection)
            }
        }
    }

    private fun bindRemoteEngine(): BoundEngine {
        val future = CompletableFuture<IBinder>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                future.complete(binder)
            }
            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        assertTrue(app.bindService(Intent(app, EngineService::class.java), connection, Context.BIND_AUTO_CREATE))
        return try {
            val binder = future.get(15, SECONDS)
            assertNull(binder.queryLocalInterface(requireNotNull(binder.interfaceDescriptor)))
            BoundEngine(app, IEngine.Stub.asInterface(binder), connection)
        } catch (error: Throwable) {
            runCatching { app.unbindService(connection) }
            throw error
        }
    }

    private fun readJobState(id: String): JSONObject? {
        val file = app.jobRoot.jobDirectory(id).resolve("state.json")
        if (!file.isFile) return null
        return runCatching { JSONObject(file.readText()) }.getOrNull()
    }

    private fun runEngineJob(
        kind: String,
        options: JSONObject,
        inputs: List<ByteArray>,
        runInBackground: Boolean,
        timeoutMs: Long,
        expectOutput: Boolean = true,
        expectPdfHeader: Boolean = true,
        beforeStart: ((IEngine, String) -> Unit)? = null,
        verify: (state: JSONObject, result: JSONObject, output: File?) -> Unit,
    ) {
        val id = UUID.randomUUID().toString()
        val staged = app.filesDir.resolve("engine/staging").jobDirectory(id)
        val notifications = requireNotNull(app.getSystemService(NotificationManager::class.java))
        notifications.cancel(ENGINE_ALERT)
        var acknowledged = false

        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            // This test is the consumer of the output. Leave the Activity visible
            // for FGS admission without racing the workspace recovery subscriber.
            scenario.onActivity { it.bridge.webView.settings.javaScriptEnabled = false }
            var bound: BoundEngine? = bindRemoteEngine()
            val terminalBroadcast = CountDownLatch(1)
            val receiver = object : BroadcastReceiver() {
                override fun onReceive(context: Context, intent: Intent) {
                    val phase = readJobState(id)?.optString("phase")
                    if (phase != null && phase !in setOf("queued", "running")) {
                        terminalBroadcast.countDown()
                    }
                }
            }
            var receiverRegistered = false
            try {
                check(staged.mkdirs())
                inputs.forEachIndexed { index, bytes ->
                    staged.resolve("input-$index").writeBytes(bytes)
                }
                val jobJson = JSONObject()
                    .put("kind", kind)
                    .put("options", options)
                    .put("count", inputs.size)
                staged.resolve("job.json").writeText(jobJson.toString())

                requireNotNull(bound).engine.submit(id)
                beforeStart?.invoke(requireNotNull(bound).engine, id)

                ContextCompat.registerReceiver(
                    app,
                    receiver,
                    IntentFilter(EngineService.CHANGED),
                    ContextCompat.RECEIVER_NOT_EXPORTED,
                )
                receiverRegistered = true

                val startIntent = Intent(app, EngineService::class.java).setIdentifier(id)
                scenario.onActivity { it.startForegroundService(startIntent) }

                val state: JSONObject
                if (runInBackground) {
                    assertTrue(
                        "POST_NOTIFICATIONS must be enabled for D11 background continuation",
                        notifications.areNotificationsEnabled(),
                    )
                    // Wait until EngineService has admitted startForeground() and entered running
                    // (or already completed) before unbinding and stopping MainActivity.
                    val startDeadline = SystemClock.elapsedRealtime() + 3_000
                    while (SystemClock.elapsedRealtime() < startDeadline) {
                        val phase = readJobState(id)?.optString("phase")
                        if (phase != null && phase != "queued") break
                        SystemClock.sleep(10)
                    }
                    // Unbind so EngineService.onUnbind marks visible=false and runs checkPower(),
                    // then move MainActivity through onPause/onStop while :engine continues running.
                    bound?.close()
                    bound = null
                    scenario.moveToState(Lifecycle.State.CREATED)
                    Log.i("EvbEngine", "$kind backgrounded phase=${readJobState(id)?.optString("phase")}")
                    val broadcastReceived = terminalBroadcast.await(timeoutMs, MILLISECONDS)
                    val diskState = readJobState(id)
                    assertTrue(
                        "Timed out waiting for $kind background completion (broadcast=$broadcastReceived state=$diskState)",
                        broadcastReceived && diskState != null,
                    )
                    assertEquals(diskState.toString(), "complete", diskState!!.optString("phase"))
                    awaitAlertNotification(notifications)
                    scenario.moveToState(Lifecycle.State.RESUMED)
                    bound = bindRemoteEngine()
                    state = JSONObject(bound!!.engine.status())
                } else {
                    val deadline = SystemClock.elapsedRealtime() + timeoutMs
                    var current: JSONObject
                    do {
                        current = JSONObject(requireNotNull(bound).engine.status())
                        if (current.optString("phase") !in setOf("queued", "running")) break
                        SystemClock.sleep(50)
                    } while (SystemClock.elapsedRealtime() < deadline)
                    state = current
                }

                awaitCleared(notifications)
                assertQuiet(notifications)
                if (!runInBackground) {
                    // Finished while visible, but the workspace has not consumed the output.
                    scenario.moveToState(Lifecycle.State.CREATED)
                    awaitAlertNotification(notifications)
                    scenario.moveToState(Lifecycle.State.RESUMED)
                    awaitCleared(notifications)
                }
                assertEquals(state.toString(), id, state.optString("id"))
                assertEquals(state.toString(), "complete", state.optString("phase"))

                val result = EngineJobs.result(app.jobRoot, id)
                val output = if (expectOutput) {
                    val file = EngineJobs.output(app.jobRoot, id)
                    assertEquals(file.length(), state.getLong("size"))
                    verifyOutputRoute(id, file, expectPdfHeader)
                    file
                } else {
                    assertEquals(0L, state.getLong("size"))
                    null
                }

                verify(state, result, output)

                requireNotNull(bound).engine.acknowledge(id)
                acknowledged = true
                assertEquals("{}", requireNotNull(bound).engine.status())
                assertFalse(app.jobRoot.jobDirectory(id).exists())
                scenario.moveToState(Lifecycle.State.CREATED)
                assertQuiet(notifications)
                if (expectOutput) {
                    val after = requireNotNull(
                        EngineRoutes.intercept(app, EngineTestFixtures.engineRouteRequest("/_evb/engine/out/$id/output")),
                    )
                    assertEquals(404, after.statusCode)
                }
                // Closing from the background waits 45 s for the empty screen that is already in front.
                scenario.moveToState(Lifecycle.State.RESUMED)
            } finally {
                if (receiverRegistered) runCatching { app.unregisterReceiver(receiver) }
                notifications.cancel(ENGINE_ALERT)
                if (!acknowledged) {
                    runCatching {
                        val cleanup = bound ?: bindRemoteEngine().also { bound = it }
                        if (!cleanup.engine.cancel(id)) cleanup.engine.acknowledge(id)
                    }
                }
                runCatching { bound?.close() }
                staged.deleteRecursively()
            }
        }
    }

    private fun awaitAlertNotification(notifications: NotificationManager, id: Int = ENGINE_ALERT) {
        val deadline = SystemClock.elapsedRealtime() + 3_000
        while (SystemClock.elapsedRealtime() < deadline) {
            if (notifications.activeNotifications.any { it.id == id }) return
            SystemClock.sleep(50)
        }
        fail("Expected completion alert notification ($id) after background job")
    }

    private fun verifyOutputRoute(id: String, output: File, expectPdfHeader: Boolean) {
        val path = "/_evb/engine/out/$id/output"
        val full = requireNotNull(EngineRoutes.intercept(app, EngineTestFixtures.engineRouteRequest(path)))
        assertEquals(200, full.statusCode)
        assertEquals(output.length().toString(), full.responseHeaders["Content-Length"])
        val fullBytes = full.data.use { it.readBytes() }
        assertArrayEquals(output.readBytes(), fullBytes)

        val partial = requireNotNull(
            EngineRoutes.intercept(app, EngineTestFixtures.engineRouteRequest(path, "bytes=0-4")),
        )
        assertEquals(206, partial.statusCode)
        assertEquals("bytes 0-4/${output.length()}", partial.responseHeaders["Content-Range"])
        val prefix = partial.data.use { it.readBytes() }
        assertEquals(5, prefix.size)
        if (expectPdfHeader) {
            assertEquals("%PDF-", String(prefix, Charsets.US_ASCII))
        }
    }

    private fun <T> openPdf(file: File, block: (PdfRenderer) -> T): T =
        ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY).use { pfd ->
            PdfRenderer(pfd).use(block)
        }

    private fun <T> openPdfBytes(bytes: ByteArray, block: (PdfRenderer) -> T): T {
        val tmp = File.createTempFile("evb-engine-test-", ".pdf", app.cacheDir)
        return try {
            tmp.writeBytes(bytes)
            openPdf(tmp, block)
        } finally {
            tmp.delete()
        }
    }
}
