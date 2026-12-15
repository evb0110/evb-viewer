package com.evbviewer.app.ota

import android.content.Intent
import android.content.pm.PackageManager
import android.os.SystemClock
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.MainActivity
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.json.JSONObject
import org.json.JSONTokener
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/** Offline instrumentation only. QaChannelSwitch supplies authenticated fixture transport;
 * WebView bridge, archive inspection and Android installer remain unmodified. */
@RunWith(AndroidJUnit4::class)
@Suppress("DEPRECATION")
class ChannelSwitch {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val app = instrumentation.targetContext
    private val assets = instrumentation.context.assets
    private val args = InstrumentationRegistry.getArguments()
    private val bridgeStable = args.getString("bridgeStable") ?: "0.1.606"
    private val nightlyVersion = args.getString("nightlyVersion") ?: "0.1.607-nightly.20261215.1"
    private val returnStable = args.getString("returnStable") ?: "0.1.607"
    private lateinit var activity: MainActivity

    private fun preserved() {
        assertEquals("com.evbviewer.app", app.packageName)
        assertEquals("evb-nightly-shared-package-retention-from-v0.1.605\n",
            File(app.filesDir, "qa-preservation.txt").readText())
        assertEquals("0.1.605", app.getSharedPreferences("qa-channel-migration", 0).getString("origin", null))
    }

    private fun installed(expected: String) {
        val installed = app.packageManager.getPackageInfo(app.packageName, PackageManager.GET_SIGNING_CERTIFICATES)
        assertEquals(expected, installed.versionName)
        assertEquals(versionCode(expected).toLong(), installed.longVersionCode)
        assertEquals(BuildConfig.SIGNING_CERT_SHA256, installed.identity().signers.single())
        assertEquals(installed.identity(), app.packageManager.archiveIdentity(File(app.applicationInfo.sourceDir)))
    }

    private fun fixture(version: String, track: UpdateTrack): Bundle {
        val stem = "EVB-Viewer-$version-android-web-manifest.json"
        return Ota.verifier.verify(assets.open(stem).use { it.readBytes() },
            assets.open("$stem.sig").use { it.readBytes() }, track).also {
            require(it.runtime.version == version && it.apk.cert == BuildConfig.SIGNING_CERT_SHA256)
        }
    }

    private fun feed(bundle: Bundle) = object : UpdateChannel {
        override fun latest(allowMirror: Boolean) = bundle.runtime.version
        override fun manifest(version: String) = bundle.also { check(it.runtime.version == version) }
        override fun blob(asset: Asset, consume: (InputStream) -> Unit): Unit = throw IOException("Offline package-only drill")
        override fun zip(bundle: Bundle, consume: (InputStream) -> Unit): Unit = throw IOException("Offline package-only drill")
    }

    private fun seed(bundle: Bundle) {
        val dir = File(app.cacheDir, "updates").also { require(it.isDirectory || it.mkdirs()) }
        val path = File(dir, bundle.apk.hash + ".apk")
        assets.open(bundle.apk.name).use { input -> path.outputStream().use { input.copyTo(it) } }
        verifyArchive(app.packageManager, path, bundle.apk, BuildConfig.SIGNING_CERT_SHA256)
    }

