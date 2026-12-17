package com.evbviewer.app.engine

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.graphics.pdf.PdfRenderer
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Base64
import android.util.Log
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import com.evbviewer.app.MainActivity
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit.SECONDS
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class EngineServiceTest {
    @Test fun remoteEngineAssemblesPngAndRetainsPdfUntilAcknowledged() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val connection = CompletableFuture<IBinder>()
        val callback = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                connection.complete(binder)
            }
            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        val id = UUID.randomUUID().toString()
        val staged = app.filesDir.resolve("engine/staging").jobDirectory(id)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            // This test is the consumer of the output. Leave the Activity visible
            // for FGS admission without racing the workspace recovery subscriber.
            scenario.onActivity { it.bridge.webView.settings.javaScriptEnabled = false }
            val service = Intent(app, EngineService::class.java)
            assertTrue(app.bindService(service, callback, Context.BIND_AUTO_CREATE))
            try {
                val binder = connection.get(15, SECONDS)
                assertNull(binder.queryLocalInterface(requireNotNull(binder.interfaceDescriptor)))
                val engine = IEngine.Stub.asInterface(binder)
                check(staged.mkdirs())
                staged.resolve("input-0").writeBytes(Base64.decode(PNG, Base64.DEFAULT))
                staged.resolve("job.json").writeText("""{"kind":"images-to-pdf","options":{"names":["page.png"]},"count":1}""")
                engine.submit(id)
                try {
                    scenario.onActivity { it.startForegroundService(service.setIdentifier(id)) }
                    val deadline = SystemClock.elapsedRealtime() + 15_000
                    var state: JSONObject
                    do {
                        state = JSONObject(engine.status())
                        if (state.optString("phase") !in setOf("queued", "running")) break
                        SystemClock.sleep(50)
                    } while (SystemClock.elapsedRealtime() < deadline)
                    assertEquals(state.toString(), "complete", state.optString("phase"))
                    val output = EngineJobs.output(app.jobRoot, id)
                    PdfRenderer(ParcelFileDescriptor.open(output, ParcelFileDescriptor.MODE_READ_ONLY)).use {
                        assertEquals(1, it.pageCount)
                    }
                    val digest = MessageDigest.getInstance("SHA-256").digest(output.readBytes())
                        .joinToString("") { "%02x".format(it) }
                    Log.i("EvbEngine", "images-to-pdf SHA-256 $digest")
                    // evb-engine run, same PNG and options, no host metadata.
                    assertEquals("4ae4a53f5c6451f5e5f593806646c9e2e7368ca2da8f879962864f1e1f1ec771", digest)
                    engine.acknowledge(id)
                    assertFalse(output.exists())
                } finally {
                    if (!engine.cancel(id)) engine.acknowledge(id)
                }
            } finally {
                staged.deleteRecursively()
                app.unbindService(callback)
            }
        }
    }

    private companion object {
        const val PNG = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAeklEQVR4nO3PUQkAIBTAwBfHeEY0miH8OITBAtxm7fN1wwUNaEEDWtCAFjSgBQ1oQQNa0IAWNKAFDWhBA1rQgBY0oAUNaEEDWtCAFjSgBQ1oQQNa0IAWNKAFDWhBA1rQgBY0oAUNaEEDWtCAFjSgBQ1oQQNa0IAWPHYBFcuBPOU8sicAAAAASUVORK5CYII="
    }
}
