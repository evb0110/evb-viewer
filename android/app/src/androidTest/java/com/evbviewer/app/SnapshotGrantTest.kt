package com.evbviewer.app

import android.accessibilityservice.AccessibilityService
import android.content.ContentValues
import android.graphics.pdf.PdfDocument
import android.os.Build
import android.os.SystemClock
import android.provider.MediaStore
import android.util.Base64
import android.view.accessibility.AccessibilityNodeInfo
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayOutputStream
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith

/** Exercises the system picker on the AOSP emulator, including its offer of a persistable grant. */
@RunWith(AndroidJUnit4::class)
class SnapshotGrantTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val resolver = instrumentation.targetContext.contentResolver

    private fun inventory() = resolver.persistedUriPermissions.map {
        Triple(it.uri, it.isReadPermission, it.isWritePermission)
    }.toSet()

    private fun await(label: String, ready: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 30_000
        while (!ready()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $label" }
            SystemClock.sleep(250)
        }
    }

    private fun select(name: String): Boolean {
        val root = instrumentation.uiAutomation.rootInActiveWindow ?: return false
        if (root.packageName?.toString()?.endsWith(".documentsui") != true) return false
        var item = root.findAccessibilityNodeInfosByText(name).firstOrNull { it.text?.toString().equals(name, ignoreCase = true) }
        while (item != null) {
            if (item.isClickable && item.isEnabled && item.isVisibleToUser) {
                return item.performAction(AccessibilityNodeInfo.ACTION_CLICK)
            }
            item = item.parent
        }
        return false
    }

    private fun pdfBytes(): ByteArray {
        val bytes = ByteArrayOutputStream()
        val pdf = PdfDocument()
        try {
            pdf.finishPage(pdf.startPage(PdfDocument.PageInfo.Builder(100, 100, 1).create()))
            pdf.writeTo(bytes)
            return bytes.toByteArray()
        } finally {
            pdf.close()
        }
    }

    @Test fun onlyAVerifiedCopyYieldsItsActualNameAndOneRead() {
        // The provider owns these exported files. Use only the disposable emulator.
        assumeTrue(Build.HARDWARE in setOf("ranchu", "goldfish"))
        val stem = "evb-" + UUID.randomUUID().toString().take(6)
        val data = Base64.encodeToString(pdfBytes(), Base64.NO_WRAP)
        val before = inventory()
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            await("workspace") {
                var healthy = false
                scenario.onActivity { healthy = it.healthy }
                healthy
            }
            // Exercise real CREATE_DOCUMENT and the WebView binary transport. The
            // second successful save must not be reported as the first filename.
            fun save(mode: String, expected: String) {
                scenario.onActivity {
                    it.bridge.webView.evaluateJavascript("""
                        window.evbCopy = null;
                        (async () => {
                            const shell = window.Capacitor.Plugins.EvbShell;
                            const bytes = Uint8Array.from(atob('$data'), c => c.charCodeAt(0));
                            const {id} = await shell.beginDocument({
                                purpose:'save', name:'$stem.pdf', mime:'application/pdf', size:bytes.length
                            });
                            if (!id) return 'cancelled';
                            if ('$mode' !== 'incomplete') {
                                const key = id + ':0';
                                const header = new TextEncoder().encode(key + '\n');
                                const response = new Promise(resolve =>
                                    EvbDocumentOutput.addEventListener('message', e => resolve(e.data), { once:true }));
                                EvbDocumentOutput.postMessage(new Uint8Array([...header, ...bytes]).buffer);
                                if (await response !== key) return 'bad-ack';
                            }
                            const {ok,file} = await shell.finishDocument({id, abort:false, returnFile:'$mode' !== 'ordinary'});
                            if (!file) return 'no-file:' + ok;
                            const url = '/_evb/saf/' + file.id;
                            const range = await fetch(url, {headers:{Range:'bytes=0-1'}});
                            const saved = new Uint8Array(await (await fetch(url)).arrayBuffer());
                            const replay = await fetch(url);
                            return [ok, file.name, file.persisted, file.size === bytes.length,
                                btoa(String.fromCharCode(...saved)) === '$data', range.status, replay.status].join(':');
                        })().then(value => window.evbCopy = value, error => window.evbCopy = error.message);
                    """.trimIndent(), null)
                }
                if (mode == "cancel") {
                    await("DocumentsUI") {
                        instrumentation.uiAutomation.rootInActiveWindow?.packageName?.toString()?.endsWith(".documentsui") == true
                    }
                    instrumentation.uiAutomation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_BACK)
                } else {
                    await("DocumentsUI Save") { select("Save") }
                }
                await("DocumentsUI closed: $mode") {
                    instrumentation.uiAutomation.rootInActiveWindow?.packageName?.toString()?.endsWith(".documentsui") != true
                }
                val result = ArrayBlockingQueue<String>(1)
                var response: String? = null
                await("copy result: $mode") {
                    scenario.onActivity { it.bridge.webView.evaluateJavascript("window.evbCopy") { value -> result.offer(value) } }
                    response = result.poll(5, TimeUnit.SECONDS)
                    response != null && response != "null"
                }
                assertEquals("\"$expected\"", response)
                assertEquals(before, inventory())
            }
            save("cancel", "cancelled")
            save("ordinary", "no-file:true")
            save("receipt", "true:$stem (1).pdf:false:true:true:416:404")
            save("incomplete", "Document verification failed; the exported copy may be incomplete")
        }
    }

    @Test fun snapshotAndRejectedSelectionDoNotRetainProviderAccess() {
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            await("workspace") {
                var healthy = false
                scenario.onActivity { healthy = it.healthy }
                healthy
            }
            for (extension in listOf("pdf", "txt")) {
                val name = "evb-" + UUID.randomUUID().toString().take(6) + "." + extension
                val uri = requireNotNull(resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, name)
                    put(MediaStore.MediaColumns.MIME_TYPE, if (extension == "pdf") "application/pdf" else "text/plain")
                }))
                try {
                    requireNotNull(resolver.openOutputStream(uri)).use { stream ->
                        stream.write(if (extension == "pdf") pdfBytes() else "unsupported".toByteArray())
                    }
                    val before = inventory()
                    val result = ArrayBlockingQueue<String>(1)
                    scenario.onActivity {
                        it.bridge.webView.evaluateJavascript("""
                            window.evbPick = null;
                            window.Capacitor.Plugins.EvbShell.pickDocuments({multiple:false, accept:".pdf"})
                              .then(async ({files:[file]}) => {
                                // Unsupported names are rejected by the workspace without fetching.
                                const body = file.name.endsWith('.pdf')
                                  ? (await (await fetch('/_evb/saf/' + file.id)).text()).slice(0, 5) : 'rejected';
                                window.evbPick = [file.name, file.persisted, body].join(':');
                              }).catch(error => window.evbPick = String(error));
                        """.trimIndent(), null)
                    }
                    await("DocumentsUI $name") { select(name) }
                    var response: String? = null
                    await("snapshot result") {
                        scenario.onActivity { it.bridge.webView.evaluateJavascript("window.evbPick") { value -> result.offer(value) } }
                        response = result.poll(5, TimeUnit.SECONDS)
                        response != null && response != "null"
                    }
                    assertEquals(before, inventory())
                    val expected = if (extension == "pdf") "%PDF-" else "rejected"
                    assertEquals("\"$name:false:$expected\"", response)
                } finally {
                    resolver.delete(uri, null, null)
                }
            }
        }
    }
}
