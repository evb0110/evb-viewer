package com.evbviewer.app.engine

import android.content.Context
internal class SandboxProbe(context: Context) {
    fun probe(): String = throw UnsupportedOperationException("Diagnostic build required")
}
