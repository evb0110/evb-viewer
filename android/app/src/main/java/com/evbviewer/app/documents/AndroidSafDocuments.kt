package com.evbviewer.app.documents

import android.app.Activity
import android.content.ContentResolver
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.provider.OpenableColumns
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.os.bundleOf
import com.getcapacitor.JSObject
import com.getcapacitor.PluginCall
import org.json.JSONArray
import java.util.concurrent.Executors

private const val READ = Intent.FLAG_GRANT_READ_URI_PERMISSION
private const val MAX_FILES = 128
private const val PENDING_STATE = "evb.documents.pending"

private fun Intent.uris(): List<Uri> = buildList {
    data?.let(::add)
    clipData?.let { clip ->
        for (index in 0 until minOf(clip.itemCount, MAX_FILES + 1)) clip.getItemAt(index).uri?.let(::add)
    }
}.distinct().filter { it.scheme == ContentResolver.SCHEME_CONTENT }

class AndroidSafDocuments(private val activity: ComponentActivity, private val webView: WebView) {
    private data class Incoming(val uris: List<Uri>, val mime: String?)

    private val sources = DocumentSources(activity.applicationContext)
    private val worker = Executors.newSingleThreadExecutor()
    private val intents = ArrayDeque<Incoming>()
    private val notices = ArrayDeque<JSObject>()
    private var awaiting: ((Intent?) -> Unit)? = null

    // What the open picker was for. Android may reclaim EVB while a picker is in front and
    // deliver its result to a new process whose page never asked: the saved kind says
    // how to finish without the lost callback.
    private data class Pending(val kind: String, val name: String)
    private var pending: Pending? = activity.savedStateRegistry.consumeRestoredStateForKey(PENDING_STATE)?.let { state ->
        state.getString("kind")?.let { Pending(it, state.getString("name").orEmpty()) }
    }

    init {
        activity.savedStateRegistry.unregisterSavedStateProvider(PENDING_STATE)
        activity.savedStateRegistry.registerSavedStateProvider(PENDING_STATE) {
            pending?.let { bundleOf("kind" to it.kind, "name" to it.name) } ?: Bundle()
        }
    }

    private val picker = activity.activityResultRegistry.register(
        "evb.documents",
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val callback = awaiting
        val interrupted = pending
        awaiting = null
        pending = null
        val data = result.data.takeIf { result.resultCode == Activity.RESULT_OK }
        when {
            callback != null -> callback(data)
            // A cancelled picker stays silent, as it does without the interruption.
            interrupted != null && data != null -> resumeInterrupted(interrupted, data)
        }
    }

    private val outputs = DocumentOutputs(activity, webView, worker, sources)

    private fun launch(intent: Intent, kind: String, name: String, receive: (Intent?) -> Unit) {
        check(awaiting == null)
        awaiting = receive
        pending = Pending(kind, name)
        try {
            picker.launch(intent)
        } catch (error: Exception) {
            awaiting = null
            pending = null
            throw error
        }
    }

    private fun resumeInterrupted(interrupted: Pending, data: Intent) {
        when (interrupted.kind) {
            // Documents chosen to open arrive once, like a share.
            "open" -> data.uris().takeIf { it.size in 1..MAX_FILES }?.let {
                intents.addLast(Incoming(it, null))
                wakeIfPending()
            }
            // The destination exists and is still empty. Never write to, replace or remove it:
            // only say which file it is so the reader can save again.
            "save" -> data.data?.takeIf { it.scheme == ContentResolver.SCHEME_CONTENT }?.let { uri ->
                notice(JSObject().apply {
                    put("kind", "save-interrupted")
                    put("name", displayName(uri) ?: interrupted.name)
                })
            }
            else -> notice(JSObject().apply { put("kind", "pick-interrupted") })
        }
    }

