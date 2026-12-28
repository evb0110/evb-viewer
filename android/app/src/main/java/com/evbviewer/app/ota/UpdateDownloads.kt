package com.evbviewer.app.ota

import android.app.Activity
import android.app.job.JobInfo
import android.app.job.JobScheduler
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Network
import android.os.Build
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import androidx.webkit.WebViewCompat
import com.evbviewer.app.BridgeAbi
import com.evbviewer.app.BuildConfig
import com.evbviewer.app.MainActivity
import com.evbviewer.app.R
import com.evbviewer.app.UPDATE_ROUTE
import com.evbviewer.app.postAlert

internal const val UPDATE_JOB = 7402
private const val HANDOFF_GRACE_MS = 5_000L

internal fun PersistableBundle.request(): DownloadRequest? = runCatching {
    val track = getString("track")
    DownloadRequest(
        requireNotNull(getString("id")), requireNotNull(getString("version")), requireNotNull(getString("digest")),
        getBoolean("apk"), getBoolean("recovery"),
        track?.let { ChannelSelection(UpdateTrack.parse(it), getLong("trackEpoch", -1)) } ?: ChannelSelection(),
    )
}.getOrNull()

internal data class DownloadState(
    val request: DownloadRequest,
    val offer: UpdateOffer? = null,
    val phase: String = "downloading",
    val received: Long = 0,
    val total: Long = 0,
) {
    val percent get() = if (total > 0) (100L * received / total).toInt() else -1
}

// Capture the queued request before probing its selection. Never cancel a replacement.
internal fun checkIdle(
    attached: () -> Boolean, queued: () -> DownloadRequest?, worker: (() -> Unit) -> Unit,
    post: (() -> Unit) -> Unit, matches: (DownloadRequest) -> Boolean, idle: () -> Unit,
) {
    if (attached()) return
    val request = queued() ?: return idle()
    worker {
        if (!matches(request)) post { if (!attached() && queued() == request) idle() }
    }
}

/**
 * Single owner for user-requested transfers. Android owns redelivery, not the
 * WebView. State transitions and subscription changes run on the main thread;
 * all file/network operations use the same serial worker as checks and installs.
 */
internal object UpdateDownloads {
    private val main = Handler(Looper.getMainLooper())
    private var listener: ((DownloadState) -> Unit)? = null
    private var execution: CancellationSignal? = null
    private var publication: PublicationGate? = null
    private var retired: String? = null
    @Volatile var current: DownloadState? = null
        private set

    fun matches(context: Context, request: DownloadRequest) =
        runCatching { Ota.selection(context) == request.selection }.getOrDefault(false)

    private fun pending(context: Context, validate: Boolean = true): DownloadRequest? {
        if (Build.VERSION.SDK_INT < 34) return null
        return context.getSystemService(JobScheduler::class.java)
            ?.getPendingJob(UPDATE_JOB)?.extras?.request()?.takeIf { !validate || matches(context, it) }
    }

    fun whenIdle(app: Context, idle: () -> Unit) =
        checkIdle({ current != null }, { pending(app, validate = false) }, { Ota.worker.execute { it() } },
            { main.post { it() } }, { matches(app, it) }, idle)

    // A renderer may be recreated before Android starts a queued job.
    fun busy(context: Context) = current != null || pending(context) != null

    fun attach(context: Context, observer: (DownloadState) -> Unit) {
        listener = observer
        // A recreated process may have a job waiting for network, before onStartJob.
        if (current == null) pending(context)?.takeIf { it.id != retired }?.let { current = DownloadState(it) }
        current?.let(observer)
    }

    fun detach(observer: (DownloadState) -> Unit) {
        if (listener === observer) listener = null
    }

    private fun publish(state: DownloadState) {
        if (state.phase == "downloading") current = state
        else {
            retired = state.request.id
            current = null
        }
        listener?.invoke(state)
    }

    fun enqueue(activity: Activity, offer: UpdateOffer, selection: ChannelSelection) =
        enqueue(activity, DownloadRequest.from(offer, selection = selection), offer)

    fun enqueueRecovery(activity: Activity) =
        enqueue(activity, DownloadRequest.recoveryProbe(Ota.selection(activity)), null)

