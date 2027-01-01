package com.evbviewer.app.ota

import java.io.InputStream

internal interface UpdateChannel : Artifacts {
    fun latest(allowMirror: Boolean = true): String?
    fun manifest(version: String): Bundle
}

/** Nightly subscribers receive whichever eligible Nightly or Stable release is newer. */
internal class NightlyChannel(
    private val nightly: UpdateChannel,
    private val stable: UpdateChannel,
) : UpdateChannel {
    private fun forTrack(track: UpdateTrack) = if (track == UpdateTrack.NIGHTLY) nightly else stable

    override fun latest(allowMirror: Boolean): String? {
        val nightlyVersion = nightly.latest(allowMirror)
        val stableVersion = stable.latest(allowMirror)
        return when {
            nightlyVersion == null -> stableVersion
            stableVersion == null -> nightlyVersion
            versionCode(stableVersion) > versionCode(nightlyVersion) -> stableVersion
            else -> nightlyVersion
        }
    }

    override fun manifest(version: String) = forTrack(parseVersion(version).track).manifest(version)

    override fun blob(asset: Asset, consume: (InputStream) -> Unit): Unit =
        error("Bundle track is required for NightlyChannel blob fetches")

    override fun blob(bundle: Bundle, asset: Asset, consume: (InputStream) -> Unit) =
        forTrack(bundle.runtime.track).blob(bundle, asset, consume)

    override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) =
        forTrack(bundle.runtime.track).zip(bundle, consume)
}

internal fun channelFeed(track: UpdateTrack, open: (UpdateTrack) -> UpdateChannel): UpdateChannel =
    if (track == UpdateTrack.NIGHTLY) NightlyChannel(open(UpdateTrack.NIGHTLY), open(UpdateTrack.STABLE))
    else open(track)

internal data class UpdateOffer(val phase: String, val bundle: Bundle? = null, val unsupported: String? = null, val apk: Boolean = false)

internal fun Bundle.requiresApk(abi: Int, shellCode: Int, installed: UpdateTrack = UpdateTrack.installed) =
    runtime.track != installed || runtime.abi != abi || minShell > shellCode

internal fun eligibleRelease(version: ReleaseVersion, shellCode: Int, floor: Int, installed: UpdateTrack) =
    version.code > shellCode && if (version.track == installed) version.code >= floor else version.code > floor

internal fun Bundle.isCompatibleWith(state: BootState, webView: Int) = runtime.minWebView <= webView && state.writes.all { it in runtime.reads }
internal fun BootState.isEligible(release: ReleaseVersion, shellCode: Int, installed: UpdateTrack = UpdateTrack.installed) =
    selection.track.accepts(release.track) && eligibleRelease(release, shellCode, floor, installed)
internal fun SlotStore.canInstallWebDelta(state: BootState, bundle: Bundle, abi: Int, shellCode: Int, installed: UpdateTrack = UpdateTrack.installed) =
    !bundle.requiresApk(abi, shellCode, installed) && bundle.runtime.code > state.floor && runningTrack(state, installed) == installed

internal fun verifyInstallBundle(
    store: SlotStore, feed: UpdateChannel, selection: ChannelSelection, selected: Bundle,
    shellCode: Int, abi: Int, webView: Int, apk: Boolean, recovery: Boolean = false,
    installed: UpdateTrack = UpdateTrack.installed, onBeforeAuthoritative: () -> Unit = {},
): Bundle? {
    fun checkState(state: BootState, bundle: Bundle) {
        require(state.selection == selection && state.isEligible(bundle.runtime.releaseVersion, shellCode, installed))
        require((apk && recovery) || (state.pending != state.active && bundle.runtime.version !in state.quarantined))
        require(bundle.isCompatibleWith(state, webView))
        if (!apk) require(store.canInstallWebDelta(state, bundle, abi, shellCode, installed) &&
            state.candidate == bundle.runtime.version && state.pending != null)
    }
    checkState(store.state(), selected)
    onBeforeAuthoritative()
    val latest = feed.latest(allowMirror = false)
    val authoritative = if (latest == selected.runtime.version) feed.manifest(latest) else null
    if (authoritative == null || authoritative.runtime.version != latest ||
        authoritative.apk != selected.apk || !authoritative.raw.contentEquals(selected.raw)) {
        store.cancelStaged(selected.runtime.version); return null
    }
    checkState(store.state(), authoritative)
    return authoritative
}

internal fun canOptIntoNightly(state: BootState, webView: Int, source: UpdateChannel): Boolean = try {
    val version = source.latest(allowMirror = false)
    if (version == null) false else {
        val bundle = source.manifest(version)
        bundle.runtime.version == version && bundle.runtime.track == UpdateTrack.NIGHTLY &&
            bundle.isCompatibleWith(state, webView)
    }
} catch (_: Exception) {
    false
}

/** Startup and explicit checks share the rollout, compatibility and anti-replay gates.
 * This layer has no installer, APK download method or ability to reload the activity. */
