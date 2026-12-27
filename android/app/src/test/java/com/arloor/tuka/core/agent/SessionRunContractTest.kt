package com.arloor.tuka.core.agent

import kotlinx.serialization.json.Json
import org.junit.Assert.*
import org.junit.Test

internal inline fun <reified T> fixture(file: String): T = Json { ignoreUnknownKeys = true }.decodeFromString<T>(
    requireNotNull(SessionRunContractTest::class.java.getResourceAsStream("/$file.json")).bufferedReader().use { it.readText() }
)
class SessionRunContractTest {
    @Test fun framesIgnoreOldRunAndDuplicates() {
        var cursor = 0L
        var accepted = 0
        for (frame in fixture<List<RunEventsResponse>>("cases/events")) {
            if (frame.bootId != "boot" || frame.runId != "run" || frame.nextCursor <= cursor) continue
            cursor = frame.nextCursor
            accepted++
        }
        assertEquals(1L, cursor)
        assertEquals(1, accepted)
    }
    @Test fun payloadAndDefaults() {
        val snapshot = fixture<RunSnapshot>("expected/snapshot")
        val item = snapshot.queue.single()
        assertEquals("plan", item.input?.mode)
        assertEquals("image/png", item.input?.images?.single()?.mimeType)
        assertFalse(Json.decodeFromString<TukaCapabilitiesResponse>("{}").features.sessionRunsV1)
    }
}
