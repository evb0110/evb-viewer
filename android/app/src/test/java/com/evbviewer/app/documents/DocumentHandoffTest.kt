package com.evbviewer.app.documents

import com.evbviewer.app.engine.EnginePromptGate
import org.junit.Assert.*
import org.junit.Test
import org.junit.Rule
import org.junit.rules.TemporaryFolder

class DocumentHandoffTest {
    @Test fun queuedSharesNoticesAndPendingStateSurviveRecreationWithoutReplayingConsumedItems() {
        val before = DocumentHandoffState()
        assertTrue(before.enqueueIntent(listOf("content://provider/share-1"), "application/pdf"))
        assertTrue(before.enqueueNotice(QueuedNotice("save-interrupted", "Draft.pdf")))
        before.start("open")

        // Simulate rendererGone -> onSaveInstanceState -> recreate() before JS drains queues.
        val saved = before.save().toString()
        val restored = DocumentHandoffState().apply { restore(saved) }
        assertEquals(PendingHandoff("open", "", null), restored.pending)
        assertTrue(restored.hasPendingWork)
        assertEquals(QueuedIntent(listOf("content://provider/share-1"), "application/pdf"), restored.takeIntent())
        assertEquals(QueuedNotice("save-interrupted", "Draft.pdf"), restored.takeNotice())
        assertFalse(restored.hasPendingWork)

        // A second recreation after JS consumed the queues must never replay them.
        val second = DocumentHandoffState().apply { restore(restored.save().toString()) }
        assertNull(second.takeIntent())
        assertNull(second.takeNotice())
        assertEquals(PendingHandoff("open", "", null), second.pending)
    }

    @Test fun interruptedOpenPickerOverMaxFilesEmitsPickInterruptedNoticeInsteadOfDropping() {
        val state = DocumentHandoffState()
        state.start("open")
        val tooMany = (1..(MAX_HANDOFF_FILES + 1)).map { "content://provider/file-$it" }
        val resolution = state.resolveResult(
            hasLiveCallback = false,
            resultOk = true,
            hasData = true,
            resultUris = tooMany,
            singleDataUri = null,
        )
        assertEquals(HandoffResolution.Recovered(wake = true), resolution)
        assertNull(state.takeIntent())
        assertEquals(QueuedNotice("pick-interrupted", null), state.takeNotice())
    }

    @get:Rule val tmp = TemporaryFolder()

    @Test fun returnedOutputSurvivesLiveRestoredAndSaturatedHandoffs() {
        val file = tmp.newFile("photo-1234.jpg")
        val bytes = byteArrayOf(-1, -40, 1, 2, -1, -39)
        file.writeBytes(bytes)
        val uri = "content://com.evbviewer.app.documents/camera/${file.name}"
        for (live in listOf(true, false)) {
            for (source in listOf("data", "clip", "null")) {
                for (full in listOf(false, true)) {
                    val pending = DocumentHandoffState().apply {
                        start("camera", "", file.name)
                        if (full) repeat(MAX_HANDOFF_QUEUE) { enqueueIntent(listOf("content://in/$it"), null) }
                    }
                    val state = if (live) pending else DocumentHandoffState().apply { restore(pending.save().toString()) }
                    val result = state.resolveResult(
                        hasLiveCallback = live,
                        resultOk = true,
                        hasData = source != "null",
                        resultUris = if (source == "null") emptyList() else listOf(uri),
                        singleDataUri = uri.takeIf { source == "data" },
                        captureReady = { file.length() > 0L },
                        captureUriFor = { uri },
                    )
                    when (result) {
                        is HandoffResolution.LiveResult -> {
                            result.deleteCaptureName?.let { file.delete() }
                            assertEquals(listOf(uri), result.uris)
                        }
                        is HandoffResolution.Recovered -> {
                            result.deleteCaptureName?.let { file.delete() }
                            if (!full) assertEquals(QueuedIntent(listOf(uri), "image/jpeg"), state.takeIntent())
                        }
                        HandoffResolution.Ignore -> fail("Dropped accepted capture")
                    }
                    assertArrayEquals(bytes, file.readBytes())
                }
            }
        }
    }

