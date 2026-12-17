package com.evbviewer.app.ota

import android.app.Instrumentation
import android.content.Context
import android.content.Intent
import android.os.Bundle as StatusBundle
import android.os.Process
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.evbviewer.app.BridgeAbi
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.MainActivity
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.util.concurrent.atomic.AtomicInteger
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Copied into androidTest only in the disposable .605 build from 706125a.
 * Its .606 APK and OTA files are test-runner assets, not shipped app inputs.
 */
@RunWith(AndroidJUnit4::class)
class HistoricalStable {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val app = instrumentation.targetContext
    private val assets = instrumentation.context.assets

    @Test fun requestUpgrade() {
        assertEquals("Run the historical leg only in the isolated, offline emulator", 1,
            Settings.Global.getInt(app.contentResolver, Settings.Global.AIRPLANE_MODE_ON, 0))
        assertFalse(BuildConfig.DEBUG)
        assertEquals("com.evbviewer.app", app.packageName)
        assertEquals("0.1.605", BuildConfig.VERSION_NAME)
        assertEquals(106050, BuildConfig.VERSION_CODE)
        assertEquals(5, BridgeAbi.VERSION)

        val prefix = "EVB-Viewer-0.1.606-android-web"
        val raw = assets.open("$prefix-manifest.json").use { it.readBytes() }
        val signature = assets.open("$prefix-manifest.json.sig").use { it.readBytes() }
        val signed = Ota.verifier.verify(raw, signature)
        assertEquals("v0.1.606", signed.tag)
        assertEquals(6, signed.runtime.abi)
        assertEquals(106060, signed.runtime.code)
        assertEquals(106060, signed.apk.code)
        assertEquals(BuildConfig.SIGNING_CERT_SHA256, signed.apk.cert)

        val activity = instrumentation.startActivitySync(Intent(app, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) as MainActivity
        awaitForeground(activity, 30_000)
        assertTrue("The historical embedded workspace must have booted", Ota.webView >= signed.runtime.minWebView)
        val store = Ota.store(app)
        val baseline = store.state()
        assertEquals("apk", baseline.active)
        assertEquals(106050, baseline.embedded)
        assertEquals(106050, baseline.floor)
        assertNull(baseline.pending)

        // Exercise the shipped .605 policy, not a copied reimplementation or
        // an updater backdoor. The in-process feed supplies only fixture bytes;
        // requesting even one OTA blob or ZIP would fail this test.
        var manifestReads = 0
        val feed = object : UpdateChannel {
            override fun latest(allowMirror: Boolean) = "0.1.606"
            override fun manifest(version: String): Bundle {
                assertEquals("0.1.606", version)
                manifestReads++
                return Ota.verifier.verify(raw, signature)
            }
            override fun blob(asset: Asset, consume: (InputStream) -> Unit) =
                error("The .605 APK must not stage an ABI 7 web bundle")
            override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) =
                error("The .605 APK must not request an ABI 7 OTA ZIP")
        }
        val offer = UpdateCheck(store, feed, BuildConfig.VERSION_CODE, BridgeAbi.VERSION, Ota.webView,
            canTransfer = { true }).run(automatic = true, skipped = null)
        assertEquals(1, manifestReads)
        assertEquals("available", offer.phase)
        assertTrue("Even an automatic .605 check must offer a full APK", offer.apk)
        assertArrayEquals(raw, requireNotNull(offer.bundle).raw)
        assertEquals("apk", store.state().active)
        assertNull(store.state().pending)
        Log.i(LOG, "historical .605 ABI 5 accepted signed .606 ABI 7; automatic check offered APK without staging")

        // Use the exact cache path consumed and verified by the real APK
        // installer. No download performer, system permission or signature
        // check is replaced by instrumentation.
        val dir = File(app.cacheDir, "updates").also { assertTrue(it.isDirectory || it.mkdirs()) }
        val apk = File(dir, signed.apk.hash + ".apk")
        assets.open(signed.apk.name).use { source ->
            FileOutputStream(apk).use { out ->
                assertEquals(signed.apk.size, source.copyTo(out))
                out.fd.sync()
            }
        }
        verifyArchive(app.packageManager, apk, signed.apk, BuildConfig.SIGNING_CERT_SHA256)

        val sentinel = File(app.filesDir, "qa-preservation.txt")
        assertFalse("Expected a fresh historical-install fixture", sentinel.exists())
        FileOutputStream(sentinel).use { out ->
            out.write("evb-nightly-shared-package-retention-from-v0.1.605\n".toByteArray())
            out.fd.sync()
        }
        assertTrue(app.getSharedPreferences("qa-channel-migration", Context.MODE_PRIVATE)
            .edit().putString("origin", "0.1.605").commit())

        val updater = ApkUpdater(activity)
        assertEquals(DENIED, permissionFailure(app.packageManager))
        observePermissionLaunch(activity, updater, signed.apk.code)
        updater.install(signed.apk)
        Log.i(LOG, "historical .605 submitted the signed .606 APK for explicit Android confirmation")
        // Successful replacement kills the historical instrumentation process.
        // The orchestrator must observe the actual package/version/digest and
        // run the next APK's independent retention checks.
        SystemClock.sleep(90_000)
        fail("Android did not replace the .605 APK through the confirmation UI")
    }