    private fun enqueue(activity: Activity, request: DownloadRequest, offer: UpdateOffer?): Boolean {
        if (busy(activity) || !matches(activity, request) || !activity.canPrompt()) return false
        val args = PersistableBundle().apply {
            putString("id", request.id)
            putString("version", request.version)
            putString("digest", request.digest)
            putBoolean("apk", request.apk)
            putBoolean("recovery", request.recovery)
            putString("track", request.selection.track.wire)
            putLong("trackEpoch", request.selection.epoch)
        }
        val state = DownloadState(request, offer)
        publish(state)
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                val job = JobInfo.Builder(UPDATE_JOB, ComponentName(activity, UpdateJob::class.java))
                    .setUserInitiated(true)
                    .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                    .setExtras(args)
                if (offer?.apk == true) job.setEstimatedNetworkBytes(requireNotNull(offer.bundle).apk.size, 0)
                val scheduler = requireNotNull(activity.getSystemService(JobScheduler::class.java))
                check(scheduler.schedule(job.build()) == JobScheduler.RESULT_SUCCESS)
            } else {
                checkNotNull(activity.startForegroundService(
                    Intent(activity, UpdateService::class.java).putExtra("request", args)
                ))
            }
        } catch (_: Exception) {
            publish(state.copy(phase = "error"))
            return false
        }
        (activity as? MainActivity)?.offerNotifications()
        return true
    }

    fun cancel(context: Context, id: String) {
        val state = current?.takeIf { it.request.id == id } ?: return
        if (publication?.claim() == false) return
        execution?.cancel()
        execution = null
        publication = null
        if (Build.VERSION.SDK_INT >= 34) context.getSystemService(JobScheduler::class.java)?.cancel(UPDATE_JOB)
        else context.stopService(Intent(context, UpdateService::class.java))
        publish(state.copy(phase = if (state.offer != null) "available" else "idle"))
    }

    fun stop(context: Context, signal: CancellationSignal, retry: Boolean): Boolean {
        if (execution !== signal || publication?.claim() == false) return false
        signal.cancel()
        execution = null
        publication = null
        val state = current ?: return false
        publish(state.copy(phase = if (retry) "downloading" else "error", received = 0, total = 0))
        if (!retry) context.postAlert(R.string.update_failed, UPDATE_ROUTE)
        return true
    }

    fun run(
        context: Context, request: DownloadRequest, network: Network?,
        notify: (Int) -> Unit, finish: () -> Unit,
    ): CancellationSignal? {
        if (!matches(context, request) || retired == request.id || execution != null ||
            current?.let { it.request != request } == true) return null
        val initial = current ?: DownloadState(request).also(::publish)
        val signal = CancellationSignal()
        execution = signal
        val gate = if (request.apk) null else PublicationGate()
        publication = gate
        val app = context.applicationContext
        Ota.worker.execute {
            var state = initial
            fun progress(received: Long, total: Long) {
                signal.throwIfCanceled()
                val next = state.copy(received = received, total = total)
                if (next.percent == state.percent) return
                state = next
                main.post {
                    if (execution === signal) {
                        publish(next)
                        notify(next.percent)
                    }
                }
            }
            var finishDelay = 0L
            val result = try {
                signal.throwIfCanceled()
                check(!BuildConfig.DEBUG && BuildConfig.VERSION_CODE > 1)
                val store = Ota.store(app)
                fun openFeed(track: UpdateTrack) = ReleaseFeed(app, Ota.verifier, network, signal, ::progress, track)
                val feed = channelFeed(request.selection.track, ::openFeed)
                val webView = WebViewCompat.getCurrentWebViewPackage(app)?.versionName
                    ?.substringBefore('.')?.toIntOrNull() ?: 0
                val prefs = app.getSharedPreferences("updates", Context.MODE_PRIVATE)
                val offer = request.resolve(
                    store, feed, BuildConfig.VERSION_CODE, BridgeAbi.VERSION, webView, initial.offer?.bundle,
                    recoveryTarget = if (request.recovery) prefs.getString("recoveryTarget", null) else null,
                    rememberRecovery = { prefs.edit().putString("recoveryTarget", it).commit() },
                )
                val bundle = offer?.bundle
                if (bundle == null) {
                    state.copy(phase = "no-update", offer = null)
                } else {
                    state = state.copy(offer = offer)
                    signal.throwIfCanceled()
                    val ready = if (request.apk) {
                        ApkCache(app).download(bundle, openFeed(bundle.runtime.track), ::progress)
                        signal.throwIfCanceled()
                        // Never boot a staged web slot instead of this full upgrade.
                        store.cancelStaged(bundle.runtime.version)
                        true
                    } else {
                        store.stage(bundle, feed, mayPublish = {
                            matches(app, request) && feed.latest(allowMirror = false) == request.version && !signal.isCanceled
                        }, publication = gate, progress = ::progress) == StageResult.STAGED
                    }
                    if (ready) state.copy(phase = "downloaded") else state.copy(phase = "no-update", offer = null)
                }
            } catch (_: JobNetworkLost) {
                // Android can close the old socket before JobScheduler sends
                // onNetworkChanged or onStopJob. Do not finish underneath it.
                // Only those callbacks may restart work, never this deadline.
                finishDelay = HANDOFF_GRACE_MS
                state.copy(phase = "error")
            } catch (_: Exception) {
                state.copy(phase = "error")
            }
            main.postDelayed({
                // A stopped job can already have a replacement running. An old
                // socket timeout must never end that job or publish stale UI.
                if (execution === signal) {
                    execution = null
                    publication = null
                    finish()
                    publish(result)
                    when (result.phase) {
                        "downloaded" -> app.postAlert(R.string.update_ready, UPDATE_ROUTE)
                        "error" -> app.postAlert(R.string.update_failed, UPDATE_ROUTE)
                    }
                }
            }, finishDelay)
        }
        return signal
    }
}
