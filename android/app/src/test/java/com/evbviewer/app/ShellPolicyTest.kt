package com.evbviewer.app

import com.getcapacitor.Plugin
import com.getcapacitor.PluginCall
import com.getcapacitor.PluginMethod
import com.getcapacitor.annotation.CapacitorPlugin
import java.io.File
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ShellPolicyTest {
    @Test fun generatedConfigPreservesStorageOrigin() {
        val config = JSONObject(File(requireNotNull(System.getProperty("evb.config"))).readText())
        assertEquals(BuildConfig.APPLICATION_ID, config.getString("appId"))
        assertEquals("EVB Viewer", config.getString("appName"))
        val server = config.getJSONObject("server")
        assertEquals("https://localhost", "${server.getString("androidScheme")}://${server.getString("hostname")}")
        assertEquals("https://localhost", ShellPolicy.ORIGIN)
        assertFalse(server.has("url"))
        assertFalse(server.has("allowNavigation"))
        assertFalse(server.getBoolean("cleartext"))
        // Capacitor owns WebView zoom configuration, including hidden zoom controls.
        assertTrue(config.getJSONObject("android").getBoolean("zoomEnabled"))
        assertFalse(config.getJSONObject("android").getBoolean("resolveServiceWorkerRequests"))
    }

    @Test fun onlyCohortFilesAndGeneratedScriptsReachTheWorkerAssetServer() {
        val base = "https://localhost/wasm/by-content/" + "a".repeat(64) + "/"
        assertTrue(ShellPolicy.isWorkerAsset("GET", base + "evb-engine.wasm"))
        assertTrue(ShellPolicy.isWorkerAsset("GET", base + "evb-engine-threads.wasm"))
        assertTrue(ShellPolicy.isWorkerAsset("GET", "https://localhost/assets/pdfPageEngine-C_Dv8gyu.js"))
        assertTrue(ShellPolicy.isWorkerAsset("GET", "https://localhost/assets/chunks/example.worker-a12345.js"))
        assertFalse(ShellPolicy.isWorkerAsset("POST", base + "evb-engine.wasm"))
        for (url in listOf(
            "https://localhost/assets/../secret.js", "https://localhost/assets/%2fsecret.js",
            "https://localhost/assets/index.html", "https://localhost/assets", "https://localhost/index.js",
            "https://localhost/_evb/documents/doc", "https://localhost/_capacitor_file_/private",
            "https://localhost/wasm/evb-engine.wasm", base + "../evb-engine.wasm",
            base + "evb-engine.wasm?x", base + "evb-engine%2fwasm", base + "evb-file.html",
            base + "evb-engine.mjs", base.replace("localhost", "example.org") + "evb-engine.wasm",
        )) assertFalse(url, ShellPolicy.isWorkerAsset("GET", url))
    }

    @Test fun reflectedPluginMatchesContract() {
        val plugin = EvbShell::class.java
        assertEquals("EvbShell", requireNotNull(plugin.getAnnotation(CapacitorPlugin::class.java)).name)
        val methods = plugin.methods.filter {
            it.declaringClass != Plugin::class.java && it.isAnnotationPresent(PluginMethod::class.java)
        }
        assertEquals(BridgeAbi.METHODS.sorted(), methods.map { it.name }.sorted())
        methods.forEach { assertEquals(listOf(PluginCall::class.java), it.parameterTypes.toList()) }
    }

    @Test fun navigationAndExternalLaunchAreSeparate() {
        assertTrue(ShellPolicy.isLocal("https://localhost/?a=1"))
        for (url in listOf("https://localhost:8888/", "https://localhost.evil/", "https://localhost@example.org/", "http://localhost/")) {
            assertFalse(ShellPolicy.isLocal(url))
        }
        for (url in listOf("javascript:alert(1)", "https:/bad", "file:///tmp", "content://provider/", "intent://app")) {
            assertFalse(ShellPolicy.isExternal(url))
        }
        assertTrue(ShellPolicy.isExternal("https://example.org/page"))
        assertTrue(ShellPolicy.isExternal("mailto:reader@example.org"))
    }

    @Test fun isolationDoesNotRemoveBlobWorkersOrFallbackWasm() {
        assertNull(ShellPolicy.headers(false)["Document-Isolation-Policy"])
        assertEquals("isolate-and-require-corp", ShellPolicy.headers(true)["Document-Isolation-Policy"])
        for (enabled in listOf(false, true)) {
            val headers = ShellPolicy.headers(enabled)
            assertEquals("same-origin", headers["Cross-Origin-Opener-Policy"])
            assertEquals("require-corp", headers["Cross-Origin-Embedder-Policy"])
            val csp = headers.getValue("Content-Security-Policy")
            assertTrue("worker-src 'self' blob:" in csp)
            assertTrue("'wasm-unsafe-eval'" in csp)
        }
    }
}
