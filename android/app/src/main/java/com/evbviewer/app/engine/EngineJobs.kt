package com.evbviewer.app.engine

import java.io.File
import java.io.FileOutputStream
import java.io.OutputStream
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.util.UUID
import java.util.concurrent.atomic.AtomicLong
import org.json.JSONArray
import org.json.JSONObject

internal fun File.syncDir() = FileChannel.open(toPath()).use { it.force(true) }
internal fun File.publish(bytes: ByteArray) = publish { it.write(bytes) }
internal fun File.publish(write: (OutputStream) -> Unit) {
    val dir = checkNotNull(absoluteFile.parentFile)
    val staging = File.createTempFile("staging-", ".part", dir)
    try {
        FileOutputStream(staging).use { write(it); it.fd.sync() }
        Files.move(staging.toPath(), toPath(), ATOMIC_MOVE)
        dir.syncDir()
    } finally {
        staging.delete()
    }
}

internal fun File.jobDirectory(id: String): File {
    require(UUID.fromString(id).toString() == id)
    return File(this, id)
}

private val JOB_KINDS = setOf("images-to-pdf", "optimize", "scan-detect", "scan-convert", "djvu-to-pdf", "ocr")

private fun File.resultFile(relative: String): File {
    val scratch = resolve("scratch")
    require(relative.isNotEmpty() && !File(relative).isAbsolute)
    val file = scratch.resolve(relative).canonicalFile
    require(file.toPath().startsWith(scratch.canonicalFile.toPath()) && file.isFile && file.length() > 0)
    return file
}

private fun File.readJobState(dir: File): JSONObject = JSONObject(dir.resolve("state.json").readText()).also {
    require(jobDirectory(it.getString("id")) == dir && it.getString("kind") in JOB_KINDS)
}

private fun File.readCompletedResult(job: JSONObject): Pair<JSONObject, File?> {
    check(job.getString("phase") == "complete")
    val result = JSONObject(resolve("result.json").readText())
    require(!result.isNull("report"))
    val output = result.get("output")
    val size = job.getLong("size")
    val file = if (output == JSONObject.NULL) {
        require(size == 0L); null
    } else {
        require(output is String)
        resultFile(output).also { require(it.length() == size) }
    }
    return result to file
}

