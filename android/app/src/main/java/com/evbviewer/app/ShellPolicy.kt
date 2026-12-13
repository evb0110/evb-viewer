package com.evbviewer.app

import java.net.URI

internal object ShellPolicy {
    const val ORIGIN = "https://localhost"

    fun isLocal(url: String): Boolean = url == ORIGIN || url.startsWith("$ORIGIN/")

    // This process-wide callback is not an alternate WebViewClient. Only
    // immutable WASM, glue and generated worker chunks from the selected shell belong on this path.
    private val cohortMember = Regex("""/wasm/by-content/[0-9a-f]{64}/evb-[a-z0-9-]+[.](wasm|mjs)""")

    private val generatedScript = Regex("""/assets/(?:[a-zA-Z0-9_-]+/)*[a-zA-Z0-9_-][a-zA-Z0-9_.-]*[.]js""")

    fun isWorkerAsset(method: String, url: String): Boolean {
        if (method != "GET" || !isLocal(url)) return false
        val path = url.removePrefix(ORIGIN)
        return cohortMember.matches(path) || generatedScript.matches(path)
    }

    fun isExternal(url: String): Boolean {
        val uri = runCatching { URI(url) }.getOrNull() ?: return false
        return when (uri.scheme) {
            "https", "http" -> !uri.host.isNullOrBlank()
            "mailto" -> uri.isOpaque && uri.rawSchemeSpecificPart.isNotBlank()
            else -> false
        }
    }

    fun headers(isolated: Boolean) = buildMap {
        val sentry = BuildConfig.SENTRY_ORIGIN.let { if (it.isBlank()) "" else " $it" }
        put("Content-Security-Policy", listOf(
            "default-src 'self'",
            "script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'",
            "script-src-attr 'none'",
            "style-src 'self' 'unsafe-inline'",
            "img-src 'self' data: blob:",
            "font-src 'self' data:",
            "connect-src 'self' blob: https://raw.githubusercontent.com/evb0110/evb-ocr-models/$sentry",
            "worker-src 'self' blob:",
            "frame-src 'self' blob:",
            "object-src 'none'",
            "base-uri 'self'",
            "frame-ancestors 'none'",
            "form-action 'self'",
        ).joinToString("; "))
        put("Cross-Origin-Opener-Policy", "same-origin")
        put("Cross-Origin-Embedder-Policy", "require-corp")
        put("Cache-Control", "no-store")
        if (isolated) put("Document-Isolation-Policy", "isolate-and-require-corp")
    }
}
