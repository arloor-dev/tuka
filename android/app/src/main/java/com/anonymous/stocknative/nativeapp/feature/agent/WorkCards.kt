package com.anonymous.stocknative.nativeapp.feature.agent

import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

internal data class WorkCard(val title: String, val markdown: String, val approval: String?)

private fun JsonObject.field(name: String) = (get(name) as? JsonPrimitive)?.content.orEmpty()

internal fun workCards(events: List<AgentEvent>, index: ToolExecutionIndex): List<WorkCard> {
    val seen = mutableSetOf<String>()
    val command = events.indexOfLast { event ->
        event.author == "user" && event.parts.any {
            it.text?.trim()?.substringBefore(' ') in setOf("/approve", "/keep", "/plan")
        }
    }
    return index.byCallLocation.values.toList().asReversed().mapNotNull { execution ->
        val call = execution.call ?: return@mapNotNull null
        if (call.name != "update_todos" && call.name != "write_artifact") return@mapNotNull null
        val args = call.args as? JsonObject ?: return@mapNotNull null
        val saved = execution.result?.result as? JsonObject ?: return@mapNotNull null
        val id = saved.field("work_id").ifBlank { return@mapNotNull null }
        if (call.name == "update_todos") {
            if (!seen.add("$id:todos")) return@mapNotNull null
            val todos = (args["todos"] as? JsonArray)?.filterIsInstance<JsonObject>() ?: return@mapNotNull null
            val done = todos.count { it.field("status") == "completed" }
            val active = todos.firstOrNull { it.field("status") == "in_progress" }?.field("content").orEmpty()
            val body = todos.joinToString("\n\n") {
                val mark = when (it.field("status")) {
                    "completed" -> "✓"
                    "in_progress" -> "◉"
                    "blocked" -> "阻塞"
                    "cancelled" -> "取消"
                    else -> "○"
                }
                "$mark  ${it.field("content")} ${it.field("reason")}"
            }
            WorkCard("任务清单 $done/${todos.size}  $active", body, null)
        } else {
            val kind = if (args.field("type") == "walkthrough") "完工说明" else "实施方案"
            val latest = seen.add("$id:$kind")
            val approval = saved.field("approval").takeIf {
                latest && (execution.callLocation?.eventIndex ?: -1) > command &&
                    it.matches(Regex("/approve [0-9a-f-]{36}"))
            }
            WorkCard("$kind · ${args.field("title")} v${saved.field("revision")}", args.field("content"), approval)
        }
    }
}
