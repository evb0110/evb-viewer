package com.evbviewer.app.engine

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.ParcelFileDescriptor
import com.evbviewer.app.R
import java.util.concurrent.Executors
import org.json.JSONArray

class EngineService : Service() {
    private val worker = Executors.newSingleThreadExecutor()
    private val runtime: IEngineRuntime by lazy { engineRuntime(this) }
    private val diagnostic by lazy { SandboxProbe(this) }
    private val jobs by lazy { EngineJobs(jobRoot, runtime) }
    private val notifications by lazy { requireNotNull(getSystemService(NotificationManager::class.java)) }
    @Volatile private var current: String? = null

    override fun onCreate() {
        super.onCreate()
        jobs.recover()
        notifications.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.engine_channel), NotificationManager.IMPORTANCE_LOW)
        )
    }

    private val binder: IEngine.Stub = object : IEngine.Stub() {
        override fun capabilities() = JSONArray(runtime.supported.map { it.name }).toString()
        override fun probeSandbox() = diagnostic.probe()
        override fun importModel(code: String, data: ParcelFileDescriptor) {
            ParcelFileDescriptor.AutoCloseInputStream(data).use { models().install(code, it) }
        }
        override fun submit(id: String, kind: String, optionsJson: String, input: ParcelFileDescriptor) {
            ParcelFileDescriptor.AutoCloseInputStream(input).use { source ->
                jobs.submit(id, Kind.valueOf(kind), optionsJson, source, input.statSize)
            }
            resume()
        }
        override fun resume() {
            if (jobs.ready().isNotEmpty() && runtime.supported.isNotEmpty()) {
                startForegroundService(Intent(this@EngineService, EngineService::class.java))
            }
        }
        override fun cancel(id: String) = jobs.cancel(id)
        override fun status(id: String) = jobs.status(id)
        override fun pendingOutputs() = jobs.pending().toTypedArray()
        override fun openOutput(id: String): ParcelFileDescriptor =
            ParcelFileDescriptor.open(EngineJobs.output(jobRoot, id), ParcelFileDescriptor.MODE_READ_ONLY)
        override fun acknowledge(id: String) = jobs.acknowledge(id)
        override fun prune() = jobs.prune()
    }

    override fun onBind(intent: Intent) = binder

    private fun notification(id: String?, percent: Int): Notification {
        val builder = Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.stat_sys_upload)
            .setContentTitle(getString(R.string.engine_notification))
            .setOngoing(true).setOnlyAlertOnce(true).setProgress(100, percent, id == null)
        if (id != null) {
            val intent = Intent(this, EngineService::class.java).setAction(CANCEL).setIdentifier(id)
            val action = PendingIntent.getService(this, 0, intent, PendingIntent.FLAG_IMMUTABLE)
            builder.addAction(Notification.Action.Builder(null, getString(R.string.cancel), action).build())
        }
        return builder.build()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == CANCEL) {
            intent.identifier?.let(jobs::cancel)
        }
        val type = if (Build.VERSION.SDK_INT >= 35) ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROCESSING
            else ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
        startForeground(NOTIFICATION, notification(current, 0), type)
        worker.execute {
            try {
                for (id in jobs.ready()) {
                    current = id
                    notifications.notify(NOTIFICATION, notification(id, 0))
                    jobs.execute(id) { percent -> notifications.notify(NOTIFICATION, notification(id, percent)) }
                }
            } finally {
                current = null
                if (stopSelfResult(startId)) stopForeground(STOP_FOREGROUND_REMOVE)
            }
        }
        return START_REDELIVER_INTENT
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        // A killed engine replays only from a committed immutable input.
        current?.let(runtime::cancel)
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        current?.let(runtime::cancel)
        worker.shutdownNow()
        super.onDestroy()
    }

    private companion object {
        const val CHANNEL = "evb-engine"
        const val NOTIFICATION = 7401
        const val CANCEL = "com.evbviewer.app.engine.CANCEL"
    }
}
