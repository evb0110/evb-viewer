package com.evbviewer.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent

internal const val ENGINE_ROUTE = "com.evbviewer.app.ENGINE"
internal const val UPDATE_ROUTE = "com.evbviewer.app.UPDATES"
internal const val ENGINE_ALERT = 7403
internal const val UPDATE_ALERT = 7404
private const val ALERTS = "evb-alerts"

internal fun Context.openRoute(route: String) = PendingIntent.getActivity(
    this, 0, Intent(this, MainActivity::class.java).setAction(route), PendingIntent.FLAG_IMMUTABLE,
)

internal fun Context.postAlert(title: Int, route: String = ENGINE_ROUTE) {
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
