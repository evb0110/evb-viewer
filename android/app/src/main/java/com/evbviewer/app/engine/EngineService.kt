package com.evbviewer.app.engine

import android.app.ActivityManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import androidx.core.content.ContextCompat
import com.evbviewer.app.ENGINE_ALERT
import com.evbviewer.app.ENGINE_ROUTE
import com.evbviewer.app.R
import com.evbviewer.app.openRoute
import com.evbviewer.app.postAlert
import java.util.concurrent.Executors
import org.json.JSONObject

class EngineService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private val runtime by lazy { NativeEngine() }
    private val jobs by lazy { EngineJobs(jobRoot, runtime, ::availableMemoryBytes, models()::verified) }
    private val notifications by lazy { requireNotNull(getSystemService(NotificationManager::class.java)) }
    private val power by lazy { requireNotNull(getSystemService(PowerManager::class.java)) }
    private val wake by lazy { power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "EVB:DocumentJob") }
    private var visible = false
    private var battery: Intent? = null
    private var current: String? = null
    private var generation = 0
    private val thermal = PowerManager.OnThermalStatusChangedListener { checkPower() }
    private val changes = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_BATTERY_CHANGED) battery = intent
            checkPower()
        }
    }

    override fun onCreate() {
        super.onCreate()
        notifications.cancel(NOTIFICATION)
        jobs.recover()
        notifications.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.engine_channel), NotificationManager.IMPORTANCE_LOW)
        )
        power.addThermalStatusListener(thermal)
        battery = ContextCompat.registerReceiver(this, changes, IntentFilter().apply {
            addAction(Intent.ACTION_BATTERY_CHANGED)
            addAction(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED)
            addAction(NotificationManager.ACTION_APP_BLOCK_STATE_CHANGED)
            addAction(NotificationManager.ACTION_NOTIFICATION_CHANNEL_BLOCK_STATE_CHANGED)
        }, ContextCompat.RECEIVER_NOT_EXPORTED)
    }

    private fun availableMemoryBytes(): Long {
        val info = ActivityManager.MemoryInfo()
        requireNotNull(getSystemService(ActivityManager::class.java)).getMemoryInfo(info)
        return info.availMem
    }

    private fun changed() = sendBroadcast(Intent(CHANGED).setPackage(packageName))

    private val binder = object : IEngine.Stub() {
        override fun submit(id: String) = jobs.submit(id)
        override fun resume(id: String) = jobs.resume(id)
        override fun pause(id: String) { jobs.pause(id, "visibility") }
        override fun cancel(id: String) = jobs.cancel(id).also { cancelled ->
            if (cancelled) main.post {
                if (current == null || current == id) stop()
                notifications.cancel(ENGINE_ALERT)
                changed()
            }
        }
        override fun status() = jobs.status()
        override fun acknowledge(id: String) = jobs.acknowledge(id)
    }

    // The Activity only holds this binding between onStart and onStop.
    override fun onBind(intent: Intent): android.os.IBinder {
        visible = true
        return binder
    }

    override fun onUnbind(intent: Intent): Boolean {
        visible = false
        checkPower()
        return true
    }

    override fun onRebind(intent: Intent) { visible = true }

    private fun checkPower() {
        val id = current ?: return
        val level = battery?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = battery?.getIntExtra(BatteryManager.EXTRA_SCALE, 0) ?: 0
        val unplugged = battery?.getIntExtra(BatteryManager.EXTRA_PLUGGED, -1) == 0
        val thermalStatus = power.currentThermalStatus
        when {
            thermalStatus >= PowerManager.THERMAL_STATUS_SEVERE -> pause(id, "thermal")
            power.isPowerSaveMode -> pause(id, "saver")
            unplugged && level >= 0 && scale > 0 && level * 100 <= scale * 15 -> pause(id, "battery")
            !visible && (!notifications.areNotificationsEnabled() ||
                notifications.getNotificationChannel(CHANNEL).importance == NotificationManager.IMPORTANCE_NONE) ->
                pause(id, "visibility")
            else -> runtime.setConcurrency(if (thermalStatus == PowerManager.THERMAL_STATUS_MODERATE) 1 else 0)
        }
    }

    private fun notification(id: String, done: Int = 0, total: Int = 0): Notification {
        val intent = Intent(this, EngineService::class.java).setAction(CANCEL).setIdentifier(id)
        val action = PendingIntent.getService(this, 0, intent, PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.stat_sys_upload)
            .setContentTitle(getString(R.string.engine_notification))
            .setContentIntent(openRoute(ENGINE_ROUTE))
            .setOngoing(true).setOnlyAlertOnce(true).setProgress(total, done, total <= 0)
            .addAction(Notification.Action.Builder(null, getString(R.string.cancel), action).build())
            .build()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val id = intent?.identifier
        if (id == null || intent.action == CANCEL) {
            val cancelled = id != null && jobs.cancel(id)
            if (current == null || (current == id && cancelled)) stop()
            changed()
            return START_NOT_STICKY
        }
        val type = if (Build.VERSION.SDK_INT >= 35) ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROCESSING
            else ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
        try {
            startForeground(NOTIFICATION, notification(id), type)
        } catch (_: RuntimeException) {
            pause(id, "timeout")
            return START_NOT_STICKY
        }
        current = id
        generation = startId
        checkPower()
        if (current == null) return START_NOT_STICKY
        wake.acquire(6L * 60 * 60 * 1000)
        worker.execute {
            var percent = -1L
            try {
                jobs.execute(id) { done, total ->
                    val next = if (total > 0) 100L * done / total else 0L
                    if (next != percent) {
                        percent = next
                        main.post {
                            if (generation == startId) {
                                notifications.notify(NOTIFICATION, notification(id, done, total))
                                changed()
                            }
                        }
                    }
                }
            } finally {
                main.post {
                    if (generation == startId) {
                        val state = JSONObject(jobs.status())
                        stop()
                        if (state.optString("id") == id) {
                            when (state.optString("phase")) {
                                "complete" -> postAlert(if (state.getString("kind") == "scan-detect")
                                    R.string.engine_review else R.string.engine_finished, resultId = id)
                                "failed" -> postAlert(R.string.engine_failed, resultId = id)
                            }
                        }
                        changed()
                    }
                }
            }
        }
        return START_NOT_STICKY
    }

    private fun pause(id: String, reason: String) {
        val paused = jobs.pause(id, reason)
        if (paused) postAlert(R.string.engine_paused)
        // Recents first hides the Activity. A started service can receive
        // onTaskRemoved after that visibility pause. Drop foreground status
        // and the wake lock immediately, leaving Android free to reclaim it.
        stop(keepStarted = paused && reason != "timeout")
        changed()
    }

    private fun stop(keepStarted: Boolean = false) {
        current = null
        generation = 0
        if (wake.isHeld) wake.release()
        stopForeground(STOP_FOREGROUND_REMOVE)
        notifications.cancel(NOTIFICATION)
        if (!keepStarted) stopSelf()
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        JSONObject(jobs.status()).optString("id").takeIf { it.isNotEmpty() }?.let(jobs::cancel)
        notifications.cancel(ENGINE_ALERT)
        stop()
        // JNI may still be inside a single page. The journal is already
        // withdrawn and this private process hosts no update or UI work.
        android.os.Process.killProcess(android.os.Process.myPid())
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        current?.let { pause(it, "timeout") } ?: stop()
    }

    override fun onDestroy() {
        power.removeThermalStatusListener(thermal)
        unregisterReceiver(changes)
        current?.let { jobs.pause(it, "interrupted") }
        stop(keepStarted = true)
        super.onDestroy()
    }

    companion object {
        // A cooperative cancellation can outlive this Service instance.
        private val worker = Executors.newSingleThreadExecutor()
        private const val CHANNEL = "evb-engine"
        internal const val NOTIFICATION = 7401
        private const val CANCEL = "com.evbviewer.app.engine.CANCEL"
        internal const val CHANGED = "com.evbviewer.app.engine.CHANGED"
    }
}
