package com.evbviewer.app.ota

import android.content.pm.PackageManager
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.security.MessageDigest
import java.security.DigestInputStream
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/** Uses the actual signed app and runner APKs. Does not bypass the debug install prohibition. */
@RunWith(AndroidJUnit4::class)
@Suppress("DEPRECATION")
class ApkVerificationTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val target = instrumentation.targetContext
    private val pm = target.packageManager
    private val installed = pm.getPackageInfo(target.packageName, PackageManager.GET_SIGNING_CERTIFICATES).identity()
    private val pin = installed.signers.single()

    private fun metadata(file: File): Apk {
        val digest = MessageDigest.getInstance("SHA-256")
        DigestInputStream(file.inputStream(), digest).use { stream ->
            val buffer = ByteArray(65536)
            while (stream.read(buffer) != -1) { /* streamed */ }
        }
        return Apk(file.name, digest.digest().hexDigest(), file.length(), installed.code.toInt() + 10, pin)
    }

    @Test fun realArchiveRejectsWrongSignerVersionHashAndPackageBeforeInstallation() {
        val app = File(target.applicationInfo.sourceDir)
        val runner = File(instrumentation.context.applicationInfo.sourceDir)
        val apk = metadata(app)
        val sessions = pm.packageInstaller.mySessions.map { it.sessionId }
        assertTrue(app.matchesDigest(apk.size, apk.hash))
        assertEquals(installed, pm.getPackageArchiveInfo(app.path, PackageManager.GET_SIGNING_CERTIFICATES)!!.identity())
        assertThrows(IllegalArgumentException::class.java) { verifyArchive(pm, app, apk.copy(hash = "0".repeat(64)), pin) }
        assertThrows(IllegalArgumentException::class.java) { verifyArchive(pm, app, apk.copy(code = installed.code.toInt()), pin) }
        assertThrows(IllegalArgumentException::class.java) { verifyArchive(pm, runner, metadata(runner), pin) }
        val next = installed.copy(code = apk.code.toLong())
        verifyIdentity(apk, installed, next, pin)
        assertThrows(IllegalArgumentException::class.java) {
            verifyIdentity(apk, installed, next, "0".repeat(64))
        }
        assertEquals(sessions, pm.packageInstaller.mySessions.map { it.sessionId })
    }

    @Test fun freshEmulatorDoesNotAllowUnknownSources() {
        assertEquals("install-permission-denied", permissionFailure(pm))
    }
}
