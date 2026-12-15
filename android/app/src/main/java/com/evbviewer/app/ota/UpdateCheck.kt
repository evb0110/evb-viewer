package com.evbviewer.app.ota

internal interface UpdateChannel : Artifacts {
    fun latest(allowMirror: Boolean = true): String?
    fun manifest(version: String): Bundle
}

internal data class UpdateOffer(val phase: String, val bundle: Bundle? = null, val unsupported: String? = null, val apk: Boolean = false)

internal fun Bundle.requiresApk(abi: Int, shellCode: Int) = runtime.abi != abi || minShell > shellCode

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
        val code = versionCode(version)
        if (code <= shellCode || code < state.floor) {
            return UpdateOffer("no-update")
        }

        val staged = state.pending?.takeIf { automatic && version == state.candidate }
        val bundle = if (staged != null) store.read(staged) else feed.manifest(version)
        if (bundle.runtime.minWebView > webView || !state.writes.all { it in bundle.runtime.reads }) {
            return UpdateOffer("unsupported", unsupported = version)
        }
        // A restart loses the in-memory offer. Restore only the eligible, verified
        // package, including when its workspace was already activated separately.
        if (cachedApk(bundle.apk)) {
            store.cancelStaged(version)
            return UpdateOffer("downloaded", bundle, apk = true)
        }
        if (staged != null) return UpdateOffer("downloaded", bundle)
        if (automatic && code == state.floor) return UpdateOffer("no-update")
        // Explicit checks include the native shell. A startup check can
        // still stage just the web delta without a package download.
        val available = UpdateOffer("available", bundle, apk = !automatic || bundle.requiresApk(abi, shellCode))
        if (available.apk || !canTransfer()) return available
        onTransfer(available, 0, 0)
        // Recheck the authoritative rollout after downloading, before publishing
        // a boot pointer. A stale mirror alone cannot authorize silent activation.
        val policy = BackgroundTransfer(maxDeltaBytes, canTransfer) { feed.latest(allowMirror = false) == version }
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
) {
    companion object {
        fun from(offer: UpdateOffer, recovery: Boolean = false): DownloadRequest {
            val bundle = requireNotNull(offer.bundle)
            return DownloadRequest(java.util.UUID.randomUUID().toString(), bundle.runtime.version, bundle.raw.sha256(), offer.apk, recovery)
        }
    }

    fun resolve(
        store: SlotStore, feed: UpdateChannel, shell: Int, abi: Int, webView: Int, verified: Bundle? = null,
    ): UpdateOffer? {
        val code = versionCode(version)
        if (feed.latest() != version) {
            store.cancelStaged(version)
            return null
        }
        val state = store.state()
        if (code <= shell || code < state.floor) return null
        // A quarantined workspace may be the reason native recovery is open.
        // It must not prevent replacing the app with a verified, newer APK.
        if (!(apk && recovery) && (state.pending == state.active || version in state.quarantined)) return null
        val bundle = verified ?: feed.manifest(version)
        if (bundle.runtime.version != version || bundle.raw.sha256() != digest ||
            bundle.runtime.minWebView > webView || !state.writes.all { it in bundle.runtime.reads }) return null
        if (!apk && (bundle.requiresApk(abi, shell) || code == state.floor)) return null
        return UpdateOffer("available", bundle, apk = apk)
    }
}
