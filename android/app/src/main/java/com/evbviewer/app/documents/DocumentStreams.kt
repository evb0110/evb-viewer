package com.evbviewer.app.documents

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
