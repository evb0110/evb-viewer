package com.evbviewer.app

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import com.evbviewer.app.engine.EnginePlugin
import com.getcapacitor.PluginCall
import com.getcapacitor.PluginMethod
import com.getcapacitor.annotation.CapacitorPlugin

@CapacitorPlugin(name = "EvbShell")
class EvbShell : EnginePlugin() {
    @PluginMethod
    fun markBundleHealthy(call: PluginCall) {
        val host = activity as MainActivity
        host.runOnUiThread {
            if (host.markHealthy()) call.resolve() else call.reject("Retired WebView")
        }
    }

    @PluginMethod
    fun openExternal(call: PluginCall) {
        val url = call.getString("url")
        if (url == null || !ShellPolicy.isExternal(url)) {
            call.reject("Invalid external URL")
            return
        }
        try {
            activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE))
            call.resolve()
        } catch (e: ActivityNotFoundException) {
            call.reject("No external handler", e)
        }
    }
}
