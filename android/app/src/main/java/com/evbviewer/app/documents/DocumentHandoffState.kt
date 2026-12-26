package com.evbviewer.app.documents

import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_HANDOFF_FILES = 128
internal const val MAX_HANDOFF_QUEUE = 16
private val SAFE_CAPTURE_NAME = Regex("^[A-Za-z0-9._-]{1,128}$")

internal fun isSafeCaptureName(name: String?): Boolean =
    name != null && SAFE_CAPTURE_NAME.matches(name) && name != "." && name != ".."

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

        if (hasLiveCallback) {
            if (!resultOk) {
                return HandoffResolution.LiveResult(emptyList(), deleteCaptureName = captureName)
            }
            if (current?.kind == "camera") {
                if (resultUris.isNotEmpty()) {
                    val chosen = resultUris.takeIf { it.size in 1..MAX_HANDOFF_FILES }.orEmpty()
                    return HandoffResolution.LiveResult(chosen, deleteCaptureName = captureName)
                }
                val uri = captureName?.takeIf(captureReady)?.let(captureUriFor)
                return if (uri != null) {
                    HandoffResolution.LiveResult(listOf(uri), deleteCaptureName = null)
                } else {
                    HandoffResolution.LiveResult(emptyList(), deleteCaptureName = captureName)
                }
            }
            return HandoffResolution.LiveResult(resultUris, deleteCaptureName = null)
        }

        // Process death or WebView renderer kill while the system picker or camera was in front.
        if (current == null) return HandoffResolution.Ignore
        if (!resultOk) {
            // A cancelled picker or camera stays silent, as it does without the interruption.
            return if (captureName != null) {
                HandoffResolution.Recovered(wake = false, deleteCaptureName = captureName)
            } else {
                HandoffResolution.Ignore
            }
        }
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
            // A photo captured to our private EXTRA_OUTPUT file has no copy in the user's Gallery;
            // recover it into the incoming intent queue so EVB imports it into durable OPFS.
            "camera" -> if (resultUris.isEmpty()) {
                val uri = captureName?.takeIf(captureReady)?.let(captureUriFor)
                if (uri != null) {
                    val queued = enqueueIntent(listOf(uri), mime = "image/jpeg")
                    HandoffResolution.Recovered(
                        wake = queued,
                        deleteCaptureName = if (queued) null else captureName,
                    )
                } else {
                    HandoffResolution.Recovered(wake = false, deleteCaptureName = captureName)
                }
            } else {
                HandoffResolution.Recovered(
                    wake = enqueueNotice(QueuedNotice("pick-interrupted")),
                    deleteCaptureName = captureName,
                )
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
