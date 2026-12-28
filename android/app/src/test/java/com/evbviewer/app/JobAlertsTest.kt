package com.evbviewer.app

import com.evbviewer.app.ota.DownloadRequest
import com.evbviewer.app.ota.checkIdle
import org.junit.Assert.*
import org.junit.Test

class JobAlertsTest {
    private class Held {
        val worker = ArrayDeque<() -> Unit>()
        val main = ArrayDeque<() -> Unit>()
        fun work() = worker.removeFirst().invoke()
        fun apply() = main.removeFirst().invoke()
    }

    @Test fun homeAndReturnWhileDirectoryReadWaits() {
        val held = Held()
        val state = JobAlertState()
        val shown = mutableListOf<Int>()
        var receipts = 0
        var reads = 0
        fun probe() = state.deliver({ held.worker.addLast(it) }, { held.main.addLast(it) },
            { reads++; true }, { shown.add(it) }, { receipts++ })
        state.started()
        state.pendingResult = "job" to 12
        state.visible = null
        probe()
        assertEquals(0, reads)
        state.started()
        held.work()
        held.apply()
        assertTrue(shown.isEmpty())
        assertEquals(1, receipts)
        assertEquals("job", state.pendingResult?.first)
        state.visible = null
        probe()
        held.work()
        held.apply()
        assertEquals(listOf(12), shown)
        assertEquals(2, receipts)
        assertNull(state.pendingResult)
    }

    @Test fun acknowledgedJobWhileDirectoryReadWaitsDoesNotAlert() {
        val held = Held()
        val state = JobAlertState()
        val shown = mutableListOf<Int>()
        var exists = true
        state.pendingResult = "job" to 12
        state.deliver({ held.worker.addLast(it) }, { held.main.addLast(it) },
            { exists }, { shown.add(it) }, {})
        exists = false
        held.work()
        held.apply()
        assertTrue(shown.isEmpty())
        assertNull(state.pendingResult)
    }

    @Test fun twoQuickReturnsInvalidateEvenAlreadyReadResult() {
        val held = Held()
        val state = JobAlertState()
        val shown = mutableListOf<Int>()
        fun stop() {
            state.visible = null
            state.deliver({ held.worker.addLast(it) }, { held.main.addLast(it) },
                { true }, { shown.add(it) }, {})
        }
        state.started()
        state.pendingResult = "job" to 12
        stop()
        held.work()
        state.started()
        stop()
        held.work()
        state.started()
        state.pendingResult = "replacement" to 13
        stop()
        held.apply()
        held.apply()
        assertTrue(shown.isEmpty())
        held.work()
        held.apply()
        assertEquals(listOf(13), shown)
    }

    @Test fun staleReplaysCannotReplacePendingResultsButColdReplayIsProbed() {
        val state = JobAlertState()
        val result = "job" to 12
        assertTrue(state.receive(result, -1, 10))
        assertTrue(state.receive(result, 10, 10))
        state.pendingResult = null
        assertFalse(state.receive(result, 10, 10))
        assertTrue(state.receive("newer" to 13, -1, 10))
        assertFalse(state.receive(result, 10, 10))
        assertFalse(state.receive(result, 5, 10))
        assertEquals("newer", state.pendingResult?.first)

        val cold = JobAlertState()
        val held = Held()
        val shown = mutableListOf<Int>()
        assertTrue(cold.receive(result, 10, 20))
        cold.deliver({ held.worker.addLast(it) }, { held.main.addLast(it) },
            { false }, { shown.add(it) }, {})
        assertEquals(result, cold.pendingResult)
        held.work()
        held.apply()
        assertNull(cold.pendingResult)
        assertTrue(shown.isEmpty())
    }

    @Test fun updateCheckCannotCancelNewJobOrOldVisibleVisit() {
        val held = Held()
        val state = JobAlertState()
        var request: DownloadRequest? = DownloadRequest("old", "", "", apk = true)
        var attached = false
        var valid = false
        var reads = 0
        var cancels = 0
        fun start() {
            val visit = state.started()
            checkIdle({ attached }, { request }, { held.worker.addLast(it) },
                { held.main.addLast(it) }, { reads++; valid }) {
                if (state.visible === visit) cancels++
            }
        }

        start()
        assertEquals(0, reads)
        held.work()
        state.visible = null
        start()
        held.apply()
        assertEquals(0, cancels)
        // The job ends while the next worker is waiting; it owns removal.
        request = null
        held.work()
        held.apply()
        assertEquals(0, cancels)
        request = DownloadRequest("next", "", "", apk = true)
        start()
        held.work()
        request = DownloadRequest("replacement", "", "", apk = true)
        held.apply()
        assertEquals(0, cancels)
        // An attached job needs neither a read nor a cancellation.
        attached = true
        start()
        assertTrue(held.worker.isEmpty())
        attached = false
        valid = true
        start()
        held.work()
        assertTrue(held.main.isEmpty())
        assertEquals(0, cancels)
        // A genuinely stale queued request still has its notification removed.
        valid = false
        start()
        held.work()
        held.apply()
        assertEquals(1, cancels)
        request = null
        start()
        assertEquals(2, cancels)
    }
}
