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
    fun run(automatic: Boolean, skipped: String?): UpdateOffer {
        val state = store.state()
        // The activated workspace still has to report health.
        if (state.pending == state.active) return UpdateOffer("idle")
        val version = feed.latest()
        val ignored = automatic && version == skipped
        if (state.pending != null && state.candidate != null) {
            if (ignored || state.candidate != version) store.cancelStaged(state.candidate)
            else if (automatic) return UpdateOffer("downloaded", store.read(state.pending))
        }
        if (version == null || version in state.quarantined || ignored) return UpdateOffer("no-update")
        // A healthy web OTA may already be at the requested release while
        // the installed APK is older. Never roll either component back.
        val code = versionCode(version)
        if (code <= shellCode || code < state.floor || (automatic && code == state.floor)) {
            return UpdateOffer("no-update")
        }

        val bundle = feed.manifest(version)
        if (bundle.runtime.minWebView > webView || !state.writes.all { it in bundle.runtime.reads }) {
            return UpdateOffer("unsupported", unsupported = version)
        }
        // Explicit checks include the native shell. A startup check can
        // still stage just the web delta without a package download.
        val available = UpdateOffer("available", bundle, apk = !automatic || bundle.requiresApk(abi, shellCode))
        if (available.apk || !canTransfer()) return available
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
