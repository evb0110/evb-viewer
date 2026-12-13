package com.evbviewer.app.ota

import android.content.Context
import android.content.SharedPreferences
import com.evbviewer.app.BridgeAbi
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.documents.DocumentsPlugin
import com.getcapacitor.JSObject
import com.getcapacitor.PluginCall
import com.getcapacitor.PluginMethod
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONObject

abstract class UpdaterPlugin : DocumentsPlugin() {
    private val prefs by lazy { context.getSharedPreferences("updates", Context.MODE_PRIVATE) }
    private val feed by lazy { ReleaseFeed(context, Ota.verifier) }
    private val updater by lazy { ApkUpdater(activity) }
    private val busy = AtomicBoolean()
    private val signed get() = !BuildConfig.DEBUG && BuildConfig.VERSION_CODE > 1 &&
        BuildConfig.TRUSTED_OTA_KEYS.isNotBlank() &&
        BuildConfig.SIGNING_CERT_SHA256.matches(digestPattern)
    @Volatile private var candidate: Bundle? = null
    @Volatile private var manual = false
    @Volatile private var current = status("idle")
    private var initialized = false
    private val reportChanged = SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (key == "result" && hasListeners("updateStatus")) takeReport()?.let { notifyListeners("updateStatus", it) }
    }

    override fun load() {
        super.load()
        prefs.registerOnSharedPreferenceChangeListener(reportChanged)
    }

    override fun handleOnDestroy() {
        prefs.unregisterOnSharedPreferenceChangeListener(reportChanged)
        super.handleOnDestroy()
    }

    @Synchronized private fun takeReport(): JSObject? {
        val result = prefs.getString("result", null) ?: return null
        val version = prefs.getString("resultVersion", BuildConfig.VERSION_NAME)
        prefs.edit().remove("result").remove("resultVersion").apply()
        current = status("idle")
        return status(if (result == APPLIED) "idle" else "error", result, version)
    }

    private fun status(phase: String, reason: String? = null, version: String? = candidate?.runtime?.version) =
        JSObject().apply {
            put("phase", phase)
            put("origin", if (manual) "manual" else "auto")
            put("requestedHere", manual || reason == APPLIED || reason == "install-failed")
            put("percent", JSONObject.NULL)
            put("version", version ?: JSONObject.NULL)
            put("message", JSONObject.NULL)
            if (reason != null) put("reason", reason)
        }

    private fun publish(value: JSObject) {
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

    private fun launch(call: PluginCall?, failure: String, action: () -> Unit) {
        val started = signed && busy.compareAndSet(false, true)
        call?.resolve(JSObject().apply { put("started", started) })
        if (!started) {
            if (!signed) publish(status("unsupported", "signed-build-required"))
            return
        }
        manual = call != null
        Ota.worker.execute {
            try {
                action()
            } catch (_: Exception) {
                publish(status("error", failure))
            } finally {
                busy.set(false)
            }
        }
    }

    @PluginMethod
    fun getUpdateState(call: PluginCall) {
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
        if (!initialized) {
            initialized = true
            checkLatest(null)
        }
    }

    private fun checkLatest(call: PluginCall?) = launch(call, "check-failed") {
        val store = Ota.store(context)
        val state = store.state()
        // Initial getState can run while the newly activated workspace is mounting.
        if (state.pending == state.active) return@launch
        candidate = null
        publish(status("checking"))
        val version = feed.latest()
        if (state.pending != null && state.candidate != null) {
            if (state.candidate == version) {
                candidate = store.read(state.pending)
                publish(status("downloaded"))
                return@launch
            }
            store.cancelStaged(state.candidate)
        }
        if (version == null || versionCode(version) <= maxOf(BuildConfig.VERSION_CODE, state.floor) ||
            version in state.quarantined || (!manual && version == prefs.getString("skip", null))) {
            publish(status("no-update"))
            return@launch
        }
        val bundle = feed.manifest(version)
        if (bundle.runtime.minWebView > Ota.webView || !state.writes.all { it in bundle.runtime.reads }) {
            publish(status("unsupported", "runtime-unsupported", version))
            return@launch
        }
        candidate = bundle
        publish(status("available"))
    }

    @PluginMethod
    fun checkUpdate(call: PluginCall) = checkLatest(call)

    private fun Bundle.requiresApk() = runtime.abi != BridgeAbi.VERSION || minShell > BuildConfig.VERSION_CODE

    @PluginMethod
    fun downloadUpdate(call: PluginCall) = launch(call, "download-failed") {
        val bundle = requireNotNull(candidate)
        require(feed.latest() == bundle.runtime.version)
        publish(status("downloading"))
        if (bundle.requiresApk()) updater.download(bundle, feed, ::progress)
        else Ota.store(context).stage(bundle, feed, ::progress)
        publish(status("downloaded"))
    }

    @PluginMethod
    fun installUpdate(call: PluginCall) = launch(call, "install-failed") {
        val bundle = requireNotNull(candidate)
        require(current.getString("phase") == "downloaded")
        if (feed.latest() != bundle.runtime.version) {
            Ota.store(context).cancelStaged(bundle.runtime.version)
            candidate = null
            publish(status("no-update"))
            return@launch
        }
        if (bundle.requiresApk()) {
            if (!updater.permission()) {
                publish(status("downloaded", DENIED))
                return@launch
            }
            publish(status("installing"))
            updater.install(bundle.apk)
        } else {
            val state = Ota.store(context).state()
            require(state.candidate == bundle.runtime.version && state.pending != null)
            publish(status("installing"))
            activity.runOnUiThread { activity.recreate() }
        }
    }

    @PluginMethod
    fun deferUpdate(call: PluginCall) {
        manual = false
        publish(status("idle"))
        call.resolve()
    }

    @PluginMethod
    fun skipUpdateVersion(call: PluginCall) {
        val version = call.getString("version")
        if (version == null || version != candidate?.runtime?.version) {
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
