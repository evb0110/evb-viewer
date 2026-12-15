package com.evbviewer.app.ota

import com.google.crypto.tink.subtle.Ed25519Verify
import java.io.File
import java.security.MessageDigest
import java.time.DateTimeException
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.util.Base64
import org.json.JSONObject

internal const val MAX_MANIFEST = 8 * 1024 * 1024
private const val MAX_ASSET = 128L * 1024 * 1024
private const val MAX_BUNDLE = 256L * 1024 * 1024
private val portablePath = Regex("[A-Za-z0-9_][A-Za-z0-9_.@/-]{0,511}")
internal const val MAX_DOWNLOAD = 512L * 1024 * 1024
internal val digestPattern = Regex("[0-9a-f]{64}")

private val stableBody = """(0|[1-9][0-9]?)[.](0|[1-9][0-9]{0,2})[.](0|[1-9][0-9]{0,3})"""
private val stableVersion = Regex(stableBody)
private val nightlyVersion = Regex("""($stableBody)-nightly[.]([0-9]{8})[.]([1-9])""")
private val nightlyEpoch = LocalDate.of(2026, 1, 1)

private fun stableCode(version: String): Int {
    require(stableVersion.matches(version))
    val (major, minor, patch) = version.split('.').map(String::toInt)
    require(major <= 20)
    return (major * 100_000_000 + minor * 100_000 + patch * 10).also { require(it > 0) }
}

internal data class ReleaseVersion(val track: UpdateTrack, val code: Int)

internal fun parseVersion(version: String): ReleaseVersion {
    val nightly = nightlyVersion.matchEntire(version) ?: return ReleaseVersion(UpdateTrack.STABLE, stableCode(version))
    val base = nightly.groupValues[1]
    val day = try {
        LocalDate.parse(nightly.groupValues[5], DateTimeFormatter.BASIC_ISO_DATE)
    } catch (invalid: DateTimeException) {
        throw IllegalArgumentException("Invalid nightly date", invalid)
    }
    require(day >= nightlyEpoch)
    val slot = nightly.groupValues[6].toInt()
    // Preserve legacy Stable codes (multiples of ten) so existing clients
    // remain on their update path. A Nightly occupies a reserved preceding slot.
    val code = stableCode(base) - 10 + slot
    require(code > 1)
    return ReleaseVersion(UpdateTrack.NIGHTLY, code)
}

internal fun versionCode(version: String) = parseVersion(version).code

internal fun ByteArray.hexDigest() = joinToString("") { "%02x".format(it) }
internal fun ByteArray.sha256() = MessageDigest.getInstance("SHA-256").digest(this).hexDigest()
internal fun File.matchesDigest(size: Long, hash: String): Boolean {
    if (!isFile || length() != size) return false
    val md = MessageDigest.getInstance("SHA-256")
    inputStream().use {
        val buffer = ByteArray(65536)
        while (true) {
            val count = it.read(buffer)
            if (count == -1) break
            md.update(buffer, 0, count)
        }
    }
    return md.digest().hexDigest() == hash
}

private fun JSONObject.int(name: String): Int = (get(name) as Int).also { require(it >= 0) }
private fun JSONObject.hash(name: String) = getString(name).also { require(it.matches(digestPattern)) }
private fun JSONObject.size(name: String) = int(name).toLong().also { require(it <= MAX_DOWNLOAD) }

