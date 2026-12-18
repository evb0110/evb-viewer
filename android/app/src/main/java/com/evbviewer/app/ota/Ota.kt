package com.evbviewer.app.ota

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.system.Os
import com.evbviewer.app.BridgeAbi
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.R
import java.io.File
import java.util.concurrent.Executors
import org.json.JSONObject

internal fun SlotStore.select(
    embedded: Runtime, shellCode: Int, abi: Int, webView: Int, apkSigner: String = "",
): Pair<File?, Runtime> {
    var state = state()
    if (embedded.code > state.embedded && embedded.code >= state.floor &&
        (state.candidate?.let(::versionCode) ?: 0) <= embedded.code) {
        // Publish the embedded selection before removing either previously referenced slot.
        require(state.writes.all { it in embedded.reads })
        state = BootState(writes = state.writes, floor = embedded.code, embedded = embedded.code, selection = state.selection)
        persist(state)
        clear()
    }
    // A manual APK replacement may change track while an unused OTA is
    // staged. Withdraw the untouched pointer, not its slot files and not
    // the release: nothing executed or failed, and its full APK may still
    // be the correct next upgrade. Attempted probation keeps its normal
    // recovery/quarantine path.
    if (state.pending != null && state.pending != state.active && state.bootAttempts == 0) {
        val stagedTrack = state.candidate?.let { runCatching { parseVersion(it).track }.getOrNull() }
        if (stagedTrack != null && stagedTrack != embedded.track) {
            state = state.copy(pending = null, candidate = null)
            persist(state)
        }
    }
    if (state.bootAttempts >= 2) {
        state = state.rollback()
        persist(state)
    }
    fun resolve(slot: String): Runtime {
        if (slot == "apk") return embedded
        val bundle = read(slot)
        require(bundle.minShell <= shellCode && bundle.runtime.abi == abi)
        require(bundle.runtime.minWebView <= webView)
        require(bundle.runtime.code > embedded.code)
        // Android permits a manual same-signer APK replacement above the
        // installed code even when that APK is below an already healthy OTA.
        // Keep only that authenticated reader (never a cross-track candidate);
        // forcing the older embedded reader could repeat a data-schema rollback.
        val preserveHealthyReader = state.pending == null && state.candidate == null &&
            state.bootAttempts == 0 && slot == state.active && slot == state.lastGood &&
            bundle.runtime.version !in state.quarantined &&
            bundle.runtime.code == state.floor && apkSigner.matches(digestPattern) && bundle.apk.cert == apkSigner
        require(bundle.runtime.track == embedded.track || preserveHealthyReader)
        if (slot == state.pending) {
            require(bundle.runtime.version == state.candidate)
            // Already-booted probation uses the existing rollback path.
            if (slot != state.active) require(state.selection.track.accepts(bundle.runtime.track))
        }
        return bundle.runtime
    }
    var name = state.pending ?: state.active
    val runtime = try {
        resolve(name)
    } catch (failure: Exception) {
        if (state.pending == null) throw failure
        state = state.rollback()
        persist(state)
        name = state.active
        resolve(name)
    }
    require(runtime.minWebView <= webView && runtime.abi == abi)
    persist(state.start(name, runtime).copy(embedded = embedded.code))
    return (if (name == "apk") null else publicDir(name)) to runtime
}

object Ota {
    class RecoveryRequired(cause: Exception) : Exception(cause)
    internal val worker = Executors.newSingleThreadExecutor()
    internal val verifier by lazy { ManifestVerifier(BuildConfig.TRUSTED_OTA_KEYS) }
    internal fun store(context: Context) = SlotStore(File(context.filesDir, "web"), verifier,
        embedded = { context.assets.open("public/$it") }) { source, target ->
        Os.link(source.path, target.path)
    }

    internal fun selection(context: Context) = store(context).state().selection

    @Volatile internal var webView = 0
        private set
    private var running: Runtime? = null

