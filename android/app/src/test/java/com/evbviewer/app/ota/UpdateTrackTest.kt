package com.evbviewer.app.ota

import java.io.File
import java.io.IOException
import java.io.InputStream
import java.nio.file.Files
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class UpdateTrackTest {
    @get:Rule val tmp = TemporaryFolder()

    private val stable = UpdateTrack.STABLE
    private val nightly = UpdateTrack.NIGHTLY
    private fun store(dir: File = tmp.root) =
        SlotStore(dir, ManifestVerifier("")) { source, target -> Files.createLink(target.toPath(), source.toPath()) }

    @Test fun oldStateDefaultsStableAndSwitchPreservesEveryWorkspaceSafetyFence() {
        val legacy = BootState(active = "A", lastGood = "A", pending = "B", candidate = "0.1.607",
            writes = setOf(1, 2), floor = 106050, embedded = 106050, quarantined = setOf("0.1.606"))
        val serialized = legacy.json().apply { remove("updateChannel"); remove("updateChannelEpoch") }
        assertEquals(legacy, BootState.parse(JSONObject(serialized.toString())))
        val original = store()
        original.persist(legacy)
        val selected = original.switchTrack(legacy.selection, nightly)
        assertEquals(ChannelSelection(nightly, 1), selected)
        // A reopened process sees selection, staging cancellation and global
        // anti-rollback/schema fences as a single durable state transition.
        val reopened = store()
        assertEquals(legacy.copy(pending = null, candidate = null, selection = selected), reopened.state())
        assertThrows(IllegalArgumentException::class.java) { reopened.switchTrack(legacy.selection, stable) }
        val back = reopened.switchTrack(selected, stable)
        assertEquals(ChannelSelection(stable, 2), back)
        assertEquals(back, reopened.switchTrack(back, stable))
    }

    @Test fun neverSwitchDuringProbationOrResetSelectionUponApkUpgrade() {
        val store = store()
        val probation = BootState(active = "A", lastGood = "apk", pending = "A", candidate = "0.1.606",
            writes = setOf(1), floor = 106060, embedded = 106050, bootAttempts = 1)
        store.persist(probation)
        assertThrows(IllegalArgumentException::class.java) { store.switchTrack(probation.selection, nightly) }
        assertEquals(probation, store.state())
        val next = Runtime("0.1.607-nightly.20261215.1", 1, 124, 2, setOf(1, 2))
        val selection = ChannelSelection(nightly, 1)
        store.persist(probation.copy(active = "apk", pending = null, candidate = null,
            bootAttempts = 0, selection = selection))
        assertEquals(null to next, store.select(next, next.code, next.abi, 124))
        val upgraded = store.state()
        assertEquals(selection, upgraded.selection)
        assertEquals(next.code, upgraded.floor)
        assertEquals(setOf(1, 2), upgraded.writes)
    }

    private fun offer(version: String) = Runtime(version, 1, 124, 2, setOf(1, 2)).let { runtime ->
        Bundle(runtime, 1, emptyList(), Apk("EVB-Viewer-$version-android-arm64.apk", "a".repeat(64),
            100, runtime.code, "b".repeat(64)), "signed $version".toByteArray(), ByteArray(0))
    }
    private class FakeFeed(val bundle: Bundle?) : UpdateChannel {
        var requests = 0
        var allowMirror = true
        var offline = false
        override fun latest(allowMirror: Boolean): String? {
            requests++
            this.allowMirror = allowMirror
            if (offline) throw IOException("offline")
            return bundle?.runtime?.version
        }
        override fun manifest(version: String) = requireNotNull(bundle).also { require(it.runtime.version == version) }
        override fun blob(asset: Asset, consume: (InputStream) -> Unit) = error("Unexpected download")
        override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) = error("Unexpected download")
    }

    @Test fun nightlyOptInUsesAuthoritativeSignedCompatibleOfferWithoutDiscardingStagedStable() {
        val companion = offer("0.1.607-nightly.20261215.1")
        val feed = FakeFeed(companion)
        val existing = BootState(pending = "A", candidate = "0.1.606", floor = 106050, writes = setOf(2))
        assertTrue(canOptIntoNightly(existing, 124, feed))
        assertFalse(feed.allowMirror)
        assertFalse(canOptIntoNightly(existing, 123, feed))
        assertFalse(canOptIntoNightly(existing.copy(writes = setOf(3)), 124, feed))
        assertFalse(canOptIntoNightly(existing, 124, FakeFeed(null)))
        assertFalse(canOptIntoNightly(existing, 124, FakeFeed(offer("0.1.607"))))
        feed.offline = true
        assertFalse(canOptIntoNightly(existing, 124, feed))
        assertEquals("A", existing.pending)
    }

    @Test fun onlyStrictlyNewerCrossChannelSignedVersionCanRequireFullApk() {
        val runningNightly = offer("0.1.607-nightly.20261215.1")
        val olderStable = offer("0.1.606")
        val newerStable = offer("0.1.607")
        assertFalse(eligibleRelease(olderStable.runtime.releaseVersion, runningNightly.apk.code, 106061, nightly))
        assertFalse(eligibleRelease(newerStable.runtime.releaseVersion, runningNightly.apk.code, 106070, nightly))
        assertTrue(eligibleRelease(newerStable.runtime.releaseVersion, runningNightly.apk.code, 106061, nightly))
        assertTrue(newerStable.requiresApk(1, runningNightly.apk.code, nightly))
        assertTrue(runningNightly.requiresApk(1, olderStable.apk.code, stable))
        assertFalse(newerStable.requiresApk(1, olderStable.apk.code, stable))
    }

    @Test fun redeliveredTicketsAreNotRevivedByReturningToSameChannel() {
        val store = store()
        val old = store.state().selection
        val candidate = offer("0.1.607")
        val oldRequest = DownloadRequest.from(UpdateOffer("available", candidate, apk = true), selection = old)
        val night = store.switchTrack(old, nightly)
        val current = store.switchTrack(night, stable)
        val feed = FakeFeed(candidate)
        assertNull(oldRequest.resolve(store, feed, 106060, 1, 124))
        assertEquals(0, feed.requests)
        val newRequest = DownloadRequest.from(UpdateOffer("available", candidate, apk = true), selection = current)
        assertEquals(candidate, newRequest.resolve(store, feed, 106060, 1, 124)?.bundle)
        assertEquals(1, feed.requests)
    }

    @Test fun nightlyChannelSelectsNewerOfNightlyAndStableAndRoutesArtifactsByReleaseTrack() {
        val oldStable = offer("0.1.606")
        val nightlyBuild = offer("0.1.607-nightly.20261215.1")
        val newerStable = offer("0.1.607")
        val nextNightly = offer("0.1.608-nightly.20261216.1")

        assertTrue(stable.accepts(stable))
        assertFalse(stable.accepts(nightly))
        assertTrue(nightly.accepts(nightly))
        assertTrue(nightly.accepts(stable))

        val blobRoutes = mutableListOf<UpdateTrack>()
        val zipRoutes = mutableListOf<UpdateTrack>()
        fun trackedFeed(track: UpdateTrack, bundle: Bundle?) = object : UpdateChannel {
            override fun latest(allowMirror: Boolean) = bundle?.runtime?.version
            override fun manifest(version: String) = requireNotNull(bundle).also { require(it.runtime.version == version) }
            override fun blob(asset: Asset, consume: (InputStream) -> Unit) {
                blobRoutes += track
            }
            override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) {
                zipRoutes += track
            }
        }

        // Nightly ahead of Stable -> picks Nightly
        assertEquals(nightlyBuild.runtime.version, NightlyChannel(trackedFeed(nightly, nightlyBuild), trackedFeed(stable, oldStable)).latest())
        // Stable ahead of Nightly -> picks Stable
        val overtaken = NightlyChannel(trackedFeed(nightly, nightlyBuild), trackedFeed(stable, newerStable))
        assertEquals(newerStable.runtime.version, overtaken.latest())
        assertEquals(newerStable, overtaken.manifest(newerStable.runtime.version))
        assertEquals(nightlyBuild, overtaken.manifest(nightlyBuild.runtime.version))
        // Next Nightly ahead of Stable -> picks Nightly
        assertEquals(nextNightly.runtime.version, NightlyChannel(trackedFeed(nightly, nextNightly), trackedFeed(stable, newerStable)).latest())
        // Paused Nightly (null) -> falls back to Stable; paused Stable (null) -> falls back to Nightly; both null -> null
        assertEquals(newerStable.runtime.version, NightlyChannel(trackedFeed(nightly, null), trackedFeed(stable, newerStable)).latest())
        assertEquals(nightlyBuild.runtime.version, NightlyChannel(trackedFeed(nightly, nightlyBuild), trackedFeed(stable, null)).latest())
        assertNull(NightlyChannel(trackedFeed(nightly, null), trackedFeed(stable, null)).latest())

        // Artifact fetches dispatch by the bundle's own track, never the channel subscription.
        val dummyAsset = Asset("index.html", "a".repeat(64), 4, 4)
        overtaken.blob(newerStable, dummyAsset) {}
        overtaken.blob(nightlyBuild, dummyAsset) {}
        overtaken.zip(newerStable) {}
        overtaken.zip(nightlyBuild) {}
        assertEquals(listOf(stable, nightly), blobRoutes)
        assertEquals(listOf(stable, nightly), zipRoutes)
        assertThrows(IllegalStateException::class.java) { overtaken.blob(dummyAsset) {} }

        // APK download URLs resolve against the bundle's mirror base (no parameter shadowing).
        assertEquals(
            "https://github.com/evb0110/evb-viewer/releases/download/v0.1.607/EVB-Viewer-0.1.607-android-arm64.apk",
            packageDownloadUrl(stable.mirrorBase, newerStable, useMirror = false),
        )
        assertEquals(
            "${stable.mirrorBase}/releases/v0.1.607/EVB-Viewer-0.1.607-android-arm64.apk",
            packageDownloadUrl(stable.mirrorBase, newerStable, useMirror = true),
        )
        assertEquals(
            "${nightly.mirrorBase}/releases/v0.1.607-nightly.20261215.1/EVB-Viewer-0.1.607-nightly.20261215.1-android-arm64.apk",
            packageDownloadUrl(nightly.mirrorBase, nightlyBuild, useMirror = true),
        )
    }

    @Test fun nightlySubscriberAcceptsNewerStableApkAndStableSubscriberStillRejectsNightly() {
        val store = store()
        val runningNightly = offer("0.1.607-nightly.20261215.1")
        val newerStable = offer("0.1.607")
        val selection = store.switchTrack(store.state().selection, nightly)
        store.persist(store.state().copy(floor = runningNightly.apk.code, embedded = runningNightly.apk.code, writes = setOf(2)))

        val channel = NightlyChannel(FakeFeed(runningNightly), FakeFeed(newerStable))
        val offer = UpdateCheck(store, channel, runningNightly.apk.code, 1, 124, { true }, installedTrack = nightly).run(true, null)
        assertEquals("available", offer.phase)
        assertEquals(newerStable, offer.bundle)
        assertTrue(offer.apk)

        // Crossing Nightly -> Stable requires full APK; web-only ticket is rejected while APK ticket resolves.
        val webTicket = DownloadRequest.from(offer.copy(apk = false), selection = selection)
        assertNull(webTicket.resolve(store, channel, runningNightly.apk.code, 1, 124, installedTrack = nightly))
        val apkTicket = DownloadRequest.from(offer, selection = selection)
        assertEquals(newerStable, apkTicket.resolve(store, channel, runningNightly.apk.code, 1, 124, installedTrack = nightly)?.bundle)

        // Switching back to Stable must still reject Nightly offers.
        val stableSelection = store.switchTrack(selection, stable)
        val nextNightly = offer("0.1.608-nightly.20261216.1")
        val stableCheck = UpdateCheck(store, FakeFeed(nextNightly), newerStable.apk.code, 1, 124, { true }, installedTrack = stable).run(true, null)
        assertEquals("no-update", stableCheck.phase)
        assertThrows(IllegalArgumentException::class.java) {
            DownloadRequest.from(UpdateOffer("available", nextNightly, apk = true), selection = stableSelection)
        }
    }

    @Test fun stableApkSubscribedToNightlyCanStageAndBootSameTrackStableWebOta() {
        val fixture = JSONObject(
            generateSequence(File("").absoluteFile) { it.parentFile }
                .map { File(it, "tests/fixtures/android/ota/nightly-vectors.json") }
                .first { it.isFile }
                .readText(),
        )
        val verifier = ManifestVerifier("test:" + fixture.getString("key"))
        val stableObj = fixture.getJSONObject("stableCompanion")
        val stableBundle = verifier.verify(
            stableObj.getString("raw").toByteArray(),
            stableObj.getJSONObject("signature").toString().toByteArray(),
            stable,
        )
        val body = fixture.getString("body").toByteArray()
        val gzBody = java.io.ByteArrayOutputStream().apply {
            java.util.zip.GZIPOutputStream(this).use { it.write(body) }
        }.toByteArray()
        val olderStable = Runtime("0.1.611", stableBundle.runtime.abi, 124, 1, setOf(1, 2))
        val store = SlotStore(tmp.newFolder(), verifier) { source, target -> Files.createLink(target.toPath(), source.toPath()) }
        assertNull(store.select(olderStable, olderStable.code, olderStable.abi, 124, stableBundle.apk.cert).first)
        store.switchTrack(store.state().selection, nightly)

        val stableFeed = object : UpdateChannel {
            override fun latest(allowMirror: Boolean) = stableBundle.runtime.version
            override fun manifest(version: String) = stableBundle.also { require(version == it.runtime.version) }
            override fun blob(asset: Asset, consume: (InputStream) -> Unit) = consume(gzBody.inputStream())
            override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) = error("Unexpected ZIP fallback")
        }
        val pausedNightly = FakeFeed(null)
        val channel = NightlyChannel(pausedNightly, stableFeed)

        val offer = UpdateCheck(store, channel, olderStable.code, olderStable.abi, 124, { true }, installedTrack = stable).run(true, null)
        assertEquals("downloaded", offer.phase)
        assertEquals(stableBundle, offer.bundle)
        assertFalse(offer.apk)
        assertEquals("A", store.state().pending)

        // Booting the staged Stable web slot while subscribed to Nightly succeeds without rollback.
        val (dir, running) = store.select(olderStable, olderStable.code, olderStable.abi, 124, stableBundle.apk.cert)
        assertNotNull(dir)
        assertEquals(stableBundle.runtime, running)
        assertEquals(nightly, store.state().selection.track)
        assertEquals(emptySet<String>(), store.state().quarantined)
    }

    @Test fun stalePackageInstallerSessionsArePrunedAndNeverBlockChecks() {
        val pkg = "com.evbviewer.app"
        val sessions = listOf(
            InstallSession(sessionId = 10, appPackageName = "com.other.app", committed = true, active = false),
            InstallSession(sessionId = 11, appPackageName = pkg, committed = false, active = false),
            InstallSession(sessionId = 12, appPackageName = pkg, committed = true, active = false),
        )
        // Untracked sessions for our package are stale and never block update checks.
        val untracked = auditInstallSessions(sessions, pkg, trackedSessionId = -1, trackedInstallingCode = -1, installedVersionCode = 106262)
        assertFalse(untracked.pending)
        assertEquals(listOf(11, 12), untracked.staleIds)
        assertFalse(untracked.clearTracking)

        // A tracked committed session for a strictly newer build blocks concurrent actions while pruning unrelated leftovers.
        val activeTracked = auditInstallSessions(sessions, pkg, trackedSessionId = 12, trackedInstallingCode = 106263, installedVersionCode = 106262)
        assertTrue(activeTracked.pending)
        assertEquals(listOf(11), activeTracked.staleIds)
        assertFalse(activeTracked.clearTracking)

        // An uncommitted tracked session (process killed mid-write) is abandoned and cleared.
        val crashedWrite = auditInstallSessions(sessions, pkg, trackedSessionId = 11, trackedInstallingCode = 106263, installedVersionCode = 106262)
        assertFalse(crashedWrite.pending)
        assertEquals(listOf(11, 12), crashedWrite.staleIds)
        assertTrue(crashedWrite.clearTracking)

        // Fresh Activity load clears leftover tracked sessions from an earlier dismissed prompt.
        val relaunched = auditInstallSessions(
            sessions, pkg, trackedSessionId = 12, trackedInstallingCode = 106263,
            installedVersionCode = 106262, allowAwaitingPrompt = false,
        )
        assertFalse(relaunched.pending)
        assertEquals(listOf(11, 12), relaunched.staleIds)
        assertTrue(relaunched.clearTracking)

        // If the replacement already applied, stale sessions are abandoned without erasing the APPLIED marker before BroadcastReceiver consumes it.
        val upgraded = auditInstallSessions(
            sessions, pkg, trackedSessionId = 12, trackedInstallingCode = 106262,
            installedVersionCode = 106262, allowAwaitingPrompt = false,
        )
        assertFalse(upgraded.pending)
        assertEquals(listOf(11, 12), upgraded.staleIds)
        assertFalse(upgraded.clearTracking)

        // Once the user approves, Android reactivates the session while it verifies and installs.
        // Returning from the closed prompt must not abandon it or forget that it was requested here.
        val approved = auditInstallSessions(
            sessions + InstallSession(sessionId = 13, appPackageName = pkg, committed = true, active = true),
            pkg, trackedSessionId = 13, trackedInstallingCode = 106263,
            installedVersionCode = 106262, allowAwaitingPrompt = false,
        )
        assertTrue(approved.pending)
        assertEquals(listOf(11, 12), approved.staleIds)
        assertFalse(approved.clearTracking)
    }

    @Test fun latestStatusSeparatesPausedRolloutFromOutageMirrorFallback() {
        assertTrue(latestStatusFailure(503, "none-eligible") is RolloutPaused)
        assertTrue(latestStatusFailure(503, null) is IOException)
        assertTrue(latestStatusFailure(502, null) is IOException)
        assertTrue(latestStatusFailure(404, null) is IllegalStateException)

        val mirrorPayload = """{"release":{"tag":"v0.1.608"}}""".toByteArray()
        assertNull(resolveLatestMetadata(stable, allowMirror = true, { throw latestStatusFailure(503, "none-eligible") }) {
            error("paused rollout must not consult mirror")
        })
        for (status in listOf(503, 502)) {
            assertEquals("0.1.608", resolveLatestMetadata(stable, allowMirror = true, { throw latestStatusFailure(status, null) }) {
                mirrorPayload
            })
            assertThrows(IOException::class.java) {
                resolveLatestMetadata(stable, allowMirror = false, { throw latestStatusFailure(status, null) }) {
                    error("mirror disabled")
                }
            }
        }
        assertThrows(IllegalStateException::class.java) {
            resolveLatestMetadata(stable, allowMirror = true, { throw latestStatusFailure(404, null) }) {
                error("4xx must not consult mirror")
            }
        }
    }
}
