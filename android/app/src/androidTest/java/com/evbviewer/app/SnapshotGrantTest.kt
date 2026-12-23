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

    @Test fun directDownloadsSaveUpdatesInPlaceAndDetectsConflicts() {
        assumeTrue(Build.HARDWARE in setOf("ranchu", "goldfish"))
        val name = "evb-direct-" + UUID.randomUUID().toString().take(6) + ".pdf"
        val v1 = Base64.encodeToString(pdfBytes(), Base64.NO_WRAP)
        val v2Bytes = pdfBytes() + "\n%evb-edit\n".toByteArray()
        val v2 = Base64.encodeToString(v2Bytes, Base64.NO_WRAP)
        val v3Bytes = pdfBytes()
        val v3 = Base64.encodeToString(v3Bytes, Base64.NO_WRAP)
        val createdUris = mutableListOf<android.net.Uri>()
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                await("workspace") {
                    var healthy = false
                    scenario.onActivity { healthy = it.healthy }
                    healthy
                }
                scenario.onActivity {
                    it.bridge.webView.evaluateJavascript("""
                        window.evbDirect = null;
                        (async () => {
                            const shell = window.Capacitor.Plugins.EvbShell;
                            async function write(base64, opts = {}) {
                                const bytes = Uint8Array.from(atob(base64), c => c.charCodeAt(0));
                                const begun = await shell.beginDocument({
                                    purpose: 'save-downloads',
                                    name: '$name',
                                    mime: 'application/pdf',
                                    size: bytes.length,
                                    ...opts,
                                });
                                if (begun.conflict) return { conflict: true };
                                const key = begun.id + ':0';
                                const header = new TextEncoder().encode(key + '\n');
                                const ack = new Promise(resolve =>
                                    EvbDocumentOutput.addEventListener('message', e => resolve(e.data), { once: true }));
                                EvbDocumentOutput.postMessage(new Uint8Array([...header, ...bytes]).buffer);
                                if (await ack !== key) return { error: 'bad-ack' };
                                return shell.finishDocument({ id: begun.id, abort: false });
                            }
                            const first = await write('$v1');
                            const stat1 = await shell.statDocument({ uri: first.savedUri });
                            // Aborted midstream repeat Save must leave the old PDF completely intact.
                            const partialBytes = Uint8Array.from(atob('$v2'), c => c.charCodeAt(0));
                            const aborted = await shell.beginDocument({
                                purpose: 'save-downloads',
                                name: 'document.pdf',
                                mime: 'application/pdf',
                                size: partialBytes.length,
                                targetUri: first.savedUri,
                                expectedWitness: stat1.witness,
                            });
                            const half = partialBytes.subarray(0, Math.floor(partialBytes.length / 2));
                            const halfKey = aborted.id + ':0';
                            const halfHeader = new TextEncoder().encode(halfKey + '\n');
                            const halfAck = new Promise(resolve =>
                                EvbDocumentOutput.addEventListener('message', e => resolve(e.data), { once: true }));
                            EvbDocumentOutput.postMessage(new Uint8Array([...halfHeader, ...half]).buffer);
                            if (await halfAck !== halfKey) return JSON.stringify({ error: 'half-ack' });
                            const pendingStatWhileWriting = await shell.statDocument({ uri: aborted.uri });
                            await shell.finishDocument({ id: aborted.id, abort: true });
                            const statAfterAbort = await shell.statDocument({ uri: first.savedUri });

                            const second = await write('$v2', { targetUri: first.savedUri, expectedWitness: stat1.witness });
                            const oldGone2 = !(await shell.statDocument({ uri: first.savedUri })).exists;
                            const stat2 = await shell.statDocument({ uri: second.savedUri });
                            const third = await write('$v3', { targetUri: second.savedUri, expectedWitness: stat2.witness });
                            const oldGone3 = !(await shell.statDocument({ uri: second.savedUri })).exists;
                            const stat3 = await shell.statDocument({ uri: third.savedUri });
                            const conflict = await write('$v1', { targetUri: third.savedUri, expectedWitness: stat2.witness });
                            return JSON.stringify({
                                uris: [first.savedUri, second.savedUri, third.savedUri],
                                replacedUri2: second.savedUri !== first.savedUri && oldGone2,
                                replacedUri3: third.savedUri !== second.savedUri && oldGone3,
                                pendingHidden: pendingStatWhileWriting.exists === false,
                                intactAfterAbort: statAfterAbort.exists === true && statAfterAbort.witness === stat1.witness,
                                name1: first.savedName,
                                name2: second.savedName,
                                name3: third.savedName,
                                witnessChanged: stat1.witness !== stat2.witness && stat2.witness !== stat3.witness,
                                restoredToV1Witness: stat3.witness === stat1.witness,
                                conflict: conflict.conflict === true,
                            });
                        })().then(v => window.evbDirect = v, e => window.evbDirect = 'ERR:' + e.message);
                    """.trimIndent(), null)
                }
                val result = ArrayBlockingQueue<String>(1)
                var raw: String? = null
                await("direct downloads result") {
                    scenario.onActivity { it.bridge.webView.evaluateJavascript("window.evbDirect") { value -> result.offer(value) } }
                    raw = result.poll(5, TimeUnit.SECONDS)
                    raw != null && raw != "null"
                }
                val parsed = org.json.JSONObject(org.json.JSONTokener(raw).nextValue().toString())
                val uris = parsed.getJSONArray("uris")
                for (index in 0 until uris.length()) {
                    createdUris.add(android.net.Uri.parse(uris.getString(index)))
                }
                assertEquals(true, parsed.getBoolean("pendingHidden"))
                assertEquals(true, parsed.getBoolean("intactAfterAbort"))
                assertEquals(true, parsed.getBoolean("replacedUri2"))
                assertEquals(true, parsed.getBoolean("replacedUri3"))
                assertEquals(name, parsed.getString("name1"))
                assertEquals(name, parsed.getString("name2"))
                assertEquals(name, parsed.getString("name3"))
                assertEquals(true, parsed.getBoolean("witnessChanged"))
                assertEquals(true, parsed.getBoolean("restoredToV1Witness"))
                assertEquals(true, parsed.getBoolean("conflict"))
            }
        } finally {
            createdUris.forEach { runCatching { resolver.delete(it, null, null) } }
        }
    }
}