internal class UpdateCheck(
    private val store: SlotStore,
    private val feed: UpdateChannel,
    private val shellCode: Int,
    private val abi: Int,
    private val webView: Int,
    private val canTransfer: () -> Boolean,
    private val maxDeltaBytes: Long = 16L * 1024 * 1024,
    private val installedTrack: UpdateTrack = UpdateTrack.installed,
) {
    fun run(
        automatic: Boolean, skipped: String?,
        cachedApk: (Apk) -> Boolean = { false },
        onTransfer: (UpdateOffer, Long, Long) -> Unit = { _, _, _ -> },
    ): UpdateOffer {
        val state = store.state()
        // The activated workspace still has to report health.
        if (state.pending == state.active) return UpdateOffer("idle")
        val version = feed.latest()
        val ignored = automatic && version == skipped
        if (state.pending != null && state.candidate != null) {
            if (ignored || state.candidate != version) store.cancelStaged(state.candidate)
        }
        if (version == null || version in state.quarantined || ignored) return UpdateOffer("no-update")
        // A healthy web OTA may already be at the requested release while
        // the installed APK is older. Never roll either component back.
        val release = parseVersion(version)
        if (!state.isEligible(release, shellCode, installedTrack)) return UpdateOffer("no-update")

        val staged = state.pending?.takeIf { automatic && version == state.candidate }
        val bundle = if (staged != null) store.read(staged) else feed.manifest(version)
        require(bundle.runtime.version == version && state.selection.track.accepts(bundle.runtime.track))
        if (!bundle.isCompatibleWith(state, webView)) return UpdateOffer("unsupported", unsupported = version)
        // A restart loses the in-memory offer. Restore only the eligible, verified
        // package, including when its workspace was already activated separately.
        if (cachedApk(bundle.apk)) {
            store.cancelStaged(version)
            return UpdateOffer("downloaded", bundle, apk = true)
        }
        if (staged != null) return UpdateOffer("downloaded", bundle)
        if (automatic && release.code == state.floor) return UpdateOffer("no-update")
        // Explicit checks include the native shell. A startup check can
        // still stage just the web delta without a package download.
        val available = UpdateOffer("available", bundle, apk = !automatic || !store.canInstallWebDelta(state, bundle, abi, shellCode, installedTrack))
        if (available.apk || !canTransfer()) return available
        onTransfer(available, 0, 0)
        // Recheck the authoritative rollout after downloading, before publishing
        // a boot pointer. A stale mirror alone cannot authorize silent activation.
        val policy = BackgroundTransfer(maxDeltaBytes, canTransfer) {
            store.state().selection == state.selection && feed.latest(allowMirror = false) == version
        }
        return when (store.stage(bundle, feed, policy) { received, total -> onTransfer(available, received, total) }) {
            StageResult.STAGED -> UpdateOffer("downloaded", bundle)
            StageResult.DEFERRED -> available
            StageResult.WITHDRAWN -> UpdateOffer("no-update")
        }
    }
}

// Only these identifiers are delivered to Android. A restarted job must
// authenticate the same manifest again, not download whatever is latest.
internal data class DownloadRequest(
    val id: String, val version: String, val digest: String, val apk: Boolean, val recovery: Boolean = false,
    val selection: ChannelSelection = ChannelSelection(),
) {
    companion object {
        fun recoveryProbe(selection: ChannelSelection) =
            DownloadRequest(java.util.UUID.randomUUID().toString(), "", "", apk = true, recovery = true, selection = selection)

        fun from(offer: UpdateOffer, recovery: Boolean = false, selection: ChannelSelection = ChannelSelection()): DownloadRequest {
            val bundle = requireNotNull(offer.bundle)
            require(selection.track.accepts(bundle.runtime.track))
            return DownloadRequest(java.util.UUID.randomUUID().toString(), bundle.runtime.version, bundle.raw.sha256(),
                offer.apk, recovery, selection)
        }
    }

    fun resolve(
        store: SlotStore, feed: UpdateChannel, shell: Int, abi: Int, webView: Int, verified: Bundle? = null,
        recoveryTarget: String? = null, installedTrack: UpdateTrack = UpdateTrack.installed,
        rememberRecovery: (String) -> Boolean = { false },
    ): UpdateOffer? {
        // Recovery has no renderer and no pre-existing offer. Admit the job
        // on the tap, then bind its first verified target before downloading.
        if (store.state().selection != selection) return null
        val probe = recovery && apk && version.isEmpty() && digest.isEmpty()
        if (!probe && version.isEmpty()) return null
        val latest = feed.latest()
        val selected = if (probe) latest ?: return null else version
        val release = parseVersion(selected)
        if (!selection.track.accepts(release.track)) return null
        if (latest != selected) {
            store.cancelStaged(selected)
            return null
        }
        val state = store.state()
        if (state.selection != selection || !state.isEligible(release, shell, installedTrack)) return null
        // A quarantined workspace may be the reason native recovery is open.
        // It must not prevent replacing the app with a verified, newer APK.
        if (!(apk && recovery) && (state.pending == state.active || selected in state.quarantined)) return null
        val bundle = verified ?: feed.manifest(selected)
        if (bundle.runtime.version != selected || !bundle.isCompatibleWith(state, webView)) return null
        val hash = bundle.raw.sha256()
        if (probe) {
            val target = "$id:$selected:$hash"
            if (recoveryTarget?.startsWith("$id:") == true) {
                if (target != recoveryTarget) return null
            } else if (!rememberRecovery(target)) return null
        } else if (hash != digest) return null
        if (!apk && !store.canInstallWebDelta(state, bundle, abi, shell, installedTrack)) return null
        return UpdateOffer("available", bundle, apk = apk)
    }
}
