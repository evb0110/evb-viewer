package com.evbviewer.app.ota

import com.google.crypto.tink.subtle.Ed25519Verify
import java.io.File
import java.security.MessageDigest
import java.util.Base64
import org.json.JSONObject

internal const val MAX_MANIFEST = 4 * 1024 * 1024
internal const val MAX_DOWNLOAD = 512L * 1024 * 1024
internal val digestPattern = Regex("[0-9a-f]{64}")

internal fun versionCode(version: String): Int {
    require(version.matches(Regex("(0|[1-9][0-9]?)\\.(0|[1-9][0-9]{0,2})\\.(0|[1-9][0-9]{0,3})")))
    val (major, minor, patch) = version.split('.').map(String::toInt)
    require(major <= 20)
    return major * 100_000_000 + minor * 100_000 + patch * 10
}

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
) {
    val code = versionCode(version)

    companion object {
        fun from(json: JSONObject): Runtime {
            val schema = json.getJSONObject("storageSchema")
            val reads = schema.getJSONArray("reads")
            return Runtime(json.getString("version"), json.int("bridgeAbi"), json.int("minWebViewMajor"),
                schema.int("writes"), (0 until reads.length()).map { reads.get(it) as Int }.toSet())
                .also { require(it.writes in it.reads) }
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
    private val pins = keys.split(',').filter { it.isNotEmpty() }.associate {
        it.substringBefore(':') to Ed25519Verify(Base64.getDecoder().decode(it.substringAfter(':')))
    }.also { require(it.size <= 2) }

    fun verify(raw: ByteArray, signature: ByteArray): Bundle {
        require(raw.size <= MAX_MANIFEST && signature.size <= 4096)
        val detached = JSONObject(signature.decodeToString(throwOnInvalidSequence = true))
        require(detached.getString("alg") == "Ed25519")
        val key = pins.getValue(detached.getString("keyId"))
        key.verify(Base64.getDecoder().decode(detached.getString("sig")), raw)
        // Only parse after authenticating the original byte stream, including trailing whitespace.
        val json = JSONObject(raw.decodeToString(throwOnInvalidSequence = true))
        val runtime = Runtime.from(json)
        require(json.getString("schema") == "evb-android-web-bundle/1")
        require(json.getString("tag") == "v" + runtime.version)
        require(json.getString("commitSha").matches(Regex("[a-f0-9]{40}")))
        require(json.getString("entry") == "index.html")
        val files = json.getJSONArray("files")
        require(files.length() in 1..20000)
        val paths = mutableSetOf<String>()
        val assets = (0 until files.length()).map { index ->
            val f = files.getJSONObject(index)
            val path = f.getString("path")
            require(path.length in 1..1024 && paths.add(path))
            require(path.none { it.isISOControl() || it in "\\?#%:" })
            require(path.split('/').none { it.isEmpty() || it == "." || it == ".." })
            Asset(path, f.hash("sha256"), f.size("size"), f.size("gzSize")).also { require(it.gzSize > 0) }
        }
        require("index.html" in paths && assets.sumOf { it.size } == json.size("totalBytes"))
        val apk = json.getJSONObject("apk").run {
            Apk(getString("name"), hash("sha256"), size("size"), int("versionCode"), hash("signingCertSha256"))
        }
        require(apk.name == "EVB-Viewer-" + runtime.version + "-android-arm64.apk")
        require(apk.code == runtime.code && apk.size > 0)
        return Bundle(runtime, json.int("minShellVersionCode"), assets, apk, raw, signature)
    }
}
