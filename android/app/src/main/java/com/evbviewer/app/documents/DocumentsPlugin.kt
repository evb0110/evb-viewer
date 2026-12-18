package com.evbviewer.app.documents

import com.evbviewer.app.MainActivity
import com.getcapacitor.Plugin
import com.getcapacitor.PluginCall
import com.getcapacitor.PluginMethod

abstract class DocumentsPlugin : Plugin() {
    private val documents get() = (activity as MainActivity).documents

    @PluginMethod
    fun pickDocuments(call: PluginCall) = activity.runOnUiThread { documents.pick(call) }

    @PluginMethod
    fun takeDocumentIntent(call: PluginCall) = activity.runOnUiThread { documents.takeIntent(call) }

    @PluginMethod
    fun takeDocumentNotice(call: PluginCall) = activity.runOnUiThread { documents.takeNotice(call) }

    @PluginMethod
    fun beginDocument(call: PluginCall) = activity.runOnUiThread { documents.begin(call) }

    @PluginMethod
    fun finishDocument(call: PluginCall) = activity.runOnUiThread { documents.finish(call) }

    @PluginMethod
    fun statDocument(call: PluginCall) = activity.runOnUiThread { documents.stat(call) }
}
