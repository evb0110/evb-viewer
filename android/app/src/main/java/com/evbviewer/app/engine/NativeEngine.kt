package com.evbviewer.app.engine

import org.json.JSONObject

internal interface IEngineRuntime {
    fun execute(attempt: Long, request: JSONObject, progress: (Int, Int) -> Unit): JSONObject
    fun cancel(attempt: Long)
    fun setConcurrency(limit: Int)
}

internal class NativeEngine : IEngineRuntime {
    companion object {
        init { System.loadLibrary("evb_engine") }
    }

    private external fun start(attempt: Long, request: String): String
    external override fun cancel(attempt: Long)
    external override fun setConcurrency(limit: Int)

    @Volatile private var listener: ((Int, Int) -> Unit)? = null
    fun progress(completed: Int, total: Int) {
        listener?.invoke(completed, total)
    }

    override fun execute(attempt: Long, request: JSONObject, progress: (Int, Int) -> Unit): JSONObject {
        listener = progress
        return try {
            JSONObject(start(attempt, request.toString()))
        } finally {
            listener = null
        }
    }
}
