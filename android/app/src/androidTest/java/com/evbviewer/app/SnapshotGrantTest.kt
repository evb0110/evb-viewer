package com.evbviewer.app

import android.content.ContentValues
import android.graphics.pdf.PdfDocument
import android.os.SystemClock
import android.provider.MediaStore
import android.view.accessibility.AccessibilityNodeInfo
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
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
        var item = root.findAccessibilityNodeInfosByText(name).firstOrNull { it.text?.toString() == name }
        while (item != null) {
            if (item.isClickable) return item.performAction(AccessibilityNodeInfo.ACTION_CLICK)
            item = item.parent
        }
        return false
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
                        if (extension == "pdf") {
                            val pdf = PdfDocument()
                            try {
                                pdf.finishPage(pdf.startPage(PdfDocument.PageInfo.Builder(100, 100, 1).create()))
                                pdf.writeTo(stream)
                            } finally {
                                pdf.close()
                            }
                        } else {
                            stream.write("unsupported".toByteArray())
                        }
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
