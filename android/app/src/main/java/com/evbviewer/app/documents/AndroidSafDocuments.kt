package com.evbviewer.app.documents

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ContentResolver
import android.content.Intent
import android.content.pm.PackageManager
import android.media.ThumbnailUtils
import android.net.Uri
import android.os.Bundle
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.text.format.DateUtils
import android.util.Size
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.widget.ImageView
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.os.bundleOf
import com.evbviewer.app.R
import com.getcapacitor.JSObject
import com.getcapacitor.PluginCall
import org.json.JSONArray
import java.io.File
import java.nio.file.Files
import java.util.UUID
import java.util.concurrent.Executors

private const val READ = Intent.FLAG_GRANT_READ_URI_PERMISSION
private const val PENDING_STATE = "evb.documents.pending"
private const val CAMERA_CAPTURE_DIR = "camera-captures"

internal fun Intent.uris(): List<Uri> = buildList {
    data?.let(::add)
    clipData?.let { clip ->
        for (index in 0 until minOf(clip.itemCount, MAX_HANDOFF_FILES + 1)) clip.getItemAt(index).uri?.let(::add)
    }
}.distinct().filter { it.scheme == ContentResolver.SCHEME_CONTENT }

class AndroidSafDocuments(private val activity: ComponentActivity, private val webView: WebView) {
    private val sources = DocumentSources(activity.applicationContext)
    private val worker = Executors.newSingleThreadExecutor()
    private val handoff = DocumentHandoffState()
    private var awaiting: ((Intent?, List<Uri>) -> Unit)? = null

    init {
        activity.savedStateRegistry.consumeRestoredStateForKey(PENDING_STATE)?.let { state ->
            val raw = state.getString("state")
            if (raw != null) {
                handoff.restore(raw)
            } else {
                handoff.restoreLegacy(state.getString("kind"), state.getString("name"))
            }
        }
        activity.savedStateRegistry.unregisterSavedStateProvider(PENDING_STATE)
        activity.savedStateRegistry.registerSavedStateProvider(PENDING_STATE) {
            val saved = handoff.save()
            if (saved.length() > 0) bundleOf("state" to saved.toString()) else Bundle()
        }
    }

    private fun cameraCaptureDir(): File = File(activity.filesDir, CAMERA_CAPTURE_DIR)

    private fun cameraCaptureFile(name: String): File? =
        if (isSafeCaptureName(name)) File(cameraCaptureDir(), name) else null

    private fun cameraCaptureUri(file: File): Uri =
        FileProvider.getUriForFile(activity, activity.packageName + ".documents", file)

    private fun deleteEmptyCapture(name: String) {
        val file = cameraCaptureFile(name) ?: return
        // File.length() also returns zero on an I/O failure.
        if (runCatching { Files.size(file.toPath()) }.getOrNull() == 0L) file.delete()
    }

    private val picker = activity.activityResultRegistry.register(
        "evb.documents",
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val callback = awaiting
        awaiting = null
        val resultOk = result.resultCode == Activity.RESULT_OK
        val data = result.data.takeIf { resultOk }
        val resultUris = data?.uris().orEmpty().map(Uri::toString)
        val singleDataUri = data?.data?.takeIf { it.scheme == ContentResolver.SCHEME_CONTENT }?.toString()
        when (
            val resolution = handoff.resolveResult(
                hasLiveCallback = callback != null,
                resultOk = resultOk,
                hasData = data != null,
                resultUris = resultUris,
                singleDataUri = singleDataUri,
                captureReady = { name -> cameraCaptureFile(name)?.let { it.isFile && it.length() > 0L } == true },
                captureUriFor = { name -> cameraCaptureFile(name)?.let(::cameraCaptureUri)?.toString() },
                displayNameFor = { raw -> displayName(Uri.parse(raw)) },
            )
        ) {
            HandoffResolution.Ignore -> Unit
            is HandoffResolution.LiveResult -> {
                resolution.deleteCaptureName?.let(::deleteEmptyCapture)
                callback?.invoke(data, resolution.uris.map(Uri::parse))
            }
            is HandoffResolution.Recovered -> {
                resolution.deleteCaptureName?.let(::deleteEmptyCapture)
                if (resolution.wake) wakeIfPending()
            }
        }
    }

