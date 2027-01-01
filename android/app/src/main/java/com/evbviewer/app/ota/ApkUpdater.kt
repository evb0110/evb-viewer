package com.evbviewer.app.ota

import android.app.Activity
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import com.evbviewer.app.BuildConfig
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption.ATOMIC_MOVE

private const val PACKAGE = BuildConfig.APPLICATION_ID
private const val RESULT = "$PACKAGE.UPDATE_INSTALL_RESULT"
internal const val APPLIED = "update-applied"
internal const val DENIED = "install-permission-denied"

internal data class Identity(val name: String, val code: Long, val signers: List<String>)

internal fun verifyIdentity(apk: Apk, installed: Identity, replacement: Identity, pin: String) {
    require(installed.name == PACKAGE && replacement.name == PACKAGE)
    require(replacement.code == apk.code.toLong() && replacement.code > installed.code)
    require(pin.matches(digestPattern) && pin == apk.cert)
    require(installed.signers.single() == pin && replacement.signers.single() == pin)
}

internal fun PackageInfo.identity(): Identity {
    val info = requireNotNull(signingInfo)
    require(!info.hasMultipleSigners())
    return Identity(packageName, longVersionCode, info.apkContentsSigners.map { it.toByteArray().sha256() })
}

// Android 10's archive parser only collects certificates when GET_SIGNATURES
// is set. Still verify the current APK signer via SigningInfo, never the legacy array.
@Suppress("DEPRECATION")
private fun PackageManager.archiveInfo(file: File): PackageInfo {
    val flags = PackageManager.GET_SIGNING_CERTIFICATES or PackageManager.GET_SIGNATURES
    return requireNotNull(getPackageArchiveInfo(file.path, flags))
}

internal fun PackageManager.archiveIdentity(file: File): Identity = archiveInfo(file).identity()

@Suppress("DEPRECATION")
internal fun verifyArchive(pm: PackageManager, file: File, apk: Apk, pin: String) {
    require(file.matchesDigest(apk.size, apk.hash))
    val flags = PackageManager.GET_SIGNING_CERTIFICATES
    val installed = pm.getPackageInfo(PACKAGE, flags).identity()
    val archive = pm.archiveInfo(file)
    require(apk.name == "EVB-Viewer-${archive.versionName}-android-arm64.apk")
    verifyIdentity(apk, installed, archive.identity(), pin)
}

internal fun permissionFailure(pm: PackageManager) = if (pm.canRequestPackageInstalls()) null else DENIED

// The download worker only has an application context. It can validate a
// package, but has no API for starting Settings or creating an install session.
internal class ApkCache(context: Context) {
    private val pm = context.packageManager
    private val directory = File(context.cacheDir, "updates")
    private fun destination(apk: Apk) = File(directory, apk.hash + ".apk")

    fun download(bundle: Bundle, feed: ReleaseFeed, progress: (Long, Long) -> Unit) {
        directory.mkdirs()
        val apk = bundle.apk
        val file = destination(apk)
        // Keep only the current immutable release and its resumable transfer.
        directory.listFiles()?.filter { it.name != file.name && it.name != file.name + ".part" }
            ?.forEach { it.delete() }
        if (!file.matchesDigest(apk.size, apk.hash)) {
            val partial = File(directory, file.name + ".part")
            feed.download(bundle, partial, progress)
            if (!partial.matchesDigest(apk.size, apk.hash)) {
                partial.delete()
                error("APK digest mismatch")
            }
            Files.move(partial.toPath(), file.toPath(), ATOMIC_MOVE)
        }
        inspect(apk)
    }

    @Suppress("DEPRECATION")
    fun inspect(apk: Apk): File {
        check(isSignedUpdateBuild() && apk.code > BuildConfig.VERSION_CODE)
        val file = destination(apk)
        verifyArchive(pm, file, apk, BuildConfig.SIGNING_CERT_SHA256)
        return file
    }

    fun isReady(apk: Apk): Boolean {
        if (!destination(apk).isFile) return false
        return try {
            inspect(apk)
            true
        } catch (_: Exception) {
            false
        }
    }
}

internal fun Activity.canPrompt() = !isFinishing && !isDestroyed &&
    (this as? LifecycleOwner)?.lifecycle?.currentState == Lifecycle.State.RESUMED

// Losing the foreground is a deferral, not a bad APK. A later tap still
// must flush the workspace and repeat all verification and permission checks.
internal class InstallDeferred : Exception()

internal data class InstallSession(
    val sessionId: Int,
    val appPackageName: String?,
    val committed: Boolean,
    val active: Boolean,
)

internal data class InstallSessionAudit(
    val pending: Boolean,
    val staleIds: List<Int>,
    val clearTracking: Boolean,
)

// Android deactivates a committed session while its confirmation prompt waits
// and reactivates it once the user approves, until the install finishes.
// `allowAwaitingPrompt = false` therefore drops only a prompt nobody answered;
// an approved install is never abandoned, so its own result decides the state.
internal fun auditInstallSessions(
    sessions: List<InstallSession>,
    packageName: String,
    trackedSessionId: Int,
    trackedInstallingCode: Int,
    installedVersionCode: Int,
    allowAwaitingPrompt: Boolean = true,
): InstallSessionAudit {
    val own = sessions.filter { it.appPackageName == packageName }
    val activePending = if (trackedSessionId >= 0 && trackedInstallingCode > installedVersionCode) {
        own.firstOrNull { it.sessionId == trackedSessionId && (it.active || (allowAwaitingPrompt && it.committed)) }
    } else null
    val staleIds = own.filter { it.sessionId != activePending?.sessionId }.map { it.sessionId }
    val clearTracking = activePending == null && trackedInstallingCode != installedVersionCode &&
        (trackedSessionId >= 0 || trackedInstallingCode >= 0)
    return InstallSessionAudit(activePending != null, staleIds, clearTracking)
}

