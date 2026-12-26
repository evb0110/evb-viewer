package com.evbviewer.app.documents

import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_HANDOFF_FILES = 128
internal const val MAX_HANDOFF_QUEUE = 16
private val SAFE_CAPTURE_NAME = Regex("^photo-[0-9a-f-]{1,36}[.]jpg$")

internal fun isSafeCaptureName(name: String?): Boolean =
    name != null && SAFE_CAPTURE_NAME.matches(name)

internal data class PendingHandoff(
    val kind: String,
    val name: String = "",
    val captureName: String? = null,
)

internal data class QueuedIntent(
    val uris: List<String>,
    val mime: String? = null,
)

internal data class QueuedNotice(
    val kind: String,
    val name: String? = null,
)

internal sealed class HandoffResolution {
    data object Ignore : HandoffResolution()
    data class LiveResult(
        val uris: List<String>,
        val deleteCaptureName: String? = null,
    ) : HandoffResolution()
    data class Recovered(
        val wake: Boolean,
        val deleteCaptureName: String? = null,
    ) : HandoffResolution()
}

// Single owner of document handoff state that must survive WebView renderer kills
// and Activity recreation (pending picker/camera, queued incoming shares, notices).
internal class DocumentHandoffState {
    var pending: PendingHandoff? = null
        private set
    private val intents = ArrayDeque<QueuedIntent>()
    private val notices = ArrayDeque<QueuedNotice>()

    val hasPendingWork: Boolean get() = intents.isNotEmpty() || notices.isNotEmpty()

    fun start(kind: String, name: String = "", captureName: String? = null) {
        require(captureName == null || isSafeCaptureName(captureName))
        pending = PendingHandoff(kind, name, captureName)
    }

    fun clearPending(): PendingHandoff? = pending.also { pending = null }

    fun enqueueIntent(uris: List<String>, mime: String?): Boolean {
        if (uris.size !in 1..MAX_HANDOFF_FILES || intents.size >= MAX_HANDOFF_QUEUE) return false
        intents.addLast(QueuedIntent(uris, mime))
        return true
    }

    fun takeIntent(): QueuedIntent? = intents.removeFirstOrNull()

    fun enqueueNotice(notice: QueuedNotice): Boolean {
        if (notices.size >= MAX_HANDOFF_QUEUE) return false
        notices.addLast(notice)
        return true
    }

    fun takeNotice(): QueuedNotice? = notices.removeFirstOrNull()

    fun clearAll() {
        pending = null
        intents.clear()
        notices.clear()
    }

    fun resolveResult(
        hasLiveCallback: Boolean,
        resultOk: Boolean,
        hasData: Boolean,
        resultUris: List<String>,
        singleDataUri: String?,
        captureReady: (String) -> Boolean = { false },
        captureUriFor: (String) -> String? = { null },
        displayNameFor: (String) -> String? = { null },
    ): HandoffResolution {
        val current = pending
        pending = null
        val captureName = current?.captureName?.takeIf(::isSafeCaptureName)

        if (current?.kind == "camera" && captureName != null) {
            // A camera can echo EXTRA_OUTPUT in data or ClipData, or return no Intent.
            // Only a different URI is a gallery selection. Never dispose of a written
            // capture on queue overflow, cancellation or a failed handoff.
            val ready = captureReady(captureName)
            val output = captureUriFor(captureName)
            val unused = captureName.takeUnless { ready }
            val capture = output?.takeIf { resultOk && ready && (resultUris.isEmpty() || it in resultUris) }
            if (hasLiveCallback) {
                val chosen = when {
                    capture != null -> listOf(capture)
                    resultOk && resultUris.size <= MAX_HANDOFF_FILES -> resultUris.filter { it != output }
                    else -> emptyList()
                }
                return HandoffResolution.LiveResult(chosen, unused)
            }
            val wake = when {
                !resultOk -> false
                capture != null && enqueueIntent(listOf(capture), "image/jpeg") -> true
                else -> enqueueNotice(QueuedNotice("pick-interrupted"))
            }
            return HandoffResolution.Recovered(wake, unused)
        }
        if (hasLiveCallback) return HandoffResolution.LiveResult(if (resultOk) resultUris else emptyList())
        if (current == null || !resultOk) return HandoffResolution.Ignore
        return when (current.kind) {
            // Documents chosen to open arrive once, like a share.
            "open" -> when {
                resultUris.size in 1..MAX_HANDOFF_FILES -> {
                    HandoffResolution.Recovered(wake = enqueueIntent(resultUris, mime = null))
                }
                resultUris.size > MAX_HANDOFF_FILES -> {
                    HandoffResolution.Recovered(wake = enqueueNotice(QueuedNotice("pick-interrupted")))
                }
                else -> HandoffResolution.Ignore
            }
            // The destination exists and is still empty. Never write to, replace or remove it:
            // only say which file it is so the reader can save again.
            "save" -> if (singleDataUri != null) {
                val name = displayNameFor(singleDataUri) ?: current.name
                HandoffResolution.Recovered(wake = enqueueNotice(QueuedNotice("save-interrupted", name)))
            } else {
                HandoffResolution.Ignore
            }
            else -> if (hasData || resultUris.isNotEmpty()) {
                HandoffResolution.Recovered(wake = enqueueNotice(QueuedNotice("pick-interrupted")))
            } else {
                HandoffResolution.Ignore
            }
        }
    }