    @Synchronized fun boot(context: Context, webViewMajor: Int): File? {
        running = null
        webView = webViewMajor
        return try {
            val embedded = context.assets.open("evb-web-manifest.json").bufferedReader().use {
                Runtime.fromEmbedded(JSONObject(it.readText()), BuildConfig.VERSION_CODE, BuildConfig.VERSION_NAME)
            }
            val (dir, runtime) = store(context).select(embedded, BuildConfig.VERSION_CODE, BridgeAbi.VERSION,
                webView, BuildConfig.SIGNING_CERT_SHA256)
            running = runtime
            dir
        } catch (failure: Exception) {
            throw RecoveryRequired(failure)
        }
    }

    @Synchronized fun markHealthy(context: Context) {
        val runtime = running ?: return
        val store = store(context)
        val state = store.state()
        if (state.pending != null && state.pending != state.active) return
        val applied = state.pending != null
        store.persist(state.healthy(runtime))
        if (applied) context.getSharedPreferences("updates", Context.MODE_PRIVATE).edit()
            .putString("resultVersion", runtime.version).putString("result", APPLIED)
            .putLong("resultSelectionEpoch", state.selection.epoch).apply()
    }

    @Synchronized fun failed(context: Context): Boolean {
        // Attempts count before load, including process deaths where no callback can run.
        val state = store(context).state()
        if (state.pending != state.active || running == null) return false
        running = null
        if (state.bootAttempts >= 2) store(context).persist(state.rollback())
        return true
    }

    fun recover(activity: Activity) {
        val dialog = AlertDialog.Builder(activity)
            .setMessage(R.string.recovery_required)
            .setNegativeButton(android.R.string.cancel) { _, _ -> activity.finish() }
            .setPositiveButton(R.string.recovery_check, null)
            .setCancelable(false).show()
        val button = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
        val updater = ApkUpdater(activity)
        var ready: Bundle? = null
        val listener: (DownloadState) -> Unit = { state ->
            button.isEnabled = state.phase != "downloading"
            if (state.phase == "downloaded" && state.request.apk) {
                ready = state.offer?.bundle
                button.setText(R.string.recovery_install)
            } else if (button.isEnabled) {
                dialog.setMessage(activity.getString(R.string.recovery_failed))
            }
        }
        UpdateDownloads.attach(activity, listener)
        dialog.setOnDismissListener { UpdateDownloads.detach(listener) }
        button.setOnClickListener {
            button.isEnabled = false
            val selected = ready
            if (selected == null) {
                if (BuildConfig.DEBUG || BuildConfig.VERSION_CODE <= 1 || BuildConfig.TRUSTED_OTA_KEYS.isBlank() ||
                    !UpdateDownloads.enqueueRecovery(activity)) {
                    button.isEnabled = true
                    dialog.setMessage(activity.getString(R.string.recovery_failed))
                }
                return@setOnClickListener
            }
            worker.execute {
                try {
                    check(!BuildConfig.DEBUG && BuildConfig.VERSION_CODE > 1 && BuildConfig.TRUSTED_OTA_KEYS.isNotBlank())
                    val selection = selection(activity)
                    require(selection.track.accepts(selected.runtime.track))
                    val feed = channelFeed(selection.track) { ReleaseFeed(activity, verifier, track = it) }
                    val version = requireNotNull(feed.latest(allowMirror = false))
                    val bundle = feed.manifest(version)
                    val state = store(activity).state()
                    require(state.selection == selection)
                    require(eligibleRelease(bundle.runtime.releaseVersion, BuildConfig.VERSION_CODE, state.floor, UpdateTrack.installed))
                    require(bundle.runtime.minWebView <= webView && state.writes.all { it in bundle.runtime.reads })
                    require(selected.apk == bundle.apk && selected.raw.contentEquals(bundle.raw))
                    // There is no renderer in recovery and thus no dirty workspace to flush.
                    if (updater.permission()) updater.install(bundle.apk) { selection(activity) == selection }
                } catch (_: InstallDeferred) {
                    // Keep the verified selection for a fresh tap on return.
                } catch (_: Exception) {
                    activity.runOnUiThread {
                        ready = null
                        button.setText(R.string.recovery_check)
                        dialog.setMessage(activity.getString(R.string.recovery_failed))
                    }
                } finally {
                    activity.runOnUiThread { button.isEnabled = UpdateDownloads.current == null }
                }
            }
        }
    }
}