internal fun SharedPreferences.Editor.clearTrackedInstall(): SharedPreferences.Editor =
    remove("installing").remove("sessionId").remove("installSelectionEpoch")
internal fun SharedPreferences.recordUpdateResult(result: String, epoch: Long, version: String? = null, clearTracked: Boolean = false) {
    edit().putString("result", result).putLong("resultSelectionEpoch", epoch).also {
        if (version != null) it.putString("resultVersion", version) else it.remove("resultVersion")
        if (clearTracked) it.clearTrackedInstall()
    }.apply()
}
internal fun SharedPreferences.finishTrackedInstall(result: String, version: String? = null) =
    recordUpdateResult(result, getLong("installSelectionEpoch", 0), version, clearTracked = true)

internal class ApkUpdater(private val activity: Activity) {
    private val pm = activity.packageManager
    private val cache = ApkCache(activity)
    fun canInstall() = permissionFailure(pm) == null

    private fun reconcileSessions(allowAwaitingPrompt: Boolean): Boolean {
        val prefs = activity.getSharedPreferences("updates", Context.MODE_PRIVATE)
        val installer = pm.packageInstaller
        val sessions = installer.mySessions.map {
            InstallSession(it.sessionId, it.appPackageName, it.isCommitted, it.isActive)
        }
        val audit = auditInstallSessions(
            sessions = sessions,
            packageName = PACKAGE,
            trackedSessionId = prefs.getInt("sessionId", -1),
            trackedInstallingCode = prefs.getInt("installing", -1),
            installedVersionCode = BuildConfig.VERSION_CODE,
            allowAwaitingPrompt = allowAwaitingPrompt,
        )
        for (id in audit.staleIds) runCatching { installer.abandonSession(id) }
        if (audit.clearTracking) prefs.edit().clearTrackedInstall().apply()
        return audit.pending
    }

    /** Drops unanswered prompts and leftovers; returns whether an approved install is still running. */
    fun clearStaleSessions() = reconcileSessions(allowAwaitingPrompt = false)

    fun hasPendingInstall() = reconcileSessions(allowAwaitingPrompt = true)

    fun permission(): Boolean {
        if (!activity.canPrompt()) throw InstallDeferred()
        if (canInstall()) return true
        val settings = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:" + activity.packageName))
        activity.runOnUiThread { if (activity.canPrompt()) runCatching { activity.startActivity(settings) } }
        return false
    }

    fun install(apk: Apk, stillCurrent: () -> Boolean = { true }) {
        val selection = Ota.selection(activity)
        val file = cache.inspect(apk)
        check(canInstall() && stillCurrent() && !hasPendingInstall())
        val installer = pm.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(PACKAGE)
            setSize(apk.size)
            if (Build.VERSION.SDK_INT >= 31) {
                setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_REQUIRED)
            }
        }
        val id = installer.createSession(params)
        val prefs = activity.getSharedPreferences("updates", Context.MODE_PRIVATE)
        try {
            installer.openSession(id).use { session ->
                session.openWrite("base.apk", 0, apk.size).use { output ->
                    file.inputStream().use { require(it.copyTo(output) == apk.size) }
                    session.fsync(output)
                }
                val result = Intent(activity, InstallReceiver::class.java).setAction(RESULT)
                val flags = if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
                val target = PendingIntent.getBroadcast(activity, id, result, flags)
                check(prefs.edit().putInt("installing", apk.code).putInt("sessionId", id)
                    .putLong("installSelectionEpoch", selection.epoch).commit())
                if (!activity.canPrompt() || !stillCurrent() || Ota.selection(activity) != selection) throw InstallDeferred()
                session.commit(target.intentSender)
            }
        } catch (failure: Exception) {
            prefs.edit().clearTrackedInstall().apply()
            installer.abandonSession(id)
            throw failure
        }
    }
}

class InstallReceiver : BroadcastReceiver() {
    @Suppress("DEPRECATION")
    override fun onReceive(context: Context, intent: Intent) {
        val prefs = context.getSharedPreferences("updates", Context.MODE_PRIVATE)
        val installer = context.packageManager.packageInstaller
        val requestedIsRunning = prefs.getInt("installing", -1) == BuildConfig.VERSION_CODE
        fun reportApplied() = prefs.finishTrackedInstall(APPLIED, BuildConfig.VERSION_NAME)
        if (intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            if (requestedIsRunning) reportApplied()
            installer.mySessions.filter { it.appPackageName == PACKAGE }
                .forEach { runCatching { installer.abandonSession(it.sessionId) } }
            return
        }
        val sessionId = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1)
        if (intent.action != RESULT || sessionId != prefs.getInt("sessionId", -2)) return
        when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_SUCCESS -> return
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirmation = intent.getParcelableExtra<Intent>(Intent.EXTRA_INTENT)
                if (confirmation != null && runCatching {
                    context.startActivity(confirmation.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }.isSuccess) return
            }
        }
        runCatching { installer.abandonSession(sessionId) }
        // A leftover session for the version that is already running cannot
        // undo that update. Its abort is not an update failure.
        if (requestedIsRunning) {
            reportApplied()
            return
        }
        prefs.finishTrackedInstall("install-failed")
    }
}
