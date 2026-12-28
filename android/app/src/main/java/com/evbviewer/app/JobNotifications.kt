package com.evbviewer.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.AsyncTask
import android.os.Handler
import android.os.Looper
import com.evbviewer.app.engine.jobDirectory
import com.evbviewer.app.engine.jobRoot
import com.evbviewer.app.ota.UPDATE_JOB
import com.evbviewer.app.ota.UpdateDownloads

internal const val ENGINE_ROUTE = "com.evbviewer.app.ENGINE"
internal const val UPDATE_ROUTE = "com.evbviewer.app.UPDATES"
internal const val ENGINE_ALERT = 7403
internal const val UPDATE_ALERT = 7404
private const val ALERTS = "evb-alerts"

internal fun Context.openRoute(route: String) = PendingIntent.getActivity(
    this, 0, Intent(this, MainActivity::class.java).setAction(route), PendingIntent.FLAG_IMMUTABLE,
)

// Main-thread owner. A fresh visible identity rejects results across Home/return.
internal class JobAlertState {
    var visible: Any? = null
    var pendingResult: Pair<String, Int>? = null

    fun started(): Any = Any().also {
        visible = it
        pendingResult = pendingResult?.copy()
    }

    fun deliver(
        worker: (() -> Unit) -> Unit, post: (() -> Unit) -> Unit, exists: (String) -> Boolean,
        show: (Int) -> Unit, done: () -> Unit,
    ) {
        val pending = pendingResult ?: return done()
        worker {
            val found = runCatching { exists(pending.first) }.getOrDefault(false)
            post {
                if (visible != null || pendingResult !== pending) return@post done()
                pendingResult = null
                try { if (found) show(pending.second) } finally { done() }
            }
        }
    }
}

// EngineService lives in :engine. Serialize both kinds of alert with Activity
// start/stop on the app main thread, including when the app has been killed.
class JobAlerts : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val title = intent.getIntExtra("title", 0)
        val id = intent.identifier
        if (id != null) {
            state.pendingResult = id to title
            if (state.visible == null) goAsync().let { deliverResult(context.applicationContext, it::finish) }
        } else if (state.visible == null) {
            context.showAlert(title, requireNotNull(intent.action))
        }
    }

    companion object {
        private val state = JobAlertState()
        private val main = Handler(Looper.getMainLooper())

        @Suppress("DEPRECATION")
        private fun deliverResult(app: Context, done: () -> Unit = {}) =
            // Acknowledgement atomically moves the job out of this directory.
            state.deliver({ AsyncTask.THREAD_POOL_EXECUTOR.execute { it() } }, { main.post { it() } },
                { app.jobRoot.jobDirectory(it).isDirectory }, { app.showAlert(it, ENGINE_ROUTE) }, done)

        internal fun acknowledged(id: String) { if (state.pendingResult?.first == id) state.pendingResult = null }

        internal fun started(context: Context) {
            val visit = state.started()
            val manager = requireNotNull(context.getSystemService(NotificationManager::class.java))
            manager.cancel(ENGINE_ALERT)
            manager.cancel(UPDATE_ALERT)
            UpdateDownloads.whenIdle(context.applicationContext) {
                if (state.visible === visit) manager.cancel(UPDATE_JOB)
            }
        }

        internal fun stopped(context: Context) {
            state.visible = null
            deliverResult(context.applicationContext)
        }
    }
}

internal fun Context.postAlert(title: Int, route: String = ENGINE_ROUTE, resultId: String? = null) {
    sendBroadcast(Intent(this, JobAlerts::class.java).addFlags(Intent.FLAG_RECEIVER_FOREGROUND)
        .setAction(route).setIdentifier(resultId).putExtra("title", title))
}

private fun Context.showAlert(title: Int, route: String) {
    val manager = requireNotNull(getSystemService(NotificationManager::class.java))
    manager.createNotificationChannel(NotificationChannel(ALERTS, getString(R.string.alert_channel), NotificationManager.IMPORTANCE_DEFAULT))
    if (!manager.areNotificationsEnabled()) return
    val notification = Notification.Builder(this, ALERTS)
        .setSmallIcon(R.drawable.ic_folio_notification)
        .setContentTitle(getString(title))
        .setAutoCancel(true)
        .setContentIntent(openRoute(route))
        .build()
    manager.notify(if (route == ENGINE_ROUTE) ENGINE_ALERT else UPDATE_ALERT, notification)
}
