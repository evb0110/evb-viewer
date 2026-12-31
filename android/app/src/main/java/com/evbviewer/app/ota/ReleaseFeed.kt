package com.evbviewer.app.ota

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.CancellationSignal
import com.evbviewer.app.BuildConfig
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
import kotlin.concurrent.thread
import org.json.JSONObject

private const val GITHUB = "https://github.com/evb0110/evb-viewer/releases/download"
private const val COHORT = "evb_release_cohort"

internal class RolloutPaused : Exception()

internal fun latestStatusFailure(status: Int, catalogHeader: String?): Exception = when {
    status == 503 && catalogHeader?.trim() == "none-eligible" -> RolloutPaused()
    status in 500..599 -> IOException("Rollout unavailable: HTTP $status")
    else -> IllegalStateException("Rollout unavailable: HTTP $status")
}

internal fun resolveLatestMetadata(
    track: UpdateTrack, allowMirror: Boolean, primary: () -> ByteArray, mirror: () -> ByteArray,
): String? {
    val metadata = try { primary() } catch (_: RolloutPaused) { return null } catch (failure: IOException) {
        if (!allowMirror) throw failure
        mirror()
    }
    return parseReleaseVersion(metadata, track)
}

// Not an IOException: a mirror bound to the same lost network cannot help.
internal class JobNetworkLost(cause: IOException) : Exception(cause)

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

private class Bounded(
    source: InputStream,
    private var remaining: Long,
    private val deadline: MetadataDeadline?,
    private val signal: CancellationSignal?,
    private val progress: ((Long) -> Unit)?,
) : FilterInputStream(source) {
    private val limit = remaining
    private fun consume(n: Int) {
        signal?.throwIfCanceled()
        deadline?.remainingMs()
        if (n > 0) remaining -= n
        if (remaining < 0) throw IOException("Oversize response")
        if (n > 0) progress?.invoke(limit - remaining)
    }
    override fun read() = super.read().also { if (it >= 0) consume(1) }
    override fun read(buffer: ByteArray, offset: Int, length: Int) =
        super.read(buffer, offset, length).also { consume(it) }
}

// A server may ignore Range and reply with the full package. Only an
// exact response for this signed size may be appended to the hash-named file.
internal fun resumesPackage(status: Int, offset: Long, size: Long, contentRange: String?): Boolean {
    if (status == 200) return false
    require(status == 206 && offset in 1 until size && contentRange == "bytes $offset-${size - 1}/$size")
    return true
}

// Open the private file before making a request. An unwritable cache is not
// a network outage and must not trigger a second download from the mirror.
internal fun receivePackage(
    partial: File, apk: Apk, progress: (Long, Long) -> Unit,
    fetch: (mirror: Boolean, offset: Long, consume: (InputStream, Boolean) -> Unit) -> Unit,
) {
    // The previous process can die between syncing the last byte and rename.
    if (partial.matchesDigest(apk.size, apk.hash)) return
    FileOutputStream(partial, true).use { output ->
        fun receive(mirror: Boolean) {
            val offset = partial.length().takeIf { it in 1 until apk.size } ?: 0L
            fetch(mirror, offset) { input, resumed ->
                val start = if (resumed) offset else 0L
                if (!resumed) output.channel.truncate(0)
                input.copyExact(output, apk.size - start) { progress(start + it, apk.size) }
            }
        }
        try { receive(false) } catch (_: IOException) { receive(true) }
    }
}

internal fun packageDownloadUrl(mirrorBase: String, bundle: Bundle, useMirror: Boolean): String {
    val base = if (useMirror) "$mirrorBase/releases" else GITHUB
    return "$base/${bundle.tag}/${bundle.apk.name}"
}

internal fun parseReleaseVersion(metadata: ByteArray, track: UpdateTrack = UpdateTrack.installed): String? {
    val json = JSONObject(metadata.decodeToString())
    // A successful empty rollout response must not be bypassed via the mirror.
    if (json.isNull("release")) return null
    val tag = json.getJSONObject("release").getString("tag")
    require(tag.startsWith("v"))
    return tag.drop(1).also { require(parseVersion(it).track == track) }
}

