package com.evbviewer.app.engine

import android.content.Context
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import com.evbviewer.app.documents.LocalBinarySource
import com.evbviewer.app.documents.interceptLocalBinary
import java.io.File
import java.io.InputStream
import java.security.MessageDigest
import org.json.JSONObject

internal class ModelStore(private val root: File, private val pins: JSONObject) {
    private fun pin(code: String): JSONObject {
        require(code.matches(Regex("[a-z][a-z0-9_]{0,31}")))
        return pins.getJSONObject(code)
    }

    private fun verify(input: InputStream, pin: JSONObject, copy: (ByteArray, Int) -> Unit) {
        val digest = MessageDigest.getInstance("SHA-256")
        val size = pin.getLong("size")
        val buffer = ByteArray(64 * 1024)
        var bytes = 0L
        while (true) {
            val n = input.read(buffer)
            if (n < 0) break
            bytes += n
            require(n > 0 && bytes <= size)
            digest.update(buffer, 0, n)
            copy(buffer, n)
        }
        require(bytes == size && digest.digest().joinToString("") { "%02x".format(it) } == pin.getString("sha256"))
    }

    // Copy, never move: a corrupt or interrupted import cannot evict a
    // usable native model or invalidate the foreground browser cache.
    fun install(code: String, input: InputStream) {
        val pin = pin(code)
        root.mkdirs()
        root.listFiles().orEmpty().filter { it.isFile && it.extension == "part" }.forEach { it.delete() }
        File(root, "$code.traineddata").publish { out ->
            verify(input, pin) { buffer, count -> out.write(buffer, 0, count) }
        }
    }

    fun installed(code: String): File? {
        val pin = pin(code)
        val file = File(root, "$code.traineddata")
        return file.takeIf { it.isFile && it.length() == pin.getLong("size") }
    }

    fun verified(code: String): File {
        val pin = pin(code)
        val file = File(root, "$code.traineddata")
        file.inputStream().use { verify(it, pin) { _, _ -> } }
        return file
    }
}

@Volatile private var cachedModelPins: JSONObject? = null
private fun Context.modelPins(): JSONObject = cachedModelPins ?: synchronized(EngineRoutes) {
    cachedModelPins ?: JSONObject(assets.open("ocr-models.json").bufferedReader().use { it.readText() }).also { cachedModelPins = it }
}

internal fun Context.models() = ModelStore(File(filesDir, "ocr-models"), modelPins())
internal val Context.jobRoot get() = File(filesDir, "engine/jobs")

internal object EngineRoutes {
    private val model = Regex("/_evb/models/([a-z][a-z0-9_]{0,31})\\.traineddata")
    private val output = Regex("/_evb/engine/out/([a-f0-9-]{36})/output")

    internal fun resolveSource(path: String, jobRoot: File, method: String = "GET", models: () -> ModelStore): LocalBinarySource? {
        val file = output.matchEntire(path)?.let { if (method == "GET") EngineJobs.output(jobRoot, it.groupValues[1]) else null }
            ?: model.matchEntire(path)?.let {
                val code = it.groupValues[1]
                if (method == "HEAD") models().installed(code) else models().verified(code)
            }
            ?: return null
        return LocalBinarySource(file.length(), advertiseFullRange = true, openFull = file::inputStream, openSeekable = file::inputStream)
    }

    fun intercept(context: Context, request: WebResourceRequest): WebResourceResponse? {
        val path = request.url.encodedPath ?: return null
        if (!path.startsWith("/_evb/engine/") && !path.startsWith("/_evb/models/")) return null
        return interceptLocalBinary(request, errorStatus = 404, allowHead = path.startsWith("/_evb/models/")) {
            resolveSource(it, context.jobRoot, request.method, context::models)
        }
    }
}
