package com.evbviewer.app.engine

import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.nio.file.Files
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.util.UUID
import java.util.concurrent.CancellationException
import org.json.JSONObject

internal enum class Kind { OCR, SCAN_CLEANUP, PAGE_OPS }
internal enum class Phase { QUEUED, RUNNING, COMPLETE, ACKNOWLEDGED, CANCELLED, FAILED }

internal data class Job(val id: String, val kind: Kind, val options: JSONObject, val input: File)

// execute owns the entire document operation, including all page scheduling
// and assembly. It must be safe to replay from its original immutable input.
internal interface IEngineRuntime {
    val supported: Set<Kind>
    fun execute(job: Job, output: OutputStream, progress: (Int) -> Unit)
    fun cancel(id: String)
}

internal fun File.publish(write: (OutputStream) -> Unit) {
    val staging = File.createTempFile("staging-", ".part", parentFile)
    try {
        FileOutputStream(staging).use {
            write(it)
            it.fd.sync()
        }
        Files.move(staging.toPath(), toPath(), ATOMIC_MOVE)
    } finally {
        staging.delete()
    }
}

// Only EngineService mutates the journal. A crash before COMPLETE leaves
// output inaccessible and the job replayable; acknowledgement precedes GC.
internal class EngineJobs(private val root: File, private val runtime: IEngineRuntime) {
    private var active: String? = null
    private var cancelled = false

    private fun directory(id: String): File {
        require(UUID.fromString(id).toString() == id)
        return File(root, id)
    }

    private fun state(id: String) = File(directory(id), "state.json")
    private fun read(id: String) = JSONObject(state(id).readText())
    private fun save(id: String, data: JSONObject, phase: Phase) {
        data.put("phase", phase.name)
        state(id).publish { it.write(data.toString().toByteArray()) }
    }

    private fun ids(vararg phases: Phase) = root.listFiles().orEmpty()
        .filter { it.isDirectory && File(it, "state.json").isFile }
        .map { it.name }
        .filter { id -> runCatching { Phase.valueOf(read(id).getString("phase")) in phases }.getOrDefault(false) }
        .sorted()

    @Synchronized fun status(id: String): String = read(id).toString()
    @Synchronized fun pending() = ids(Phase.COMPLETE)
    @Synchronized fun ready() = ids(Phase.QUEUED, Phase.RUNNING)

    fun submit(id: String, kind: Kind, options: String, source: InputStream, bytes: Long) {
        require(kind in runtime.supported) { "Engine has not passed the D2 parity gate" }
        require(bytes > 0 && options.toByteArray().size <= 64 * 1024)
        val data = JSONObject().put("id", id).put("kind", kind.name).put("options", JSONObject(options)).put("percent", 0)
        val dir = directory(id)
        root.mkdirs()
        val staging = Files.createTempDirectory(root.toPath(), "input-").toFile()
        try {
            File(staging, "input").publish { check(source.copyTo(it, 64 * 1024) == bytes) }
            synchronized(this) {
                require(!dir.exists()) { "Duplicate job" }
                check(staging.renameTo(dir))
                save(id, data, Phase.QUEUED)
            }
        } finally {
            staging.deleteRecursively()
        }
    }

    // Invoked once at service creation, before binding clients.
    fun recover() {
        root.listFiles().orEmpty().filter { it.isDirectory }.forEach { dir ->
            if (dir.name.startsWith("input-") || !File(dir, "state.json").isFile) {
                dir.deleteRecursively()
            } else {
                dir.listFiles().orEmpty().filter { it.extension == "part" }.forEach { it.delete() }
            }
        }
    }

    fun execute(id: String, notify: (Int) -> Unit) {
        val data = synchronized(this) {
            check(active == null)
            if (!state(id).exists()) return
            val value = read(id)
            if (Phase.valueOf(value.getString("phase")) !in setOf(Phase.QUEUED, Phase.RUNNING)) return
            val kind = Kind.valueOf(value.getString("kind"))
            if (kind !in runtime.supported) return
            save(id, value.put("percent", 0), Phase.RUNNING)
            cancelled = false
            active = id
            value
        }
        val dir = directory(id)
        try {
            val job = Job(id, Kind.valueOf(data.getString("kind")), data.getJSONObject("options"), File(dir, "input"))
            val output = File(dir, "output")
            output.publish { stream ->
                runtime.execute(job, stream) { percent ->
                    synchronized(this) {
                        if (active != id || cancelled) throw CancellationException()
                        require(percent in 0..100)
                        if (percent > data.getInt("percent")) {
                            save(id, data.put("percent", percent), Phase.RUNNING)
                            notify(percent)
                        }
                    }
                }
            }
            synchronized(this) {
                if (!cancelled) {
                    check(output.length() > 0)
                    save(id, data.put("percent", 100), Phase.COMPLETE)
                    job.input.delete()
                }
            }
        } catch (error: Exception) {
            synchronized(this) {
                if (!cancelled) save(id, data.put("failure", error.javaClass.simpleName), Phase.FAILED)
            }
        } finally {
            synchronized(this) { active = null }
        }
    }

    fun cancel(id: String): Boolean {
        val running = synchronized(this) {
            if (!state(id).exists()) return false
            val data = read(id)
            if (Phase.valueOf(data.getString("phase")) !in setOf(Phase.RUNNING, Phase.QUEUED)) return false
            save(id, data, Phase.CANCELLED)
            (active == id).also { if (it) cancelled = true }
        }
        if (running) runtime.cancel(id)
        return true
    }

    @Synchronized fun acknowledge(id: String) {
        val data = read(id)
        if (data.getString("phase") == Phase.ACKNOWLEDGED.name) return
        require(data.getString("phase") == Phase.COMPLETE.name)
        save(id, data, Phase.ACKNOWLEDGED)
    }

    @Synchronized fun prune() = ids(Phase.ACKNOWLEDGED, Phase.CANCELLED, Phase.FAILED)
        .count { it != active && directory(it).deleteRecursively() }

    companion object {
        fun output(root: File, id: String): File {
            require(UUID.fromString(id).toString() == id)
            val dir = File(root, id)
            check(JSONObject(File(dir, "state.json").readText()).getString("phase") == Phase.COMPLETE.name)
            return File(dir, "output")
        }
    }
}