internal class ReleaseFeed(
    context: Context,
    private val verifier: ManifestVerifier,
    private val network: Network? = null,
    private val signal: CancellationSignal? = null,
    private val zipProgress: ((Long, Long) -> Unit)? = null,
    private val track: UpdateTrack,
) : UpdateChannel {
    private val latestUrl = track.latestUrl
    private val mirror = track.mirrorBase
    private val cookieKey = if (track == UpdateTrack.STABLE) COHORT else "$COHORT-nightly"
    private val prefs = context.getSharedPreferences("updates", Context.MODE_PRIVATE)
    private val connectivity = context.getSystemService(ConnectivityManager::class.java)

    private fun <T> get(
        url: String, limit: Long, offset: Long = 0, deadline: MetadataDeadline? = null,
        progress: ((Long, Long) -> Unit)? = null, read: (InputStream, Boolean) -> T,
    ): T {
        signal?.throwIfCanceled()
        val address = URL(url)
        val connection = (network?.openConnection(address) ?: address.openConnection()) as HttpsURLConnection
        // responseCode reads headers inside Android's HTTP stack. A slow stream
        // can keep it busy without ever triggering the socket inactivity timeout.
        val timeout = deadline?.let {
            metadataTimer.schedule(it.remainingMs().toLong()) { connection.disconnect() }
        }
        try {
            // Disconnect a blocked read off the JobService / notification main thread.
            signal?.setOnCancelListener {
                thread(isDaemon = true, name = "EVB cancel transfer") { runCatching { connection.disconnect() } }
            }
            signal?.throwIfCanceled()
            connection.connectTimeout = deadline?.remainingMs()?.coerceAtMost(6000) ?: 12000
            connection.readTimeout = deadline?.remainingMs()?.coerceAtMost(6000) ?: 30000
            connection.setRequestProperty("Accept-Encoding", "identity")
            if (offset > 0) connection.setRequestProperty("Range", "bytes=$offset-")
            if (url == latestUrl) {
                connection.instanceFollowRedirects = false
                prefs.getString(cookieKey, null)?.let { connection.setRequestProperty("Cookie", "$COHORT=$it") }
            }
            val status = connection.responseCode
            deadline?.remainingMs()
            val resumed = when (status) {
                200, 206 -> resumesPackage(status, offset, limit, connection.getHeaderField("Content-Range"))
                else -> {
                    if (url == latestUrl) throw latestStatusFailure(status, connection.getHeaderField("x-evb-release-catalog"))
                    throw IOException("HTTP $status")
                }
            }
            if (url == latestUrl) {
                connection.headerFields.entries.filter { it.key.equals("Set-Cookie", true) }
                    .flatMap { it.value }.flatMap { HttpCookie.parse(it) }
                    .firstOrNull { it.name == COHORT && it.value.matches(Regex("[a-zA-Z0-9._~-]{1,256}")) }
                    ?.let { prefs.edit().putString(cookieKey, it.value).apply() }
            }
            val max = if (resumed) limit - offset else limit
            require(connection.contentLengthLong <= max)
            val length = connection.contentLengthLong
            val report = progress?.takeIf { length > 0 }?.let { callback -> { bytes: Long -> callback(bytes, length) } }
            return connection.inputStream.use { read(Bounded(it, max, deadline, signal, report), resumed) }
        } catch (failure: IOException) {
            signal?.throwIfCanceled()
            if (network != null && connectivity?.getNetworkCapabilities(network)
                    ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) != true) {
                throw JobNetworkLost(failure)
            }
            deadline?.remainingMs()
            throw failure
        } finally {
            signal?.setOnCancelListener(null)
            timeout?.cancel()
            connection.disconnect()
        }
    }

    private fun MetadataDeadline.bytes(url: String, limit: Int) = get(url, limit.toLong(), deadline = this) { input, _ ->
        ByteArrayOutputStream().use { input.copyTo(it); it.toByteArray() }
    }

    override fun latest(allowMirror: Boolean): String? = MetadataDeadline().run {
        resolveLatestMetadata(track, allowMirror, { bytes(latestUrl, MAX_MANIFEST) }) {
            bytes("$mirror/${track.mirrorChannelPath}", MAX_MANIFEST)
        }
    }

    override fun manifest(version: String): Bundle {
        require(parseVersion(version).track == track)
        val deadline = MetadataDeadline()
        fun fetch(base: String): Bundle {
            val url = "$base/v$version/EVB-Viewer-$version-android-web-manifest.json"
            return verifier.verify(deadline.bytes(url, MAX_MANIFEST), deadline.bytes("$url.sig", 4096), track)
                .also { require(it.runtime.version == version && it.apk.cert == BuildConfig.SIGNING_CERT_SHA256) }
        }
        return try { fetch("$mirror/releases") } catch (_: IOException) { fetch(GITHUB) }
    }

    override fun blob(asset: Asset, consume: (InputStream) -> Unit) {
        val hash = asset.hash
        get("$mirror/android-web/blobs/sha256/${hash.take(2)}/$hash.gz", asset.gzSize) { input, _ -> consume(input) }
    }

    override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) {
        require(bundle.runtime.track == track)
        get("$GITHUB/${bundle.tag}/${bundle.prefix}-web.zip", MAX_DOWNLOAD, progress = zipProgress) { input, _ -> consume(input) }
    }

    fun download(bundle: Bundle, partial: File, progress: (Long, Long) -> Unit) {
        require(bundle.runtime.track == track)
        val apk = bundle.apk
        receivePackage(partial, apk, progress) { useMirror, offset, consume ->
            get(packageDownloadUrl(mirror, bundle, useMirror), apk.size, offset, read = consume)
        }
    }
}
