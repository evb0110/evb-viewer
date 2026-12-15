package com.evbviewer.app.ota

import android.content.Context
import android.content.SharedPreferences
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import com.evbviewer.app.BridgeAbi
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.documents.DocumentsPlugin
import com.getcapacitor.JSObject
import com.getcapacitor.PluginCall
import com.getcapacitor.PluginMethod
import java.net.SocketTimeoutException
import org.json.JSONObject

abstract class UpdaterPlugin : DocumentsPlugin() {
    private val prefs by lazy { context.getSharedPreferences("updates", Context.MODE_PRIVATE) }
    private val feed by lazy { ReleaseFeed(context, Ota.verifier) }
    private val updater by lazy { ApkUpdater(activity) }
    private enum class Operation(val failure: String) {
        STARTUP("check-failed"), CHECK("check-failed"), INSTALL("install-failed"),
    }
    @Volatile private var operation: Operation? = null
    private val signed get() = !BuildConfig.DEBUG && BuildConfig.VERSION_CODE > 1 &&
        BuildConfig.TRUSTED_OTA_KEYS.isNotBlank() &&
        BuildConfig.SIGNING_CERT_SHA256.matches(digestPattern)
    @Volatile private var candidate: UpdateOffer? = null
    @Volatile private var manual = false
    @Volatile private var current = status("idle")
    private var initialized = false
    private val reportChanged = SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (key == "result" && hasListeners("updateStatus")) takeReport()?.let { notifyListeners("updateStatus", it) }
    }

    private val onDownload: (DownloadState) -> Unit = { transfer ->
        manual = true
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
        if (signed) UpdateDownloads.attach(context, onDownload)
    }

    override fun handleOnResume() {
        super.handleOnResume()
        // Returning from Settings must not trigger an install. Require a fresh
        // tap (and a fresh workspace flush) before opening Android's prompt.
        if (current.optString("reason") == DENIED && updater.canInstall()) {
            publish(status("downloaded", requestedHere = false))
        }
    }

    override fun handleOnDestroy() {
        UpdateDownloads.detach(onDownload)
        prefs.unregisterOnSharedPreferenceChangeListener(reportChanged)
        super.handleOnDestroy()
    }

    @Synchronized private fun takeReport(): JSObject? {
        val result = prefs.getString("result", null) ?: return null
        val version = prefs.getString("resultVersion", BuildConfig.VERSION_NAME)
        prefs.edit().remove("result").remove("resultVersion").apply()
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
    ) =
        JSObject().apply {
            put("phase", phase)
            candidate?.let { put("androidPayload", if (it.apk) "apk" else "web") }
            put("origin", if (manual) "manual" else "auto")
            put("requestedHere", requestedHere)
            put("percent", JSONObject.NULL)
            put("version", version ?: if (phase == "no-update") BuildConfig.VERSION_NAME else JSONObject.NULL)
            put("message", JSONObject.NULL)
            if (reason != null) put("reason", reason)
        }

    @Synchronized private fun publish(value: JSObject) {
        // A manual check can take over while the worker finishes the current blob.
        if (!manual && operation == Operation.CHECK) return
        current = value
        notifyListeners("updateStatus", value)
    }

    private fun progress(received: Long, total: Long) {
        val percent = (100L * received / total).toInt()
        if (current.optInt("percent", -1) == percent) return
        publish(status("downloading").apply {
            put("percent", percent)
            put("bytes", JSObject().apply { put("transferred", received); put("total", total) })
        })
    }

    @Synchronized private fun launch(call: PluginCall?, request: Operation, action: () -> Unit) {
        val takeover = request == Operation.CHECK && operation == Operation.STARTUP
        val started = signed && UpdateDownloads.current == null && (operation == null || takeover)
        call?.resolve(JSObject().apply { put("started", started) })
        if (!started) {
            if (!signed) publish(status("unsupported", "signed-build-required"))
            return
        }
        operation = request
        Ota.worker.execute {
            manual = request != Operation.STARTUP
            try {
                action()
            } catch (_: InstallDeferred) {
                publish(status("downloaded", requestedHere = false))
            } catch (error: Exception) {
                val reason = if (request.failure == "check-failed" && error is SocketTimeoutException) "check-timed-out" else request.failure
                publish(status("error", reason))
            } finally {
                synchronized(this) { if (operation == request) operation = null }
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
        if (operation != Operation.STARTUP || activity.isDestroyed) return false
        val manager = context.getSystemService(ConnectivityManager::class.java) ?: return false
        val network = manager.activeNetwork ?: return false
        val caps = manager.getNetworkCapabilities(network) ?: return false
        return caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) &&
            caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) &&
            caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_ROAMING)
    }

    private fun checkLatest(call: PluginCall?) = launch(call, if (call == null) Operation.STARTUP else Operation.CHECK) {
        candidate = null
        publish(status("checking"))
        val check = UpdateCheck(Ota.store(context), feed, BuildConfig.VERSION_CODE,
            BridgeAbi.VERSION, Ota.webView, ::canTransferInBackground)
        val offer = check.run(call == null, prefs.getString("skip", null), ApkCache(context)::isReady) { transfer, received, total ->
            candidate = transfer
            if (total == 0L) publish(status("downloading")) else progress(received, total)
        }
        candidate = offer.takeIf { it.bundle != null }
        publish(if (offer.unsupported != null) status("unsupported", "runtime-unsupported", offer.unsupported)
            else status(offer.phase))
    }

    @PluginMethod
    fun checkUpdate(call: PluginCall) = checkLatest(call)

    @PluginMethod
    fun downloadUpdate(call: PluginCall) = activity.runOnUiThread { admitDownload(call) }

    @Synchronized private fun admitDownload(call: PluginCall) {
        val offer = candidate
        val downloadable = current.optString("phase") == "available" || current.optString("reason") == "download-failed"
        // Schedule in the tap's visible window, before any network round trip.
        val started = signed && operation == null && downloadable && offer != null &&
            UpdateDownloads.enqueue(activity, offer)
        call.resolve(JSObject().put("started", started))
    }

    @PluginMethod
    fun installUpdate(call: PluginCall) = launch(call, Operation.INSTALL) {
        val offer = requireNotNull(candidate)
        val bundle = requireNotNull(offer.bundle)
        require(current.getString("phase") == "downloaded")
        publish(status("installing"))
        if (feed.latest(allowMirror = !offer.apk) != bundle.runtime.version) {
            Ota.store(context).cancelStaged(bundle.runtime.version)
            candidate = null
            publish(status("no-update"))
            return@launch
        }
        if (offer.apk) {
            if (!updater.permission()) {
                publish(status("downloaded", DENIED, requestedHere = false))
                return@launch
            }
            updater.install(bundle.apk)
        } else {
            val state = Ota.store(context).state()
            require(state.candidate == bundle.runtime.version && state.pending != null)
            activity.runOnUiThread {
                if (activity.canPrompt()) activity.recreate()
                else publish(status("downloaded", requestedHere = false))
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
        if (UpdateDownloads.current != null || version == null || version != candidate?.bundle?.runtime?.version) {
            call.reject("Unknown version")
            return
        }
        Ota.worker.execute {
            try {
                Ota.store(context).cancelStaged(version)
                check(prefs.edit().putString("skip", version).commit())
                candidate = null
                deferUpdate(call)
            } catch (failure: Exception) {
                call.reject("Could not persist update decision", failure)
            }
        }
    }
}
