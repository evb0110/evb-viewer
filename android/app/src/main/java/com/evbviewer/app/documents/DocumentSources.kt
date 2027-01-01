package com.evbviewer.app.documents

import android.content.ContentResolver
import android.content.ContentUris
import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import com.getcapacitor.JSObject
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

private const val RECEIPT_TTL_MS = 5 * 60_000L
private const val PDF_MIME = "application/pdf"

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
            if (cursor.moveToFirst() && isOwnedEvbDownload(context.packageName, cursor.getString(0), cursor.getString(1))) {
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
                val fileName = evbDownloadsFileNameFromExternalDocId(docId) ?: return null
                val projection = arrayOf(MediaStore.MediaColumns._ID, MediaStore.MediaColumns.OWNER_PACKAGE_NAME, MediaStore.MediaColumns.RELATIVE_PATH)
                resolver.query(collection, projection, "${MediaStore.MediaColumns.DISPLAY_NAME} = ?", arrayOf(fileName), null)?.use { cursor ->
                    while (cursor.moveToNext()) {
                        if (isOwnedEvbDownload(context.packageName, cursor.getString(1), cursor.getString(2))) {
                            return ContentUris.withAppendedId(collection, cursor.getLong(0))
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
        val path = request.url.encodedPath ?: return null
        if (!path.startsWith("/_evb/saf/") && !path.startsWith("/_evb/intent/")) return null
        return interceptLocalBinary(request, errorStatus = 409) { matched ->
            val source = sources[matched] ?: return@interceptLocalBinary null
            val receipt = source.expiresAt != Long.MAX_VALUE
            LocalBinarySource(
                source.size, allowRange = !receipt,
                openFull = {
                    if (receipt && (!sources.remove(matched, source) || SystemClock.elapsedRealtime() >= source.expiresAt)) null
                    else resolver.openInputStream(source.uri)?.also { sources.remove(matched) }
                },
                openSeekable = { resolver.openFileDescriptor(source.uri, "r")?.let(ParcelFileDescriptor::AutoCloseInputStream) },
            )
        }
    }

    fun remove(route: String, id: String) {
        sources.remove("/_evb/$route/$id")
    }

    fun clear() = sources.clear()
}
