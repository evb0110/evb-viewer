package com.evbviewer.app

import android.Manifest
import android.content.Intent
import android.content.res.Configuration
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.ViewGroup
import android.webkit.PermissionRequest
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.webkit.WebViewCompat
import com.evbviewer.app.documents.AndroidSafDocuments
import com.evbviewer.app.engine.EngineRoutes
import com.evbviewer.app.ota.Ota
import com.getcapacitor.BridgeActivity
import com.getcapacitor.CapConfig
import com.getcapacitor.ServerPath
import kotlin.math.roundToInt

class MainActivity : BridgeActivity() {
    internal lateinit var documents: AndroidSafDocuments
        private set
    private val timer = Handler(Looper.getMainLooper())
    internal var healthy = false
        private set
    private var retired = false
    private var redirected = false
    private var activeFontScale: Float? = null
    private var cameraRequest: PermissionRequest? = null
    private val camera = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val request = cameraRequest ?: return@registerForActivityResult
        cameraRequest = null
        if (granted && !retired) request.grant(arrayOf(PermissionRequest.RESOURCE_VIDEO_CAPTURE))
        else request.deny()
    }
    // Notification access is optional. Never gate a transfer on the answer
    // or ask at startup. Settings also exposes progress and cancellation.
    private val notifications = registerForActivityResult(ActivityResultContracts.RequestPermission()) {}
    internal fun offerNotifications() {
        if (Build.VERSION.SDK_INT < 33) return
        val prefs = getSharedPreferences("updates", MODE_PRIVATE)
        if (prefs.getBoolean("askedNotifications", false)) return
        prefs.edit().putBoolean("askedNotifications", true).apply()
        notifications.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    private val timeout = Runnable {
        if (!retired && !healthy && Ota.failed(this)) {
            retired = true
            recreate()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Callers like Telegram use startActivityForResult without NEW_TASK, which makes Android
        // ignore singleTask and stack a second viewer in the caller's task. Re-enter our own task
        // before creating a WebView/bridge, preserving URI read grants and ClipData.
        redirected = savedInstanceState == null && !isTaskRoot && isDocumentIntent(intent)
        if (redirected) {
            super.onCreate(savedInstanceState)
            startActivity(forwardedDocumentIntent(intent))
            finish()
            return
        }
        super.onCreate(savedInstanceState)
        if (::documents.isInitialized && savedInstanceState == null) documents.acceptIntent(intent)
    }

    private fun isDocumentIntent(candidate: Intent?): Boolean =
        candidate?.action in setOf(Intent.ACTION_VIEW, Intent.ACTION_SEND, Intent.ACTION_SEND_MULTIPLE)

    private fun forwardedDocumentIntent(source: Intent): Intent = Intent(source.action).apply {
        setClass(this@MainActivity, MainActivity::class.java)
        setDataAndType(source.data, source.type)
        source.clipData?.let { clipData = it }
        source.extras?.let { putExtras(it) }
        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }

    override fun load() {
        if (redirected) return
        val major = WebViewCompat.getCurrentWebViewPackage(this)?.versionName
            ?.substringBefore('.')?.toIntOrNull() ?: 0
        if (major < BridgeAbi.MIN_WEBVIEW_MAJOR) {
            setContentView(TextView(this).apply {
                gravity = Gravity.CENTER
                setText(R.string.unsupported_webview)
            })
            return
        }

        val slot = try {
            Ota.boot(this, major)
        } catch (_: Ota.RecoveryRequired) {
            Ota.recover(this)
            return
        }
        val cfg = CapConfig.loadDefault(this)
        check("${cfg.androidScheme}://${cfg.hostname}" == ShellPolicy.ORIGIN)
        check(cfg.serverUrl.isNullOrEmpty() && cfg.allowNavigation.isNullOrEmpty())
        // Explicit ServerPath makes Capacitor post the initial loadUrl. Install
        // interception, permissions and isolation before that first navigation.
        val server = if (slot == null) ServerPath(ServerPath.PathType.ASSET_PATH, "public")
            else ServerPath(ServerPath.PathType.BASE_PATH, slot.absolutePath)
        bridge = bridgeBuilder.setServerPath(server).setConfig(cfg).addPlugin(EvbShell::class.java).create()
        keepRunning = bridge.shouldKeepRunning()
        val view = bridge.webView
        activeFontScale = resources.configuration.fontScale
        view.settings.apply {
            allowContentAccess = false
            allowFileAccess = false
        }
        view.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_IMPORTANT, false)
        documents = AndroidSafDocuments(this, view)
        bridge.setWebViewClient(EvbWebViewClient(bridge, major, { request ->
            EngineRoutes.intercept(this, request) ?: documents.intercept(request)
        }, ::rendererGone))
        view.webChromeClient = object : WebChromeClient() {
            override fun onShowFileChooser(
                view: WebView, callback: ValueCallback<Array<Uri>>, params: FileChooserParams,
            ) = documents.showFileChooser(callback, params)

            override fun onPermissionRequest(request: PermissionRequest) {
                if (retired || cameraRequest != null || !ShellPolicy.isLocal(request.origin.toString()) ||
                    !request.resources.contentEquals(arrayOf(PermissionRequest.RESOURCE_VIDEO_CAPTURE))
                ) {
                    request.deny()
                    return
                }
                cameraRequest = request
                camera.launch(Manifest.permission.CAMERA)
            }

            override fun onPermissionRequestCanceled(request: PermissionRequest) {
                if (cameraRequest === request) cameraRequest = null
            }
        }
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (retired) return
                view.evaluateJavascript(
                    "window.dispatchEvent(new Event('evb:back', { cancelable: true }))",
                ) { unhandled ->
                    if (unhandled != "false" && !retired && !isFinishing) moveTaskToBack(true)
                }
            }
        })
        timer.postDelayed(timeout, 30_000L)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (::documents.isInitialized && !retired) documents.acceptIntent(intent)
    }

    internal fun markHealthy(): Boolean {
        if (retired) return false
        if (!healthy) {
            Ota.markHealthy(this)
            healthy = true
            timer.removeCallbacks(timeout)
            if (BuildConfig.DEBUG) Log.i("EvbShell", "markBundleHealthy")
        }
        return true
    }

    private fun rendererGone(view: WebView) {
        timer.removeCallbacks(timeout)
        if (!retired && !healthy) Ota.failed(this)
        retired = true
        val willRecreate = !isFinishing && !isDestroyed
        disposeWebView(view, preserveDocuments = willRecreate)
        // Start a fresh renderer at the same origin/profile. Browser workspace
        // recovery reopens persisted OPFS checkpoints on its normal cold path.
        if (willRecreate) recreate()
    }

    // Capacitor normally destroys the WebView on window detach. An activity
    // replaced during startup can be destroyed before its window ever attaches.
    private fun disposeWebView(view: WebView, preserveDocuments: Boolean = false) {
        cameraRequest = null
        (view.parent as? ViewGroup)?.removeView(view)
        documents.close(preserveForRecreate = preserveDocuments)
        bridge.onDestroy()
        bridge = null
        view.destroy()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val previous = activeFontScale ?: return
        if (!retired && previous != newConfig.fontScale) {
            val view = bridge?.webView
            if (view != null) {
                view.settings.textZoom = (newConfig.fontScale * 100).roundToInt()
                view.evaluateJavascript(
                    "window.dispatchEvent(new Event('evb:text-zoom-change'))",
                    null,
                )
            }
            activeFontScale = newConfig.fontScale
        }
    }

    override fun onStart() {
        JobAlerts.started(this)
        super.onStart()
    }

    override fun onStop() {
        JobAlerts.stopped(this)
        super.onStop()
    }

    override fun onDestroy() {
        retired = true
        timer.removeCallbacks(timeout)
        cameraRequest = null
        bridge?.webView?.let(::disposeWebView)
        super.onDestroy()
    }
}