    fun save(): JSONObject = JSONObject().apply {
        pending?.let { p ->
            put("pending", JSONObject().apply {
                put("kind", p.kind)
                put("name", p.name)
                p.captureName?.let { put("captureName", it) }
            })
        }
        if (intents.isNotEmpty()) {
            put("intents", JSONArray().apply {
                for (item in intents) {
                    put(JSONObject().apply {
                        put("uris", JSONArray(item.uris))
                        item.mime?.let { put("mime", it) }
                    })
                }
            })
        }
        if (notices.isNotEmpty()) {
            put("notices", JSONArray().apply {
                for (item in notices) {
                    put(JSONObject().apply {
                        put("kind", item.kind)
                        item.name?.let { put("name", it) }
                    })
                }
            })
        }
    }

    fun restore(raw: String?) {
        if (raw.isNullOrBlank()) return
        val root = runCatching { JSONObject(raw) }.getOrNull() ?: return
        root.optJSONObject("pending")?.let { p ->
            val kind = p.optString("kind", "")
            if (kind.isNotEmpty()) {
                val captureName = p.optString("captureName", "").takeIf(::isSafeCaptureName)
                pending = PendingHandoff(kind, p.optString("name", ""), captureName)
            }
        }
        root.optJSONArray("intents")?.let { array ->
            for (i in 0 until minOf(array.length(), MAX_HANDOFF_QUEUE)) {
                val item = array.optJSONObject(i) ?: continue
                val uriArray = item.optJSONArray("uris") ?: continue
                val uris = buildList {
                    for (j in 0 until minOf(uriArray.length(), MAX_HANDOFF_FILES + 1)) {
                        val value = uriArray.optString(j, "")
                        if (value.startsWith("content://")) add(value)
                    }
                }
                val mime = item.optString("mime", "").takeIf { it.isNotEmpty() }
                enqueueIntent(uris, mime)
            }
        }
        root.optJSONArray("notices")?.let { array ->
            for (i in 0 until minOf(array.length(), MAX_HANDOFF_QUEUE)) {
                val item = array.optJSONObject(i) ?: continue
                val kind = item.optString("kind", "")
                if (kind.isEmpty()) continue
                val name = if (item.has("name") && !item.isNull("name")) item.optString("name", "") else null
                enqueueNotice(QueuedNotice(kind, name))
            }
        }
    }

    fun restoreLegacy(kind: String?, name: String?) {
        if (!kind.isNullOrEmpty()) {
            pending = PendingHandoff(kind, name.orEmpty(), null)
        }
    }
}
