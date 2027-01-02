package com.evbviewer.app.documents

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.io.RandomAccessFile
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class DocumentOutputsTest {
    @get:Rule val tmp = TemporaryFolder()

    private class FakeDownloadsMediaStore(private val root: File) : DownloadsMediaStore {
        data class Row(
            val uri: String,
            var displayName: String,
            var pending: Boolean,
            val file: File,
        )

        private var nextId = 100
        val rows = linkedMapOf<String, Row>()
        var failWriteAfterBytes: Int? = null
        var onBeforePublish: (() -> Unit)? = null
        var unreadable: String? = null
        var failDeleteUri: String? = null
        var zeroRowDeleteUri: String? = null
        var renameCalls = 0

        private fun uniquePublishedName(requested: String, ignoreUri: String? = null): String {
            val taken = rows.values.filter { !it.pending && it.uri != ignoreUri }.map { it.displayName }.toSet()
            if (requested !in taken) return requested
            val dot = requested.lastIndexOf('.')
            val stem = if (dot > 0) requested.substring(0, dot) else requested
            val ext = if (dot > 0) requested.substring(dot) else ""
            var n = 1
            while ("$stem ($n)$ext" in taken) n++
            return "$stem ($n)$ext"
        }

        fun visibleRows(): List<Row> = rows.values.filter { !it.pending }

        fun bytesOf(uri: String): ByteArray = requireNotNull(rows[uri]).file.readBytes()

        fun replaceExternally(uri: String, newBytes: ByteArray) {
            requireNotNull(rows[uri]).file.writeBytes(newBytes)
        }

        private fun handleFor(file: File): DownloadsOutputHandle {
            val raf = RandomAccessFile(file, "rw")
            raf.seek(0)
            var written = 0
            val stream = object : OutputStream() {
                override fun write(b: Int) = write(byteArrayOf(b.toByte()), 0, 1)
                override fun write(b: ByteArray, off: Int, len: Int) {
                    val limit = failWriteAfterBytes
                    if (limit != null && written + len > limit) {
                        val allowed = maxOf(0, limit - written)
                        if (allowed > 0) {
                            raf.write(b, off, allowed)
                            written += allowed
                        }
                        throw IOException("No space left on device")
                    }
                    raf.write(b, off, len)
                    written += len
                }
            }
            return object : DownloadsOutputHandle {
                override val output: OutputStream = stream
                override fun finishWrite(expectedSize: Long) {
                    raf.setLength(expectedSize)
                    raf.fd.sync()
                    raf.close()
                }
                override fun closeQuietly() {
                    runCatching { raf.close() }
                }
            }
        }

        override fun openPublishedInput(uri: String): InputStream? {
            val row = rows[uri] ?: return null
            if (row.pending || uri == unreadable) return null
            return ByteArrayInputStream(row.file.readBytes())
        }

        override fun openPendingInput(uri: String): InputStream? {
            val row = rows[uri] ?: return null
            return ByteArrayInputStream(row.file.readBytes())
        }

        override fun displayName(uri: String): String? = rows[uri]?.displayName

        override fun createPending(name: String, mime: String): Pair<String, DownloadsOutputHandle> {
            val id = nextId++
            val uri = "content://media/external_primary/downloads/$id"
            val file = File(root, "row-$id.pdf").apply { createNewFile() }
            rows[uri] = Row(uri, name, pending = true, file = file)
            return uri to handleFor(file)
        }

        override fun publishPending(uri: String) {
            onBeforePublish?.invoke()
            val row = requireNotNull(rows[uri])
            row.displayName = uniquePublishedName(row.displayName, ignoreUri = uri)
            row.pending = false
        }

        override fun rename(uri: String, displayName: String) {
            renameCalls += 1
            val row = requireNotNull(rows[uri])
            row.displayName = uniquePublishedName(displayName, ignoreUri = uri)
        }

        override fun delete(uri: String): Boolean {
            if (uri == failDeleteUri) throw IOException("Delete refused")
            if (uri == zeroRowDeleteUri) return false
            return rows.remove(uri)?.file?.delete() != null
        }
    }

    private fun saveFull(
        pub: DownloadsPublication,
        name: String,
        bytes: ByteArray,
        targetUri: String? = null,
        expectedWitness: String? = null,
        chunkSize: Int = 1024,
    ): Pair<String, String> {
        val begun = pub.begin(name, "application/pdf", bytes.size.toLong(), targetUri, expectedWitness)
        assertTrue("Expected save to begin, got $begun", begun is BeginDownloadsResult.Started)
        val pending = (begun as BeginDownloadsResult.Started).pending
        var offset = 0
        var seq = 0
        while (offset < bytes.size) {
            val len = minOf(chunkSize, bytes.size - offset)
            val chunk = bytes.copyOfRange(offset, offset + len)
            pending.writer.append(seq++, chunk, 0)
            offset += len
        }
        return pub.finish(pending)
    }

    private fun witness(bytes: ByteArray) = contentWitnessV2(bytes.inputStream())

    @Test fun killedMidstreamAfterFirstChangedChunkLeavesCompleteOldPdf() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("killed"))
        val pub = DownloadsPublication(store)
        val oldPdf = ("%PDF-1.7\n" + "OLD-".repeat(200) + "\n%%EOF\n").toByteArray()
        val newPdf = ("%PDF-1.7\n" + "NEW-".repeat(250) + "\n%%EOF\n").toByteArray()
        val (uri1, name1) = saveFull(pub, "report.pdf", oldPdf)
        assertEquals("report.pdf", name1)

        // Start repeat Save, write only the first changed chunk, then simulate SIGKILL (no finish/abort).
        val begun = pub.begin("document.pdf", "application/pdf", newPdf.size.toLong(), uri1, witness(oldPdf))
        assertTrue(begun is BeginDownloadsResult.Started)
        val pending = (begun as BeginDownloadsResult.Started).pending
        val firstChunk = newPdf.copyOfRange(0, 64)
        pending.writer.append(0, firstChunk, 0)
        // Process dies here without calling finish() or abort().

        // Visible Downloads must still hold the complete, uncorrupted old PDF.
        val visible = store.visibleRows()
        assertEquals(1, visible.size)
        assertEquals("report.pdf", visible[0].displayName)
        assertArrayEquals(oldPdf, visible[0].file.readBytes())
        // Recovery stat on the interrupted pending URI must NOT report a published file.
        if (pending.uri != uri1) {
            assertNull(pub.stat(pending.uri))
        }
        // Reopening/stating the old URI still sees the intact old PDF.
        assertEquals(witness(oldPdf) to "report.pdf", pub.stat(uri1))
    }

    @Test fun abortMidstreamLeavesCompleteOldPdfAndRemovesPendingRow() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("abort"))
        val pub = DownloadsPublication(store)
        val oldPdf = ("%PDF-1.7\n" + "OLD-".repeat(100) + "\n%%EOF\n").toByteArray()
        val newPdf = ("%PDF-1.7\n" + "NEW-".repeat(120) + "\n%%EOF\n").toByteArray()
        val (uri1, _) = saveFull(pub, "notes.pdf", oldPdf)

        val begun = pub.begin("document.pdf", "application/pdf", newPdf.size.toLong(), uri1, witness(oldPdf)) as BeginDownloadsResult.Started
        begun.pending.writer.append(0, newPdf.copyOfRange(0, 64), 0)
        begun.pending.abort()

        assertEquals(1, store.rows.size)
        assertArrayEquals(oldPdf, store.bytesOf(uri1))
    }

    @Test fun diskFullMidstreamLeavesCompleteOldPdfAndRemovesPendingRow() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("diskfull"))
        val pub = DownloadsPublication(store)
        val oldPdf = ("%PDF-1.7\n" + "OLD-".repeat(100) + "\n%%EOF\n").toByteArray()
        val newPdf = ("%PDF-1.7\n" + "NEW-".repeat(120) + "\n%%EOF\n").toByteArray()
        val (uri1, _) = saveFull(pub, "book.pdf", oldPdf)

        store.failWriteAfterBytes = 64
        val begun = pub.begin("document.pdf", "application/pdf", newPdf.size.toLong(), uri1, witness(oldPdf)) as BeginDownloadsResult.Started
        try {
            begun.pending.writer.append(0, newPdf.copyOfRange(0, 32), 0)
            assertThrows(IOException::class.java) {
                begun.pending.writer.append(1, newPdf.copyOfRange(32, 128), 0)
            }
        } finally {
            begun.pending.abort()
        }

        assertEquals(1, store.rows.size)
        assertArrayEquals(oldPdf, store.bytesOf(uri1))
    }

    @Test fun externalChangeBeforeBeginOrBeforeFinishIsRejectedWithoutDamagingFile() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("conflict"))
        val pub = DownloadsPublication(store)
        val v1 = "%PDF-1.7\nversion-1\n%%EOF\n".toByteArray()
        val foreign = "%PDF-1.7\nforeign-edit\n%%EOF\n".toByteArray()
        val v2 = "%PDF-1.7\nversion-2\n%%EOF\n".toByteArray()
        val (uri1, _) = saveFull(pub, "doc.pdf", v1)

        // External change before begin -> Conflict immediately.
        store.replaceExternally(uri1, foreign)
        assertEquals(
            BeginDownloadsResult.Conflict,
            pub.begin("document.pdf", "application/pdf", v2.size.toLong(), uri1, witness(v1)),
        )
        assertEquals(1, store.rows.size)
        assertArrayEquals(foreign, store.bytesOf(uri1))

        // External change between begin and finish -> finish refuses and leaves external bytes intact.
        val foreign2 = "%PDF-1.7\nforeign-race\n%%EOF\n".toByteArray()
        val begun = pub.begin("document.pdf", "application/pdf", v2.size.toLong(), uri1, witness(foreign)) as BeginDownloadsResult.Started
        begun.pending.writer.append(0, v2, 0)
        store.replaceExternally(uri1, foreign2)
        try {
            assertThrows(IllegalStateException::class.java) {
                pub.finish(begun.pending)
            }
        } finally {
            begun.pending.abort()
        }
        assertEquals(1, store.visibleRows().size)
        assertArrayEquals(foreign2, store.bytesOf(uri1))
    }

    @Test fun originalThatCannotBeReadAtTheEndStaysBesideTheNewCopy() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("unreadable"))
        val pub = DownloadsPublication(store)
        val v1 = "%PDF-1.7\nversion-1\n%%EOF\n".toByteArray()
        val v2 = "%PDF-1.7\nversion-2\n%%EOF\n".toByteArray()
        val (uri1, _) = saveFull(pub, "doc.pdf", v1)

        val begun = pub.begin("document.pdf", "application/pdf", v2.size.toLong(), uri1, witness(v1)) as BeginDownloadsResult.Started
        begun.pending.writer.append(0, v2, 0)
        store.unreadable = uri1
        val (uri2, name2) = pub.finish(begun.pending)

        assertFalse(begun.pending.replaced)
        assertEquals("doc (1).pdf", name2)
        assertArrayEquals(v1, store.bytesOf(uri1))
        assertArrayEquals(v2, store.bytesOf(uri2))
    }

    @Test fun normalRepeatSaveTwiceAndReopenPreservesNameAndReplacesOldRow() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("repeat"))
        val pub = DownloadsPublication(store)
        val v1 = "%PDF-1.7\nfirst-save-long-body\n%%EOF\n".toByteArray()
        val v2 = "%PDF-1.7\nsecond-save\n%%EOF\n".toByteArray()
        val v3 = "%PDF-1.7\nthird-save-longer-than-both-previous-versions\n%%EOF\n".toByteArray()

        val (uri1, name1) = saveFull(pub, "Report.pdf", v1)
        assertEquals("Report.pdf", name1)
        assertEquals(witness(v1) to "Report.pdf", pub.stat(uri1))

        val (uri2, name2) = saveFull(pub, "document.pdf", v2, targetUri = uri1, expectedWitness = witness(v1))
        assertNotEquals(uri1, uri2)
        assertEquals("Report.pdf", name2)
        assertNull(pub.stat(uri1))
        assertEquals(1, store.visibleRows().size)
        assertEquals(witness(v2) to "Report.pdf", pub.stat(uri2))
        assertArrayEquals(v2, store.bytesOf(uri2))

        val (uri3, name3) = saveFull(pub, "document.pdf", v3, targetUri = uri2, expectedWitness = witness(v2))
        assertNotEquals(uri2, uri3)
        assertEquals("Report.pdf", name3)
        assertNull(pub.stat(uri2))
        assertEquals(1, store.visibleRows().size)
        assertEquals(witness(v3) to "Report.pdf", pub.stat(uri3))
        assertArrayEquals(v3, store.bytesOf(uri3))
    }

    @Test fun beginReturnsConflictWhenTargetUriDisappearedExternally() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("vanished"))
        val pub = DownloadsPublication(store)
        val v1 = "%PDF-1.7\nversion-1\n%%EOF\n".toByteArray()
        val v2 = "%PDF-1.7\nversion-2\n%%EOF\n".toByteArray()
        val (uri1, _) = saveFull(pub, "Report.pdf", v1)

        // User or another app deleted the file outside EVB before repeat Save.
        store.delete(uri1)
        assertEquals(
            BeginDownloadsResult.Conflict,
            pub.begin("document.pdf", "application/pdf", v2.size.toLong(), uri1, witness(v1)),
        )
        assertTrue(store.rows.isEmpty())
    }

    @Test fun failedDeleteOfOldRowSkipsRenameAndReportsUnreplaced() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("delete-fail"))
        val pub = DownloadsPublication(store)
        val v1 = "%PDF-1.7\nversion-1\n%%EOF\n".toByteArray()
        val v2 = "%PDF-1.7\nversion-2\n%%EOF\n".toByteArray()
        val (uri1, _) = saveFull(pub, "doc.pdf", v1)

        val begun = pub.begin("document.pdf", "application/pdf", v2.size.toLong(), uri1, witness(v1)) as BeginDownloadsResult.Started
        begun.pending.writer.append(0, v2, 0)
        store.failDeleteUri = uri1
        val (uri2, name2) = pub.finish(begun.pending)

        assertFalse(begun.pending.replaced)
        assertEquals(0, store.renameCalls)
        assertEquals("doc (1).pdf", name2)
        assertArrayEquals(v1, store.bytesOf(uri1))
        assertArrayEquals(v2, store.bytesOf(uri2))
    }

    @Test fun zeroRowDeleteOfOldRowSkipsRenameAndReportsUnreplaced() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("delete-zero"))
        val pub = DownloadsPublication(store)
        val v1 = "%PDF-1.7\nversion-1\n%%EOF\n".toByteArray()
        val v2 = "%PDF-1.7\nversion-2\n%%EOF\n".toByteArray()
        val (uri1, _) = saveFull(pub, "doc.pdf", v1)

        val begun = pub.begin("document.pdf", "application/pdf", v2.size.toLong(), uri1, witness(v1)) as BeginDownloadsResult.Started
        begun.pending.writer.append(0, v2, 0)
        store.zeroRowDeleteUri = uri1
        val (uri2, name2) = pub.finish(begun.pending)

        assertFalse(begun.pending.replaced)
        assertEquals(0, store.renameCalls)
        assertEquals("doc (1).pdf", name2)
        assertArrayEquals(v1, store.bytesOf(uri1))
        assertArrayEquals(v2, store.bytesOf(uri2))
    }

    @Test fun externalChangeDuringPublishKeepsBothFilesAndReportsUnreplaced() {
        val store = FakeDownloadsMediaStore(tmp.newFolder("publish-race"))
        val pub = DownloadsPublication(store)
        val v1 = "%PDF-1.7\nversion-1\n%%EOF\n".toByteArray()
        val foreign = "%PDF-1.7\nforeign-during-publish\n%%EOF\n".toByteArray()
        val v2 = "%PDF-1.7\nversion-2\n%%EOF\n".toByteArray()
        val (uri1, _) = saveFull(pub, "doc.pdf", v1)

        val begun = pub.begin("document.pdf", "application/pdf", v2.size.toLong(), uri1, witness(v1)) as BeginDownloadsResult.Started
        begun.pending.writer.append(0, v2, 0)
        store.onBeforePublish = { store.replaceExternally(uri1, foreign) }
        val (uri2, name2) = pub.finish(begun.pending)

        assertFalse(begun.pending.replaced)
        assertEquals(0, store.renameCalls)
        assertEquals("doc (1).pdf", name2)
        assertEquals(2, store.visibleRows().size)
        assertArrayEquals(foreign, store.bytesOf(uri1))
        assertArrayEquals(v2, store.bytesOf(uri2))
    }
}
