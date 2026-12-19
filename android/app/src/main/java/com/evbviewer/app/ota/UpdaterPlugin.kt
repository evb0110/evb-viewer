package com.evbviewer.app.ota

import android.content.Context
import android.content.SharedPreferences
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import android.os.OperationCanceledException
import com.evbviewer.app.BridgeAbi
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.R
import com.evbviewer.app.UPDATE_ROUTE
import com.evbviewer.app.postAlert
import com.evbviewer.app.documents.DocumentsPlugin
import com.getcapacitor.JSObject
import com.getcapacitor.PluginCall
import com.getcapacitor.PluginMethod
import java.net.SocketTimeoutException
import org.json.JSONObject

abstract class UpdaterPlugin : DocumentsPlugin() {
    private val prefs by lazy { context.getSharedPreferences("updates", Context.MODE_PRIVATE) }
    private val updater by lazy { ApkUpdater(activity) }
    private enum class Operation(val failure: String) {
        STARTUP("check-failed"), CHECK("check-failed"), INSTALL("install-failed"), SWITCH("check-failed"),
    }
    @Volatile private var operation: Operation? = null
    @Volatile private var operationToken = 0L
    @Volatile private var startupSignal: CancellationSignal? = null
    private val main = Handler(Looper.getMainLooper())
    private val signed get() = !BuildConfig.DEBUG && BuildConfig.VERSION_CODE > 1 &&
        BuildConfig.TRUSTED_OTA_KEYS.isNotBlank() &&
        BuildConfig.SIGNING_CERT_SHA256.matches(digestPattern)
    @Volatile private var candidate: UpdateOffer? = null
    @Volatile private var candidateSelection: ChannelSelection? = null
    @Volatile private var manual = false
    @Volatile private var current = status("idle")
    private var initialized = false
    private val resumeInstallCheck = Runnable {
        synchronized(this) {
            // An approved install keeps running after Android's prompt closes.
            // Its result or the package replacement ends "installing".
            if (operation == null && current.optString("phase") == "installing" && !updater.clearStaleSessions()) {
                val next = if (candidate != null) status("downloaded", requestedHere = false) else status("idle", requestedHere = false)
                publish(next)
            }
        }
    }
    private val reportChanged = SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (key == "result" && hasListeners("updateStatus")) takeReport()?.let { notifyListeners("updateStatus", it) }
    }

    private val onDownload: (DownloadState) -> Unit = download@{ transfer ->
        if (!UpdateDownloads.matches(context, transfer.request)) return@download
        manual = true
        candidateSelection = transfer.request.selection
        candidate = transfer.offer
        val reason = if (transfer.phase == "error") {
            if (transfer.offer == null) "check-failed" else "download-failed"
        } else null
        val version = if (transfer.phase == "no-update" || transfer.phase == "idle") null else
            transfer.offer?.bundle?.runtime?.version ?: transfer.request.version.ifEmpty { null }
        publish(status(transfer.phase, reason, version, requestedHere = transfer.phase != "available").apply {
            if (transfer.phase == "downloading") {
                put("androidCanCancel", true)
                put("androidPayload", if (transfer.request.apk) "apk" else "web")
                if (transfer.total > 0) {
                    put("percent", transfer.percent)
                    put("bytes", JSObject().apply { put("transferred", transfer.received); put("total", transfer.total) })
                }
            }
        })
    }

    override fun load() {
        super.load()
        prefs.registerOnSharedPreferenceChangeListener(reportChanged)
        if (signed) {
            updater.clearStaleSessions()
            UpdateDownloads.attach(context, onDownload)
        }
    }

    override fun handleOnResume() {
        super.handleOnResume()
        main.removeCallbacks(resumeInstallCheck)
        // Returning from Settings must not trigger an install. Require a fresh
        // tap (and a fresh workspace flush) before opening Android's prompt.
        if (current.optString("reason") == DENIED && updater.canInstall()) {
            publish(status("downloaded", requestedHere = false))
        } else if (operation == null && current.optString("phase") == "installing") {
            main.postDelayed(resumeInstallCheck, 750L)
        }
    }

    override fun handleOnPause() {
        main.removeCallbacks(resumeInstallCheck)
        super.handleOnPause()
    }

    override fun handleOnDestroy() {
        main.removeCallbacks(resumeInstallCheck)
        startupSignal?.cancel()
        UpdateDownloads.detach(onDownload)
        prefs.unregisterOnSharedPreferenceChangeListener(reportChanged)
        super.handleOnDestroy()
    }

    @Synchronized private fun takeReport(): JSObject? {
        val result = prefs.getString("result", null) ?: return null
        val version = prefs.getString("resultVersion", BuildConfig.VERSION_NAME)
        val epoch = prefs.getLong("resultSelectionEpoch", 0)
        prefs.edit().remove("result").remove("resultVersion").remove("resultSelectionEpoch").apply()
        if (runCatching { Ota.selection(context).epoch }.getOrNull() != epoch) return null
        if (result == "install-failed" && candidate?.apk == true && current.optString("phase") == "installing") {
            current = status("downloaded", result, requestedHere = false)
            return current
        }
        current = status("idle")
        return status(if (result == APPLIED) "idle" else "error", result, version)
    }

    private fun status(
        phase: String, reason: String? = null, version: String? = candidate?.bundle?.runtime?.version,
        requestedHere: Boolean = manual || reason == APPLIED || reason == "install-failed",
        isManual: Boolean = manual,
    ) =
        JSObject().apply {
            put("phase", phase)
            candidate?.let { put("androidPayload", if (it.apk) "apk" else "web") }
            put("origin", if (isManual) "manual" else "auto")
            put("requestedHere", requestedHere)
            put("percent", JSONObject.NULL)
            put("version", version ?: if (phase == "no-update") BuildConfig.VERSION_NAME else JSONObject.NULL)
            put("message", JSONObject.NULL)
            if (reason != null) put("reason", reason)
        }

    @Synchronized private fun publish(value: JSObject, token: Long? = null) {
        if (token != null && token != operationToken) return
        // The automatic web delta runs here, outside UpdateDownloads. A
        // restored, already staged candidate must not alert again on launch.
        if (operation == Operation.STARTUP && current.optString("phase") == "downloading") {
            when (value.optString("phase")) {
                "downloaded" -> context.postAlert(R.string.update_ready, UPDATE_ROUTE)
                "error" -> context.postAlert(R.string.update_failed, UPDATE_ROUTE)
            }
        }
        current = value
        notifyListeners("updateStatus", value)
    }

    private fun progress(received: Long, total: Long, token: Long, isManual: Boolean) {
        val percent = (100L * received / total).toInt()
        if (current.optInt("percent", -1) == percent) return
        publish(status("downloading", requestedHere = isManual, isManual = isManual).apply {
            put("percent", percent)
            put("bytes", JSObject().apply { put("transferred", received); put("total", total) })
        }, token)
    }

    @Synchronized private fun launch(call: PluginCall?, request: Operation, action: (Long, CancellationSignal?) -> Unit) {
        val takeover = request == Operation.CHECK && operation == Operation.STARTUP
        val started = signed && !UpdateDownloads.busy(context) && !updater.hasPendingInstall() &&
            (operation == null || takeover)
        call?.resolve(JSObject().apply { put("started", started) })
        if (!started) {
            if (!signed) publish(status("unsupported", "signed-build-required"))
            return
        }
        val token = ++operationToken
        operation = request
        val signal = if (request == Operation.STARTUP) CancellationSignal().also { startupSignal = it } else null
        if (request == Operation.CHECK) {
            startupSignal?.cancel()
            startupSignal = null
            manual = true
            candidate = null
            candidateSelection = null
            publish(status("checking", requestedHere = true, isManual = true), token)
        }
        Ota.worker.execute {
            if (token != operationToken) return@execute
            manual = request != Operation.STARTUP
            try {
                action(token, signal)
            } catch (_: OperationCanceledException) {
                // Superseded by an explicit manual check or plugin teardown.
            } catch (_: InstallDeferred) {
                publish(status("downloaded", requestedHere = false, isManual = request != Operation.STARTUP), token)
            } catch (error: Exception) {
                val reason = if (request.failure == "check-failed" && error is SocketTimeoutException) "check-timed-out" else request.failure
                publish(status("error", reason, requestedHere = request != Operation.STARTUP, isManual = request != Operation.STARTUP), token)
            } finally {
                synchronized(this) {
                    if (startupSignal === signal) startupSignal = null
                    if (operationToken == token) operation = null
                }
            }
        }
    }

    @PluginMethod
    fun getUpdateState(call: PluginCall) {
        val first = !initialized
        initialized = true
        if (UpdateDownloads.current != null) {
            call.resolve(current)
            return
        }
        val report = takeReport()
        if (report != null) {
            call.resolve(report)
            return
        }
        if (!signed) {
            call.resolve(status("unsupported", "signed-build-required"))
            return
        }
        call.resolve(current)
        if (first) {
            checkLatest(null)
        }
    }

    private fun canTransferInBackground(): Boolean {
        if (operation != Operation.STARTUP || startupSignal?.isCanceled == true || activity.isDestroyed) return false
        val manager = context.getSystemService(ConnectivityManager::class.java) ?: return false
        val network = manager.activeNetwork ?: return false
        val caps = manager.getNetworkCapabilities(network) ?: return false
        return caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) &&
            caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) &&
            caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_ROAMING)
    }

    private fun channelState(selection: ChannelSelection) = JSObject()
        .put("supported", signed).put("channel", selection.track.wire).put("buildChannel", UpdateTrack.installed.wire)

    @PluginMethod
    fun getUpdateChannel(call: PluginCall) {
        try {
            call.resolve(channelState(Ota.selection(context)))
        } catch (failure: Exception) {
            call.reject("Could not read update channel", failure)
        }
    }

    @PluginMethod
    fun setUpdateChannel(call: PluginCall) = activity.runOnUiThread { selectTrack(call) }

    @Synchronized private fun selectTrack(call: PluginCall) {
        val track = try {
            UpdateTrack.parse(requireNotNull(call.getString("channel")))
        } catch (_: IllegalArgumentException) {
            call.reject("Unknown update channel")
            return
        }
        if (operation != null || UpdateDownloads.busy(context) || !activity.canPrompt() || updater.hasPendingInstall()) {
            call.reject("An update is busy")
            return
        }
        val token = ++operationToken
        operation = Operation.SWITCH
        Ota.worker.execute {
            try {
                val store = Ota.store(context)
                val previous = store.state()
                if (!signed || previous.selection.track == track) {
                    call.resolve(channelState(previous.selection))
                    return@execute
                }
                if (track == UpdateTrack.NIGHTLY &&
                    !canOptIntoNightly(previous, Ota.webView, singleTrackFeed(track))) {
                    // A missing, paused, invalid, or incompatible Nightly feed
                    // must not flush Stable's saved candidate or stage.
                    call.resolve(channelState(previous.selection))
                    return@execute
                }
                // Keep one operation through durable selection and the single
                // following check. No renderer action can take over that gap.
                val selection = store.switchTrack(previous.selection, track)
                candidate = null
                candidateSelection = null
                manual = true
                publish(status("idle"), token)
                call.resolve(channelState(selection))
                try {
                    runCheck(store, selection, automatic = false, token = token)
                } catch (failure: Exception) {
                    publish(status("error", if (failure is SocketTimeoutException) "check-timed-out" else "check-failed"), token)
                }
            } catch (failure: Exception) {
                call.reject("Could not switch update channel", failure)
            } finally {
                synchronized(this) { if (operationToken == token) operation = null }
            }
        }
    }

    private fun singleTrackFeed(track: UpdateTrack, signal: CancellationSignal? = null): UpdateChannel =
        ReleaseFeed(context, Ota.verifier, signal = signal, track = track)

    private fun skipPref(track: UpdateTrack) = if (track == UpdateTrack.STABLE) "skip" else "skip-nightly"

    private fun runCheck(
        store: SlotStore,
        selection: ChannelSelection,
        automatic: Boolean,
        token: Long,
        signal: CancellationSignal? = null,
    ) {
        if (token != operationToken) return
        candidate = null
        candidateSelection = null
        if (current.optString("phase") != "checking" || (current.optString("origin") == "manual") == automatic) {
            publish(status("checking", requestedHere = !automatic, isManual = !automatic), token)
        }
        val feed = channelFeed(selection.track) { singleTrackFeed(it, signal) }
        val check = UpdateCheck(store, feed, BuildConfig.VERSION_CODE,
            BridgeAbi.VERSION, Ota.webView, ::canTransferInBackground)
        val offer = check.run(automatic, prefs.getString(skipPref(selection.track), null), ApkCache(context)::isReady) { transfer, received, total ->
            if (token != operationToken) return@run
            candidateSelection = selection
            candidate = transfer
            if (total == 0L) publish(status("downloading", requestedHere = !automatic, isManual = !automatic), token)
            else progress(received, total, token, !automatic)
        }
        require(store.state().selection == selection)
        if (token != operationToken) return
        candidateSelection = selection
        candidate = offer.takeIf { it.bundle != null }
        publish(
            if (offer.unsupported != null) status("unsupported", "runtime-unsupported", offer.unsupported, requestedHere = !automatic, isManual = !automatic)
            else status(offer.phase, requestedHere = !automatic, isManual = !automatic),
            token,
        )
    }

    private fun checkLatest(call: PluginCall?) = launch(call, if (call == null) Operation.STARTUP else Operation.CHECK) { token, signal ->
        val store = Ota.store(context)
        runCheck(store, store.state().selection, automatic = call == null, token = token, signal = signal)
    }

    @PluginMethod
    fun checkUpdate(call: PluginCall) = checkLatest(call)

    @PluginMethod
    fun downloadUpdate(call: PluginCall) = activity.runOnUiThread { admitDownload(call) }

    @Synchronized private fun admitDownload(call: PluginCall) {
        val offer = candidate
        val downloadable = current.optString("phase") == "available" || current.optString("reason") == "download-failed"
        // Schedule in the tap's visible window, before any network round trip.
        val selection = candidateSelection
        val started = signed && operation == null && downloadable && offer != null && selection != null &&
            !updater.hasPendingInstall() && UpdateDownloads.enqueue(activity, offer, selection)
        call.resolve(JSObject().put("started", started))
    }

    @PluginMethod
    @Synchronized fun installUpdate(call: PluginCall) {
        val offer = candidate
        val bundle = offer?.bundle
        val selection = candidateSelection
        val expected = call.getString("expectedVersion")
        if (offer == null || bundle == null || selection == null ||
            current.optString("phase") != "downloaded" || (expected != null && expected != bundle.runtime.version)) {
            call.resolve(JSObject().put("started", false))
            return
        }
        launch(call, Operation.INSTALL) { token, _ ->
            val store = Ota.store(context)
            val state = store.state()
            require(state.selection == selection && selection.track.accepts(bundle.runtime.track))
            require(eligibleRelease(bundle.runtime.releaseVersion, BuildConfig.VERSION_CODE, state.floor, UpdateTrack.installed))
            require(current.getString("phase") == "downloaded")
            publish(status("installing"), token)
            val feed = channelFeed(selection.track) { singleTrackFeed(it) }
            val latest = feed.latest(allowMirror = false)
            // A same-tag retry may not swap authenticated contents underneath the tap.
            if (latest != bundle.runtime.version || !feed.manifest(latest).raw.contentEquals(bundle.raw)) {
                store.cancelStaged(bundle.runtime.version)
                candidate = null
                candidateSelection = null
                publish(status("no-update"), token)
                return@launch
            }
            require(store.state().selection == selection)
            if (offer.apk) {
                if (!updater.permission()) {
                    publish(status("downloaded", DENIED, requestedHere = false), token)
                    return@launch
                }
                updater.install(bundle.apk) { store.state().selection == selection }
            } else {
                val staged = store.state()
                require(bundle.runtime.track == UpdateTrack.installed &&
                    store.runningTrack(staged, UpdateTrack.installed) == UpdateTrack.installed)
                require(staged.candidate == bundle.runtime.version && staged.pending != null)
                activity.runOnUiThread {
                    if (store.state().selection == selection) {
                        if (activity.canPrompt()) activity.recreate()
                        else publish(status("downloaded", requestedHere = false))
                    }
                }
            }
        }
    }

    @PluginMethod
    fun deferUpdate(call: PluginCall) = activity.runOnUiThread {
        val transfer = UpdateDownloads.current
        if (transfer != null) {
            UpdateDownloads.cancel(context, transfer.request.id)
        } else {
            manual = false
            publish(status("idle"))
        }
        call.resolve()
    }

    @PluginMethod
    fun skipUpdateVersion(call: PluginCall) {
        val version = call.getString("version")
        val selection = candidateSelection
        if (operation != null || UpdateDownloads.busy(context) || selection == null ||
            version == null || version != candidate?.bundle?.runtime?.version) {
            call.reject("Unknown version")
            return
        }
        Ota.worker.execute {
            try {
                val store = Ota.store(context)
                require(store.state().selection == selection && candidate?.bundle?.runtime?.version == version)
                store.cancelStaged(version)
                check(prefs.edit().putString(skipPref(selection.track), version).commit())
                candidate = null
                candidateSelection = null
                deferUpdate(call)
            } catch (failure: Exception) {
                call.reject("Could not persist update decision", failure)
            }
        }
    }
}
