package com.evbviewer.app.engine

// One engine prompt at a time. A re-entrant request, a show() failure, or a dialog
// dismissed without a button click resolves "later" once so the WebView caller never hangs.
internal class EnginePromptGate {
    private class Active(private val resolve: (String) -> Unit) {
        private var settled = false
        fun settle(action: String) {
            if (settled) return
            settled = true
            resolve(action)
        }
    }

    private var active: Active? = null

    fun open(canShow: Boolean, resolve: (String) -> Unit, show: () -> Unit): Boolean {
        if (!canShow || active != null) {
            resolve("later")
            return false
        }
        val entry = Active(resolve)
        active = entry
        return try {
            show()
            true
        } catch (_: Exception) {
            if (active === entry) active = null
            entry.settle("later")
            false
        }
    }

    fun choose(action: String) {
        val entry = active ?: return
        active = null
        entry.settle(action)
    }

    fun dismissed() {
        val entry = active ?: return
        active = null
        entry.settle("later")
    }
}
