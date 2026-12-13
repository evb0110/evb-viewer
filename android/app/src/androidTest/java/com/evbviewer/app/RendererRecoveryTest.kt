package com.evbviewer.app

import android.os.SystemClock
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

/** Kill only Chromium's renderer, not the application or instrumentation process. */
@RunWith(AndroidJUnit4::class)
class RendererRecoveryTest {
    private fun waitFor(label: String, check: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 45_000
        while (!check()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $label" }
            SystemClock.sleep(150)
        }
    }

    private fun ActivityScenario<MainActivity>.awaitHealthy(previous: MainActivity? = null): MainActivity {
        var active: MainActivity? = null
        waitFor("healthy workspace after WASM initialization") {
            onActivity { if (it !== previous && it.healthy) active = it }
            active != null
        }
        return requireNotNull(active)
    }

    private fun ActivityScenario<MainActivity>.evaluate(js: String): String {
        val results = ArrayBlockingQueue<String>(1)
        onActivity { it.bridge.webView.evaluateJavascript(js) { result -> results.offer(result) } }
        return requireNotNull(results.poll(5, TimeUnit.SECONDS))
    }

    @Test fun healthyRendererRecreatesAtSameOriginWithOpfsIntact() {
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            val initial = scenario.awaitHealthy()
            val key = "evb-renderer-test-" + UUID.randomUUID()
            assertTrue(scenario.evaluate("location.origin === 'https://localhost'") == "true")
            scenario.evaluate("""
                (async () => {
                    const root = await navigator.storage.getDirectory();
                    const file = await root.getFileHandle('$key', {create: true});
                    const writer = await file.createWritable();
                    await writer.write('$key');
                    await writer.close();
                    window.evbProbeWritten = true;
                })()
            """.trimIndent())
            waitFor("OPFS commit") { scenario.evaluate("window.evbProbeWritten") == "true" }
            scenario.onActivity { assertTrue(requireNotNull(it.bridge.webView.webViewRenderProcess).terminate()) }
            scenario.awaitHealthy(initial)
            scenario.evaluate("""
                (async () => {
                    const root = await navigator.storage.getDirectory();
                    const handle = await root.getFileHandle('$key');
                    const contents = await (await handle.getFile()).text();
                    await root.removeEntry('$key');
                    window.evbProbeRestored = contents === '$key';
                })()
            """.trimIndent())
            waitFor("OPFS restore") { scenario.evaluate("window.evbProbeRestored") == "true" }
        }
    }
}
