package com.evbviewer.app.ota

import android.content.Intent
import android.os.SystemClock
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.MainActivity
import java.io.File
import java.io.IOException
import java.io.InputStream
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/** Included only in the disposable, locally signed test APK by qaSignedPair.sh. */
@RunWith(AndroidJUnit4::class)
class SignedPair {
    @Test fun validateRealReplacementStageAndBootWorkspace() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext
        val assets = instrumentation.context.assets
        val prefix = "EVB-Viewer-0.1.611-android-web"
        val signed = Ota.verifier.verify(assets.open("$prefix-manifest.json").use { it.readBytes() },
            assets.open("$prefix-manifest.json.sig").use { it.readBytes() })
        assertFalse(BuildConfig.DEBUG)
        assertEquals(106100, BuildConfig.VERSION_CODE)
        assertEquals(106110, signed.apk.code)
        val apk = File(app.cacheDir, signed.apk.name)
        assets.open(signed.apk.name).use { source -> apk.outputStream().use { source.copyTo(it) } }
        verifyArchive(app.packageManager, apk, signed.apk, BuildConfig.SIGNING_CERT_SHA256)
        assertThrows(IllegalArgumentException::class.java) {
            verifyArchive(app.packageManager, apk, signed.apk, "0".repeat(64))
        }
        assertThrows(IllegalArgumentException::class.java) {
            verifyArchive(app.packageManager, apk, signed.apk.copy(code = 106090), BuildConfig.SIGNING_CERT_SHA256)
        }
        apk.appendBytes(byteArrayOf(0))
        assertThrows(IllegalArgumentException::class.java) {
            verifyArchive(app.packageManager, apk, signed.apk, BuildConfig.SIGNING_CERT_SHA256)
        }
        assertEquals(DENIED, permissionFailure(app.packageManager))
        // This fresh instrumentation process has not yet launched a WebView.
        val store = Ota.store(app)
        assertEquals("apk", store.state().active)
        assertEquals(signed.runtime.version, store.state().candidate)
        assertEquals("A", store.state().pending)
        val activity = instrumentation.startActivitySync(Intent(app, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        val deadline = SystemClock.elapsedRealtime() + 35000
        while (store.state().pending != null && SystemClock.elapsedRealtime() < deadline) {
            SystemClock.sleep(200)
        }
        assertEquals("A", store.state().active)
        assertEquals("A", store.state().lastGood)
        assertNull(store.state().pending)
        assertFalse(Ota.failed(app))
        val marker = java.util.concurrent.ArrayBlockingQueue<String>(1)
        instrumentation.runOnMainSync {
            (activity as MainActivity).bridge.webView.evaluateJavascript(
                "document.querySelector('meta[name=qa-ota]')?.content === '0.1.611' && !window.qaLive"
            ) { marker.offer(it) }
        }
        assertEquals("true", marker.poll(5, java.util.concurrent.TimeUnit.SECONDS))
        android.util.Log.i("EvbPair", "Fresh process: N+1 marker in healthy workspace; active and lastGood A")
        instrumentation.runOnMainSync { activity.finish() }
    }
}

@RunWith(AndroidJUnit4::class)
class SignedReplacement {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val app = instrumentation.targetContext
    private val assets = instrumentation.context.assets
    private val prefix = "EVB-Viewer-0.1.611-android-web"
    private val sentinel = File(app.filesDir, "qa-preservation.txt")

