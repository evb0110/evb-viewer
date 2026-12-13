package com.evbviewer.app.engine

import java.io.File
import java.io.OutputStream
import java.util.UUID
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class EngineJobsTest {
    @get:Rule val tmp = TemporaryFolder()
    private val id = UUID.randomUUID().toString()
    private val input = "original".toByteArray()

    private class TestRuntime : IEngineRuntime {
        override var supported = setOf(Kind.OCR)
        var cancelled: String? = null
        var onProgress: () -> Unit = {}
        override fun cancel(id: String) { cancelled = id }
        override fun execute(job: Job, output: OutputStream, progress: (Int) -> Unit) {
            check(job.options.getInt("page") == 2)
            job.input.inputStream().use { it.copyTo(output) }
            progress(50)
            onProgress()
            progress(100)
        }
    }

    private val runtime = TestRuntime()
    private fun service() = EngineJobs(tmp.root, runtime).also { it.recover() }
    private fun submit(jobs: EngineJobs, job: String = id, size: Long = input.size.toLong()) =
        jobs.submit(job, Kind.OCR, """{"page":2}""", input.inputStream(), size)

    @Test fun restartsFromOriginalInputAndRetainsOutputUntilAcknowledged() {
        val app = service()
        submit(app)
        assertThrows(IllegalArgumentException::class.java) { submit(app) }
        assertThrows(IllegalStateException::class.java) { EngineJobs.output(tmp.root, id) }
        // A process exit cannot run finally blocks: leave its last committed journal and partial file.
        val dir = File(tmp.root, id)
        val state = File(dir, "state.json")
        state.writeText(JSONObject(state.readText()).put("phase", "RUNNING").toString())
        File(dir, "staging-1.part").writeText("partial")
        File(dir, "output").writeText("incomplete")
        val restarted = service()
        assertFalse(File(dir, "staging-1.part").exists())
        assertEquals(listOf(id), restarted.ready())
        val progress = mutableListOf<Int>()
        restarted.execute(id) { progress.add(it) }
        assertEquals(listOf(50, 100), progress)
        val reconnected = service()
        assertTrue(reconnected.ready().isEmpty())
        assertEquals(listOf(id), reconnected.pending())
        assertArrayEquals(input, EngineJobs.output(tmp.root, id).readBytes())
        assertEquals(0, reconnected.prune())
        reconnected.acknowledge(id)
        reconnected.acknowledge(id)
        assertTrue(service().pending().isEmpty())
        assertEquals(1, reconnected.prune())
        assertFalse(dir.exists())
    }

    @Test fun cancellationWinsAgainstLateWrites() {
        val jobs = service()
        submit(jobs)
        runtime.onProgress = { assertTrue(jobs.cancel(id)) }
        jobs.execute(id) {}
        assertEquals(id, runtime.cancelled)
        assertEquals("CANCELLED", JSONObject(jobs.status(id)).getString("phase"))
        assertFalse(jobs.cancel(id))
        assertTrue(service().pending().isEmpty())
        assertThrows(IllegalStateException::class.java) { EngineJobs.output(tmp.root, id) }
        assertEquals(1, jobs.prune())
    }

    @Test fun refusesMalformedOrUnqualifiedJobsAndNeverExposesPartialResults() {
        val jobs = service()
        assertThrows(IllegalArgumentException::class.java) { submit(jobs, "../escape") }
        assertThrows(IllegalStateException::class.java) { submit(jobs, size = 200) }
        runtime.supported = emptySet()
        assertThrows(IllegalArgumentException::class.java) { submit(jobs) }
        assertTrue(jobs.ready().isEmpty())
        runtime.supported = setOf(Kind.OCR)
        submit(jobs)
        runtime.onProgress = { error("worker failed") }
        jobs.execute(id) {}
        assertEquals("FAILED", JSONObject(jobs.status(id)).getString("phase"))
        assertTrue(jobs.pending().isEmpty())
        assertFalse(File(tmp.root, "$id/output").exists())
    }

    @Test fun modelImportChecksBytesAndDigestBeforePublicationAndOnReuse() {
        val pins = JSONObject().put("eng", JSONObject().put("size", 3).put("sha256",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
        val store = ModelStore(tmp.root, pins)
        store.install("eng", "abc".byteInputStream())
        for (invalid in listOf("xyz", "ab", "abc!")) {
            assertThrows(IllegalArgumentException::class.java) { store.install("eng", invalid.byteInputStream()) }
        }
        assertEquals("abc", store.verified("eng").readText())
        assertThrows(IllegalArgumentException::class.java) { store.verified("../eng") }
        store.verified("eng").writeText("xyz")
        assertThrows(IllegalArgumentException::class.java) { store.verified("eng") }
    }
}