    private val outputs = DocumentOutputs(activity, webView, worker, sources)

    private fun launch(
        intent: Intent,
        kind: String,
        name: String,
        captureName: String? = null,
        receive: (Intent?, List<Uri>) -> Unit,
    ) {
        check(awaiting == null)
        awaiting = receive
        handoff.start(kind, name, captureName)
        try {
            picker.launch(intent)
        } catch (error: Exception) {
            awaiting = null
            handoff.clearPending()
            throw error
        }
    }

    private fun displayName(uri: Uri): String? = runCatching {
        activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
            if (cursor.moveToFirst() && !cursor.isNull(0)) safeName(cursor.getString(0)) else null
        }
    }.getOrNull()

    fun takeNotice(call: PluginCall) {
        val next = handoff.takeNotice()
        call.resolve(JSObject().apply {
            next?.let { notice ->
                put("notice", JSObject().apply {
                    put("kind", notice.kind)
                    notice.name?.let { put("name", it) }
                })
            }
        })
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
        if (params.mode == WebChromeClient.FileChooserParams.MODE_SAVE || awaiting != null) {
            callback.onReceiveValue(null)
            return true
        }
        val accept = params.acceptTypes.joinToString()
        val openIntent = open(params.mode == WebChromeClient.FileChooserParams.MODE_OPEN_MULTIPLE, accept)
        val wantsCamera = params.isCaptureEnabled && (accept.isEmpty() || accept.contains("image/", ignoreCase = true))
        // A chooser callback only lends a URI to WebView. The page may die before import
        // or keep it in the scan tray. Keep originals private and available until discarded.
        val photos = if (wantsCamera) cameraCaptureDir().listFiles().orEmpty()
            .filter { isSafeCaptureName(it.name) && it.isFile && it.length() > 0L }
            .sortedByDescending { it.lastModified() } else emptyList()
        if (photos.isEmpty()) return launchPhotoPicker(callback, openIntent, wantsCamera)
        val labels = photos.map {
            DateUtils.formatDateTime(activity, it.lastModified(), DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME) + " · " + it.name.takeLast(10)
        }
        fun cancel() = callback.onReceiveValue(null)
        try {
            AlertDialog.Builder(activity)
                .setTitle(R.string.saved_photos)
                .setItems((listOf(activity.getString(R.string.choose_photo)) + labels).toTypedArray()) { _, index ->
                    if (index == 0) {
                        launchPhotoPicker(callback, openIntent, wantsCamera)
                    } else {
                        val photo = photos[index - 1]
                        val preview = ImageView(activity).apply { adjustViewBounds = true }
                        worker.execute {
                            val image = runCatching { ThumbnailUtils.createImageThumbnail(photo, Size(512, 512), null) }.getOrNull()
                            activity.runOnUiThread { preview.setImageBitmap(image) }
                        }
                        AlertDialog.Builder(activity)
                            .setTitle(labels[index - 1])
                            .setView(preview)
                            .setMessage(R.string.keep_photo)
                            .setPositiveButton(R.string.use_photo) { _, _ -> callback.onReceiveValue(arrayOf(cameraCaptureUri(photo))) }
                            .setNegativeButton(R.string.delete_photo) { _, _ ->
                                photo.delete()
                                cancel()
                            }
                            .setNeutralButton(R.string.cancel) { _, _ -> cancel() }
                            .setOnCancelListener { cancel() }
                            .show()
                    }
                }
                .setOnCancelListener { cancel() }
                .show()
        } catch (_: Exception) {
            cancel()
        }
        return true
    }

    private fun launchPhotoPicker(callback: ValueCallback<Array<Uri>>, openIntent: Intent, wantsCamera: Boolean): Boolean {
        val hasCameraPermission = ContextCompat.checkSelfPermission(activity, Manifest.permission.CAMERA) ==
            PackageManager.PERMISSION_GRANTED
        if (wantsCamera && hasCameraPermission &&
            Intent(MediaStore.ACTION_IMAGE_CAPTURE).resolveActivity(activity.packageManager) != null
        ) {
            var captureFile: File? = null
            try {
                val dir = cameraCaptureDir().apply { mkdirs() }
                val file = File(dir, "photo-${UUID.randomUUID()}.jpg")
                captureFile = file
                val uri = cameraCaptureUri(file)
                val capture = Intent(MediaStore.ACTION_IMAGE_CAPTURE).apply {
                    putExtra(MediaStore.EXTRA_OUTPUT, uri)
                    clipData = ClipData.newRawUri("", uri)
                    addFlags(READ or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
                }
                val chooser = Intent.createChooser(openIntent, null).apply {
                    putExtra(Intent.EXTRA_INITIAL_INTENTS, arrayOf(capture))
                }
                launch(chooser, "camera", "", file.name) { _, uris ->
                    callback.onReceiveValue(uris.takeIf { it.size in 1..MAX_HANDOFF_FILES }?.toTypedArray())
                }
            } catch (_: Exception) {
                captureFile?.let { deleteEmptyCapture(it.name) }
                callback.onReceiveValue(null)
            }
            return true
        }
        try {
            launch(openIntent, "pick", "") { _, uris ->
                callback.onReceiveValue(uris.takeIf { it.size in 1..MAX_HANDOFF_FILES }?.toTypedArray())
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
            launch(open(multiple, call.getString("accept").orEmpty()), kind, "") { _, uris ->
                deliver(call, uris, "saf")
            }
        } catch (_: Exception) {
            call.reject("Document picker unavailable")
        }
    }

    private fun deliver(call: PluginCall, uris: List<Uri>, route: String, intentMime: String? = null) {
        worker.execute {
            val registeredIds = mutableListOf<String>()
            try {
                require(uris.size <= MAX_HANDOFF_FILES)
                val files = JSONArray()
                for (uri in uris) {
                    val registered = sources.register(uri, route, intentMime = intentMime)
                    registered.getString("id")?.let(registeredIds::add)
                    files.put(registered)
                }
                call.resolve(JSObject().apply { put("files", files) })
            } catch (_: Exception) {
                registeredIds.forEach { sources.remove(route, it) }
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
        if (handoff.enqueueIntent(uris.map(Uri::toString), intent.type)) {
            wakeIfPending()
        }
    }

    private fun wakeIfPending() {
        // A cold launch may precede JS. The menu subscriber also drains once at startup.
        if (handoff.hasPendingWork) {
            webView.evaluateJavascript("window.dispatchEvent(new Event('evb-document-intent'))", null)
        }
    }

    fun takeIntent(call: PluginCall) {
        val next = handoff.takeIntent()
        deliver(call, next?.uris.orEmpty().map(Uri::parse), "intent", next?.mime)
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
            launch(create, "save", spec.name) { result, _ ->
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

    internal fun stage(call: PluginCall, ready: (String, File) -> Unit) = outputs.stage(call, ready)
    fun finish(call: PluginCall) = outputs.finish(call)
    fun stat(call: PluginCall) = outputs.stat(call)
    fun intercept(request: WebResourceRequest): WebResourceResponse? = sources.intercept(request)

    fun close(preserveForRecreate: Boolean = false) {
        if (preserveForRecreate) {
            // MainActivity is recreating after a WebView renderer crash. Keep the saved-state
            // provider, launcher and queued handoffs intact so onSaveInstanceState() hands them
            // to the recreated Activity.
            awaiting = null
        } else {
            awaiting?.invoke(null, emptyList())
            awaiting = null
            activity.savedStateRegistry.unregisterSavedStateProvider(PENDING_STATE)
            picker.unregister()
            handoff.clearAll()
        }
        outputs.close()
        sources.clear()
        worker.shutdown()
    }
}