    @Test fun cameraCaptureHandlesLiveCaptureGalleryChoiceCancelAndProcessDeathRecovery() {
        val captureName = "photo-1234.jpg"
        val captureUri = "content://com.evbviewer.app.documents/camera/$captureName"

        // 1. Live camera capture returns RESULT_OK with data == null and non-empty EXTRA_OUTPUT file.
        val live = DocumentHandoffState()
        live.start("camera", "", captureName)
        assertEquals(
            HandoffResolution.LiveResult(listOf(captureUri), deleteCaptureName = null),
            live.resolveResult(
                hasLiveCallback = true,
                resultOk = true,
                hasData = false,
                resultUris = emptyList(),
                singleDataUri = null,
                captureReady = { it == captureName },
                captureUriFor = { captureUri },
            ),
        )

        // 2. Live gallery choice from chooser deletes the unused camera temp file.
        live.start("camera", "", captureName)
        assertEquals(
            HandoffResolution.LiveResult(listOf("content://media/photo/7"), deleteCaptureName = captureName),
            live.resolveResult(
                hasLiveCallback = true,
                resultOk = true,
                hasData = true,
                resultUris = listOf("content://media/photo/7"),
                singleDataUri = "content://media/photo/7",
                captureReady = { false },
                captureUriFor = { captureUri },
            ),
        )

        // 3. Process death while camera app is in front: RESULT_OK + data == null recovers photo into intents!
        val beforeDeath = DocumentHandoffState()
        beforeDeath.start("camera", "", captureName)
        val afterDeath = DocumentHandoffState().apply { restore(beforeDeath.save().toString()) }
        assertEquals(
            HandoffResolution.Recovered(wake = true, deleteCaptureName = null),
            afterDeath.resolveResult(
                hasLiveCallback = false,
                resultOk = true,
                hasData = false,
                resultUris = emptyList(),
                singleDataUri = null,
                captureReady = { it == captureName },
                captureUriFor = { captureUri },
            ),
        )
        assertEquals(QueuedIntent(listOf(captureUri), "image/jpeg"), afterDeath.takeIntent())

        // 4. Process death + user cancels camera: deletes empty temp file and stays silent.
        val cancelled = DocumentHandoffState()
        cancelled.start("camera", "", captureName)
        assertEquals(
            HandoffResolution.Recovered(wake = false, deleteCaptureName = captureName),
            cancelled.resolveResult(
                hasLiveCallback = false,
                resultOk = false,
                hasData = false,
                resultUris = emptyList(),
                singleDataUri = null,
            ),
        )
        assertFalse(cancelled.hasPendingWork)
    }

    @Test fun promptGateResolvesOnceOnButtonOrDismissAndRejectsReentrantShow() {
        val gate = EnginePromptGate()
        val firstResults = mutableListOf<String>()
        val secondResults = mutableListOf<String>()

        assertTrue(gate.open(canShow = true, resolve = firstResults::add) {})
        // Re-entrant prompt resolves "later" immediately without displacing the active dialog.
        assertFalse(gate.open(canShow = true, resolve = secondResults::add) { fail("Must not show second dialog") })
        assertEquals(listOf("later"), secondResults)

        // Dismiss without clicking a button resolves "later" once so the caller never hangs.
        gate.dismissed()
        gate.dismissed()
        assertEquals(listOf("later"), firstResults)

        // Next prompt can open normally and button click followed by dismiss resolves only once.
        val thirdResults = mutableListOf<String>()
        assertTrue(gate.open(canShow = true, resolve = thirdResults::add) {})
        gate.choose("resume")
        gate.dismissed()
        assertEquals(listOf("resume"), thirdResults)
    }
}
