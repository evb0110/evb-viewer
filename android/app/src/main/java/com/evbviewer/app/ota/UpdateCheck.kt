package com.evbviewer.app.ota

internal interface UpdateChannel : Artifacts {
    fun latest(allowMirror: Boolean = true): String?
    fun manifest(version: String): Bundle
}

internal data class UpdateOffer(val phase: String, val bundle: Bundle? = null, val unsupported: String? = null)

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
    fun run(automatic: Boolean, skipped: String?): UpdateOffer {
        val state = store.state()
        // The activated workspace still has to report health.
        if (state.pending == state.active) return UpdateOffer("idle")
        val version = feed.latest()
        val ignored = automatic && version == skipped
        if (state.pending != null && state.candidate != null) {
            if (!ignored && state.candidate == version) return UpdateOffer("downloaded", store.read(state.pending))
            store.cancelStaged(state.candidate)
        }
        if (version == null || versionCode(version) <= maxOf(shellCode, state.floor) ||
            version in state.quarantined || ignored) return UpdateOffer("no-update")

        val bundle = feed.manifest(version)
        if (bundle.runtime.minWebView > webView || !state.writes.all { it in bundle.runtime.reads }) {
            return UpdateOffer("unsupported", unsupported = version)
        }
        val available = UpdateOffer("available", bundle)
        if (!automatic || bundle.requiresApk(abi, shellCode) || !canTransfer()) return available
        // Recheck the authoritative rollout after downloading, before publishing
        // a boot pointer. A stale mirror alone cannot authorize silent activation.
        val policy = BackgroundTransfer(maxDeltaBytes, canTransfer) { feed.latest(allowMirror = false) == version }
        return when (store.stage(bundle, feed, policy) { _, _ -> }) {
            StageResult.STAGED -> UpdateOffer("downloaded", bundle)
            StageResult.DEFERRED -> available
            StageResult.WITHDRAWN -> UpdateOffer("no-update")
        }
    }
}
