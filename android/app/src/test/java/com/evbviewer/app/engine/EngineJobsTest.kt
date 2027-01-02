package com.evbviewer.app.engine

import com.evbviewer.app.ota.BootState
import com.evbviewer.app.ota.ManifestVerifier
import com.evbviewer.app.ota.SlotStore
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.nio.file.attribute.BasicFileAttributes
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class EngineJobsTest {
    @get:Rule val tmp = TemporaryFolder()
    private val id = UUID.randomUUID().toString()
    private val root get() = tmp.root.resolve("jobs")
    private val dir get() = root.resolve(id)
    private val availableMemoryBytes = { 731L * 1024 * 1024 + 512 }
    private val runtime = object : IEngineRuntime {
        var onProgress: () -> Unit = {}
        var output: String? = "nested/output.pdf"
        var memoryMb = 0L
        override fun cancel(attempt: Long) = Unit
        override fun setConcurrency(limit: Int) = Unit
        override fun execute(attempt: Long, request: JSONObject, progress: (Int, Int) -> Unit): JSONObject {
            val inputs = request.getJSONArray("inputs")
            val scratch = File(request.getString("scratch"))
            val result = scratch.resolve("nested/output.pdf")
            result.parentFile!!.mkdirs()
            assertEquals("images-to-pdf", request.getJSONObject("job").getString("kind"))
            assertEquals(2, request.getJSONObject("job").getJSONObject("options").getInt("pages"))
            memoryMb = request.optLong("memoryMb")
            result.writeText(File(inputs.getString(0)).readText())
            progress(1, 2)
            onProgress()
            result.appendText(File(inputs.getString(1)).readText())
            progress(2, 2)
            return JSONObject().put("type", "result").put("result",
                JSONObject().put("output", output ?: JSONObject.NULL).put("report", "done"))
        }
    }
    private fun service() = EngineJobs(root, runtime, availableMemoryBytes) { error("Unexpected model") }.also { it.recover() }
    private fun stage(kind: String = "images-to-pdf") {
        val staging = tmp.root.resolve("staging/$id")
        staging.mkdirs()
        staging.resolve("input-0").writeText("first")
        staging.resolve("input-1").writeText("second")
        staging.resolve("job.json").writeText("""{"kind":"$kind","options":{"pages":2},"count":2}""")
    }

    @Test fun restartsFromOriginalInputsOnlyAfterResumeAndRetainsOutputUntilAcknowledged() {
        val app = service()
        stage()
        app.submit(id)
        assertThrows(IllegalStateException::class.java) { app.submit(id) }
        assertThrows(IllegalStateException::class.java) { EngineJobs.output(root, id) }
        val state = dir.resolve("state.json")
        state.writeText(JSONObject(state.readText()).put("phase", "running").toString())
        dir.resolve("staging-1.part").writeText("partial")
        dir.resolve("scratch").mkdir()
        dir.resolve("scratch/checkpoint").writeText("keep")
        val restarted = service()
        assertFalse(dir.resolve("staging-1.part").exists())
        restarted.execute(id) { _, _ -> fail() }
        assertEquals("interrupted", JSONObject(restarted.status()).getString("reason"))
        assertEquals("keep", dir.resolve("scratch/checkpoint").readText())
        restarted.resume(id)
        val progress = mutableListOf<Int>()
        restarted.execute(id) { completed, total -> progress.add(100 * completed / total) }
        assertEquals(731L, runtime.memoryMb)
        assertEquals(listOf(50, 100), progress)
        val reconnected = service()
        assertEquals("complete", JSONObject(reconnected.status()).getString("phase"))
        assertFalse(reconnected.cancel(id)) // A stale notification cannot discard a published result.
        assertEquals("firstsecond", EngineJobs.output(root, id).readText())
        reconnected.acknowledge(id)
        reconnected.acknowledge(id)
        assertEquals("{}", service().status())
        assertFalse(dir.exists())
    }

    @Test fun restartFinishesInterruptedDisposalButKeepsAnUnmarkedJob() {
        val jobs = service()
        stage()
        jobs.submit(id)
        jobs.execute(id) { _, _ -> }
        val metadata = dir.resolve("state.json")
        val saved = tmp.root.resolve("saved-state")
        assertTrue(metadata.renameTo(saved))
        val dotId = UUID.randomUUID().toString()
        val dotDiscarded = root.resolve(".${dotId.drop(1)}")
        assertTrue(dotDiscarded.mkdirs())
        // The process stopped just after renaming a complete job in place. Its state still says complete.
        dir.copyRecursively(dotDiscarded)
        dotDiscarded.resolve("state.json").writeText(JSONObject(saved.readText()).put("id", dotId).toString())
        // Also sweep a legacy .discarded folder left behind by earlier builds.
        val legacyId = UUID.randomUUID().toString()
        val legacyDiscarded = root.resolve(".discarded").resolve(legacyId)
        assertTrue(legacyDiscarded.mkdirs())
        dir.copyRecursively(legacyDiscarded)
        legacyDiscarded.resolve("state.json").writeText(JSONObject(saved.readText()).put("id", legacyId).toString())
        assertEquals("firstsecond", dotDiscarded.resolve("scratch/nested/output.pdf").readText())
        assertEquals("firstsecond", legacyDiscarded.resolve("scratch/nested/output.pdf").readText())
        assertEquals("{}", service().status())
        assertFalse(dotDiscarded.exists())
        assertFalse(root.resolve(".discarded").exists())
        assertEquals("firstsecond", dir.resolve("scratch/nested/output.pdf").readText())
        assertTrue(saved.renameTo(metadata))
        assertEquals(id, JSONObject(service().status()).getString("id"))
        assertEquals("firstsecond", EngineJobs.output(root, id).readText())
    }

    @Test fun failedRecursiveDeleteIsRetriedAfterCancellationAndAcknowledgement() {
        for (completed in listOf(false, true)) {
            val jobs = service()
            stage()
            jobs.submit(id)
            if (completed) jobs.execute(id) { _, _ -> } else jobs.pause(id, "interrupted")
            // A real child deletion fails after the in-place rename. Restore access for the second restart.
            val source = if (completed) EngineJobs.output(root, id) else {
                val scratch = dir.resolve("scratch").apply { mkdir() }
                dir.resolve("input-0").copyTo(scratch.resolve("checkpoint"))
            }
            val originalKey = Files.readAttributes(dir.toPath(), BasicFileAttributes::class.java).fileKey()
            val relative = source.canonicalFile.relativeTo(dir.canonicalFile)
            val pending = root.resolve(".${id.drop(1)}")
            val kept = pending.resolve(relative)
            val bytes = source.readBytes()
            try {
                org.junit.Assume.assumeTrue(source.parentFile!!.setWritable(false) && !source.parentFile!!.canWrite())
                if (completed) jobs.acknowledge(id) else assertTrue(jobs.cancel(id))
                assertFalse(dir.exists())
                assertEquals(listOf(pending.name), root.listFiles().orEmpty().map { it.name })
                assertEquals(id.length, pending.name.length)
                assertEquals(originalKey, Files.readAttributes(pending.toPath(), BasicFileAttributes::class.java).fileKey())
                assertArrayEquals(bytes, kept.readBytes())
                assertEquals("{}", service().status())
                assertArrayEquals(bytes, kept.readBytes())
            } finally {
                for (parent in listOf(source.parentFile, kept.parentFile)) {
                    if (parent!!.exists()) parent.setWritable(true)
                }
            }
            assertEquals("{}", service().status())
            assertFalse(pending.exists())
        }
    }

    @Test fun discardSucceedsWhenMkdirInRootIsRefused() {
        for (completed in listOf(false, true)) {
            val jobs = service()
            stage()
            jobs.submit(id)
            if (completed) jobs.execute(id) { _, _ -> } else jobs.pause(id, "interrupted")
            // Refuse mkdir(".discarded") in root; in-place dot rename allocates no directory and sweeps it.
            val refusedMkdir = root.resolve(".discarded").apply { writeText("no-mkdir") }
            if (completed) jobs.acknowledge(id) else assertTrue(jobs.cancel(id))
            assertFalse(dir.exists())
            assertFalse(refusedMkdir.exists())
            assertTrue(root.listFiles().orEmpty().isEmpty())
            assertEquals("{}", service().status())
        }
    }

    @Test fun recoversAndDiscardsV020FoldersWithoutMkdirAndSweepsLegacyDiscarded() {
        val completeId = UUID.randomUUID().toString()
        val pausedId = UUID.randomUUID().toString()
        val legacyId = UUID.randomUUID().toString()
        val interruptedId = UUID.randomUUID().toString()
        root.mkdirs()

        // 0.2.0 complete job folder with no .discarded directory in root.
        val completeDir = root.resolve(completeId).apply { mkdirs() }
        completeDir.resolve("scratch/nested").apply { mkdirs() }.resolve("output.pdf").writeText("firstsecond")
        completeDir.resolve("result.json").writeText(
            JSONObject().put("output", "nested/output.pdf").put("report", "done").toString(),
        )
        completeDir.resolve("staging-old.part").writeText("partial")
        completeDir.resolve("state.json").apply {
            writeText(
                JSONObject().put("id", completeId).put("kind", "images-to-pdf")
                    .put("phase", "complete").put("size", 11).toString(),
            )
            setLastModified(2_000L)
        }

        // Older 0.2.0 paused job folder.
        val pausedDir = root.resolve(pausedId).apply { mkdirs() }
        pausedDir.resolve("job.json").writeText("""{"kind":"ocr","options":{"models":["eng"]},"count":1}""")
        pausedDir.resolve("input-0").writeText("pdf-bytes")
        pausedDir.resolve("state.json").apply {
            writeText(
                JSONObject().put("id", pausedId).put("kind", "ocr")
                    .put("phase", "paused").put("reason", "interrupted").toString(),
            )
            setLastModified(1_000L)
        }

        // Leftover .discarded folder from 126177d46c and an interrupted dot-renamed folder.
        val legacyDir = root.resolve(".discarded").resolve(legacyId).apply { mkdirs() }
        legacyDir.resolve("state.json").writeText(
            JSONObject().put("id", legacyId).put("kind", "images-to-pdf").put("phase", "complete").put("size", 11).toString(),
        )
        legacyDir.resolve("scratch/nested").apply { mkdirs() }.resolve("output.pdf").writeText("stale")
        val interruptedDir = root.resolve(".${interruptedId.drop(1)}").apply { mkdirs() }
        interruptedDir.resolve("state.json").writeText(
            JSONObject().put("id", interruptedId).put("kind", "ocr").put("phase", "paused").toString(),
        )

        val recovered = service()
        assertFalse(root.resolve(".discarded").exists())
        assertFalse(interruptedDir.exists())
        assertFalse(completeDir.resolve("staging-old.part").exists())
        assertEquals(completeId, JSONObject(recovered.status()).getString("id"))
        assertEquals("firstsecond", EngineJobs.output(root, completeId).readText())

        // Refuse mkdir(".discarded") while discarding both recovered 0.2.0 jobs.
        root.resolve(".discarded").writeText("no-mkdir")
        recovered.acknowledge(completeId)
        assertFalse(completeDir.exists())
        assertFalse(root.resolve(".discarded").exists())
        assertEquals(pausedId, JSONObject(recovered.status()).getString("id"))

        root.resolve(".discarded").writeText("no-mkdir")
        assertTrue(recovered.cancel(pausedId))
        assertFalse(pausedDir.exists())
        assertFalse(root.resolve(".discarded").exists())
        assertTrue(root.listFiles().orEmpty().isEmpty())
        assertEquals("{}", service().status())
    }

    @Test fun failedDisposalMoveLeavesTheJobAvailableToDiscardAgain() {
        val jobs = service()
        stage()
        jobs.submit(id)
        jobs.execute(id) { _, _ -> }
        val obstruction = root.resolve(".${id.drop(1)}").apply {
            mkdirs()
            resolve("busy").writeText("busy")
        }
        assertThrows(java.io.IOException::class.java) { jobs.acknowledge(id) }
        assertEquals(id, JSONObject(jobs.status()).getString("id"))
        assertEquals("firstsecond", EngineJobs.output(root, id).readText())
        assertTrue(obstruction.deleteRecursively())
        jobs.acknowledge(id)
        assertFalse(dir.exists())
        assertEquals("{}", service().status())
    }

    @Test fun failedInitialStateWriteKeepsInputsOutOfJobRecovery() {
        val jobs = service()
        stage()
        val staged = tmp.root.resolve("staging/$id")
        assertTrue(staged.resolve("state.json").mkdir())
        assertThrows(java.io.IOException::class.java) { jobs.submit(id) }
        assertFalse(dir.exists())
        assertEquals("first", staged.resolve("input-0").readText())
        assertEquals("{}", service().status())
    }

    @Test fun cancellationWinsAgainstLateWrites() {
        val jobs = service()
        stage()
        jobs.submit(id)
        runtime.onProgress = { assertTrue(jobs.cancel(id)) }
        jobs.execute(id) { _, _ -> }
        assertFalse(jobs.cancel(id))
        assertEquals("{}", service().status())
        assertFalse(dir.exists())
    }

    @Test fun refusesMalformedJobsAndNeverExposesPartialOrEscapedResults() {
        val jobs = service()
        assertThrows(IllegalArgumentException::class.java) { jobs.submit("../escape") }
        stage("unsupported")
        assertThrows(IllegalArgumentException::class.java) { jobs.submit(id) }
        stage()
        jobs.submit(id)
        runtime.output = "../input-0"
        jobs.execute(id) { _, _ -> }
        assertEquals("failed", JSONObject(jobs.status()).getString("phase"))
        assertThrows(IllegalStateException::class.java) { EngineJobs.output(root, id) }
    }

    @Test fun pausedJobKeepsItsSnapshotAndCanCompleteWithOnlyAReport() {
        val jobs = service()
        stage()
        jobs.submit(id)
        runtime.onProgress = { jobs.pause(id, "thermal") }
        jobs.execute(id) { _, _ -> }
        assertEquals("paused", JSONObject(jobs.status()).getString("phase"))
        assertThrows(IllegalStateException::class.java) { EngineJobs.output(root, id) }
        runtime.onProgress = {}
        runtime.output = null
        jobs.resume(id)
        jobs.execute(id) { _, _ -> }
        assertEquals(0, JSONObject(jobs.status()).getInt("size"))
        assertEquals("done", EngineJobs.result(root, id).getString("report"))
        jobs.acknowledge(id)
        assertFalse(dir.exists())
    }

    @Test fun ocrReusesTheVerifiedModelsInRequestOrderAndOnlyDiscardsTheSnapshot() {
        val store = tmp.newFolder("ocr-models")
        val codes = listOf("ell", "grc")
        codes.forEach { store.resolve(it).writeText(it) }
        val ocr = object : IEngineRuntime {
            override fun cancel(attempt: Long) = Unit
            override fun setConcurrency(limit: Int) = Unit
            override fun execute(attempt: Long, request: JSONObject, progress: (Int, Int) -> Unit): JSONObject {
                val inputs = request.getJSONArray("inputs")
                assertEquals(3, inputs.length())
                assertEquals("first", File(inputs.getString(0)).readText())
                codes.forEachIndexed { index, code ->
                    assertEquals(store.resolve(code), File(inputs.getString(index + 1)))
                }
                return JSONObject("""{"type":"result","result":{"output":null,"report":{"recognizedPages":0}}}""")
            }
        }
        val jobs = EngineJobs(root, ocr, availableMemoryBytes) { code -> store.resolve(code).also { require(it.isFile) } }
        val staging = tmp.root.resolve("staging/$id")
        staging.mkdirs()
        staging.resolve("input-0").writeText("first")
        staging.resolve("job.json").writeText("""{"kind":"ocr","options":{"models":["ell","grc"]},"count":1}""")
        jobs.submit(id)
        jobs.execute(id) { _, _ -> }
        assertEquals("complete", JSONObject(jobs.status()).getString("phase"))
        assertFalse(dir.resolve("input-0").exists())
        jobs.acknowledge(id)
        codes.forEach { assertEquals(it, store.resolve(it).readText()) }
    }

    @Test fun ocrReportsCorruptModelWithoutInvokingRuntimeAndPreservesPause() {
        var executed = false
        val ocr = object : IEngineRuntime {
            override fun cancel(attempt: Long) = Unit
            override fun setConcurrency(limit: Int) = Unit
            override fun execute(attempt: Long, request: JSONObject, progress: (Int, Int) -> Unit): JSONObject {
                executed = true
                return JSONObject("""{"type":"result","result":{"output":null,"report":{"recognizedPages":0}}}""")
            }
        }
        val jobs = EngineJobs(root, ocr, availableMemoryBytes) { code ->
            throw IllegalArgumentException("corrupt $code")
        }
        val staging = tmp.root.resolve("staging/$id")
        staging.mkdirs()
        staging.resolve("input-0").writeText("pdf-bytes")
        staging.resolve("job.json").writeText("""{"kind":"ocr","options":{"models":["eng"]},"count":1}""")
        jobs.submit(id)
        jobs.execute(id) { _, _ -> fail() }

        assertFalse(executed)
        val failed = JSONObject(jobs.status())
        assertEquals("failed", failed.getString("phase"))
        assertEquals("model-corrupt", failed.getString("code"))
        assertEquals("eng", failed.getString("message"))
        assertTrue(dir.resolve("input-0").isFile)
        jobs.acknowledge(id)
        assertFalse(dir.exists())

        val pausedId = UUID.randomUUID().toString()
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val pausedJobs = EngineJobs(root, ocr, availableMemoryBytes) { code ->
            entered.countDown()
            assertTrue(release.await(5, TimeUnit.SECONDS))
            throw IllegalArgumentException("corrupt $code")
        }
        val pausedStaging = tmp.root.resolve("staging/$pausedId").apply { mkdirs() }
        pausedStaging.resolve("input-0").writeText("pdf-bytes")
        pausedStaging.resolve("job.json").writeText("""{"kind":"ocr","options":{"models":["eng"]},"count":1}""")
        pausedJobs.submit(pausedId)

        val worker = Thread { pausedJobs.execute(pausedId) { _, _ -> fail() } }
        worker.start()
        assertTrue(entered.await(5, TimeUnit.SECONDS))
        assertTrue(pausedJobs.pause(pausedId, "saver"))
        release.countDown()
        worker.join(5_000)
        assertFalse(worker.isAlive)
        assertFalse(executed)

        val paused = JSONObject(pausedJobs.status())
        assertEquals("paused", paused.getString("phase"))
        assertEquals("saver", paused.getString("reason"))
        assertFalse(paused.has("code"))
        assertTrue(pausedJobs.cancel(pausedId))
    }

    @Test fun modelImportChecksBytesAndDigestBeforePublicationAndOnReuse() {
        val pins = JSONObject().put("eng", JSONObject().put("size", 3).put("sha256",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
        val store = ModelStore(tmp.root, pins)
        assertNull(store.installed("eng"))
        store.install("eng", "abc".byteInputStream())
        for (invalid in listOf("xyz", "ab", "abc!")) {
            assertThrows(IllegalArgumentException::class.java) { store.install("eng", invalid.byteInputStream()) }
        }
        assertEquals(store.verified("eng"), store.installed("eng"))
        assertEquals("abc", store.verified("eng").readText())
        assertThrows(IllegalArgumentException::class.java) { store.installed("../eng") }
        assertThrows(IllegalArgumentException::class.java) { store.verified("../eng") }
        store.verified("eng").writeText("xyz")
        assertNotNull(store.installed("eng"))
        assertThrows(IllegalArgumentException::class.java) { store.verified("eng") }
        store.installed("eng")!!.writeText("ab")
        assertNull(store.installed("eng"))
    }

    @Test fun pauseDuringOcrModelVerificationSkipsRuntimeAndAllowsFreshResume() {
        val store = tmp.newFolder("ocr-models-pause")
        store.resolve("eng").writeText("model-bytes")
        val enteredVerification = CountDownLatch(1)
        val releaseVerification = CountDownLatch(1)
        val executedAttempts = mutableListOf<Long>()
        val cancelledAttempts = mutableListOf<Long>()
        val ocr = object : IEngineRuntime {
            override fun cancel(attempt: Long) { synchronized(cancelledAttempts) { cancelledAttempts.add(attempt) } }
            override fun setConcurrency(limit: Int) = Unit
            override fun execute(attempt: Long, request: JSONObject, progress: (Int, Int) -> Unit): JSONObject {
                synchronized(executedAttempts) { executedAttempts.add(attempt) }
                return JSONObject("""{"type":"result","result":{"output":null,"report":{"recognizedPages":1}}}""")
            }
        }
        var blockVerification = true
        val jobs = EngineJobs(root, ocr, availableMemoryBytes) { code ->
            if (blockVerification) {
                enteredVerification.countDown()
                assertTrue(releaseVerification.await(5, TimeUnit.SECONDS))
            }
            store.resolve(code).also { require(it.isFile) }
        }
        val staging = tmp.root.resolve("staging/$id")
        staging.mkdirs()
        staging.resolve("input-0").writeText("pdf-bytes")
        staging.resolve("job.json").writeText("""{"kind":"ocr","options":{"models":["eng"]},"count":1}""")
        jobs.submit(id)

        val worker = Thread { jobs.execute(id) { _, _ -> } }
        worker.start()
        assertTrue(enteredVerification.await(5, TimeUnit.SECONDS))
        assertEquals("running", JSONObject(jobs.status()).getString("phase"))
        assertTrue(jobs.pause(id, "saver"))
        releaseVerification.countDown()
        worker.join(5_000)
        assertFalse(worker.isAlive)

        assertEquals(1, cancelledAttempts.size)
        assertTrue(cancelledAttempts[0] > 0L)
        assertTrue(executedAttempts.isEmpty())
        assertEquals("paused", JSONObject(jobs.status()).getString("phase"))
        assertEquals("saver", JSONObject(jobs.status()).getString("reason"))
        assertTrue(dir.resolve("input-0").isFile)

        blockVerification = false
        jobs.resume(id)
        jobs.execute(id) { _, _ -> }
        assertEquals(1, executedAttempts.size)
        assertTrue(executedAttempts[0] > cancelledAttempts[0])
        assertEquals("complete", JSONObject(jobs.status()).getString("phase"))
        jobs.acknowledge(id)
        assertFalse(dir.exists())
    }

    @Test fun unreadableJobsStayOnDiskWithoutBlockingTheSlot() {
        // 1. Corrupt state.json must not crash recovery or block new jobs.
        val corruptId = UUID.randomUUID().toString()
        val corruptDir = root.resolve(corruptId).apply { mkdirs() }
        corruptDir.resolve("state.json").writeText("{not-json")
        val afterCorrupt = service()
        assertEquals("{}", afterCorrupt.status())
        assertTrue(corruptDir.exists())

        // 2. Complete job missing result.json cannot be read by engineStatus and must not deadlock the slot.
        val missingResultId = UUID.randomUUID().toString()
        val missingResultDir = root.resolve(missingResultId).apply { mkdirs() }
        missingResultDir.resolve("state.json").writeText(
            JSONObject().put("id", missingResultId).put("kind", "ocr").put("phase", "complete").toString(),
        )
        val afterMissingResult = service()
        assertEquals("{}", afterMissingResult.status())
        assertTrue(missingResultDir.exists())

        // 3. Complete job whose declared output file is missing must not deadlock the slot.
        val missingOutputId = UUID.randomUUID().toString()
        val missingOutputDir = root.resolve(missingOutputId).apply { mkdirs() }
        missingOutputDir.resolve("state.json").writeText(
            JSONObject().put("id", missingOutputId).put("kind", "images-to-pdf").put("phase", "complete").toString(),
        )
        missingOutputDir.resolve("result.json").writeText(
            JSONObject().put("output", "nested/missing.pdf").put("report", JSONObject()).toString(),
        )
        val afterMissingOutput = service()
        assertEquals("{}", afterMissingOutput.status())
        assertTrue(missingOutputDir.exists())

        // Slot is free to accept a new job.
        stage()
        afterMissingOutput.submit(id)
        assertEquals("queued", JSONObject(afterMissingOutput.status()).getString("phase"))
    }

    @Test fun olderJobsRemainAvailableAfterTheNewestIsResolved() {
        val olderId = UUID.randomUUID().toString()
        val newerId = UUID.randomUUID().toString()
        val olderDir = root.resolve(olderId).apply { mkdirs() }
        val newerDir = root.resolve(newerId).apply { mkdirs() }
        val olderState = olderDir.resolve("state.json").apply {
            writeText(JSONObject().put("id", olderId).put("kind", "ocr").put("phase", "paused").toString())
            setLastModified(1_000L)
        }
        val newerState = newerDir.resolve("state.json").apply {
            writeText(JSONObject().put("id", newerId).put("kind", "ocr").put("phase", "paused").toString())
            setLastModified(2_000L)
        }
        assertTrue(olderState.lastModified() < newerState.lastModified())

        val recovered = service()
        assertEquals(newerId, JSONObject(recovered.status()).getString("id"))
        assertTrue(olderDir.exists())
        assertTrue(newerDir.exists())
        assertTrue(recovered.cancel(newerId))
        assertEquals(olderId, JSONObject(recovered.status()).getString("id"))
    }

    @Test fun retriesUnavailableMetadataWithoutLosingTheOnlyFinishedCopy() {
        val app = service()
        stage()
        app.submit(id)
        app.execute(id) { _, _ -> }
        val output = EngineJobs.output(root, id)
        assertFalse(dir.resolve("input-0").exists())
        for (name in listOf("state.json", "result.json")) {
            val file = dir.resolve(name)
            val saved = tmp.root.resolve(name)
            assertTrue(file.renameTo(saved))
            val restarted = service()
            assertEquals("firstsecond", output.readText())
            assertTrue(saved.renameTo(file))
            assertEquals(id, JSONObject(restarted.status()).getString("id"))
            assertEquals("firstsecond", EngineJobs.output(root, id).readText())
        }
        service().acknowledge(id)
        assertFalse(dir.exists())
    }

    @Test fun metadataAloneCannotProveACompleteResult() {
        val app = service()
        stage()
        app.submit(id)
        app.execute(id) { _, _ -> }
        val output = EngineJobs.output(root, id)
        val result = dir.resolve("result.json")
        val valid = result.readText()
        for (bad in listOf(
            JSONObject(valid).apply { remove("report") },
            JSONObject(valid).apply { remove("output") },
            JSONObject(valid).put("output", JSONObject.NULL),
        )) {
            result.writeText(bad.toString())
            assertEquals("{}", service().status())
            assertEquals("firstsecond", output.readText())
        }
        result.writeText(valid)
        output.writeText("first")
        assertEquals("{}", service().status())
        assertEquals("first", output.readText())
        output.appendText("second")
        assertEquals(id, JSONObject(service().status()).getString("id"))
    }

    @Test fun modelInstallCleansStalePartFilesLeftByKilledImport() {
        val pins = JSONObject().put("eng", JSONObject().put("size", 3).put("sha256",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
        val modelDir = tmp.newFolder("ocr-models-part")
        val stale = modelDir.resolve("staging-killed.part").apply { writeText("partial-model") }
        val store = ModelStore(modelDir, pins)
        store.install("eng", "abc".byteInputStream())
        assertFalse(stale.exists())
        assertEquals("abc", store.verified("eng").readText())
    }

    @Test fun resultAndOutputEnforceCompleteMetadataAndExactOutputSize() {
        val app = service()
        stage()
        app.submit(id)
        app.execute(id) { _, _ -> }
        val output = EngineJobs.output(root, id)
        val stateFile = dir.resolve("state.json")
        val resultFile = dir.resolve("result.json")
        val validState = stateFile.readText()
        val validResult = resultFile.readText()

        // Truncated output must be rejected by both result() and output().
        output.writeText("first")
        assertThrows(IllegalArgumentException::class.java) { EngineJobs.result(root, id) }
        assertThrows(IllegalArgumentException::class.java) { EngineJobs.output(root, id) }
        output.writeText("firstsecond")

        // Missing report or null output with non-zero size must be rejected.
        for (bad in listOf(
            JSONObject(validResult).apply { remove("report") },
            JSONObject(validResult).put("output", JSONObject.NULL),
        )) {
            resultFile.writeText(bad.toString())
            assertThrows(IllegalArgumentException::class.java) { EngineJobs.result(root, id) }
            assertThrows(IllegalArgumentException::class.java) { EngineJobs.output(root, id) }
        }
        resultFile.writeText(validResult)

        // Mismatched id or unknown kind in state.json must be rejected.
        for (bad in listOf(
            JSONObject(validState).put("id", UUID.randomUUID().toString()),
            JSONObject(validState).put("kind", "unknown-kind"),
        )) {
            stateFile.writeText(bad.toString())
            assertThrows(IllegalArgumentException::class.java) { EngineJobs.result(root, id) }
            assertThrows(IllegalArgumentException::class.java) { EngineJobs.output(root, id) }
        }
        stateFile.writeText(validState)
        assertEquals("firstsecond", EngineJobs.output(root, id).readText())
    }

    @Test fun failedSlotStorePersistLeavesNoStagingFilesBehind() {
        val otaRoot = tmp.newFolder("ota-publish-fail")
        assertTrue(otaRoot.resolve("state.json").mkdir())
        val store = SlotStore(otaRoot, ManifestVerifier("")) { _, _ -> }
        assertThrows(IOException::class.java) { store.persist(BootState()) }
        assertEquals(listOf("state.json"), otaRoot.listFiles().orEmpty().map { it.name })
    }
}
