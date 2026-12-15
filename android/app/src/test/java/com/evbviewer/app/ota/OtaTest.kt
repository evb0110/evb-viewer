package com.evbviewer.app.ota

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.nio.file.Files
import java.security.GeneralSecurityException
import java.util.zip.GZIPOutputStream
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class OtaTest {
    @get:Rule val tmp = TemporaryFolder()
    private val fixture = JSONObject(generateSequence(File("").absoluteFile) { it.parentFile }
        .map { File(it, "tests/fixtures/android/ota/vectors.json") }.first { it.isFile }.readText())
    private val body = fixture.getString("body").toByteArray()
    private val verifier = ManifestVerifier("test:" + fixture.getString("key"))
    private fun vector(id: String): Bundle {
        val vector = fixture.getJSONObject("vectors").getJSONObject(id)
        return verifier.verify(vector.getString("raw").toByteArray(), vector.getJSONObject("signature").toString().toByteArray())
    }
    private val bundle = vector("valid")
    private val embedded = Runtime("0.1.459", 1, 124, 1, setOf(1))
    private fun store() = SlotStore(tmp.root, verifier) { source, target -> Files.createLink(target.toPath(), source.toPath()) }
    private fun boot(runtime: Runtime = embedded) = store().select(runtime, runtime.code, 1, 124).first

    private fun feed(payload: ByteArray = body, fallback: Boolean = false) = object : Artifacts {
        override fun blob(asset: Asset, consume: (InputStream) -> Unit) {
            if (fallback) throw IOException("mirror unavailable")
            val output = ByteArrayOutputStream()
            GZIPOutputStream(output).use { it.write(payload) }
            consume(output.toByteArray().inputStream())
        }
        override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) {
            val output = ByteArrayOutputStream()
            ZipOutputStream(output).use {
                it.putNextEntry(ZipEntry("index.html"))
                it.write(payload)
            }
            consume(output.toByteArray().inputStream())
        }
    }

    private inner class SignedChannel(
        val payload: ByteArray = body,
        val unavailable: Boolean = false,
        val vectorId: String = "valid",
    ) : UpdateChannel {
        var failRecheck = false
        var withdrawn = false
        var withdrawDuringTransfer = false
        var requests = 0
        var rechecks = 0
        override fun latest(allowMirror: Boolean): String? {
            if (!allowMirror) {
                rechecks++
                if (failRecheck) throw IOException("rollout unavailable")
            }
            return if (withdrawn) null else bundle.runtime.version
        }
        override fun manifest(version: String): Bundle = vector(vectorId).also { assertEquals(version, it.runtime.version) }
        override fun blob(asset: Asset, consume: (InputStream) -> Unit) {
            requests++
            feed(payload, unavailable).blob(asset, consume)
            if (withdrawDuringTransfer) withdrawn = true
        }
        override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) = fail("unexpected full download")
    }

    private fun check(
        channel: UpdateChannel,
        shell: Int = embedded.code,
        abi: Int = embedded.abi,
        webView: Int = embedded.minWebView,
        allowed: () -> Boolean = { true },
    ) = UpdateCheck(store(), channel, shell, abi, webView, allowed)

    @Test fun redeliveredDownloadRequiresTheSameSignedOfferAndCurrentRollout() {
        boot()
        val channel = SignedChannel()
        val request = DownloadRequest.from(UpdateOffer("available", bundle, apk = true))
        fun restore(ticket: DownloadRequest = request, abi: Int = embedded.abi, webView: Int = embedded.minWebView) =
            ticket.resolve(store(), channel, embedded.code, abi, webView)
        val restored = requireNotNull(restore())
        assertTrue(restored.apk)
        assertEquals(bundle.apk, restored.bundle?.apk)
        assertTrue(requireNotNull(restore(abi = 2)).apk)
        val web = request.copy(apk = false)
        assertFalse(requireNotNull(restore(web)).apk)
        assertNull(restore(web, abi = 2))
        assertNull(restore(webView = 123))
        assertNull(restore(request.copy(digest = "0".repeat(64))))
        channel.withdrawn = true
        assertNull(restore())
        channel.withdrawn = false
        val original = store().state()
        store().persist(original.copy(quarantined = setOf(request.version)))
        assertNull(restore())
        store().persist(original.copy(floor = bundle.apk.code + 10))
        assertNull(restore())
        store().persist(original.copy(writes = setOf(123)))
        assertNull(restore())
        assertEquals(0, channel.requests)
    }

    @Test fun onlyNativeApkRecoveryCanReplaceAQuarantinedOrProbationaryWorkspace() {
        boot()
        val request = DownloadRequest.from(UpdateOffer("available", bundle, apk = true), recovery = true)
        val channel = SignedChannel()
        fun restore(ticket: DownloadRequest = request) =
            ticket.resolve(store(), channel, embedded.code, embedded.abi, embedded.minWebView)
        val original = store().state()
        for (state in listOf(
            original.copy(quarantined = setOf(request.version)),
            original.copy(active = "A", pending = "A", candidate = request.version, bootAttempts = 1),
        )) {
            store().persist(state)
            assertTrue(requireNotNull(restore()).apk)
            assertNull(restore(request.copy(apk = false)))
            assertNull(restore(request.copy(recovery = false)))
            assertNull(restore(request.copy(digest = "0".repeat(64))))
            store().persist(state.copy(floor = bundle.apk.code + 10))
            assertNull(restore())
            store().persist(state.copy(writes = setOf(123)))
            assertNull(restore())
        }
    }

    @Test fun cancelledOrWithdrawnManualTransferNeverPublishesAndReusesVerifiedBlobs() {
        boot()
        val channel = SignedChannel()
        var cancelled = false
        val skipped = store().stage(bundle, channel, mayPublish = { !cancelled }) { _, _ -> cancelled = true }
        assertEquals(StageResult.WITHDRAWN, skipped)
        assertNull(store().state().pending)
        assertEquals(1, channel.requests)
        assertEquals(StageResult.STAGED, store().stage(bundle, channel) { _, _ -> })
        assertEquals(1, channel.requests)
        assertEquals("A", store().state().pending)
    }

    @Test fun recoveryProbeBindsTheFirstSignedTargetBeforeAcceptingPayloadBytes() {
        boot()
        val probe = DownloadRequest.recoveryProbe()
        val channel = SignedChannel()
        var target: String? = null
        var writes = 0
        fun recover(ticket: DownloadRequest = probe) = ticket.resolve(
            store(), channel, embedded.code, embedded.abi, embedded.minWebView,
            recoveryTarget = target, rememberRecovery = { writes++; target = it; true },
        )
        assertNull(recover(probe.copy(recovery = false)))
        assertNull(recover(probe.copy(apk = false)))
        channel.withdrawn = true
        assertNull(recover())
        assertNull(target)
        channel.withdrawn = false
        assertEquals(bundle.apk, recover()?.bundle?.apk)
        assertEquals(bundle.apk, recover()?.bundle?.apk)
        assertEquals(1, writes)
        target = probe.id + ":different-release"
        assertNull(recover())
        assertEquals(1, writes)
        // Only a new explicit recovery check can bind a different target.
        assertEquals(bundle.apk, recover(DownloadRequest.recoveryProbe())?.bundle?.apk)
        assertEquals(2, writes)
        assertEquals(0, channel.requests)
    }

    @Test fun cancellingAfterTheRolloutCheckWinsBeforeThePendingWrite() {
        boot()
        val channel = SignedChannel()
        val cancelled = PublicationGate()
        val result = store().stage(bundle, channel, publication = cancelled, mayPublish = {
            assertTrue(cancelled.claim())
            true
        }) { _, _ -> }
        assertEquals(StageResult.WITHDRAWN, result)
        assertNull(store().state().pending)
        val completed = PublicationGate()
        assertEquals(StageResult.STAGED, store().stage(bundle, channel, publication = completed) { _, _ -> })
        assertFalse(completed.claim())
        assertEquals("A", store().state().pending)
        assertEquals(1, channel.requests)
    }

    @Test fun unavailableDiskAndCompletedPartNeverStartAnotherNetworkRequest() {
        val apk = bundle.apk.copy(size = body.size.toLong(), hash = body.sha256())
        fun receive(file: File) = receivePackage(file, apk, { _, _ -> }) { _, _, _ -> fail("unexpected GET") }
        assertThrows(IOException::class.java) { receive(tmp.newFolder()) }
        val complete = tmp.newFile().apply { writeBytes(body) }
        receive(complete)
        assertArrayEquals(body, complete.readBytes())
    }

    @Test fun losingTheAssignedNetworkYieldsToTheSchedulerWithoutASecondConnection() {
        val apk = bundle.apk.copy(size = body.size.toLong(), hash = body.sha256())
        val part = tmp.newFile().apply { writeBytes(body.copyOfRange(0, 2)) }
        val attempts = mutableListOf<Pair<Boolean, Long>>()
        assertThrows(JobNetworkLost::class.java) {
            receivePackage(part, apk, { _, _ -> }) { mirror, offset, _ ->
                attempts.add(mirror to offset)
                throw JobNetworkLost(IOException("route removed"))
            }
        }
        assertEquals(listOf(false to 2L), attempts)
        assertArrayEquals(body.copyOfRange(0, 2), part.readBytes())
        receivePackage(part, apk, { _, _ -> }) { mirror, offset, consume ->
            attempts.add(mirror to offset)
            consume(body.copyOfRange(offset.toInt(), body.size).inputStream(), true)
        }
        assertEquals(listOf(false to 2L, false to 2L), attempts)
        assertTrue(part.matchesDigest(apk.size, apk.hash))
    }

    @Test fun fallbackResumesOnlyAfterReceivedBytesOrReplacesThemOnFullResponse() {
        val apk = bundle.apk.copy(size = body.size.toLong(), hash = body.sha256())
        for (partialResponse in listOf(true, false)) {
            val file = tmp.newFile()
            val received = mutableListOf<Long>()
            val offsets = mutableListOf<Long>()
            receivePackage(file, apk, { bytes, _ -> received.add(bytes) }) { mirror, offset, consume ->
                offsets.add(offset)
                if (!mirror) {
                    consume(object : java.io.ByteArrayInputStream(body, 0, 2) {
                        override fun read(buffer: ByteArray, off: Int, len: Int): Int {
                            if (available() == 0) throw IOException("interrupted socket")
                            return super.read(buffer, off, len)
                        }
                    }, false)
                } else {
                    consume(body.copyOfRange(if (partialResponse) 2 else 0, body.size).inputStream(), partialResponse)
                }
            }
            assertEquals(listOf(0L, 2L), offsets)
            assertEquals(apk.size, received.last())
            assertArrayEquals(body, file.readBytes())
        }
    }

    @Test fun onlyAnExactPartialResponseCanAppendToTheSignedPackage() {
        assertTrue(resumesPackage(206, 42L, 100L, "bytes 42-99/100"))
        assertFalse(resumesPackage(200, 42L, 100L, null))
        for (header in listOf(null, "bytes 0-99/100", "bytes 42-98/100", "bytes 42-99/101")) {
            assertThrows(IllegalArgumentException::class.java) { resumesPackage(206, 42L, 100L, header) }
        }
        assertThrows(IllegalArgumentException::class.java) { resumesPackage(206, 0L, 100L, "bytes 0-99/100") }
    }

    @Test fun startupStagesVerifiedDeltaButLeavesRunningWorkspaceAloneUntilBoot() {
        boot()
        val channel = SignedChannel()
        val offer = check(channel).run(automatic = true, skipped = null)
        assertEquals("downloaded", offer.phase)
        assertEquals(bundle.runtime, offer.bundle?.runtime)
        assertEquals(1, channel.requests)
        assertEquals(1, channel.rechecks)
        val staged = store().state()
        assertEquals("apk", staged.active)
        assertEquals("A", staged.pending)
        assertEquals(0, staged.bootAttempts)
        assertArrayEquals(body, File(boot(), "index.html").readBytes())
        assertEquals(1, store().state().bootAttempts)
        assertEquals("idle", check(channel).run(true, null).phase)
        assertEquals("apk", store().state().lastGood)
    }

    @Test fun slowMetadataDoesNotGetAFreshBudgetOnFallback() {
        var now = 0L
        val deadline = MetadataDeadline { now }
        now += 14_900_000_000L
        assertEquals(100, deadline.remainingMs())
        now += 100_000_000L
        assertThrows(java.net.SocketTimeoutException::class.java) { deadline.remainingMs() }
    }

    @Test fun verifiedPackageWinsAfterRestartEvenIfWebAlreadyUpdated() {
        boot()
        val channel = SignedChannel()
        val update = check(channel)
        val version = bundle.runtime.version
        fun restored(automatic: Boolean = true, skipped: String? = null) =
            update.run(automatic, skipped, cachedApk = { it == bundle.apk })
        assertEquals("downloaded", restored().phase)
        assertTrue(restored().apk)
        assertTrue(restored(false).apk)
        assertEquals("no-update", restored(skipped = version).phase)
        assertEquals(0, channel.requests)
        assertNull(store().state().pending)
        // A user can request the APK after a background delta was staged.
        assertEquals("downloaded", update.run(true, null).phase)
        assertTrue(restored().apk)
        assertNull(store().state().pending)
        update.run(true, null)
        boot()
        store().persist(store().state().healthy(bundle.runtime))
        assertEquals("downloaded", restored().phase)
        channel.withdrawn = true
        assertEquals("no-update", restored().phase)
    }

    @Test fun backgroundTransferPublishesPreparationAndProgressAndYieldsToManualCheck() {
        boot()
        val channel = SignedChannel()
        val events = mutableListOf<Pair<Long, Long>>()
        var allow = true
        val update = check(channel) { allow }
        val result = update.run(true, null, onTransfer = { offer, received, total ->
            assertEquals(bundle.runtime, offer.bundle?.runtime)
            assertFalse(offer.apk)
            events.add(received to total)
            if (received > 0) allow = false
        })
        val size = bundle.assets.single().gzSize
        assertEquals(listOf(0L to 0L, size to size), events)
        assertEquals("available", result.phase)
        assertNull(store().state().pending)
        assertTrue(update.run(false, null).apk)
    }

    @Test fun explicitCheckOffersNativeUpgradeEvenAfterTheSameSignedOta() {
        boot()
        val channel = SignedChannel()
        val manual = check(channel).run(automatic = false, skipped = null)
        assertEquals("available", manual.phase)
        assertTrue(manual.apk)
        assertFalse(check(channel) { false }.run(true, null).apk)
        assertTrue(check(channel, abi = 2).run(true, null).apk)
        assertEquals(0, channel.requests)

        val staged = check(channel).run(true, null)
        assertEquals("downloaded", staged.phase)
        assertFalse(staged.apk)
        assertTrue(check(channel).run(false, null).apk)
        assertEquals("A", store().state().pending)
        boot()
        assertEquals("idle", check(channel).run(false, null).phase)
        store().persist(store().state().healthy(bundle.runtime))
        assertEquals("no-update", check(channel).run(true, null).phase)
        assertTrue(check(channel).run(false, null).apk)
        assertEquals("no-update", check(channel, shell = bundle.apk.code).run(false, null).phase)
        store().persist(store().state().copy(floor = bundle.apk.code + 10))
        assertEquals("no-update", check(channel).run(false, null).phase)
    }

    @Test fun receiptBridgeUpgradeRequiresTheApkAndPreventsSchemaOneRollback() {
        assertNull(boot())
        val downloads = SignedChannel()
        // Model the new native contract at the verified-manifest boundary.
        val next = bundle.runtime.copy(abi = 2, writes = 2, reads = setOf(1, 2))
        val channel = object : UpdateChannel by downloads {
            override fun manifest(version: String) = downloads.manifest(version).copy(runtime = next)
        }
        for (automatic in listOf(true, false)) {
            val offer = check(channel).run(automatic, skipped = null)
            assertEquals("available", offer.phase)
            assertTrue(offer.apk)
        }
        assertEquals(0, downloads.requests)
        assertNull(store().state().pending)
        assertNull(boot())
        assertEquals(setOf(1), store().state().writes)

        // Installing the APK can read v1, but even a crash before markHealthy
        // must not let an older workspace interpret data written by v2.
        assertEquals(null to next, store().select(next, next.code, next.abi, next.minWebView))
        assertEquals(setOf(1, 2), store().state().writes)
        assertThrows(IllegalArgumentException::class.java) { boot() }
        store().persist(store().state().healthy(next))
        assertEquals(setOf(2), store().state().writes)
        assertThrows(IllegalArgumentException::class.java) { boot() }
    }

    @Test fun automaticBudgetCountsOnlyUniqueMissingCompressedBytes() {
        boot()
        val channel = SignedChannel(vectorId = "generatedDash")
        val bytes = bundle.assets.single().gzSize
        fun checkBudget(limit: Long) = UpdateCheck(store(), channel, embedded.code, embedded.abi,
            embedded.minWebView, { true }, maxDeltaBytes = limit).run(true, null)
        assertEquals("available", checkBudget(bytes - 1).phase)
        assertEquals(0, channel.requests)
        assertNull(store().state().pending)
        // The signed manifest names the same blob twice. One copy fits exactly.
        assertEquals("downloaded", checkBudget(bytes).phase)
        assertEquals(1, channel.requests)
        assertTrue(store().cancelStaged(bundle.runtime.version))
        assertEquals("downloaded", checkBudget(0).phase)
        assertEquals(1, channel.requests)
        assertArrayEquals(body, File(boot(), "assets/-1_Z4qxW.js").readBytes())
    }

    @Test fun authoritativeRolloutFailureCannotPublishSilentlyButManualZipStillWorks() {
        boot()
        val channel = SignedChannel().apply { failRecheck = true }
        assertThrows(IOException::class.java) { check(channel).run(true, null) }
        assertEquals(1, channel.rechecks)
        assertNull(store().state().pending)
        assertNull(boot())
        val explicit = check(channel) { false }.run(automatic = false, skipped = bundle.runtime.version)
        assertEquals("available", explicit.phase)
        val manual = SlotStore(tmp.newFolder(), verifier) { src, dest -> Files.createLink(dest.toPath(), src.toPath()) }
        assertEquals(StageResult.STAGED, manual.stage(requireNotNull(explicit.bundle), feed(fallback = true)) { _, _ -> })
        assertArrayEquals(body, File(manual.publicDir("A"), "index.html").readBytes())
    }

    @Test fun explicitChecksNativeReleasesAndRestrictedNetworksNeverStartTransfers() {
        boot()
        val channel = SignedChannel()
        assertEquals("available", check(channel).run(false, null).phase)
        assertEquals("available", check(channel, abi = 2).run(true, null).phase)
        assertEquals("available", check(channel, shell = bundle.minShell - 1).run(true, null).phase)
        assertEquals("available", check(channel) { false }.run(true, null).phase)
        var connected = true
        assertEquals("available", check(channel) { connected.also { connected = false } }.run(true, null).phase)
        assertEquals("unsupported", check(channel, webView = 123).run(true, null).phase)
        assertEquals("no-update", check(channel).run(true, bundle.runtime.version).phase)
        val saved = store().state()
        store().persist(saved.copy(writes = setOf(3)))
        assertEquals("unsupported", check(channel).run(true, null).phase)
        store().persist(saved.copy(quarantined = setOf(bundle.runtime.version)))
        assertEquals("no-update", check(channel).run(true, null).phase)
        store().persist(saved.copy(floor = bundle.runtime.code))
        assertEquals("no-update", check(channel).run(true, null).phase)
        assertEquals(0, channel.requests)
        assertNull(store().state().pending)
    }

    @Test fun automaticTransferNeverFallsBackToZipOrPublishesCorruptOrWithdrawnBytes() {
        boot()
        assertEquals("available", check(SignedChannel(unavailable = true)).run(true, null).phase)
        assertThrows(IllegalArgumentException::class.java) {
            check(SignedChannel(ByteArray(body.size))).run(true, null)
        }
        val channel = SignedChannel().apply { withdrawDuringTransfer = true }
        assertEquals("no-update", check(channel).run(true, null).phase)
        assertEquals(1, channel.rechecks)
        assertNull(store().state().pending)
        assertNull(boot())
        channel.withdrawn = false
        assertEquals("downloaded", check(channel).run(true, null).phase)
        channel.withdrawn = true
        assertEquals("no-update", check(channel).run(true, null).phase)
        assertNull(boot())
    }

    @Test fun onlyTheMatchingEmbeddedDrillCanBootAtReservedCodeOne() {
        val name = "0.0.0-drill.123456789"
        val metadata = JSONObject(bundle.raw.decodeToString()).put("version", name)
        val drill = Runtime.fromEmbedded(metadata, 1, name)
        assertEquals(1, drill.code)
        assertEquals(name, drill.version)
        assertNull(boot(drill))
        assertEquals(1, store().state().floor)
        assertThrows(IllegalArgumentException::class.java) { Runtime.from(metadata) }
        assertThrows(IllegalArgumentException::class.java) { Runtime.fromEmbedded(metadata, 106110, name) }
        assertThrows(IllegalArgumentException::class.java) { Runtime.fromEmbedded(metadata, 1, "0.0.0-drill.2") }
        assertThrows(IllegalArgumentException::class.java) { versionCode(name) }
    }

    @Test fun authenticateExactBytesBeforeParsing() {
        assertEquals(106120, bundle.apk.code)
        assertThrows(GeneralSecurityException::class.java) {
            verifier.verify("invalid JSON".toByteArray(), bundle.signature)
        }
        assertThrows(GeneralSecurityException::class.java) {
            verifier.verify(bundle.raw + 32.toByte(), bundle.signature)
        }
        assertThrows(NoSuchElementException::class.java) {
            ManifestVerifier("").verify(bundle.raw, bundle.signature)
        }
        for (id in listOf("absolute", "traversal", "encoded")) {
            assertThrows(IllegalArgumentException::class.java) { vector(id) }
        }
    }

    @Test fun generatedNestedDashAssetIsNotAnArchiveOption() {
        val generated = vector("generatedDash")
        boot()
        store().stage(generated, feed()) { _, _ -> }
        assertArrayEquals(body, File(boot(), "assets/-1_Z4qxW.js").readBytes())
    }

    @Test fun digestAndSizeFailureNeverPublishPending() {
        assertNull(boot())
        val initial = store().state()
        for (payload in listOf(ByteArray(body.size), body + 0.toByte(), body.dropLast(1).toByteArray())) {
            assertThrows(IllegalArgumentException::class.java) {
                store().stage(bundle, feed(payload)) { _, _ -> }
            }
            assertEquals(initial, store().state())
            assertNull(boot())
        }
    }

    @Test fun twoProcessDeathsRollBackOnlyToCompatibleReader() {
        val compatible = embedded.copy(reads = setOf(1, 2))
        assertNull(boot(compatible))
        store().stage(bundle, feed(fallback = true)) { _, _ -> }
        repeat(2) {
            assertArrayEquals(body, File(boot(compatible), "index.html").readBytes())
            assertEquals(it + 1, store().state().bootAttempts)
        }
        assertNull(boot(compatible))
        assertEquals(setOf("0.1.612"), store().state().quarantined)
        assertThrows(IllegalArgumentException::class.java) { store().stage(bundle, feed()) { _, _ -> } }
    }

    @Test fun incompatibleRollbackRequiresRecoveryAndNewEmbeddedCanRecover() {
        boot()
        store().stage(bundle, feed()) { _, _ -> }
        repeat(2) { assertNotNull(boot()) }
        assertThrows(IllegalArgumentException::class.java) { boot() }
        assertThrows(IllegalArgumentException::class.java) { boot() }
        assertNull(boot(bundle.runtime.copy(version = "0.1.613")))
        assertFalse(store().publicDir("A").exists())
    }

    @Test fun healthySlotSurvivesRendererDeathsAndOlderApkUpgrade() {
        boot()
        store().stage(bundle, feed()) { _, _ -> }
        val active = boot()
        store().persist(store().state().healthy(bundle.runtime))
        repeat(4) { assertEquals(active, boot()) }
        assertEquals(active, boot(embedded.copy(version = "0.1.600")))
        assertNull(store().state().pending)
        assertEquals(0, store().state().bootAttempts)
        assertTrue(store().state().quarantined.isEmpty())
    }

    @Test fun firstOtaReusesSignedEmbeddedBytesAndCopiesOnUnsupportedHardlinks() {
        boot()
        val local = SlotStore(tmp.root, verifier, embedded = { body.inputStream() }) { _, _ ->
            throw IOException("hardlinks unavailable")
        }
        val offline = object : Artifacts {
            override fun blob(asset: Asset, consume: (InputStream) -> Unit) = error("unnecessary download")
            override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) = error("unnecessary fallback")
        }
        local.stage(bundle, offline) { _, _ -> fail("unexpected network progress") }
        assertArrayEquals(body, File(boot(), "index.html").readBytes())
    }

    @Test fun staleEmbeddedBytesNeverReplaceVerifiedDownloads() {
        boot()
        val local = SlotStore(tmp.root, verifier, embedded = { ByteArray(body.size).inputStream() }) { src, dest ->
            Files.createLink(dest.toPath(), src.toPath())
        }
        var downloaded = 0L
        local.stage(bundle, feed()) { received, _ -> downloaded = received }
        assertEquals(bundle.assets.single().gzSize, downloaded)
        assertArrayEquals(body, File(boot(), "index.html").readBytes())
    }

    @Test fun skipOrWithdrawalSurvivesColdStartButCannotBypassProbation() {
        boot()
        store().stage(bundle, feed()) { _, _ -> }
        assertFalse(store().cancelStaged("0.1.611"))
        assertTrue(store().cancelStaged(bundle.runtime.version))
        repeat(3) { assertNull(boot()) }
        assertNull(store().state().candidate)
        assertNull(store().state().pending)
        assertEquals(embedded.code, store().state().floor)
        store().stage(bundle, feed()) { _, _ -> }
        assertNotNull(boot())
        assertFalse(store().cancelStaged(bundle.runtime.version))
        assertEquals(1, store().state().bootAttempts)
    }

    @Test fun interruptedPublicationNeverSelectsOrphanedSlot() {
        boot()
        val original = store().state()
        store().stage(bundle, feed()) { _, _ -> }
        val published = store().state()
        store().persist(original)
        File(tmp.root, "state.json.tmp").writeText(published.json().toString())
        assertNull(boot())
        store().persist(published)
        File(store().publicDir("A"), "index.html").writeText("corruption")
        assertNull(boot())
        assertTrue(bundle.runtime.version in store().state().quarantined)
    }

    @Test fun rejectsWrongPackageCertVersionAndMultipleSigners() {
        val apk = bundle.apk
        val installed = Identity("com.evbviewer.app", 104590, listOf(apk.cert))
        val candidate = installed.copy(code = apk.code.toLong())
        verifyIdentity(apk, installed, candidate, apk.cert)
        for (invalid in listOf(candidate.copy(name = "wrong"), candidate.copy(code = 104589),
            candidate.copy(code = 106130), candidate.copy(signers = listOf("d".repeat(64))),
            candidate.copy(signers = listOf(apk.cert, apk.cert)))) {
            assertThrows(IllegalArgumentException::class.java) { verifyIdentity(apk, installed, invalid, apk.cert) }
        }
        assertThrows(IllegalArgumentException::class.java) { verifyIdentity(apk, candidate, candidate, apk.cert) }
        assertThrows(IllegalArgumentException::class.java) { verifyIdentity(apk, installed, candidate, "a".repeat(64)) }
    }
}
