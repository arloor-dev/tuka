package com.arloor.tuka.core.agent

import kotlinx.serialization.json.Json
import okio.Buffer
import org.junit.Assert.*
import org.junit.Test

internal val contractJson = Json { ignoreUnknownKeys = true }

internal inline fun <reified T> fixture(file: String): T = contractJson.decodeFromString<T>(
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
        assertTrue(snapshot.allowedActions.isEmpty())
        assertTrue(item.allowedActions.isEmpty())
        assertFalse(Json.decodeFromString<RunEventsResponse>("{}").hasMore)
        assertFalse(Json.decodeFromString<RunEventsResponse>("{}").resetRequired)
        assertEquals("plan", item.input?.mode)
        assertEquals("image/png", item.input?.images?.single()?.mimeType)
        assertFalse(Json.decodeFromString<TukaCapabilitiesResponse>("{}").features.sessionRunsV1)
    }

    @Test fun runStateCarriesCallerPermissionsAndCursorFlags() {
        val snapshot = contractJson.decodeFromString<RunSnapshot>(
            """{"sessionId":"s","bootId":"boot","revision":8,"historyEpoch":2,"gate":"ready",
                "allowedActions":["enqueue","pause"],"queue":[{"itemId":"q","itemVersion":4,
                "state":"queued","origin":"feishu","allowedActions":["remove","send_now"]}]}""",
        )
        assertEquals(listOf("enqueue", "pause"), snapshot.allowedActions)
        assertEquals(listOf("remove", "send_now"), snapshot.queue.single().allowedActions)
        assertNull(snapshot.queue.single().input)
        assertTrue(Json.decodeFromString<RunEventsResponse>("""{"hasMore":true}""").hasMore)
        assertTrue(Json.decodeFromString<RunEventsResponse>("""{"resetRequired":true}""").resetRequired)
    }

    @Test fun schedulePendingOccurrencesAreOptionalAndPreservePauseReason() {
        val response = contractJson.decodeFromString<AgentScheduleListResponse>(
            """{"schedules":[
              {"id":1,"name":"旧版","scheduleKind":"daily","timeOfDay":"10:00"},
              {"id":2,"name":"提醒","scheduleKind":"daily","timeOfDay":"11:00","pendingOccurrences":[
                {"occurrenceId":"o1","sessionId":"a","state":"queued"},
                {"occurrenceId":"o2","sessionId":"b","state":"blocked","pauseReason":"restart"}]}]}""",
        )
        assertTrue(response.schedules.first().pendingOccurrences.isEmpty())
        assertEquals(listOf(
            SchedulePendingOccurrence("o1", "a", "queued"),
            SchedulePendingOccurrence("o2", "b", "blocked", "restart"),
        ), response.schedules.last().pendingOccurrences)
    }

    @Test fun runStreamParsesTailBeforeCommitAndAllTerminalFrames() {
        val frames = mutableListOf<RunStreamEvent>()
        val source = Buffer().writeUtf8(
            """
            : heartbeat
            event: session
            data: {"sessionId":"s","runId":"r","historyEpoch":2,"bootId":"b"}

            event: event
            data: {"partial":true,"parts":[
            data: {"type":"text","text":"第一段"}]}

            event: cursor
            data: {"nextCursor":1,"revision":8}

            event: input_committed
            data: {"runId":"r","eventId":"user-1","revision":9}

            event: done
            data: {"bootId":"b","runId":"r","nextCursor":1,"status":"completed","earlyToolResults":null}
            """.trimIndent(),
        )
        readRunStream(source, contractJson, frames::add)
        assertEquals(RunStreamEvent.Session("s", "b", "r", 2), frames[0])
        assertEquals("第一段", (frames[1] as RunStreamEvent.Event).event.text)
        assertEquals(RunStreamEvent.Cursor(1, 8), frames[2])
        assertEquals(RunStreamEvent.InputCommitted("r", "user-1", 9), frames[3])
        assertEquals("completed", (frames[4] as RunStreamEvent.Done).page.status)
        readRunStream(Buffer().writeUtf8("event: error\ndata: {\"code\":\"media_missing\",\"status\":\"error\"}\n\n"), contractJson, frames::add)
        assertEquals("media_missing", (frames.last() as RunStreamEvent.Error).page.code)
        readRunStream(Buffer().writeUtf8("event: reset\r\ndata: {\"resetRequired\":true,\"bootId\":\"new\"}\r\n\r\n"), contractJson, frames::add)
        val reset = (frames.last() as RunStreamEvent.Reset).page
        assertTrue(reset.resetRequired)
        assertEquals("new", reset.bootId)
    }
}
