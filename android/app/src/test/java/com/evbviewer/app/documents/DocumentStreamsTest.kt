package com.evbviewer.app.documents

import com.evbviewer.app.engine.EngineRoutes
import com.evbviewer.app.engine.ModelStore
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.IOException
import java.util.UUID
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class DocumentStreamsTest {
    @get:Rule val tmp = TemporaryFolder()
    @Test fun pdfIntentOnlyFillsInMissingProviderMetadata() {
        val pdf = "application/pdf"
        val binary = "application/octet-stream"
        assertEquals(pdf, sourceMime(null, pdf))
        assertEquals(pdf, sourceMime(binary, pdf))
        assertEquals(binary, sourceMime(null, null))
        assertEquals("image/vnd.djvu", sourceMime("image/vnd.djvu", pdf))
        assertEquals("image/png", sourceMime("image/png", pdf))
    }

    @Test fun pdfShareTitlesWithDotsBecomeOpenablePdfNames() {
        val name = "Invoice 12.03.2026"
        val pdf = "application/pdf"
        val resolvedMime = sourceMime("application/octet-stream", pdf)
        assertEquals("$name.pdf", sourceName(name, resolvedMime, fromIntent = true))
        assertEquals("Invoice.pdf", sourceName("Invoice", pdf, fromIntent = true))
        assertEquals("$name.PDF", sourceName("$name.PDF", pdf, fromIntent = true))
        assertEquals(name, sourceName(name, pdf, fromIntent = false))
        assertEquals("$name.djvu", sourceName("$name.djvu", "image/vnd.djvu", fromIntent = true))
        assertEquals("文".repeat(165) + " 12.03.2026.pdf", sourceName("文".repeat(200) + " 12.03.2026", pdf, fromIntent = true))
    }

    @Test fun sharedFileNamesKeepTheirExtensionWithinTheUtf8CacheLimit() {
        val exact = "Ա".repeat(125) + "1.pdf"
        assertEquals(exact, cacheFileName(safeName(exact)))
        assertEquals("文".repeat(83) + ".pdf", cacheFileName(safeName("文".repeat(175) + ".pdf")))
        assertEquals("📄".repeat(62) + ".pdf", cacheFileName(safeName("📄".repeat(120) + ".pdf")))
        val title = "a".repeat(175) + ".pdf"
        assertEquals(title, safeName("📄$title"))
        assertEquals(".._A_B.pdf", cacheFileName(safeName("../A\\B.pdf")))
    }

    @Test fun singleRangeOnly() {
        assertEquals(2L..4L, parseRange("bytes=2-7", 5))
        assertEquals(2L..4L, parseRange("bytes=2-", 5))
        for (invalid in listOf("bytes=5-5", "bytes=4-1", "bytes=0-1,3-4", "bytes=0-9999999999999999999999")) {
            assertNull(parseRange(invalid, 5))
        }
        assertNull(parseRange("bytes=0-0", 0))
    }

    @Test fun responseStopsAtBoundary() {
        val input = LimitedStream(byteArrayOf(1, 2, 3, 4).inputStream(), 3)
        assertEquals(1, input.read())
        assertArrayEquals(byteArrayOf(2, 3), input.readBytes())
        assertEquals(-1, input.read())
    }

    @Test fun interceptedRangeIsNotSkippedTwice() {
        val input = LimitedStream("1.7content".byteInputStream(), 3, 5)
        assertEquals(8, input.available())
        assertEquals(5L, input.skip(5))
        assertEquals(3, input.available())
        assertEquals("1.7", input.readBytes().decodeToString())
        val direct = LimitedStream("1.7content".byteInputStream(), 3, 5)
        assertEquals("1.7", direct.readBytes().decodeToString())
    }

    @Test fun rejectsDuplicateFramesAndUnverifiedCopies() {
        val out = ByteArrayOutputStream()
        val writer = DocumentWriter(out, 3)
        val first = byteArrayOf(0, 1, 2)
        writer.append(0, first, 1)
        assertThrows(IllegalArgumentException::class.java) { writer.append(0, byteArrayOf(3), 0) }
        assertThrows(IllegalStateException::class.java) { writer.verify(out.toByteArray().inputStream()) }
        writer.append(1, byteArrayOf(3), 0)
        assertArrayEquals(byteArrayOf(1, 2, 3), out.toByteArray())
        writer.verify(out.toByteArray().inputStream())
        val corrupt = DocumentWriter(ByteArrayOutputStream(), 3)
        corrupt.append(0, first, 0)
        assertThrows(IllegalStateException::class.java) { corrupt.verify(out.toByteArray().inputStream()) }
    }

    @Test fun contentWitnessV2MatchesDocumentStoreVectors() {
        assertEquals("content-v2:0:", contentWitnessV2(ByteArray(0).inputStream()))
        assertEquals(
            "content-v2:5:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
            contentWitnessV2("hello".toByteArray().inputStream()),
        )
        val multi = ByteArray(65536 + 7) { index -> (index and 0xff).toByte() }
        assertEquals(
            "content-v2:65543:bbfa18e5773aa21047247c952111b76e0177e8d8019c626009019526b6baf8c8",
            contentWitnessV2(multi.inputStream()),
        )
    }

    @Test fun ownedDownloadsOwnershipAcceptsCaseAndTrailingSlashVariants() {
        val pkg = "com.evbviewer.app"
        for (path in listOf("Download/EVB Viewer", "Download/EVB Viewer/", "download/evb viewer", "Download/EVB Viewer//")) {
            assertTrue(path, isOwnedEvbDownload(pkg, pkg, path, "Download"))
        }
        assertFalse(isOwnedEvbDownload(pkg, "com.other.app", "Download/EVB Viewer/", "Download"))
        assertFalse(isOwnedEvbDownload(pkg, null, "Download/EVB Viewer/", "Download"))
        assertFalse(isOwnedEvbDownload(pkg, pkg, null, "Download"))
        assertFalse(isOwnedEvbDownload(pkg, pkg, "Download/Other/", "Download"))
        assertFalse(isOwnedEvbDownload(pkg, pkg, "Download/EVB Viewer/sub/", "Download"))

        assertEquals("report.pdf", evbDownloadsFileNameFromExternalDocId("primary:Download/EVB Viewer/report.pdf", "Download"))
        assertEquals("report.pdf", evbDownloadsFileNameFromExternalDocId("primary:download/evb viewer/report.pdf", "Download"))
        assertNull(evbDownloadsFileNameFromExternalDocId("primary:Download/EVB Viewer/", "Download"))
        assertNull(evbDownloadsFileNameFromExternalDocId("primary:Download/EVB Viewer/sub/report.pdf", "Download"))
        assertNull(evbDownloadsFileNameFromExternalDocId("home:Download/EVB Viewer/report.pdf", "Download"))
        assertNull(evbDownloadsFileNameFromExternalDocId("primary:Download/report.pdf", "Download"))
    }

    @Test fun localBinaryRouteFramingAppliesAllSecurityHeadersAndRangeSemantics() {
        val security = mapOf(
            "Cache-Control" to "no-store", "X-Content-Type-Options" to "nosniff",
            "Cross-Origin-Resource-Policy" to "same-origin", "Content-Security-Policy" to "default-src 'none'; sandbox",
        )
        fun assertSecurity(headers: Map<String, String>) = security.forEach { (k, v) -> assertEquals("missing $k", v, headers[k]) }

        for (bad in listOf(
            serveLocalBinary("http", "localhost", null, "GET", false, null, 404) { fail(); null },
            serveLocalBinary("https", "example.com", null, "GET", false, null, 404) { fail(); null },
            serveLocalBinary("https", "localhost", "a=1", "GET", false, null, 404) { fail(); null },
            serveLocalBinary("https", "localhost", null, "POST", false, null, 404) { fail(); null },
            serveLocalBinary("https", "localhost", null, "GET", true, null, 404) { fail(); null },
        )) {
            assertEquals(403, bad.status)
            assertSecurity(bad.headers)
        }

        val jobRoot = tmp.newFolder("jobs")
        val id = UUID.randomUUID().toString()
        val dir = jobRoot.resolve(id).apply { mkdirs() }
        val pdf = dir.resolve("scratch/out.pdf").apply { parentFile!!.mkdirs(); writeText("%PDF-1.7body") }
        dir.resolve("result.json").writeText(JSONObject().put("output", "out.pdf").put("report", "ok").toString())
        dir.resolve("state.json").writeText(
            JSONObject().put("id", id).put("kind", "optimize").put("phase", "complete").put("size", pdf.length()).toString(),
        )
        val pins = JSONObject().put("eng", JSONObject().put("size", 3).put("sha256",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
        val modelStore = ModelStore(tmp.newFolder("models"), pins).apply { install("eng", "abc".byteInputStream()) }
        fun engine(path: String, headers: Map<String, String> = emptyMap()) =
            serveLocalBinary("https", "localhost", null, "GET", false, headers, 404) {
                EngineRoutes.resolveSource(path, jobRoot) { modelStore }
            }

        val full = engine("/_evb/engine/out/$id/output")
        assertEquals(200, full.status)
        assertSecurity(full.headers)
        assertEquals("bytes", full.headers["Accept-Ranges"])
        assertEquals(pdf.length().toString(), full.headers["Content-Length"])
        assertEquals("%PDF-1.7body", full.data.use { it.readBytes().decodeToString() })

        val partial = engine("/_evb/engine/out/$id/output", mapOf("range" to "bytes=0-4"))
        assertEquals(206, partial.status)
        assertSecurity(partial.headers)
        assertEquals("bytes 0-4/${pdf.length()}", partial.headers["Content-Range"])
        assertEquals("5", partial.headers["Content-Length"])
        assertEquals("%PDF-", partial.data.use { it.readBytes().decodeToString() })

        val invalidRange = engine("/_evb/models/eng.traineddata", mapOf("Range" to "bytes=99-100"))
        assertEquals(416, invalidRange.status)
        assertSecurity(invalidRange.headers)
        assertEquals("bytes */3", invalidRange.headers["Content-Range"])

        // HEAD on models checks presence and pinned size without reading or hashing bytes;
        // GET still verifies the full digest, and HEAD on non-model routes stays forbidden.
        assertEquals(403, serveLocalBinary("https", "localhost", null, "HEAD", false, emptyMap(), 404) { fail(); null }.status)
        val modelHead = serveLocalBinary("https", "localhost", null, "HEAD", false, emptyMap(), 404, allowHead = true) {
            EngineRoutes.resolveSource("/_evb/models/eng.traineddata", jobRoot, "HEAD") { modelStore }
        }
        assertEquals(200, modelHead.status)
        assertSecurity(modelHead.headers)
        assertEquals("3", modelHead.headers["Content-Length"])
        assertArrayEquals(byteArrayOf(), modelHead.data.use { it.readBytes() })
        modelStore.verified("eng").writeText("xyz")
        val corruptHead = serveLocalBinary("https", "localhost", null, "HEAD", false, emptyMap(), 404, allowHead = true) {
            EngineRoutes.resolveSource("/_evb/models/eng.traineddata", jobRoot, "HEAD") { modelStore }
        }
        assertEquals(200, corruptHead.status)
        assertEquals(404, engine("/_evb/models/eng.traineddata", mapOf("Range" to "bytes=0-0")).status)
        modelStore.installed("eng")!!.writeText("ab")
        val wrongSizeHead = serveLocalBinary("https", "localhost", null, "HEAD", false, emptyMap(), 404, allowHead = true) {
            EngineRoutes.resolveSource("/_evb/models/eng.traineddata", jobRoot, "HEAD") { modelStore }
        }
        assertEquals(404, wrongSizeHead.status)

        pdf.writeText("%PDF-")
        val truncated = engine("/_evb/engine/out/$id/output")
        assertEquals(404, truncated.status)
        assertSecurity(truncated.headers)

        var consumed = false
        val receipt = {
            if (consumed) null else LocalBinarySource(5, allowRange = false, openFull = { consumed = true; "hello".byteInputStream() }, openSeekable = { fail(); null })
        }
        assertEquals(416, serveLocalBinary("https", "localhost", null, "GET", false, mapOf("Range" to "bytes=0-1"), 409, resolve = receipt).status)
        assertFalse(consumed)
        val receiptFull = serveLocalBinary("https", "localhost", null, "GET", false, emptyMap(), 409, resolve = receipt)
        assertEquals(200, receiptFull.status)
        assertNull(receiptFull.headers["Accept-Ranges"])
        assertNull(receiptFull.headers["Content-Length"])
        assertEquals("hello", receiptFull.data.use { it.readBytes().decodeToString() })
        assertTrue(consumed)
        assertEquals(404, serveLocalBinary("https", "localhost", null, "GET", false, emptyMap(), 409, resolve = receipt).status)

        val broken = serveLocalBinary("https", "localhost", null, "GET", false, emptyMap(), 409) {
            LocalBinarySource(5, openFull = { throw IOException("gone") }, openSeekable = { null })
        }
        assertEquals(409, broken.status)
        assertSecurity(broken.headers)

        val sample = File(tmp.root, "sample.bin").apply { writeText("abcdef") }
        val closed = booleanArrayOf(false)
        val seekFailure = serveLocalBinary("https", "localhost", null, "GET", false, mapOf("Range" to "bytes=0-2"), 409) {
            LocalBinarySource(6, openFull = { null }, openSeekable = {
                object : FileInputStream(sample) {
                    init { super.close() }
                    override fun close() { closed[0] = true; super.close() }
                }
            })
        }
        assertEquals(409, seekFailure.status)
        assertTrue(closed[0])
    }
}
