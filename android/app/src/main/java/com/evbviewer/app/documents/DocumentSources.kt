package com.evbviewer.app.documents

import android.content.ContentResolver
import android.content.ContentUris
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import com.getcapacitor.JSObject
import java.io.ByteArrayInputStream
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

private const val RECEIPT_TTL_MS = 5 * 60_000L
private const val PDF_MIME = "application/pdf"
private val EVB_DOWNLOADS_RELATIVE_PATH = "${Environment.DIRECTORY_DOWNLOADS}/$EVB_DOWNLOADS_SUBDIR"

internal fun safeName(name: String): String =
    name.replace(Regex("""[\p{Cntrl}/\\]"""), "_").trim().takeLast(180).dropWhile(Char::isLowSurrogate)
        .takeUnless { it.isEmpty() || it == "." || it == ".." } ?: "document"

// Some senders have only a title and a generic stream. Prefer a specific provider
// type, but allow the PDF intent type to supply the missing extension below.
internal fun sourceMime(provider: String?, intent: String?): String =
    if (intent == PDF_MIME && (provider.isNullOrBlank() || provider == "application/octet-stream")) intent
    else provider ?: "application/octet-stream"

internal fun sourceName(title: String, mime: String, fromIntent: Boolean): String {
    val name = safeName(title)
    // A provider's display name can be a title with dots, not a filename.
    return if (fromIntent && mime == PDF_MIME && !name.endsWith(".pdf", ignoreCase = true)) {
        safeName("$name.pdf")
    } else name
}

internal class DocumentSources(private val context: Context) {
    private val resolver: ContentResolver = context.contentResolver
    private data class Source(val uri: Uri, val size: Long, val expiresAt: Long = Long.MAX_VALUE)
    private val sources = ConcurrentHashMap<String, Source>()

    private fun verifyOwnedDownloadsRow(mediaUri: Uri): Uri? = runCatching {
        if (!isOwnedMediaStoreDownloadsUri(mediaUri)) return null
        val projection = arrayOf(MediaStore.MediaColumns.OWNER_PACKAGE_NAME, MediaStore.MediaColumns.RELATIVE_PATH)
        resolver.query(mediaUri, projection, null, null, null)?.use { cursor ->
            if (!cursor.moveToFirst()) return null
            val owner = cursor.getString(0)
            val relative = cursor.getString(1)?.trimEnd('/')
            if (owner == context.packageName && relative.equals(EVB_DOWNLOADS_RELATIVE_PATH, ignoreCase = true)) {
                mediaUri
            } else null
        }
    }.getOrNull()

    private fun resolveOwnedDownloadsUri(uri: Uri): Uri? = runCatching {
        if (isOwnedMediaStoreDownloadsUri(uri)) {
            return verifyOwnedDownloadsRow(uri)
        }
        val collection = MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        if (!DocumentsContract.isDocumentUri(context, uri)) return null
        val docId = DocumentsContract.getDocumentId(uri)
        when (uri.authority) {
            "com.android.externalstorage.documents" -> {
                val prefix = "primary:$EVB_DOWNLOADS_RELATIVE_PATH/"
                if (!docId.startsWith(prefix, ignoreCase = true)) return null
                val fileName = docId.substring(prefix.length)
                if (fileName.isEmpty() || fileName.contains('/')) return null
                val projection = arrayOf(MediaStore.MediaColumns._ID, MediaStore.MediaColumns.OWNER_PACKAGE_NAME)
                val selection = "${MediaStore.MediaColumns.DISPLAY_NAME} = ? AND ${MediaStore.MediaColumns.RELATIVE_PATH} = ?"
                val args = arrayOf(fileName, "$EVB_DOWNLOADS_RELATIVE_PATH/")
                resolver.query(collection, projection, selection, args, null)?.use { cursor ->
                    while (cursor.moveToNext()) {
                        val id = cursor.getLong(0)
                        val owner = cursor.getString(1)
                        if (owner == context.packageName) {
                            return ContentUris.withAppendedId(collection, id)
                        }
                    }
                }
                null
            }
            "com.android.providers.downloads.documents" -> {
                val rawId = docId.removePrefix("msf:")
                val id = rawId.toLongOrNull() ?: return null
                verifyOwnedDownloadsRow(ContentUris.withAppendedId(collection, id))
            }
            else -> null
        }
    }.getOrNull()

    fun receipt(uri: Uri, spec: OutputSpec): JSObject? = try {
        register(uri, "saf", spec)
    } catch (_: Exception) {
        null
    }

