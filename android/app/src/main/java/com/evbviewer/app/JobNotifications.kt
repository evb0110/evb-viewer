package com.evbviewer.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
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
        if (!visible) context.showAlert(intent.getIntExtra("title", 0), requireNotNull(intent.action))
    }

    companion object {
        private var visible = false

        internal fun started(context: Context) {
            visible = true
            val manager = requireNotNull(context.getSystemService(NotificationManager::class.java))
            manager.cancel(ENGINE_ALERT)
            manager.cancel(UPDATE_ALERT)
            if (!UpdateDownloads.busy(context)) manager.cancel(UPDATE_JOB)
        }

        internal fun stopped() { visible = false }
    }
}

internal fun Context.postAlert(title: Int, route: String = ENGINE_ROUTE) {
    sendBroadcast(Intent(this, JobAlerts::class.java).addFlags(Intent.FLAG_RECEIVER_FOREGROUND).setAction(route).putExtra("title", title))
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
