package com.evbviewer.app.documents

import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.print.PrintManager
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.core.content.FileProvider
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.evbviewer.app.engine.jobDirectory
import com.evbviewer.app.engine.models
import com.evbviewer.app.engine.publish
import com.getcapacitor.JSObject
import org.json.JSONObject
import com.getcapacitor.PluginCall
import java.io.File
import java.io.FileOutputStream
import java.io.OutputStream
import java.util.UUID
import java.util.concurrent.ExecutorService

// Cache filename components are limited to 255 UTF-8 bytes, not 255 characters.
// Keep the extension and skip a partial leading code point when shortening a title.
internal fun cacheFileName(name: String): String {
    val bytes = name.encodeToByteArray()
    if (bytes.size <= 255) return name
    var start = bytes.size - 255
    while ((bytes[start].toInt() and 0xc0) == 0x80) start++
    return bytes.decodeToString(start)
}

internal data class OutputSpec(val name: String, val mime: String, val purpose: String, val size: Long) {
    companion object {
        fun from(call: PluginCall): OutputSpec {
            val purpose = requireNotNull(call.getString("purpose"))
            require(purpose in setOf("print", "share", "save", "engine", "ocr-model"))
            val mime = requireNotNull(call.getString("mime"))
            require(mime.length in 1..256 && mime.contains('/'))
            val size = call.data.getLong("size")
            require(size >= 0)
            return OutputSpec(safeName(requireNotNull(call.getString("name"))), mime, purpose, size)
        }
    }
}

