package com.evbviewer.app.documents

import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import java.io.ByteArrayInputStream
import java.io.FileInputStream
import java.io.FilterInputStream
import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest

internal const val CHUNK_SIZE = 4 * 1024 * 1024
private const val WITNESS_BLOCK_BYTES = 64 * 1024

/** Exact match for packages/document-store/contentWitness.ts (`content-v2:<size>:<hex>`). */
internal fun contentWitnessV2(input: InputStream): String {
    val block = ByteArray(WITNESS_BLOCK_BYTES)
    var digest: ByteArray? = null
    var total = 0L
    while (true) {
        var filled = 0
        while (filled < WITNESS_BLOCK_BYTES) {
            val n = input.read(block, filled, WITNESS_BLOCK_BYTES - filled)
            if (n < 0) break
            filled += n
        }
        if (filled == 0) break
        total += filled
        val sha = MessageDigest.getInstance("SHA-256")
        if (digest != null) sha.update(digest)
        sha.update(block, 0, filled)
        digest = sha.digest()
    }
    val hex = digest?.joinToString("") { "%02x".format(it) }.orEmpty()
    return "content-v2:$total:$hex"
}

internal fun parseRange(header: String, size: Long): LongRange? {
    if (size <= 0) return null
    val match = Regex("bytes=([0-9]+)-([0-9]*)").matchEntire(header) ?: return null
    val start = match.groupValues[1].toLongOrNull() ?: return null
    val endText = match.groupValues[2]
    val end = if (endText.isEmpty()) size - 1 else endText.toLongOrNull() ?: return null
    if (start >= size || end < start) return null
    return start..minOf(end, size - 1)
}

internal class LimitedStream(
    input: InputStream,
    private var left: Long,
    private var positionedAt: Long = 0,
) : FilterInputStream(input) {
    override fun read(): Int {
        if (left == 0L) return -1
        positionedAt = 0
        return super.read().also { if (it >= 0) left-- }
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (length == 0) return 0
        if (left == 0L) return -1
        positionedAt = 0
        return super.read(buffer, offset, minOf(left, length.toLong()).toInt()).also { if (it > 0) left -= it }
    }

    override fun skip(n: Long): Long {
        // Chromium's intercepted request loader may still skip the Range start
        // even for an explicit 206. The descriptor is already positioned there.
        if (positionedAt > 0) {
            val alreadySkipped = minOf(n, positionedAt)
            positionedAt -= alreadySkipped
            return alreadySkipped
        }
        return super.skip(minOf(n, left)).also { left -= it }
    }
    // WebView checks that the skip fits before calling it. Include the virtual
    // prefix until it has performed its initial seek.
    override fun available(): Int = minOf(Int.MAX_VALUE.toLong(), positionedAt + minOf(left, super.available().toLong())).toInt()
}

internal data class LocalBinaryResponse(val mime: String, val encoding: String?, val status: Int, val reason: String, val headers: Map<String, String>, val data: InputStream)
internal class LocalBinarySource(val size: Long, val allowRange: Boolean = true, val advertiseFullRange: Boolean = false, val openFull: () -> InputStream?, val openSeekable: () -> FileInputStream?)

internal fun serveLocalBinary(
    scheme: String?, authority: String?, query: String?, method: String?, isForMainFrame: Boolean,
    requestHeaders: Map<String, String>?, errorStatus: Int, allowHead: Boolean = false,
    resolve: () -> LocalBinarySource?,
): LocalBinaryResponse {
    val headers = mutableMapOf(
        "Cache-Control" to "no-store", "X-Content-Type-Options" to "nosniff",
        "Cross-Origin-Resource-Policy" to "same-origin", "Content-Security-Policy" to "default-src 'none'; sandbox",
    )
    fun error(status: Int) = LocalBinaryResponse("text/plain", "utf-8", status, "Unavailable", headers, ByteArrayInputStream(byteArrayOf()))
    val isHead = method == "HEAD" && allowHead
    if (scheme != "https" || authority != "localhost" || query != null || isForMainFrame || (method != "GET" && !isHead)) return error(403)
    return try {
        val source = resolve() ?: return error(404)
        if (isHead) {
            if (source.advertiseFullRange) { headers["Accept-Ranges"] = "bytes"; headers["Content-Length"] = source.size.toString() }
            return LocalBinaryResponse("application/octet-stream", null, 200, "OK", headers, ByteArrayInputStream(byteArrayOf()))
        }
        val requested = requestHeaders?.entries?.firstOrNull { it.key.equals("Range", true) }?.value
        if (requested != null && !source.allowRange) return error(416)
        val range = requested?.let { parseRange(it, source.size) }
        if (requested != null && range == null) {
            headers["Content-Range"] = "bytes */${source.size}"
            return error(416)
        }
        if (range == null) {
            val stream = source.openFull() ?: return error(404)
            if (source.advertiseFullRange) { headers["Accept-Ranges"] = "bytes"; headers["Content-Length"] = source.size.toString() }
            LocalBinaryResponse("application/octet-stream", null, 200, "OK", headers, stream)
        } else {
            val input = source.openSeekable() ?: return error(404)
            try {
                // No skip-and-discard on a pipe. A failed probe requires sequential import.
                input.channel.position(range.first)
                val length = range.last - range.first + 1
                headers["Content-Length"] = length.toString()
                headers["Accept-Ranges"] = "bytes"
                headers["Content-Range"] = "bytes ${range.first}-${range.last}/${source.size}"
                LocalBinaryResponse("application/octet-stream", null, 206, "Partial Content", headers, LimitedStream(input, length, range.first))
            } catch (error: Exception) {
                input.close()
                throw error
            }
        }
    } catch (_: Exception) {
        error(errorStatus)
    }
}

internal fun interceptLocalBinary(
    request: WebResourceRequest,
    errorStatus: Int,
    allowHead: Boolean = false,
    resolve: (String) -> LocalBinarySource?,
): WebResourceResponse =
    serveLocalBinary(request.url.scheme, request.url.encodedAuthority, request.url.query, request.method, request.isForMainFrame, request.requestHeaders, errorStatus, allowHead) {
        resolve(requireNotNull(request.url.encodedPath))
    }.let { WebResourceResponse(it.mime, it.encoding, it.status, it.reason, it.headers, it.data) }

internal class DocumentWriter(private val output: OutputStream, private val size: Long) {
    private val digest = MessageDigest.getInstance("SHA-256")
    private var written = 0L
    private var sequence = 0

    fun append(index: Int, data: ByteArray, offset: Int) {
        val count = data.size - offset
        require(index == sequence && count in 1..CHUNK_SIZE && count <= size - written)
        output.write(data, offset, count)
        digest.update(data, offset, count)
        written += count
        sequence++
    }

    fun verify(input: InputStream) {
        check(written == size)
        val readBack = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(64 * 1024)
        var total = 0L
        while (true) {
            val n = input.read(buffer)
            if (n < 0) break
            require(n > 0 && n <= size - total)
            readBack.update(buffer, 0, n)
            total += n
        }
        check(total == size && digest.digest().contentEquals(readBack.digest()))
    }
}
