package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.*
import org.junit.Assert.*
import org.junit.Test

class SessionRunStateTest {
    @Test fun legacyImportIsExplicitStableAndNeverDuplicatesRemoteRows() {
        val row = QueuedAgentMessage("local", "text", "plan", emptyList(), emptyList(), "original")
        val once = listOf(row, row.copy(localId = "remote", sharedItem = true)).parkLegacy()
        assertEquals("local", once.single().localId)
        assertEquals("plan", once.single().mode)
        assertFalse(once.single().importOperation.isNullOrEmpty())
        assertTrue(once.single().importIssued > 0)
        assertEquals(once, once.parkLegacy())
    }
    @Test fun staleSnapshotsCannotReplaceCurrent() {
        val state = SessionRunState()
        fixture<List<RunSnapshot>>("cases/snapshots").forEachIndexed { index, snapshot ->
            assertEquals(index < 2, state.apply(snapshot, "fixture", "boot"))
        }
        val expected = fixture<RunSnapshot>("expected/snapshot")
        assertEquals(expected, state["side"])
        assertEquals(RunError("run", "interrupted"), state["side"]?.lastRunError)
        val recovered = expected.copy(revision = expected.revision + 1, lastRunError = null)
        assertTrue(state.apply(recovered, "fixture", "boot"))
        assertFalse(state.apply(expected, "fixture", "boot"))
        assertEquals(recovered, state["side"])
        state.clear()
        assertNull(state["side"])
    }
}
