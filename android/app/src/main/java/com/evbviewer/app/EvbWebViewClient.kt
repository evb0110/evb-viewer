package com.evbviewer.app

import android.webkit.RenderProcessGoneDetail
import android.webkit.ServiceWorkerClient
import android.webkit.ServiceWorkerController
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.getcapacitor.Bridge
import com.getcapacitor.BridgeWebViewClient
import com.getcapacitor.WebViewLocalServer
import java.lang.ref.WeakReference

internal class EvbWebViewClient(
    bridge: Bridge,
    major: Int,
    private val intercept: (WebResourceRequest) -> WebResourceResponse?,
    private val rendererGone: (WebView) -> Unit,
) : BridgeWebViewClient(bridge) {
    private val localServer = bridge.localServer
    private val headers = ShellPolicy.headers(enableIsolation(bridge.webView, major))

    init {
        // Android WebView sends frame-less dedicated worker subrequests
        // through the service-worker callback, even without a registered SW.
        ServiceWorkerController.getInstance().setServiceWorkerClient(WorkerAssets(localServer, headers))
    }

    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) =
        !ShellPolicy.isLocal(request.url.toString())

    override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
        if (!ShellPolicy.isLocal(request.url.toString())) {
            // Subresources (e.g. pinned OCR models) are controlled by the document CSP.
            return if (request.isForMainFrame) blocked() else null
        }
        val path = request.url.path ?: return blocked()
        if (path.startsWith("/_capacitor_") || '\\' in path || ".." in path.split('/')) return blocked()
        if (path.startsWith("/_evb/")) return intercept(request) ?: blocked()
        return assetResponse(localServer, request, headers)
    }

    override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
        rendererGone(view)
        return true
    }

    // The allowlist alone does not imply SAB. The existing WASM runtime checks
    // crossOriginIsolated and SharedArrayBuffer before starting threaded workers.
    private fun enableIsolation(view: WebView, major: Int): Boolean {
        if (major < 153 ||
            !WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE) ||
            !WebViewFeature.isFeatureSupported(WebViewFeature.CROSS_ORIGIN_ISOLATED_ALLOWLIST)
        ) return false
        return try {
            WebViewCompat.getProfile(view).setCrossOriginIsolatedAllowlist(setOf(ShellPolicy.ORIGIN))
            true
        } catch (_: UnsupportedOperationException) {
            false
        }
    }
}

// The controller outlives Activity recreation. Do not retain an old bridge,
// and never choose a slot independently of the foreground WebView.
private class WorkerAssets(
    server: WebViewLocalServer,
    private val headers: Map<String, String>,
) : ServiceWorkerClient() {
    private val owner = WeakReference(server)

    override fun shouldInterceptRequest(request: WebResourceRequest): WebResourceResponse? {
        val url = request.url.toString()
        if (!ShellPolicy.isLocal(url)) return null
        if (!ShellPolicy.isWorkerAsset(request.method, url)) return blocked()
        return assetResponse(owner.get() ?: return blocked(), request, headers)
    }
}

private fun assetResponse(
    server: WebViewLocalServer,
    request: WebResourceRequest,
    headers: Map<String, String>,
): WebResourceResponse {
    val response = server.shouldInterceptRequest(request) ?: return blocked()
    response.responseHeaders = response.responseHeaders.orEmpty() + headers
    return response
}

private fun blocked() = WebResourceResponse(
    "text/plain", "UTF-8", 403, "Forbidden", emptyMap(), ByteArray(0).inputStream(),
)