    private fun observePermissionLaunch(activity: MainActivity, updater: ApkUpdater, targetCode: Int) {
        val nonce = requireNotNull(InstrumentationRegistry.getArguments().getString("evbConsentNonce"))
        require(Regex("^[0-9a-f]{32}$").matches(nonce))
        val launches = AtomicInteger()
        val verified = AtomicInteger()
        val monitor = object : Instrumentation.ActivityMonitor() {
            override fun onStartActivity(intent: Intent): Instrumentation.ActivityResult? {
                if (intent.action != Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES) return null
                launches.incrementAndGet()
                val sourceTask = activity.taskId
                if (
                    intent.dataString != "package:${activity.packageName}" || intent.flags != 0 ||
                    activity.packageName != app.packageName || sourceTask < 0 ||
                    !activity.canPrompt() || !activity.hasWindowFocus()
                ) return null
                val witness = JSONObject()
                    .put("schemaVersion", 1)
                    .put("nonce", nonce)
                    .put("sourcePackage", activity.packageName)
                    .put("sourceActivity", activity.javaClass.name)
                    .put("sourceTaskId", sourceTask)
                    .put("sourcePid", Process.myPid())
                    .put("sourceVersionCode", BuildConfig.VERSION_CODE)
                    .put("targetVersionCode", targetCode)
                    .put("action", intent.action)
                    .put("uri", intent.dataString)
                    .put("flags", intent.flags)
                    .put("elapsedRealtimeMs", SystemClock.elapsedRealtime())
                instrumentation.sendStatus(177, StatusBundle().apply {
                    putString("evbConsentWitness", witness.toString())
                })
                verified.incrementAndGet()
                // Always return null: leave the exact outbound Activity intent
                // alone. OS Settings and the subsequent user-action guard run.
                return null
            }
        }
        instrumentation.addMonitor(monitor)
        try {
            instrumentation.runOnMainSync { assertFalse(updater.permission()) }
            assertEquals("Expected one actual outbound EVB Settings launch", 1, launches.get())
            assertEquals("The observed intent was not for this EVB activity", 1, verified.get())
            Log.i(LOG, "historical .605 opened the app-specific unknown sources permission")
            val deadline = SystemClock.elapsedRealtime() + 120_000
            while (!app.packageManager.canRequestPackageInstalls() && SystemClock.elapsedRealtime() < deadline) {
                SystemClock.sleep(200)
            }
            assertTrue("The app-specific permission was not granted through Android Settings",
                app.packageManager.canRequestPackageInstalls())
            awaitForeground(activity, 30_000)
            assertEquals("Repeated permission launch invalidates the witness", 1, launches.get())
        } finally {
            instrumentation.removeMonitor(monitor)
        }
    }

    private fun awaitForeground(activity: MainActivity, timeoutMs: Long) {
        val deadline = SystemClock.elapsedRealtime() + timeoutMs
        while (SystemClock.elapsedRealtime() < deadline) {
            var focused = false
            instrumentation.runOnMainSync { focused = activity.canPrompt() && activity.hasWindowFocus() }
            if (focused) return
            SystemClock.sleep(200)
        }
        fail("The .605 activity did not resume in the foreground")
    }

    private companion object {
        const val LOG = "EvbChannelQa"
    }
}
