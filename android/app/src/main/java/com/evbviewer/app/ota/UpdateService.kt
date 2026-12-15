package com.evbviewer.app.ota

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.app.job.JobParameters
import android.app.job.JobService
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Network
import android.os.CancellationSignal
import android.os.PersistableBundle
import android.os.PowerManager
import androidx.annotation.RequiresApi
import com.evbviewer.app.MainActivity
import com.evbviewer.app.R

private const val CHANNEL = "evb-updates"

private fun Context.notification(request: DownloadRequest, percent: Int): Notification {
    val manager = requireNotNull(getSystemService(NotificationManager::class.java))
    if (percent == -1) {
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.update_channel), NotificationManager.IMPORTANCE_LOW)
        )
    }
    val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java)
        .setAction(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER), PendingIntent.FLAG_IMMUTABLE)
    val cancel = PendingIntent.getBroadcast(this, 0, Intent(this, CancelUpdate::class.java)
        .setIdentifier(request.id), PendingIntent.FLAG_IMMUTABLE)
    return Notification.Builder(this, CHANNEL)
        .setSmallIcon(android.R.drawable.stat_sys_download)
        .setContentTitle(getString(R.string.update_downloading))
        .setContentText(request.version.ifEmpty { getString(R.string.recovery_check) })
        .setOnlyAlertOnce(true).setOngoing(true)
        .setContentIntent(open)
        .setProgress(100, percent.coerceAtLeast(0), percent < 0)
        .addAction(Notification.Action.Builder(null, getString(R.string.cancel), cancel).build())
        .build()
}

class CancelUpdate : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        intent.identifier?.let { UpdateDownloads.cancel(context, it) }
    }
}

@RequiresApi(34)
class UpdateJob : JobService() {
    private var signal: CancellationSignal? = null

    private var network: Network? = null

    override fun onStartJob(params: JobParameters): Boolean = start(params)

    private fun start(params: JobParameters): Boolean {
        val request = params.extras.request() ?: return false
        if (!UpdateDownloads.matches(this, request)) return false
        network = params.network
        fun show(percent: Int) {
            setNotification(params, UPDATE_JOB, notification(request, percent), JOB_END_NOTIFICATION_POLICY_REMOVE)
        }
        signal = UpdateDownloads.run(this, request, params.network, ::show) {
            signal = null
            jobFinished(params, false)
        }
        if (signal != null) show(-1)
        return signal != null
    }

    override fun onNetworkChanged(params: JobParameters) {
        val previous = signal ?: return
        if (params.network == network || params.extras.request() != UpdateDownloads.current?.request) return
        // Interrupt sockets bound to the old network. The same serial worker
        // revalidates the target and resumes the hash-bound partial, never
        // opening a second connection while the old transfer is still running.
        if (UpdateDownloads.stop(previous, retry = true) && !start(params)) jobFinished(params, false)
    }

    override fun onStopJob(params: JobParameters): Boolean {
        val running = signal ?: return false
        if (params.extras.request() != UpdateDownloads.current?.request) return false
        signal = null
        val retry = params.stopReason != JobParameters.STOP_REASON_CANCELLED_BY_APP &&
            params.stopReason != JobParameters.STOP_REASON_USER &&
            params.stopReason != JobParameters.STOP_REASON_TIMEOUT
        return UpdateDownloads.stop(running, retry) && retry
    }
}

// API 29–33: there is no user-initiated JobScheduler API. Only a direct
// foreground tap starts this service, which owns no Activity or WebView.
class UpdateService : Service() {
    private var signal: CancellationSignal? = null
    private var wakeLock: PowerManager.WakeLock? = null

    override fun onBind(intent: Intent?) = null

    @Suppress("DEPRECATION")
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val request = intent?.getParcelableExtra<PersistableBundle>("request")?.request()
        if (request == null || !UpdateDownloads.matches(this, request)) {
            stopSelfResult(startId)
            return START_NOT_STICKY
        }
        startForeground(UPDATE_JOB, notification(request, -1), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        val running = UpdateDownloads.run(this, request, null, { percent ->
            getSystemService(NotificationManager::class.java)?.notify(UPDATE_JOB, notification(request, percent))
        }) {
            signal = null
            stopSelfResult(startId)
        }
        if (running == null) {
            stopSelfResult(startId)
            return START_NOT_STICKY
        }
        signal = running
        wakeLock = getSystemService(PowerManager::class.java)
            ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "EVB:UpdateDownload")
            ?.apply { acquire(30L * 60 * 1000) }
        return START_REDELIVER_INTENT
    }

    override fun onDestroy() {
        signal?.let { UpdateDownloads.stop(it, retry = false) }
        wakeLock?.let { if (it.isHeld) it.release() }
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }
}
