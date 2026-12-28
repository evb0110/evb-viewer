package com.evbviewer.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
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

// EngineService lives in :engine. Serialize both kinds of alert with Activity
// start/stop on the app main thread, including when the app has been killed.
class JobAlerts : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val title = intent.getIntExtra("title", 0)
        val id = intent.identifier
        if (id != null) {
            pendingResult = id to title
            if (!visible) deliverResult(context)
        } else if (!visible) {
            context.showAlert(title, requireNotNull(intent.action))
        }
    }

    companion object {
        private var visible = false
        // A fast job can finish between Home and onStop, before the UI takes its result.
        private var pendingResult: Pair<String, Int>? = null

        private fun deliverResult(context: Context) {
            val (id, title) = pendingResult ?: return
            pendingResult = null
            // Acknowledgement atomically moves the job out of this directory.
            if (context.jobRoot.jobDirectory(id).isDirectory) context.showAlert(title, ENGINE_ROUTE)
        }

        internal fun started(context: Context) {
            visible = true
            val manager = requireNotNull(context.getSystemService(NotificationManager::class.java))
            manager.cancel(ENGINE_ALERT)
            manager.cancel(UPDATE_ALERT)
            if (!UpdateDownloads.busy(context)) manager.cancel(UPDATE_JOB)
        }

        internal fun stopped(context: Context) {
            visible = false
            deliverResult(context)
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