internal class DocumentOutputs(
    private val activity: ComponentActivity,
    private val webView: WebView,
    private val worker: ExecutorService,
    private val sources: DocumentSources,
) {
    private class Transfer(
        val spec: OutputSpec,
        val uri: Uri?,
        val file: File?,
        val output: OutputStream,
    ) {
        val writer = DocumentWriter(output, spec.size)
        fun abort() {
            runCatching { output.close() }
            file?.delete()
            file?.parentFile?.delete()
        }
    }

    private val snapshots = mutableMapOf<String, File>()
    private val transfers = mutableMapOf<String, Transfer>()
    private val supported = WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER) &&
        WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER)

    init {
        worker.execute {
            val roots = listOf("document-shares", "document-print", "engine-inputs").map { File(activity.cacheDir, it) }
            for (root in roots + File(activity.filesDir, "engine/staging")) {
                root.listFiles()?.filter { it.lastModified() < System.currentTimeMillis() - 86400000L }
                    ?.forEach { it.deleteRecursively() }
            }
        }
        if (supported) {
            WebViewCompat.addWebMessageListener(webView, "EvbDocumentOutput", setOf("https://localhost")) { _, message, _, main, reply ->
                if (!main || message.type != WebMessageCompat.TYPE_ARRAY_BUFFER) return@addWebMessageListener
                val frame = message.arrayBuffer ?: return@addWebMessageListener
                val separator = frame.indexOf(10.toByte())
                if (separator !in 1..64) return@addWebMessageListener
                val key = String(frame, 0, separator, Charsets.US_ASCII)
                val id = key.substringBefore(':')
                worker.execute {
                    val result = try {
                        val transfer = requireNotNull(transfers[id])
                        transfer.writer.append(key.substringAfter(':').toInt(), frame, separator + 1)
                        key
                    } catch (_: Exception) {
                        transfers.remove(id)?.abort()
                        "error:$key"
                    }
                    webView.post { reply.postMessage(result) }
                }
            }
        }
    }

    fun begin(call: PluginCall, spec: OutputSpec, uri: Uri?) {
        worker.execute {
            try {
                check(supported && transfers.size < 4)
                val id = UUID.randomUUID().toString()
                val file = if (spec.purpose == "engine" || spec.purpose == "ocr-model") {
                    File(activity.cacheDir, "engine-inputs/$id").also { check(it.mkdirs()) }.resolve("input")
                } else if (uri == null) {
                    val dir = if (spec.purpose == "share") "document-shares" else "document-print"
                    File(activity.cacheDir, "$dir/$id").also { check(it.mkdirs()) }.resolve(cacheFileName(spec.name))
                } else null
                val output = if (uri == null) requireNotNull(file).outputStream() else {
                    // CREATE_DOCUMENT only. Never request "w", "wt" or "rwt": providers can
                    // truncate on open. Decline a non-empty or unverifiable destination.
                    val fd = requireNotNull(activity.contentResolver.openFileDescriptor(uri, "rw"))
                    if (fd.statSize != 0L) {
                        fd.close()
                        error("Expected a new empty document")
                    }
                    ParcelFileDescriptor.AutoCloseOutputStream(fd)
                }
                transfers[id] = Transfer(spec, uri, file, output)
                call.resolve(JSObject().apply { put("id", id) })
            } catch (_: Exception) {
                call.reject("Choose a new, empty destination that supports verified copies")
            }
        }
    }

    fun finish(call: PluginCall) {
        worker.execute {
            val transfer = transfers.remove(call.getString("id").orEmpty())
            if (call.getBoolean("abort") == true) {
                transfer?.abort()
                snapshots.remove(call.getString("id"))?.parentFile?.deleteRecursively()
                call.resolve(JSObject().apply { put("ok", true) })
                return@execute
            }
            try {
                requireNotNull(transfer)
                if (transfer.spec.purpose == "engine") (transfer.output as FileOutputStream).fd.sync()
                transfer.output.close()
                val input = transfer.uri?.let { activity.contentResolver.openInputStream(it) } ?: transfer.file?.inputStream()
                requireNotNull(input).use(transfer.writer::verify)
                val result = JSObject().apply { put("ok", true) }
                if (transfer.spec.purpose == "ocr-model") {
                    val file = requireNotNull(transfer.file)
                    file.inputStream().use { activity.models().install(transfer.spec.name, it) }
                    file.parentFile?.deleteRecursively()
                    call.resolve(result)
                    return@execute
                }
                if (transfer.spec.purpose == "engine") {
                    snapshots[requireNotNull(call.getString("id"))] = requireNotNull(transfer.file)
                    call.resolve(result)
                    return@execute
                }
                if (transfer.uri != null && transfer.spec.mime == "application/pdf" && call.getBoolean("returnFile") == true) {
                    // Only issue a receipt after byte-for-byte verification. Missing provider
                    // metadata must not turn a completed copy into a failed (and retried) save.
                    sources.receipt(transfer.uri, transfer.spec)?.let { result.put("file", it) }
                }
                activity.runOnUiThread {
                    try {
                        transfer.file?.let { present(it, transfer.spec) }
                        call.resolve(result)
                    } catch (_: Exception) {
                        transfer.abort()
                        call.reject("Cannot present the document")
                    }
                }
            } catch (_: Exception) {
                transfer?.abort()
                call.reject("Document verification failed; the exported copy may be incomplete")
            }
        }
    }

    fun stage(call: PluginCall, ready: (String, File) -> Unit) {
        worker.execute {
            val id = UUID.randomUUID().toString()
            val dir = File(activity.filesDir, "engine/staging").jobDirectory(id)
            try {
                check(dir.mkdirs())
                val ids = call.data.getJSONArray("inputs")
                require(ids.length() > 0)
                repeat(ids.length()) { index ->
                    val input = requireNotNull(snapshots.remove(ids.getString(index)))
                    try {
                        check(input.renameTo(dir.resolve("input-$index")))
                    } finally {
                        input.parentFile?.deleteRecursively()
                    }
                }
                // Never accept a path, scratch location or extra request field from JS.
                val job = JSONObject().put("kind", call.data.getString("kind"))
                    .put("options", call.data.get("options")).put("count", ids.length())
                dir.resolve("job.json").publish { it.write(job.toString().toByteArray()) }
                activity.runOnUiThread { ready(id, dir) }
            } catch (_: Exception) {
                dir.deleteRecursively()
                call.reject("Cannot stage document inputs")
            }
        }
    }

    private fun present(file: File, spec: OutputSpec) {
        if (spec.purpose == "print") {
            activity.getSystemService(PrintManager::class.java).print(spec.name, PdfPrintAdapter(file), null)
        } else {
            val uri = FileProvider.getUriForFile(activity, activity.packageName + ".documents", file)
            val send = Intent(Intent.ACTION_SEND).apply {
                type = spec.mime
                clipData = ClipData.newUri(activity.contentResolver, spec.name, uri)
                putExtra(Intent.EXTRA_STREAM, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            // We accept external shares but never reimport our own FileProvider URIs.
            val chooser = Intent.createChooser(send, null).apply {
                putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, arrayOf(activity.componentName))
            }
            activity.startActivity(chooser)
        }
    }

    fun close() {
        if (supported) WebViewCompat.removeWebMessageListener(webView, "EvbDocumentOutput")
        worker.execute {
            transfers.values.forEach { it.abort() }
            transfers.clear()
            snapshots.values.forEach { it.parentFile?.deleteRecursively() }
            snapshots.clear()
        }
    }
}