internal data class Runtime(
    val version: String,
    val abi: Int,
    val minWebView: Int,
    val writes: Int,
    val reads: Set<Int>,
    private val embeddedDrill: Boolean = false,
) {
    val releaseVersion = if (embeddedDrill) ReleaseVersion(UpdateTrack.installed, 1) else parseVersion(version)
    val code get() = releaseVersion.code
    val track get() = releaseVersion.track

    companion object {
        fun from(json: JSONObject) = parse(json, false)

        // A release drill has no semver successor. Only the matching APK's
        // own assets may take its reserved code; feed/slot parsing stays strict.
        fun fromEmbedded(json: JSONObject, apkCode: Int, apkVersion: String): Runtime {
            val suffix = if (UpdateTrack.installed == UpdateTrack.NIGHTLY) "nightly[.]drill" else "drill"
            val drill = apkCode == 1 && apkVersion.matches(Regex("0[.]0[.]0-$suffix[.][0-9]+"))
            if (drill || apkCode > 1) require(json.getString("version") == apkVersion)
            return parse(json, drill).also {
                if (apkCode > 1 || drill) require(it.code == apkCode && it.track == UpdateTrack.installed)
            }
        }

        private fun parse(json: JSONObject, drill: Boolean): Runtime {
            val schema = json.getJSONObject("storageSchema")
            val reads = schema.getJSONArray("reads")
            return Runtime(json.getString("version"), json.int("bridgeAbi"), json.int("minWebViewMajor"),
                schema.int("writes"), (0 until reads.length()).map { reads.get(it) as Int }.toSet(), drill)
                .also { require(it.abi > 0 && it.minWebView > 0 && it.writes in it.reads && it.reads.all { schema -> schema > 0 }) }
        }
    }
}

internal data class Asset(val path: String, val hash: String, val size: Long, val gzSize: Long)
internal data class Apk(val name: String, val hash: String, val size: Long, val code: Int, val cert: String)
internal data class Bundle(
    val runtime: Runtime, val minShell: Int, val assets: List<Asset>, val apk: Apk,
    val raw: ByteArray, val signature: ByteArray,
) {
    val tag get() = "v" + runtime.version
    val prefix get() = "EVB-Viewer-" + runtime.version + "-android"
}

internal class ManifestVerifier(keys: String) {
    private val pins = buildMap {
        for (entry in keys.split(',').filter { it.isNotEmpty() }) {
            val id = entry.substringBefore(':')
            require(id.matches(Regex("[A-Za-z0-9][A-Za-z0-9._-]{0,63}")) && !containsKey(id))
            val key = Base64.getDecoder().decode(entry.substringAfter(':'))
            require(key.size == 32 && Base64.getEncoder().encodeToString(key) == entry.substringAfter(':'))
            put(id, Ed25519Verify(key))
        }
        require(size <= 2)
    }

    fun verify(raw: ByteArray, signature: ByteArray, track: UpdateTrack? = null): Bundle {
        require(raw.size <= MAX_MANIFEST && signature.size <= 2048)
        val detached = JSONObject(signature.decodeToString(throwOnInvalidSequence = true))
        require(detached.getString("alg") == "Ed25519")
        val key = pins.getValue(detached.getString("keyId"))
        key.verify(Base64.getDecoder().decode(detached.getString("sig")), raw)
        // Only parse after authenticating the original byte stream, including trailing whitespace.
        val json = JSONObject(raw.decodeToString(throwOnInvalidSequence = true))
        val runtime = Runtime.from(json)
        require(track == null || runtime.track == track)
        require(json.getString("schema") == "evb-android-web-bundle/1")
        require(json.getString("tag") == "v" + runtime.version)
        require(json.getString("commitSha").matches(Regex("[a-f0-9]{40}")))
        require(json.getString("entry") == "index.html")
        val files = json.getJSONArray("files")
        require(files.length() in 1..25000)
        val paths = mutableSetOf<String>()
        val assets = (0 until files.length()).map { index ->
            val f = files.getJSONObject(index)
            val path = f.getString("path")
            require(path.matches(portablePath) && paths.add(path.lowercase()))
            require(path.split('/').none { it.isEmpty() || it == "." || it == ".." })
            Asset(path, f.hash("sha256"), f.size("size"), f.size("gzSize")).also {
                require(it.size <= MAX_ASSET && it.gzSize in 1..MAX_ASSET)
            }
        }
        val total = json.size("totalBytes")
        require(assets.any { it.path == "index.html" } && total <= MAX_BUNDLE && assets.sumOf { it.size } == total)
        val apk = json.getJSONObject("apk").run {
            Apk(getString("name"), hash("sha256"), size("size"), int("versionCode"), hash("signingCertSha256"))
        }
        require(apk.name == "EVB-Viewer-" + runtime.version + "-android-arm64.apk")
        require(apk.code == runtime.code && apk.size > 0)
        val floor = json.int("minShellVersionCode")
        require(floor in 1..apk.code)
        return Bundle(runtime, floor, assets, apk, raw, signature)
    }
}
