package com.evbviewer.app

import android.content.ComponentName
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Telegram opens a file with startActivityForResult from its own task. Android then
 * ignores singleTask and stacks a second viewer, with its own workspace, on the caller.
 */
@RunWith(AndroidJUnit4::class)
class ForResultLaunchTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val app = instrumentation.targetContext.packageName
    private val probe = "$app.test"
    private val viewer = ComponentName(app, MainActivity::class.java.name).flattenToShortString()
    private val record = Regex("""Hist +#\d+: ActivityRecord\{\S+ u0 (\S+) t(\d+)""")

    private fun waitFor(label: String, check: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 60_000
        while (!check()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $label" }
            SystemClock.sleep(200)
        }
    }

    /** Activity records in system tasks, as component to task id. */
    private fun records(): List<Pair<String, Int>> {
        val dump = ParcelFileDescriptor.AutoCloseInputStream(
            instrumentation.uiAutomation.executeShellCommand("dumpsys activity activities"),
        ).bufferedReader().readText()
        return record.findAll(dump).map { it.groupValues[1] to it.groupValues[2].toInt() }.distinct().toList()
    }

    private fun live(): List<MainActivity> {
        val found = mutableListOf<MainActivity>()
        instrumentation.runOnMainSync {
            val monitor = ActivityLifecycleMonitorRegistry.getInstance()
            Stage.values().filter { it != Stage.DESTROYED }.forEach { stage ->
                found += monitor.getActivitiesInStage(stage).filterIsInstance<MainActivity>()
            }
        }
        return found.distinct()
    }

    private fun eval(activity: MainActivity, script: String): String {
        val result = ArrayBlockingQueue<String>(1)
        instrumentation.runOnMainSync {
            activity.bridge?.webView?.evaluateJavascript(script) { result.offer(it) } ?: result.offer("")
        }
        return result.poll(5, TimeUnit.SECONDS).orEmpty()
    }

    private fun tabs(activity: MainActivity): String = eval(
        activity,
        "[...document.querySelectorAll('[data-tab-id]')].map(tab => tab.getAttribute('aria-label')).join('|')",
    )

    private fun recentFiles(activity: MainActivity): String = eval(
        activity,
        "localStorage.getItem('evb-viewer:browser:recentFiles') || ''",
    )

    private fun call(action: String, names: List<String> = emptyList()) {
        val link = Uri.parse("evb-probe://open").buildUpon()
            .appendQueryParameter("action", action)
            .apply { if (names.isNotEmpty()) appendQueryParameter("names", names.joinToString(",")) }
            .build()
        instrumentation.context.startActivity(
            Intent(Intent.ACTION_VIEW, link).setClassName(probe, "com.evbviewer.app.ForResultCallerActivity")
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
    }

    private fun closeCaller() {
        call("close")
        waitFor("caller closed") { records().none { it.first.startsWith("$probe/") } }
    }

    /** Waits until one viewer, rooted in its own task, shows every name and records it in recents, then checks its read grants. */
    private fun opened(names: List<String>): MainActivity {
        var active: MainActivity? = null
        waitFor("one viewer showing $names") {
            val viewers = records().filter { it.first == viewer }
            active = live().singleOrNull()?.takeIf { it.healthy }
            viewers.size == 1 && active?.let { activity ->
                val openTabs = tabs(activity)
                names.all { it.removeSuffix(".pdf") in openTabs }
            } == true
        }
        val activity = requireNotNull(active)
        val snapshot = records()
        val callers = snapshot.filter { it.first.startsWith("$probe/") }.map { it.second }
        assertTrue("caller missing from task records: $snapshot", callers.isNotEmpty())
        assertFalse("viewer joined the caller's task: $snapshot", activity.taskId in callers)
        assertTrue("viewer is not task root: $snapshot", activity.isTaskRoot)
        // Recent Files must reflect every opened document immediately in this single viewer.
        waitFor("recent files include $names") {
            val recents = recentFiles(activity)
            names.all { it in recents }
        }
        // Grants must outlive the redirected launch that carried them.
        for (name in names) {
            val uri = Uri.parse("content://$probe.probe/$name")
            val head = instrumentation.targetContext.contentResolver.openInputStream(uri)!!.use { it.readNBytes(5) }
            assertEquals("%PDF-", String(head))
        }
        return activity
    }

    @Test fun forResultOpensReachTheOneViewerTask() {
        try {
            for (action in listOf("view", "send", "send_multiple")) {
                val count = if (action == "send_multiple") 2 else 1
                fun names() = List(count) { "evb-caller-" + UUID.randomUUID().toString().take(8) + ".pdf" }
                val cold = names()
                call(action, cold)
                val first = opened(cold)
                val running = names()
                call(action, running)
                assertSame(first, opened(cold + running))
                instrumentation.runOnMainSync { first.finish() }
                waitFor("viewer closed") { live().isEmpty() && records().none { it.first == viewer } }
            }
        } finally {
            closeCaller()
        }
    }
}
