package com.evbviewer.app.ota

import android.content.Context
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.FilterInputStream
import java.io.IOException
import java.io.InputStream
import java.net.HttpCookie
import java.net.SocketTimeoutException
import java.net.URL
import java.util.Timer
import javax.net.ssl.HttpsURLConnection
import kotlin.concurrent.schedule
import org.json.JSONObject

private const val LATEST = "https://evb-viewer.com/api/releases/latest"
private const val MIRROR = "https://vps-420c0bae.vps.ovh.net/api/mss-backend/api/evb-viewer"
private const val GITHUB = "https://github.com/evb0110/evb-viewer/releases/download"
private const val COHORT = "evb_release_cohort"

private class RolloutPaused : Exception()
private val metadataTimer = Timer("EVB metadata timeout", true)

// Share one time budget across the primary, fallback and detached signature.
// Socket inactivity timeouts alone do not bound a slow trickle of metadata.
internal class MetadataDeadline(private val now: () -> Long = System::nanoTime) {
    private val start = now()
    fun remainingMs(): Int {
        val left = 15_000L - (now() - start) / 1_000_000
        if (left <= 0) throw SocketTimeoutException("Update metadata timed out")
        return left.toInt()
    }
}

private class Bounded(source: InputStream, private var remaining: Long, private val deadline: MetadataDeadline?) : FilterInputStream(source) {
    private fun consume(n: Int) {
        deadline?.remainingMs()
        if (n > 0) remaining -= n
        if (remaining < 0) throw IOException("Oversize response")
    }
    override fun read() = super.read().also { if (it >= 0) consume(1) }
    override fun read(buffer: ByteArray, offset: Int, length: Int) =
        super.read(buffer, offset, length).also { consume(it) }
}

internal class ReleaseFeed(context: Context, private val verifier: ManifestVerifier) : UpdateChannel {
    private val prefs = context.getSharedPreferences("updates", Context.MODE_PRIVATE)

    private fun <T> get(
        url: String, limit: Long, offset: Long = 0, deadline: MetadataDeadline? = null, read: (InputStream, Boolean) -> T,
    ): T {
        val connection = URL(url).openConnection() as HttpsURLConnection
        // responseCode reads headers inside Android's HTTP stack. A slow stream
        // can keep it busy without ever triggering the socket inactivity timeout.
        val timeout = deadline?.let {
            metadataTimer.schedule(it.remainingMs().toLong()) { connection.disconnect() }
        }
        try {
            connection.connectTimeout = deadline?.remainingMs()?.coerceAtMost(6000) ?: 12000
            connection.readTimeout = deadline?.remainingMs()?.coerceAtMost(6000) ?: 30000
            connection.setRequestProperty("Accept-Encoding", "identity")
            if (offset > 0) connection.setRequestProperty("Range", "bytes=$offset-")
            if (url == LATEST) {
                connection.instanceFollowRedirects = false
                prefs.getString(COHORT, null)?.let { connection.setRequestProperty("Cookie", "$COHORT=$it") }
            }
            val status = connection.responseCode
            deadline?.remainingMs()
            val resumed = when (status) {
                200 -> false
                206 -> {
                    require(offset > 0 && connection.getHeaderField("Content-Range") ==
                        "bytes $offset-${limit - 1}/$limit")
                    true
                }
                else -> {
                    // The rollout endpoint uses 503 when every release is withdrawn.
                    // A reachable policy decision must never fall through to a stale tag.
                    if (url == LATEST && status == 503) throw RolloutPaused()
                    if (url == LATEST) error("Rollout unavailable: HTTP $status")
                    throw IOException("HTTP $status")
                }
            }
            if (url == LATEST) {
                connection.headerFields.entries.filter { it.key.equals("Set-Cookie", true) }
                    .flatMap { it.value }.flatMap { HttpCookie.parse(it) }
                    .firstOrNull { it.name == COHORT && it.value.matches(Regex("[a-zA-Z0-9._~-]{1,256}")) }
                    ?.let { prefs.edit().putString(COHORT, it.value).apply() }
            }
            val max = if (resumed) limit - offset else limit
            require(connection.contentLengthLong <= max)
            return connection.inputStream.use { read(Bounded(it, max, deadline), resumed) }
        } catch (failure: IOException) {
            deadline?.remainingMs()
            throw failure
        } finally {
            timeout?.cancel()
            connection.disconnect()
        }
    }

    private fun MetadataDeadline.bytes(url: String, limit: Int) = get(url, limit.toLong(), deadline = this) { input, _ ->
        ByteArrayOutputStream().use { input.copyTo(it); it.toByteArray() }
    }

    override fun latest(allowMirror: Boolean): String? {
        val deadline = MetadataDeadline()
        val metadata = try {
            deadline.bytes(LATEST, MAX_MANIFEST)
        } catch (_: RolloutPaused) {
            return null
        } catch (failure: IOException) {
            if (!allowMirror) throw failure
            deadline.bytes("$MIRROR/channels/stable.json", MAX_MANIFEST)
        }
        val json = JSONObject(metadata.decodeToString())
        // A successful empty rollout response must not be bypassed via the mirror.
        if (json.isNull("release")) return null
        val tag = json.getJSONObject("release").getString("tag")
        require(tag.startsWith("v"))
        return tag.drop(1).also { versionCode(it) }
    }

    override fun manifest(version: String): Bundle {
        versionCode(version)
        val deadline = MetadataDeadline()
        fun fetch(base: String): Bundle {
            val url = "$base/v$version/EVB-Viewer-$version-android-web-manifest.json"
            return verifier.verify(deadline.bytes(url, MAX_MANIFEST), deadline.bytes("$url.sig", 4096))
                .also { require(it.runtime.version == version) }
        }
        return try { fetch("$MIRROR/releases") } catch (_: IOException) { fetch(GITHUB) }
    }

    override fun blob(asset: Asset, consume: (InputStream) -> Unit) {
        val hash = asset.hash
        get("$MIRROR/android-web/blobs/sha256/${hash.take(2)}/$hash.gz", asset.gzSize) { input, _ -> consume(input) }
    }

    override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) {
        get("$GITHUB/${bundle.tag}/${bundle.prefix}-web.zip", MAX_DOWNLOAD) { input, _ -> consume(input) }
    }

    fun download(bundle: Bundle, partial: File, progress: (Long, Long) -> Unit) {
        val apk = bundle.apk
        fun fetch(base: String) {
            val offset = partial.length().takeIf { it in 1 until apk.size } ?: 0L
            get("$base/${bundle.tag}/${apk.name}", apk.size, offset) { input, resumed ->
                val start = if (resumed) offset else 0L
                FileOutputStream(partial, resumed).use { output ->
                    input.copyExact(output, apk.size - start) { progress(start + it, apk.size) }
                }
            }
        }
        try { fetch(GITHUB) } catch (_: IOException) { fetch("$MIRROR/releases") }
    }
}
