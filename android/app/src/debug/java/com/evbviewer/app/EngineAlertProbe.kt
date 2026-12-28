package com.evbviewer.app

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** The instrumentation runner itself lives in the UI process and cannot test its absence. */
class EngineAlertProbe : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        context.postAlert(R.string.engine_finished)
    }
}
