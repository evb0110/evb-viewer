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
}
