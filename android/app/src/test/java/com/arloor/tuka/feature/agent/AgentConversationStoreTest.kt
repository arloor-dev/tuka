package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AgentPendingQuestion
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentConversationStoreTest {
    @Test
    fun lateAnswerCannotDismissOrBlockAnotherQuestion() {
        val store = AgentConversationStore()
        val first = AgentPendingQuestion("q1", "a")
        val second = AgentPendingQuestion("q2", "a")
        store.update("a") { it.copy(pendingQuestion = first) }
        store.update("a") { it.copy(answeringQuestion = true) }
        store.update("b") { it.copy(pendingQuestion = AgentPendingQuestion("q3", "b")) }
        assertFalse(store.get("b").answeringQuestion)
        assertTrue(store.get("a").answeringQuestion)
        store.update("a") { it.answerResult("q1", "冲突") }
        assertEquals("冲突", store.get("a").questionError)
        store.update("a") { it.copy(pendingQuestion = second) }
        assertEquals(null, store.get("a").questionError)
        val submitting = store.update("a") { it.copy(answeringQuestion = true) }
        assertEquals(submitting, store.update("a") { it.answerResult("q1") })
        assertEquals(submitting, store.update("a") { it.answerResult("q1", "过期") })
        assertFalse(store.update("a") { it.copy(pendingQuestion = null) }.answeringQuestion)
    }

    @Test
    fun movingDraftToSessionKeepsItsStreamStateIsolated() {
        val store = AgentConversationStore()
        val draftKey = "draft:1"
        val sessionAKey = "session:a"
        val sessionBKey = "session:b"
        val eventA = textEvent("a", "A partial", partial = true)
        val eventB = textEvent("b", "B history", partial = false)

        val queued = QueuedAgentMessage(
            localId = "queue-1",
            text = "queued question",
            images = emptyList(),
            files = emptyList(),
            model = "deepseek",
        )
        store.put(
            draftKey,
            ConversationView(
                events = listOf(eventA),
                running = true,
                queuedMessages = listOf(queued),
            ),
        )
        store.put(sessionBKey, ConversationView(events = listOf(eventB)))

        store.move(draftKey, sessionAKey)
        store.update(sessionAKey) {
            it.copy(events = it.events + textEvent("a-final", "A final", partial = false))
        }

        assertTrue(store.get(sessionAKey).running)
        assertEquals(listOf("queued question"), store.get(sessionAKey).queuedMessages.map { it.text })
        assertEquals(listOf("A partial", "A final"), store.get(sessionAKey).events.map { it.text })
        assertFalse(store.get(sessionBKey).running)
        assertEquals(listOf("B history"), store.get(sessionBKey).events.map { it.text })
        assertTrue(store.get(draftKey).events.isEmpty())
    }

    @Test
    fun compactionStateAndQueuedModeAreScopedToTheSession() {
        val store = AgentConversationStore()
        val plan = QueuedAgentMessage("q", "设计", "plan", emptyList(), emptyList(), "openai")
        store.put("session:a", ConversationView(compacting = true, canCompact = true, queuedMessages = listOf(plan)))
        store.put("session:b", ConversationView(canCompact = false))
        assertFalse(store.get("session:b").compacting)
        assertEquals(false, store.get("session:b").canCompact)
        val settled = store.update("session:a") { it.copy(compacting = false, canCompact = false) }
        assertEquals("plan", settled.queuedMessages.single().mode)
        assertTrue(store.get("session:b").queuedMessages.isEmpty())
    }

    private fun textEvent(id: String, text: String, partial: Boolean): AgentEvent {
        return AgentEvent(
            id = id,
            author = "assistant",
            partial = partial,
            parts = listOf(AgentPart(type = "text", text = text)),
        )
    }
}
