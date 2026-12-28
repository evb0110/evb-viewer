package com.evbviewer.app.engine

import android.app.AlertDialog
import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.ServiceConnection
import android.os.IBinder
import androidx.core.content.ContextCompat
import com.evbviewer.app.ENGINE_ROUTE
import com.evbviewer.app.JobAlerts
import com.evbviewer.app.MainActivity
import com.evbviewer.app.R
import com.evbviewer.app.UPDATE_ROUTE
import com.evbviewer.app.ota.UpdaterPlugin
import com.getcapacitor.JSObject
import com.getcapacitor.PluginCall
import com.getcapacitor.PluginMethod
import java.util.concurrent.Executors

abstract class EnginePlugin : UpdaterPlugin() {
    private val host get() = activity as MainActivity
    private val worker = Executors.newSingleThreadExecutor()
    private var prompt: AlertDialog? = null
    private val promptGate = EnginePromptGate()
    private var visible = false
    private var bound = false
    private var engine: IEngine? = null
    private val pending = mutableListOf<(IEngine?) -> Unit>()
    private val service get() = Intent(context, EngineService::class.java)
    private val changes = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = changed()
    }
    private fun changed(route: String = "job") {
        notifyListeners("engineJob", JSObject().put("route", route), route != "job")
    }

    private fun connected(value: IEngine?) {
        engine = value
        val calls = pending.toList()
        pending.clear()
        calls.forEach { it(value) }
    }

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            if (!bound) return
            connected(IEngine.Stub.asInterface(binder))
            changed()
        }
        override fun onServiceDisconnected(name: ComponentName) { connected(null) }
    }

    override fun handleOnStart() {
        super.handleOnStart()
        visible = true
        ContextCompat.registerReceiver(context, changes, IntentFilter(EngineService.CHANGED), ContextCompat.RECEIVER_NOT_EXPORTED)
        // A stale progress notification needs a fresh service to recover its journal.
        if (context.getSystemService(NotificationManager::class.java)?.activeNotifications
                ?.any { it.id == EngineService.NOTIFICATION } == true) connect {}
        bindPending()
        changed()
    }

    override fun handleOnResume() {
        super.handleOnResume()
        route(activity.intent)
    }

    override fun handleOnNewIntent(intent: Intent) {
        super.handleOnNewIntent(intent)
        route(intent)
    }

    private fun route(intent: Intent) {
        when (intent.action) {
            UPDATE_ROUTE -> changed("updates")
            ENGINE_ROUTE -> changed("document")
            else -> return
        }
        intent.action = Intent.ACTION_MAIN
    }

    override fun handleOnStop() {
        detach()
        super.handleOnStop()
    }

    private fun detach() {
        if (visible) context.unregisterReceiver(changes)
        visible = false
        if (bound) context.unbindService(connection)
        bound = false
        engine = null
    }

    override fun handleOnDestroy() {
        detach()
        prompt?.dismiss()
        prompt = null
        promptGate.dismissed()
        connected(null)
        worker.shutdown()
        super.handleOnDestroy()
    }

    private fun connect(action: (IEngine?) -> Unit) {
        if (engine != null || worker.isShutdown) return action(engine)
        // A transfer or import may finish after Home. Keep the handoff in
        // this Activity until visible again. Never bind or start from hiding.
        pending.add(action)
        bindPending()
    }

    private fun bindPending() {
        if (visible && !bound && pending.isNotEmpty()) {
            bound = context.bindService(service, connection, Context.BIND_AUTO_CREATE)
            if (!bound) connected(null)
        }
    }

    private fun command(call: PluginCall, action: (IEngine) -> Unit) = activity.runOnUiThread {
        connect { remote ->
            if (remote == null) call.reject("Document service unavailable")
            else worker.execute {
                try {
                    action(remote)
                } catch (_: Exception) {
                    call.reject("Document service request failed")
                }
            }
        }
    }

    @PluginMethod
    fun submitEngine(call: PluginCall) = activity.runOnUiThread {
        host.documents.stage(call) { id, dir ->
            connect { remote ->
                if (remote == null) {
                    dir.deleteRecursively()
                    call.reject("Start document processing while EVB Viewer is visible")
                } else worker.execute {
                    try {
                        remote.submit(id)
                        start(call, id, remote)
                    } catch (_: Exception) {
                        dir.deleteRecursively()
                        call.reject("Cannot submit the document job")
                    }
                }
            }
        }
    }

    @PluginMethod
    fun resumeEngine(call: PluginCall) = command(call) { remote ->
        val id = requireNotNull(call.getString("id"))
        remote.resume(id)
        start(call, id, remote)
    }

    private fun start(call: PluginCall, id: String, remote: IEngine) = activity.runOnUiThread {
        val started = visible && !activity.isFinishing && !activity.isDestroyed && runCatching {
            host.offerNotifications()
            context.startForegroundService(service.setIdentifier(id)) != null
        }.getOrDefault(false)
        if (!started && !worker.isShutdown) worker.execute {
            runCatching { remote.pause(id) }
            changed()
        }
        call.resolve(JSObject().put("id", id))
    }

    @PluginMethod
    fun engineStatus(call: PluginCall) = activity.runOnUiThread {
        if (!visible || (!bound && context.jobRoot.list().isNullOrEmpty())) {
            call.resolve(JSObject().put("visible", visible))
        } else command(call) { remote ->
            val state = JSObject(remote.status())
            val response = JSObject().put("visible", true)
            if (state.has("id")) {
                response.put("job", state)
                if (state.getString("phase") == "complete") {
                    response.put("report", EngineJobs.result(context.jobRoot, requireNotNull(state.getString("id"))).get("report"))
                }
            }
            call.resolve(response)
        }
    }

    @PluginMethod
    fun cancelEngine(call: PluginCall) = command(call) {
        it.cancel(requireNotNull(call.getString("id")))
        call.resolve()
    }

    @PluginMethod
    fun acknowledgeEngine(call: PluginCall) = command(call) {
        val id = requireNotNull(call.getString("id"))
        it.acknowledge(id)
        activity.runOnUiThread { JobAlerts.acknowledged(id) }
        call.resolve()
    }

    @PluginMethod
    fun promptEngine(call: PluginCall) = activity.runOnUiThread {
        val canShow = visible && !activity.isFinishing && !activity.isDestroyed
        val reason = call.getString("reason")
        val message = when (reason) {
            "interrupted" -> R.string.engine_interrupted
            "thermal" -> R.string.engine_thermal
            "battery" -> R.string.engine_battery
            "saver" -> R.string.engine_saver
            "visibility" -> R.string.engine_visibility
            "timeout" -> R.string.engine_timeout
            "failed" -> R.string.engine_failed
            "review" -> R.string.engine_review_unavailable
            "complete" -> R.string.engine_finished
            else -> R.string.engine_paused
        }
        promptGate.open(
            canShow = canShow,
            resolve = { action -> call.resolve(JSObject().put("action", action)) },
            show = {
                val dialog = AlertDialog.Builder(activity).setMessage(message)
                when (reason) {
                    "failed", "complete", "review" -> dialog.setPositiveButton(android.R.string.ok) { _, _ -> promptGate.choose("ok") }
                    else -> dialog.setPositiveButton(R.string.engine_resume) { _, _ -> promptGate.choose("resume") }
                        .setNegativeButton(R.string.engine_discard) { _, _ -> promptGate.choose("discard") }
                }
                prompt = dialog.setCancelable(false).setOnDismissListener {
                    prompt = null
                    promptGate.dismissed()
                }.show()
            },
        )
    }
}