    fun register(uri: Uri, route: String, verifiedCopy: OutputSpec? = null, intentMime: String? = null): JSObject {
        require(uri.scheme == ContentResolver.SCHEME_CONTENT)
        val mime = verifiedCopy?.mime ?: sourceMime(resolver.getType(uri), intentMime)
        var name = ""
        var size = 0L
        var modified = 0L
        resolver.query(uri, null, null, null, null)?.use { cursor ->
            if (cursor.moveToFirst()) {
                fun field(key: String) = cursor.getColumnIndex(key).takeIf { it >= 0 && !cursor.isNull(it) }
                name = field(OpenableColumns.DISPLAY_NAME)?.let(cursor::getString).orEmpty()
                size = field(OpenableColumns.SIZE)?.let(cursor::getLong)?.coerceAtLeast(0) ?: 0L
                modified = field(DocumentsContract.Document.COLUMN_LAST_MODIFIED)?.let(cursor::getLong)?.coerceAtLeast(0) ?: 0L
            }
        }
        if (verifiedCopy != null) {
            // Never invent or guess the final filename from the suggested name.
            require(name == safeName(name))
            size = verifiedCopy.size
        } else {
            name = sourceName(name, mime, fromIntent = route == "intent")
        }
        if (verifiedCopy == null && !name.contains('.')) {
            val extension = if (mime.contains("djvu")) "djvu" else android.webkit.MimeTypeMap.getSingleton().getExtensionFromMimeType(mime)
            if (extension != null) name += ".$extension"
        }
        val ownedUri = if (verifiedCopy == null && mime == PDF_MIME) resolveOwnedDownloadsUri(uri) else null
        val id = UUID.randomUUID().toString()
        sources["/_evb/$route/$id"] = if (verifiedCopy == null) Source(uri, size) else {
            val now = SystemClock.elapsedRealtime()
            sources.entries.removeIf { it.value.expiresAt <= now }
            Source(uri, size, now + RECEIPT_TTL_MS)
        }
        return JSObject().apply {
            put("id", id)
            put("name", name)
            put("mime", mime)
            put("size", size)
            put("modified", modified)
            put("persisted", false)
            ownedUri?.let { put("ownedUri", it.toString()) }
        }
    }

    fun intercept(request: WebResourceRequest): WebResourceResponse? {
        val url = request.url
        val path = url.encodedPath ?: return null
        if (!path.startsWith("/_evb/saf/") && !path.startsWith("/_evb/intent/")) return null
        val headers = mutableMapOf(
            "Cache-Control" to "no-store",
            "X-Content-Type-Options" to "nosniff",
            "Cross-Origin-Resource-Policy" to "same-origin",
            "Content-Security-Policy" to "default-src 'none'; sandbox",
        )
        fun error(status: Int) = WebResourceResponse("text/plain", "utf-8", status, "Unavailable", headers, ByteArrayInputStream(byteArrayOf()))
        if (url.scheme != "https" || url.encodedAuthority != "localhost" || request.method != "GET" ||
            request.isForMainFrame || url.query != null) return error(403)
        val source = sources[path] ?: return error(404)
        val header = request.requestHeaders.entries.firstOrNull { it.key.equals("Range", true) }?.value
        if (source.expiresAt != Long.MAX_VALUE) {
            // Receipt IDs only allow one sequential read, never a reusable range handle.
            if (header != null) return error(416)
            if (!sources.remove(path, source) || SystemClock.elapsedRealtime() >= source.expiresAt) return error(404)
        }
        val range = header?.let { parseRange(it, source.size) }
        if (header != null && range == null) {
            headers["Content-Range"] = "bytes */${source.size}"
            return error(416)
        }
        return try {
            if (range == null) {
                // Pipes, cloud documents and transient grants need only one sequential read.
                val stream = resolver.openInputStream(source.uri) ?: return error(404)
                sources.remove(path)
                WebResourceResponse("application/octet-stream", null, 200, "OK", headers, stream)
            } else {
                val descriptor = resolver.openFileDescriptor(source.uri, "r") ?: return error(404)
                val input = ParcelFileDescriptor.AutoCloseInputStream(descriptor)
                try {
                    // No skip-and-discard on a pipe. A failed probe requires sequential import.
                    input.channel.position(range.first)
                    val length = range.last - range.first + 1
                    headers["Content-Length"] = length.toString()
                    headers["Accept-Ranges"] = "bytes"
                    headers["Content-Range"] = "bytes ${range.first}-${range.last}/${source.size}"
                    WebResourceResponse("application/octet-stream", null, 206, "Partial Content", headers, LimitedStream(input, length, range.first))
                } catch (error: Exception) {
                    input.close()
                    throw error
                }
            }
        } catch (_: Exception) {
            error(409)
        }
    }

    fun remove(route: String, id: String) {
        sources.remove("/_evb/$route/$id")
    }

    fun clear() = sources.clear()
}
