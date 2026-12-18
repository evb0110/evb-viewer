package com.evbviewer.app.engine

import org.json.JSONObject

internal interface IEngineRuntime {
    fun execute(request: JSONObject, progress: (Int, Int) -> Unit): JSONObject
    fun cancel()
    fun setConcurrency(limit: Int)
}

internal class NativeEngine : IEngineRuntime {
    companion object {
        init { System.loadLibrary("evb_engine") }
    }

    private external fun start(request: String): String
    external override fun cancel()
    external override fun setConcurrency(limit: Int)

    @Volatile private var listener: ((Int, Int) -> Unit)? = null
    fun progress(completed: Int, total: Int) {
        listener?.invoke(completed, total)
    }

    override fun execute(request: JSONObject, progress: (Int, Int) -> Unit): JSONObject {
        listener = progress
        return try {
            JSONObject(start(request.toString()))
        } finally {
            listener = null
        }
    }
}