    private fun displayName(uri: Uri): String? = runCatching {
        activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
            if (cursor.moveToFirst() && !cursor.isNull(0)) safeName(cursor.getString(0)) else null
        }
    }.getOrNull()

    private fun notice(notice: JSObject) {
        if (notices.size >= 16) return
        notices.addLast(notice)
        wakeIfPending()
    }

    fun takeNotice(call: PluginCall) {
        call.resolve(JSObject().apply { notices.removeFirstOrNull()?.let { put("notice", it) } })
    }

    private fun open(multiple: Boolean, accept: String) = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
        addCategory(Intent.CATEGORY_OPENABLE)
        type = when {
            accept == "application/pdf" -> accept
            accept.contains("image/") && !accept.contains("pdf", true) && !accept.contains("djv", true) -> "image/*"
            else -> "*/*"
        }
        putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple)
        // OPFS owns the durable snapshot. Never retain access to the original,
        // even when DocumentsUI offers a persistable grant in the result.
        addFlags(READ)
    }

    // HTML inputs only. A WebView file picker may not turn a read grant
    // into a writable FSA handle until the in-place publication gate passes.
    fun showFileChooser(callback: ValueCallback<Array<Uri>>, params: WebChromeClient.FileChooserParams): Boolean {
        if (params.mode == WebChromeClient.FileChooserParams.MODE_SAVE) {
            callback.onReceiveValue(null)
            return true
        }
        try {
            launch(open(params.mode == WebChromeClient.FileChooserParams.MODE_OPEN_MULTIPLE, params.acceptTypes.joinToString()), "pick", "") {
                callback.onReceiveValue(it?.uris()?.takeIf { list -> list.size in 1..MAX_FILES }?.toTypedArray())
            }
        } catch (_: Exception) {
            callback.onReceiveValue(null)
        }
        return true
    }

    fun pick(call: PluginCall) {
        val multiple = call.getBoolean("multiple") == true
        val kind = if (call.getString("purpose") == "open") "open" else "pick"
        try {
            launch(open(multiple, call.getString("accept").orEmpty()), kind, "") { result ->
                deliver(call, result?.uris().orEmpty(), "saf")
            }
        } catch (_: Exception) {
            call.reject("Document picker unavailable")
        }
    }

    private fun deliver(call: PluginCall, uris: List<Uri>, route: String, intentMime: String? = null) {
        worker.execute {
            try {
                require(uris.size <= MAX_FILES)
                val files = JSONArray()
                for (uri in uris) {
                    files.put(sources.register(uri, route, intentMime = intentMime))
                }
                call.resolve(JSObject().apply { put("files", files) })
            } catch (_: Exception) {
                call.reject("Cannot read selected documents")
                // The rejected batch may be the first of several queued before JS subscribed.
                if (route == "intent") activity.runOnUiThread(::wakeIfPending)
            }
        }
    }

    @Suppress("DEPRECATION")
    fun acceptIntent(intent: Intent) {
        val uris = runCatching {
            when (intent.action) {
                Intent.ACTION_VIEW -> listOfNotNull(intent.data)
                Intent.ACTION_SEND -> listOfNotNull(intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)).ifEmpty { intent.uris() }
                Intent.ACTION_SEND_MULTIPLE -> intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty().ifEmpty { intent.uris() }
                else -> emptyList()
            }.distinct().filter { it.scheme == ContentResolver.SCHEME_CONTENT && it.authority != activity.packageName + ".documents" }
        }.getOrNull() ?: return
        if (uris.size !in 1..MAX_FILES || intents.size >= 16) return
        intents.addLast(Incoming(uris, intent.type))
        wakeIfPending()
    }

    private fun wakeIfPending() {
        // A cold launch may precede JS. The menu subscriber also drains once at startup.
        if (intents.isNotEmpty() || notices.isNotEmpty()) {
            webView.evaluateJavascript("window.dispatchEvent(new Event('evb-document-intent'))", null)
        }
    }

    fun takeIntent(call: PluginCall) {
        val next = intents.removeFirstOrNull()
        deliver(call, next?.uris.orEmpty(), "intent", next?.mime)
    }

    fun begin(call: PluginCall) {
        try {
            val spec = OutputSpec.from(call)
            if (spec.purpose != "save") {
                outputs.begin(call, spec, null)
                return
            }
            val create = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = spec.mime
                putExtra(Intent.EXTRA_TITLE, spec.name)
                addFlags(READ or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
            }
            launch(create, "save", spec.name) { result ->
                val uri = result?.data
                if (uri == null) {
                    call.resolve(JSObject().apply { put("id", "") })
                } else if (uri.scheme != ContentResolver.SCHEME_CONTENT) {
                    call.reject("Invalid document destination")
                } else {
                    outputs.begin(call, spec, uri)
                }
            }
        } catch (_: Exception) {
            call.reject("Cannot create a document copy")
        }
    }

    internal fun stage(call: PluginCall, ready: (String, java.io.File) -> Unit) = outputs.stage(call, ready)
    fun finish(call: PluginCall) = outputs.finish(call)
    fun stat(call: PluginCall) = outputs.stat(call)
    fun intercept(request: WebResourceRequest): WebResourceResponse? = sources.intercept(request)

    fun close() {
        awaiting?.invoke(null)
        awaiting = null
        activity.savedStateRegistry.unregisterSavedStateProvider(PENDING_STATE)
        picker.unregister()
        outputs.close()
        sources.clear()
        intents.clear()
        notices.clear()
        worker.shutdown()
    }
}
