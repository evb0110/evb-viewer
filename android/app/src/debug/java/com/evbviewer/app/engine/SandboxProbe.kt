package com.evbviewer.app.engine

import android.content.Context
import androidx.javascriptengine.IsolateStartupParameters
import androidx.javascriptengine.JavaScriptSandbox
import java.util.concurrent.TimeUnit.SECONDS
import org.json.JSONObject

internal class SandboxProbe(private val context: Context) {
    // Run on a background binder thread. Use only the APK's signed cohorts,
    // never renderer-supplied JavaScript, and never confuse compile with execution.
    @Synchronized fun probe(): String {
        val result = JSONObject().put("production", false)
        if (!JavaScriptSandbox.isSupported()) return result.put("reason", "sandbox-unavailable").toString()
        val connection = JavaScriptSandbox.createConnectedInstanceAsync(context)
        try {
            connection.get(15, SECONDS).use { sandbox ->
                val missing = listOf(
                    JavaScriptSandbox.JS_FEATURE_WASM_COMPILATION,
                    JavaScriptSandbox.JS_FEATURE_PROVIDE_CONSUME_ARRAY_BUFFER,
                    JavaScriptSandbox.JS_FEATURE_PROMISE_RETURN,
                    JavaScriptSandbox.JS_FEATURE_ISOLATE_MAX_HEAP_SIZE,
                    JavaScriptSandbox.JS_FEATURE_ISOLATE_TERMINATION,
                ).filterNot(sandbox::isFeatureSupported)
                if (missing.isNotEmpty()) return result.put("missing", missing).toString()
                val assets = context.assets
                val root = "public/wasm/by-content"
                val cohorts = assets.list(root).orEmpty()
                for (name in listOf("evb-tesseract.wasm", "evb-pdf-page-ops.wasm", "evb-scan-cleanup.wasm")) {
                    val cohort = cohorts.single { name in assets.list("$root/$it").orEmpty() }
                    val params = IsolateStartupParameters().apply { setMaxHeapSizeBytes(512L * 1024 * 1024) }
                    sandbox.createIsolate(params).use { isolate ->
                        isolate.provideNamedData("module", assets.open("$root/$cohort/$name").use { it.readBytes() })
                        val count = isolate.evaluateJavaScriptAsync(
                            """android.consumeNamedDataAsArrayBuffer("module")
                                .then(bytes => WebAssembly.compile(bytes))
                                .then(module => String(WebAssembly.Module.exports(module).length))"""
                        ).get(30, SECONDS).toInt()
                        check(count > 0)
                        result.put(name, count)
                    }
                }
            }
        } catch (error: Exception) {
            connection.cancel(true)
            result.put("reason", error.javaClass.simpleName)
        }
        return result.toString()
    }
}