// One service owns one unacknowledged job. Binder never transports a document,
// options or a potentially large page report. Only state.json publishes a result.
internal class EngineJobs(
    private val root: File,
    private val runtime: IEngineRuntime,
    private val availableMemoryBytes: () -> Long,
    private val model: (String) -> File,
) {
    private var state: JSONObject? = null
    private var activeAttempt = 0L
    private val id get() = state?.getString("id")
    private val phase get() = state?.getString("phase")

    // Same-length dot-prefixed sibling inside root: atomic in-place rename without mkdir,
    // while keeping jobRoot non-empty so foreground startup still retries interrupted cleanup.
    private fun disposedDirectory(key: String): File {
        require(UUID.fromString(key).toString() == key)
        return File(root, ".${key.drop(1)}")
    }

    private fun sweepDisposed() {
        root.listFiles().orEmpty()
            .filter { it.name.startsWith(".") && it.name != "." && it.name != ".." }
            .forEach { it.deleteRecursively() }
    }

    private fun save(next: JSONObject) {
        val file = root.jobDirectory(next.getString("id")).resolve("state.json")
        file.publish(next.toString().toByteArray())
        state = next
    }

    private fun readJob(dir: File): JSONObject = root.readJobState(dir).also { job ->
        when (job.getString("phase")) {
            "complete" -> dir.readCompletedResult(job)
            "queued", "running", "paused", "failed" -> Unit
            else -> error("Unknown job phase")
        }
    }

    @Synchronized fun recover() {
        // Only an atomic rename to a dot-prefixed entry inside root authorizes cleanup.
        // Sweeping all dot-prefixed entries also clears interrupted deletes and legacy .discarded folders.
        sweepDisposed()
        if (state != null) return
        // An unavailable manifest or result may be the last copy after input cleanup.
        // Order determines which job to offer first, never which directories to delete.
        val dirs = root.listFiles().orEmpty().filter { !it.name.startsWith(".") && it.isDirectory }
            .sortedByDescending { it.resolve("state.json").lastModified() }
        for (dir in dirs) {
            val job = try {
                readJob(dir)
            } catch (_: Exception) {
                continue
            }
            dir.listFiles().orEmpty().filter { it.name.startsWith("staging-") && it.extension == "part" }.forEach { it.delete() }
            state = job
            if (phase == "running" || phase == "queued") pause(dir.name, "interrupted")
            return
        }
    }

    @Synchronized fun status(): String {
        // Foreground refresh retries unreadable jobs and offers the next retained job after acknowledgement.
        if (state == null) recover()
        return state?.toString() ?: "{}"
    }

    @Synchronized fun submit(key: String) {
        check(state == null) { "Finish the current job first" }
        val dir = root.jobDirectory(key)
        val staged = root.parentFile!!.resolve("staging").jobDirectory(key)
        val job = JSONObject(staged.resolve("job.json").readText())
        val kind = job.getString("kind")
        require(kind in JOB_KINDS)
        val count = job.getInt("count")
        require(count > 0 && (0 until count).all { staged.resolve("input-$it").length() > 0 })
        // Keep incomplete jobs in staging, where the normal staging sweep can reclaim them.
        val queued = JSONObject().put("id", key).put("kind", kind).put("phase", "queued")
        staged.resolve("state.json").publish(queued.toString().toByteArray())
        root.mkdirs()
        Files.move(staged.toPath(), dir.toPath(), ATOMIC_MOVE)
        root.syncDir()
        state = queued
    }

    @Synchronized fun resume(key: String) {
        check(key == id && phase == "paused")
        save(JSONObject(status()).put("phase", "queued").apply { remove("reason") })
    }

    @Synchronized fun pause(key: String, reason: String): Boolean {
        if (key != id || phase !in setOf("running", "queued")) return false
        val attempt = if (phase == "running") activeAttempt else 0L
        activeAttempt = 0L
        save(JSONObject(status()).put("phase", "paused").put("reason", reason))
        if (attempt > 0L) runtime.cancel(attempt)
        return true
    }

    @Synchronized fun cancel(key: String): Boolean {
        if (key != id || phase !in setOf("running", "queued", "paused")) return false
        remove(key)
        return true
    }

    private fun remove(key: String) {
        val dir = root.jobDirectory(key)
        val disposed = disposedDirectory(key)
        Files.move(dir.toPath(), disposed.toPath(), ATOMIC_MOVE)
        val attempt = activeAttempt
        activeAttempt = 0L
        state = null
        if (attempt > 0L) runtime.cancel(attempt)
        sweepDisposed()
    }

    @Synchronized fun acknowledge(key: String) {
        if (key != id) return
        check(phase == "complete" || phase == "failed")
        remove(key)
    }

    fun execute(key: String, notify: (Int, Int) -> Unit) {
        val dir = root.jobDirectory(key)
        val (run, attempt) = synchronized(this) {
            if (key != id || phase != "queued") return
            val next = attempts.incrementAndGet()
            activeAttempt = next
            JSONObject(status()).put("phase", "running").also(::save) to next
        }
        try {
            val job = JSONObject(dir.resolve("job.json").readText())
            val inputs = JSONArray()
            val snapshots = job.getInt("count")
            repeat(snapshots) { inputs.put(dir.resolve("input-$it").absolutePath) }
            if (run.getString("kind") == "ocr") {
                require(snapshots == 1)
                val models = job.getJSONObject("options").getJSONArray("models")
                repeat(models.length()) {
                    synchronized(this) { if (state !== run) return }
                    val code = models.getString(it)
                    val file = try {
                        model(code)
                    } catch (_: Exception) {
                        synchronized(this) {
                            if (state === run) {
                                activeAttempt = 0L
                                save(JSONObject(status()).put("phase", "failed").put("code", "model-corrupt").put("message", code))
                            }
                        }
                        return
                    }
                    inputs.put(file.absolutePath)
                }
            }
            val scratch = dir.resolve("scratch").apply { mkdirs() }
            val request = JSONObject().put("inputs", inputs).put("scratch", scratch.absolutePath)
                .put("memoryMb", availableMemoryBytes() / (1024 * 1024))
                .put("job", JSONObject().put("kind", run.getString("kind")).put("options", job.get("options")))
            synchronized(this) { if (state !== run) return }
            val response = runtime.execute(attempt, request) { completed, total ->
                synchronized(this) {
                    if (state === run) {
                        run.put("completed", completed).put("total", total)
                        notify(completed, total)
                    }
                }
            }
            synchronized(this) {
                if (state !== run) return
                activeAttempt = 0L
                val next = JSONObject(status())
                if (response.getString("type") == "error") {
                    save(next.put("phase", "failed").put("code", response.getString("code"))
                        .put("message", response.getString("message").take(2048)))
                } else {
                    check(response.getString("type") == "result")
                    val result = response.getJSONObject("result")
                    val output = result.get("output")
                    val size = if (output == JSONObject.NULL) 0L else dir.resultFile(result.getString("output")).length()
                    dir.resolve("result.json").publish(result.toString().toByteArray())
                    save(next.put("phase", "complete").put("size", size))
                }
                repeat(snapshots) { dir.resolve("input-$it").delete() }
            }
        } catch (_: Exception) {
            synchronized(this) {
                if (state === run) {
                    activeAttempt = 0L
                    save(JSONObject(status()).put("phase", "failed"))
                }
            }
        } finally {
            synchronized(this) {
                if (state === run && activeAttempt == attempt) activeAttempt = 0L
                if (id != key) dir.deleteRecursively()
            }
        }
    }

    companion object {
        private val attempts = AtomicLong(0L)

        fun result(root: File, id: String) = root.jobDirectory(id).let { it.readCompletedResult(root.readJobState(it)).first }
        fun output(root: File, id: String) = requireNotNull(root.jobDirectory(id).let { it.readCompletedResult(root.readJobState(it)).second })
    }
}
