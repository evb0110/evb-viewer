package com.evbviewer.app.documents

import java.io.ByteArrayOutputStream
import org.junit.Assert.*
import org.junit.Test

class DocumentStreamsTest {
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
}
