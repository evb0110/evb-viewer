package com.evbviewer.app

import android.Manifest
import android.app.Activity
import android.app.Instrumentation
import android.content.ClipData
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.net.Uri
import android.provider.MediaStore
import android.webkit.WebChromeClient
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayOutputStream
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class CameraHandoffTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val app = instrumentation.targetContext
    private val params = object : WebChromeClient.FileChooserParams() {
        override fun createIntent() = Intent(Intent.ACTION_OPEN_DOCUMENT)
        override fun getAcceptTypes() = arrayOf("image/*")
        override fun getFilenameHint(): String? = null
        override fun getTitle(): CharSequence? = null
        override fun getMode() = MODE_OPEN
        override fun isCaptureEnabled() = true
    }

    // Interpose at the outgoing intent. Android still delivers the result through the
    // Activity registry, and the returned URI must remain readable after the callback.
    private fun choose(
        scenario: ActivityScenario<MainActivity>,
        result: (Intent) -> Instrumentation.ActivityResult,
    ): List<Uri> {
        val reply = ArrayBlockingQueue<List<Uri>>(1)
        val monitor = object : Instrumentation.ActivityMonitor() {
            override fun onStartActivity(intent: Intent): Instrumentation.ActivityResult? =
                when (intent.action) {
                    Intent.ACTION_CHOOSER, Intent.ACTION_OPEN_DOCUMENT -> result(intent)
                    else -> null
                }
        }
        instrumentation.addMonitor(monitor)
        try {
            scenario.onActivity { it.documents.showFileChooser({ uris -> reply.offer(uris?.toList().orEmpty()) }, params) }
            return requireNotNull(reply.poll(10, TimeUnit.SECONDS))
        } finally {
            instrumentation.removeMonitor(monitor)
        }
    }

    @Suppress("DEPRECATION")
    @Test fun cameraCanReturnItsOwnOutputInDataClipOrNeither() {
        val permission = Manifest.permission.CAMERA
        val before = app.contentResolver.persistedUriPermissions.map { it.uri }
        if (app.checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                assertTrue(choose(scenario) {
                    assertEquals(Intent.ACTION_OPEN_DOCUMENT, it.action)
                    Instrumentation.ActivityResult(Activity.RESULT_CANCELED, null)
                }.isEmpty())
            }
        }
        assumeTrue(Intent(MediaStore.ACTION_IMAGE_CAPTURE).resolveActivity(app.packageManager) != null)
        instrumentation.uiAutomation.grantRuntimePermission(app.packageName, permission)
        val jpeg = ByteArrayOutputStream().apply {
            val image = Bitmap.createBitmap(8, 8, Bitmap.Config.ARGB_8888)
            assertTrue(image.compress(Bitmap.CompressFormat.JPEG, 90, this))
            image.recycle()
        }.toByteArray()
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            for (source in listOf("data", "clip", "none", "gallery", "cancel")) {
                var output: Uri? = null
                val gallery = Uri.parse("content://test.gallery/images/1")
                try {
                    val chosen = choose(scenario) { chooser ->
                        assertEquals(Intent.ACTION_CHOOSER, chooser.action)
                        val capture = requireNotNull(chooser.getParcelableArrayExtra(Intent.EXTRA_INITIAL_INTENTS)).single() as Intent
                        assertEquals(MediaStore.ACTION_IMAGE_CAPTURE, capture.action)
                        val uri = requireNotNull(capture.getParcelableExtra<Uri>(MediaStore.EXTRA_OUTPUT))
                        output = uri
                        assertEquals(uri, capture.clipData?.getItemAt(0)?.uri)
                        if (source == "cancel") return@choose Instrumentation.ActivityResult(Activity.RESULT_CANCELED, null)
                        if (source != "gallery") requireNotNull(app.contentResolver.openOutputStream(uri)).use { it.write(jpeg) }
                        val result = when (source) {
                            "data" -> Intent().setData(uri)
                            "clip" -> Intent().apply { clipData = ClipData.newRawUri("", uri) }
                            "gallery" -> Intent().setData(gallery)
                            else -> null
                        }
                        Instrumentation.ActivityResult(Activity.RESULT_OK, result)
                    }
                    when (source) {
                        "cancel" -> assertTrue(chosen.isEmpty())
                        "gallery" -> assertEquals(listOf(gallery), chosen)
                        else -> {
                            assertEquals(output, chosen.single())
                            assertArrayEquals(jpeg, requireNotNull(app.contentResolver.openInputStream(chosen.single())).use { it.readBytes() })
                        }
                    }
                } finally {
                    output?.let { app.contentResolver.delete(it, null, null) }
                }
            }
        }
        assertEquals(before, app.contentResolver.persistedUriPermissions.map { it.uri })
    }
}
