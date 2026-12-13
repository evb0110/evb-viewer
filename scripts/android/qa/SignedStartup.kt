package com.evbviewer.app.ota

import android.os.SystemClock
import android.util.Log
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.evbviewer.app.MainActivity
import java.io.InputStream
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/** The mounted workspace alone initiates getUpdateState. Never call check,
 * stage, install, markHealthy or a bridge method from this fixture. */
@RunWith(AndroidJUnit4::class)
class SignedStartup {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val store = Ota.store(instrumentation.targetContext)
    private val assets = instrumentation.context.assets
    private val confirming = CountDownLatch(1)
    private val approve = CountDownLatch(1)
    private var verified = false
    private var checks = 0
    private var transfers = 0

    private val channel = object : UpdateChannel {
        override fun latest(allowMirror: Boolean): String {
            if (!allowMirror) {
                confirming.countDown()
                check(approve.await(45, TimeUnit.SECONDS))
            }
            return "0.1.611"
        }

        override fun manifest(version: String): Bundle {
            val prefix = "EVB-Viewer-$version-android-web-manifest.json"
            val signed = Ota.verifier.verify(assets.open(prefix).use { it.readBytes() },
                assets.open("$prefix.sig").use { it.readBytes() })
            check(signed.runtime.version == version)
            verified = true
            return signed
        }

        override fun blob(asset: Asset, consume: (InputStream) -> Unit) {
            check(verified && asset.path == "index.html")
            assets.open("index-delta.bin").use(consume)
            transfers++
        }

        override fun zip(bundle: Bundle, consume: (InputStream) -> Unit) = error("unexpected ZIP")
    }

    private fun ActivityScenario<MainActivity>.probe(js: String) {
        val result = ArrayBlockingQueue<String>(1)
        onActivity { it.bridge.webView.evaluateJavascript(js) { value -> result.offer(value) } }
        assertEquals("true", result.poll(5, TimeUnit.SECONDS))
    }

    @Test fun mountedWorkspaceSilentlyStagesOnlyAfterRolloutConfirmation() {
        assertNull(store.state().pending)
        QaStartup.dependencies = channel to { checks++; true }
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                assertTrue("No automatic rollout recheck", confirming.await(60, TimeUnit.SECONDS))
                assertTrue(verified)
                assertEquals(1, transfers)
                assertTrue(checks >= 3)
                var initial: MainActivity? = null
                val deadline = SystemClock.elapsedRealtime() + 35000
                while (initial == null && SystemClock.elapsedRealtime() < deadline) {
                    scenario.onActivity { if (it.healthy) initial = it }
                    if (initial == null) SystemClock.sleep(100)
                }
                assertNotNull(initial)
                scenario.probe("location.origin === 'https://localhost' && !document.querySelector('meta[name=qa-ota]') && (window.qaLive = true)")
                assertNull(store.state().pending)
                Log.i("EvbPair", "Mounted N: signed index delta verified, awaiting rollout; no pending slot")
                approve.countDown()
                Ota.worker.submit {}.get(30, TimeUnit.SECONDS)
                val state = store.state()
                assertEquals("apk", state.active)
                assertEquals("A", state.pending)
                assertEquals("0.1.611", state.candidate)
                assertEquals(0, state.bootAttempts)
                assertEquals("0.1.611", store.read("A").runtime.version)
                instrumentation.waitForIdleSync()
                scenario.onActivity { assertSame(initial, it); assertTrue(it.healthy) }
                scenario.probe("window.qaLive === true && !document.querySelector('meta[name=qa-ota]')")
                Log.i("EvbPair", "Confirmed N+1 pending in A; same healthy N activity and JS context")
            }
        } finally {
            approve.countDown()
            QaStartup.dependencies = null
        }
    }
}