    @Test fun requestUpgrade() {
        assertEquals("A", Ota.store(app).state().active)
        val bundle = Ota.verifier.verify(assets.open("$prefix-manifest.json").use { it.readBytes() },
            assets.open("$prefix-manifest.json.sig").use { it.readBytes() })
        val dir = File(app.cacheDir, "updates").also { it.mkdirs() }
        val apk = File(dir, bundle.apk.hash + ".apk")
        assets.open(bundle.apk.name).use { source -> apk.outputStream().use { source.copyTo(it) } }
        verifyArchive(app.packageManager, apk, bundle.apk, BuildConfig.SIGNING_CERT_SHA256)
        val activity = instrumentation.startActivitySync(Intent(app, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        sentinel.writeText(bundle.apk.hash)
        val updater = ApkUpdater(activity)
        assertFalse(updater.permission())
        val deadline = SystemClock.elapsedRealtime() + 120000
        while ((!app.packageManager.canRequestPackageInstalls() || !activity.hasWindowFocus()) &&
            SystemClock.elapsedRealtime() < deadline) SystemClock.sleep(250)
        assertTrue(activity.hasWindowFocus())
        updater.install(bundle.apk)
        // Keep foreground until OS confirmation. Replacement terminates instrumentation.
        SystemClock.sleep(90000)
        fail("OS did not replace the package")
    }

    @Test fun verifyPreservation() {
        val bundle = Ota.verifier.verify(assets.open("$prefix-manifest.json").use { it.readBytes() },
            assets.open("$prefix-manifest.json.sig").use { it.readBytes() })
        assertEquals(bundle.apk.code.toLong(), app.packageManager.getPackageInfo(app.packageName, 0).longVersionCode)
        assertTrue(File(app.applicationInfo.sourceDir).matchesDigest(bundle.apk.size, bundle.apk.hash))
        assertEquals(bundle.apk.hash, sentinel.readText())
        assertEquals(APPLIED, app.getSharedPreferences("updates", 0).getString("result", null))
        assertNull(Ota.boot(app, 124))
        assertEquals("apk", Ota.store(app).state().active)
    }
}

/** Observe actual activity timeouts. Suppress JavaScript only on the two
 * probationary WebViews, before their first page can call markBundleHealthy.
 * Neither the signed files nor the production health timer are changed. */
@RunWith(AndroidJUnit4::class)
class SignedRollback {
    @Test fun skipThenTimeoutTwice() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext.applicationContext as android.app.Application
        val assets = instrumentation.context.assets
        val prefix = "EVB-Viewer-0.1.611-android-web"
        val signed = Ota.verifier.verify(assets.open("$prefix-manifest.json").use { it.readBytes() },
            assets.open("$prefix-manifest.json.sig").use { it.readBytes() })
        val source = object : Artifacts {
            override fun blob(asset: Asset, consume: (InputStream) -> Unit) = throw IOException("offline QA")
            override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) = assets.open("$prefix.zip").use(consume)
        }
        val store = Ota.store(app)
        assertNull(Ota.boot(app, 124))
        Ota.markHealthy(app)
        store.stage(signed, source) { _, _ -> }
        assertTrue(store.cancelStaged(signed.runtime.version))
        assertNull(Ota.boot(app, 124))
        assertNull(store.state().pending)
        Ota.markHealthy(app)
        store.stage(signed, source) { _, _ -> }
        val attempts = java.util.concurrent.CopyOnWriteArrayList<Int>()
        val fallback = java.util.concurrent.CountDownLatch(1)
        val observer = object : android.app.Application.ActivityLifecycleCallbacks {
            override fun onActivityStarted(activity: android.app.Activity) {
                if (activity !is MainActivity) return
                val state = store.state()
                if (state.pending == "A") {
                    attempts.add(state.bootAttempts)
                    activity.bridge.webView.settings.javaScriptEnabled = false
                    android.util.Log.i("EvbPair", "Withheld readiness on pending boot " + state.bootAttempts)
                } else if (state.active == "apk") {
                    fallback.countDown()
                }
            }
            override fun onActivityCreated(a: android.app.Activity, b: android.os.Bundle?) {}
            override fun onActivityResumed(a: android.app.Activity) {}
            override fun onActivityPaused(a: android.app.Activity) {}
            override fun onActivityStopped(a: android.app.Activity) {}
            override fun onActivitySaveInstanceState(a: android.app.Activity, b: android.os.Bundle) {}
            override fun onActivityDestroyed(a: android.app.Activity) {}
        }
        app.registerActivityLifecycleCallbacks(observer)
        try {
            instrumentation.startActivitySync(Intent(app, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            assertTrue(fallback.await(85, java.util.concurrent.TimeUnit.SECONDS))
            assertEquals(listOf(1, 2), attempts.toList())
            assertEquals("apk", store.state().active)
            assertNull(store.state().pending)
            assertTrue(signed.runtime.version in store.state().quarantined)
            android.util.Log.i("EvbPair", "Restored embedded bundle; quarantined " + signed.runtime.version)
        } finally {
            app.unregisterActivityLifecycleCallbacks(observer)
        }
    }
}
