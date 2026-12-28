package com.evbviewer.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Process
import com.evbviewer.app.engine.jobDirectory
import com.evbviewer.app.engine.jobRoot
import com.evbviewer.app.ota.UPDATE_JOB
import com.evbviewer.app.ota.UpdateDownloads
import java.util.concurrent.ForkJoinPool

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

    fun receive(result: Pair<String, Int>, replay: Long, process: Long) =
        (replay < 0 || pendingResult == result || (replay != process && pendingResult == null))
            .also { if (it) pendingResult = result }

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
        if (id == null) {
            if (state.visible == null) context.showAlert(title, requireNotNull(intent.action))
            return
        }
        if (!state.receive(id to title, intent.getLongExtra("replay", -1), Process.getStartElapsedRealtime()) ||
            state.visible != null) return
        val receipt = goAsync()
        val app = context.applicationContext
        // Acknowledgement atomically moves the job out of this directory.
        state.deliver({ ForkJoinPool.commonPool().execute { it() } }, { app.mainExecutor.execute { it() } },
            { app.jobRoot.jobDirectory(it).isDirectory }, { app.showAlert(it, ENGINE_ROUTE) }, receipt::finish)
    }

    companion object {
        private val state = JobAlertState()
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
            state.pendingResult?.let { (id, title) -> context.postAlert(title, resultId = id, replay = Process.getStartElapsedRealtime()) }
        }
    }
}

internal fun Context.postAlert(title: Int, route: String = ENGINE_ROUTE, resultId: String? = null, replay: Long = -1) {
    sendBroadcast(Intent(this, JobAlerts::class.java).addFlags(Intent.FLAG_RECEIVER_FOREGROUND)
        .setAction(route).setIdentifier(resultId).putExtra("title", title).putExtra("replay", replay))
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
