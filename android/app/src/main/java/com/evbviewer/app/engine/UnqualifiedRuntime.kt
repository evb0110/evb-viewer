package com.evbviewer.app.engine

import java.io.OutputStream

// A successful compile does not prove a portable job runner, corpus parity,
// or renderer-death recovery. The production allowlist stays empty until D2.
internal object UnqualifiedRuntime : IEngineRuntime {
    override val supported = emptySet<Kind>()

    override fun execute(job: Job, output: OutputStream, progress: (Int) -> Unit): Nothing =
        throw UnsupportedOperationException("Whole-job parity not established")

    override fun cancel(id: String) = Unit
}
