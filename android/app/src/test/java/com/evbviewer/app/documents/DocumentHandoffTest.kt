package com.evbviewer.app.documents

import com.evbviewer.app.engine.EnginePromptGate
import org.junit.Assert.*
import org.junit.Test

class DocumentHandoffTest {
    @Test fun queuedSharesNoticesAndPendingStateSurviveRecreationWithoutReplayingConsumedItems() {
        val before = DocumentHandoffState()
        assertTrue(before.enqueueIntent(listOf("content://provider/share-1"), "application/pdf"))
        assertTrue(before.enqueueNotice(QueuedNotice("save-interrupted", "Draft.pdf")))
        before.start("open")

        // Simulate rendererGone -> onSaveInstanceState -> recreate() before JS drains queues.
        val saved = before.save().toString()
        val restored = DocumentHandoffState().apply { restore(saved) }
        assertEquals(PendingHandoff("open"), restored.pending)
        assertTrue(restored.hasPendingWork)
        assertEquals(QueuedIntent(listOf("content://provider/share-1"), "application/pdf"), restored.takeIntent())
        assertEquals(QueuedNotice("save-interrupted", "Draft.pdf"), restored.takeNotice())
        assertFalse(restored.hasPendingWork)

        // A second recreation after JS consumed the queues must never replay them.
        val second = DocumentHandoffState().apply { restore(restored.save().toString()) }
        assertNull(second.takeIntent())
        assertNull(second.takeNotice())
        assertEquals(PendingHandoff("open"), second.pending)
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
