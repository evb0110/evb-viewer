package com.evbviewer.app.documents

import java.io.ByteArrayOutputStream
import org.junit.Assert.*
import org.junit.Test

class DocumentStreamsTest {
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
}