    private fun open() {
        activity = instrumentation.startActivitySync(Intent(app, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) as MainActivity
        await("EVB Capacitor plugin did not load") {
            activity.hasWindowFocus() &&
                runCatching { js("Boolean(window.Capacitor?.Plugins?.EvbShell)") == "true" }.getOrDefault(false)
        }
    }

    private fun js(source: String): String {
        val result = LinkedBlockingQueue<String>(1)
        instrumentation.runOnMainSync { activity.bridge.webView.evaluateJavascript(source) { result.offer(it ?: "null") } }
        return requireNotNull(result.poll(8, TimeUnit.SECONDS)) { "No response from actual WebView" }
    }

    private fun call(method: String, options: JSONObject = JSONObject(), allowBusy: Boolean = false): JSONObject {
        val name = JSONObject.quote(method)
        js("""
            (() => {
              window.qaResult = null;
              window.Capacitor.Plugins.EvbShell[$name]($options).then(
                value => { window.qaResult = {ok:true, value}; },
                error => { window.qaResult = {ok:false, error:String(error)}; }
              );
              return true;
            })()
        """.trimIndent())
        var reply: JSONObject? = null
        await("No native response to $method", timeout = 45_000) {
            reply = JSONTokener(js("window.qaResult")).nextValue() as? JSONObject
            reply != null
        }
        val value = requireNotNull(reply)
        if (allowBusy && !value.getBoolean("ok") && value.optString("error").contains("An update is busy"))
            return JSONObject().put("qaBusy", true)
        assertTrue("$method rejected: $value", value.getBoolean("ok"))
        return value.optJSONObject("value") ?: JSONObject()
    }

    private fun await(message: String, timeout: Long = 40_000, complete: () -> Boolean) {
        val end = SystemClock.elapsedRealtime() + timeout
        while (SystemClock.elapsedRealtime() < end) {
            if (complete()) return
            SystemClock.sleep(250)
        }
        fail(message)
    }

    private fun assertSelection(selected: UpdateTrack, running: UpdateTrack, result: JSONObject = call("getUpdateChannel")) {
        assertTrue(result.getBoolean("supported"))
        assertEquals(selected.wire, result.getString("channel"))
        assertEquals(running.wire, result.getString("buildChannel"))
    }

    private fun check() = await("Native check stayed busy") { call("checkUpdate").optBoolean("started") }

    private fun setTrack(track: UpdateTrack): JSONObject {
        var selected = JSONObject()
        await("Native channel switching stayed busy") {
            selected = call("setUpdateChannel", JSONObject().put("channel", track.wire), allowBusy = true)
            !selected.optBoolean("qaBusy")
        }
        return selected
    }

    private fun awaitPhase(phase: String) =
        await("Expected update phase $phase") { call("getUpdateState").optString("phase") == phase }

    private fun awaitOffer(version: String) {
        await("Did not offer verified $version as a full cached APK") {
            val status = call("getUpdateState")
            status.optString("phase") == "downloaded" && status.optString("version") == version &&
                status.optString("androidPayload") == "apk"
        }
    }

    private fun install(version: String) {
        val previouslyAllowed = app.packageManager.canRequestPackageInstalls()
        val expected = JSONObject().put("expectedVersion", version)
        assertTrue(call("installUpdate", expected).getBoolean("started"))
        if (!previouslyAllowed) {
            // The operator grants permission in real Android Settings; the
            // return itself never starts installation without a fresh tap.
            await("Did not observe Android Settings permission and return to EVB", timeout = 120_000) {
                app.packageManager.canRequestPackageInstalls() && activity.hasWindowFocus()
            }
            awaitOffer(version)
            assertTrue(call("installUpdate", expected).getBoolean("started"))
        }
        // A genuine successful PackageInstaller replacement kills this runner.
        // The subsequent test verifies exact installed bytes and retained data.
        SystemClock.sleep(120_000)
        fail("Android did not replace the package with $version")
    }

    @Test fun installNightly() {
        preserved()
        installed(bridgeStable)
        val stable = fixture(bridgeStable, UpdateTrack.STABLE)
        assertTrue(File(app.applicationInfo.sourceDir).matchesDigest(stable.apk.size, stable.apk.hash))
        val nightly = fixture(nightlyVersion, UpdateTrack.NIGHTLY)
        QaChannelSwitch.source = { track -> feed(if (track == UpdateTrack.NIGHTLY) nightly else stable) }
        try {
            seed(nightly)
            open()
            assertSelection(UpdateTrack.STABLE, UpdateTrack.STABLE)
            check()
            awaitPhase("no-update")
            val selected = setTrack(UpdateTrack.NIGHTLY)
            assertSelection(UpdateTrack.NIGHTLY, UpdateTrack.STABLE, selected)
            awaitOffer(nightlyVersion)
            install(nightlyVersion)
        } finally {
            QaChannelSwitch.source = { null }
        }
    }

    @Test fun returnToNewerStable() {
        preserved()
        installed(nightlyVersion)
        val oldStable = fixture(bridgeStable, UpdateTrack.STABLE)
        val nextStable = fixture(returnStable, UpdateTrack.STABLE)
        val nightly = fixture(nightlyVersion, UpdateTrack.NIGHTLY)
        assertTrue(File(app.applicationInfo.sourceDir).matchesDigest(nightly.apk.size, nightly.apk.hash))
        QaChannelSwitch.source = { track -> feed(if (track == UpdateTrack.NIGHTLY) nightly else oldStable) }
        try {
            open()
            assertSelection(UpdateTrack.NIGHTLY, UpdateTrack.NIGHTLY)
            check()
            awaitPhase("no-update")
            val selected = setTrack(UpdateTrack.STABLE)
            assertSelection(UpdateTrack.STABLE, UpdateTrack.NIGHTLY, selected)
            awaitPhase("no-update")
            installed(nightlyVersion)
            preserved()
            assertTrue(app.packageManager.packageInstaller.mySessions.isEmpty())
            seed(nextStable)
            QaChannelSwitch.source = { track -> feed(if (track == UpdateTrack.STABLE) nextStable else nightly) }
            check()
            awaitOffer(returnStable)
            install(returnStable)
        } finally {
            QaChannelSwitch.source = { null }
        }
    }

    @Test fun verifyReturnedStable() {
        preserved()
        installed(returnStable)
        val returned = fixture(returnStable, UpdateTrack.STABLE)
        assertTrue(File(app.applicationInfo.sourceDir).matchesDigest(returned.apk.size, returned.apk.hash))
        QaChannelSwitch.source = { feed(returned) }
        try {
            open()
            assertSelection(UpdateTrack.STABLE, UpdateTrack.STABLE)
            preserved()
        } finally {
            QaChannelSwitch.source = { null }
        }
    }
}
