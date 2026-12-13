package com.evbviewer.app.engine

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.util.Log
import androidx.test.platform.app.InstrumentationRegistry
import com.evbviewer.app.BuildConfig
import java.io.File
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit.SECONDS
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class EngineServiceTest {
    @Test fun engineIsRemoteAndCompilationDoesNotAuthorizeProcessing() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val connection = CompletableFuture<IBinder>()
        val callback = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                connection.complete(binder)
            }
            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        assertTrue(app.bindService(Intent(app, EngineService::class.java), callback, Context.BIND_AUTO_CREATE))
        try {
            val binder = connection.get(15, SECONDS)
            assertNull(binder.queryLocalInterface(requireNotNull(binder.interfaceDescriptor)))
            val engine = IEngine.Stub.asInterface(binder)
            val expectedCapabilities = if (BuildConfig.ENGINE_QA) """["OCR","SCAN_CLEANUP","PAGE_OPS"]""" else "[]"
            assertEquals(expectedCapabilities, engine.capabilities())
            val file = File.createTempFile("engine-input-", ".bin", app.cacheDir)
            try {
                file.writeText("test")
                val id = UUID.randomUUID().toString()
                ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY).use { input ->
                    assertThrows(IllegalArgumentException::class.java) { engine.submit(id, if (BuildConfig.ENGINE_QA) "UNSUPPORTED" else "OCR", "{}", input) }
                }
                assertFalse(engine.pendingOutputs().contains(id))
            } finally {
                file.delete()
            }
            val probe = JSONObject(engine.probeSandbox())
            Log.i("EvbEngineProbe", probe.toString())
            assertFalse(probe.getBoolean("production"))
            assertEquals(expectedCapabilities, engine.capabilities())
        } finally {
            app.unbindService(callback)
        }
    }
}
