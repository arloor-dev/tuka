package com.anonymous.stocknative.nativeapp.core.agent

import kotlinx.serialization.json.JsonPrimitive

/** 与 Web 端 app/lib/memory-notes.ts 对齐的长期记忆格式与限制。 */
data class AgentMemoryCategory(val value: String, val label: String, val hint: String)

val agentMemoryCategories = listOf(
    AgentMemoryCategory("preference", "偏好", "回答风格、语言、习惯等"),
    AgentMemoryCategory("feedback", "反馈", "对助手表现的纠正或要求"),
    AgentMemoryCategory("fact", "事实", "关于你的稳定信息"),
    AgentMemoryCategory("project", "项目", "特定项目或场景，需要填写具体范围"),
)

fun agentMemoryCategoryLabel(category: String): String =
    agentMemoryCategories.firstOrNull { it.value == category }?.label ?: category

data class AgentMemoryDraft(
    val name: String,
    val summary: String,
    val category: String,
    val scope: String,
    val body: String,
)

private const val MEMORY_NAME_BYTES = 200
private const val MEMORY_SUMMARY_BYTES = 1024
private const val MEMORY_SCOPE_BYTES = 256
private const val MEMORY_FILE_BYTES = 32 * 1024

/** 返回表单校验错误；null 表示可以提交。服务端仍会做同样的校验。 */
fun validateAgentMemoryDraft(draft: AgentMemoryDraft): String? {
    val name = draft.name.trim()
    val summary = draft.summary.trim()
    val scope = draft.scope.trim()
    return when {
        name.isEmpty() || summary.isEmpty() || scope.isEmpty() || draft.body.isBlank() ->
            "请填写名称、摘要、范围和正文"
        name.utf8Size() > MEMORY_NAME_BYTES -> "名称过长"
        summary.utf8Size() > MEMORY_SUMMARY_BYTES -> "摘要过长"
        scope.utf8Size() > MEMORY_SCOPE_BYTES -> "范围过长"
        draft.category == "project" && scope == "global" -> "项目类记忆需要填写具体范围，不能使用 global"
        buildAgentMemoryContent(draft).utf8Size() > MEMORY_FILE_BYTES - 512 -> "内容过长，单条记忆最多约 32 KiB"
        else -> null
    }
}

/**
 * 只提交可编辑字段；revision、updated_at、sources 由服务端重写。
 * JSON 字符串同时是合法的 YAML 双引号标量。
 */
fun buildAgentMemoryContent(draft: AgentMemoryDraft): String = buildString {
    append("---\n")
    append("name: ").append(JsonPrimitive(draft.name.trim())).append('\n')
    append("summary: ").append(JsonPrimitive(draft.summary.trim())).append('\n')
    append("category: ").append(draft.category).append('\n')
    append("scope: ").append(JsonPrimitive(draft.scope.trim())).append('\n')
    append("---\n\n")
    append(draft.body.trim()).append('\n')
}

/** 去掉服务端 frontmatter，返回笔记正文。 */
fun agentMemoryBody(content: String): String {
    val normalized = content.replace("\r\n", "\n")
    if (!normalized.startsWith("---\n")) return normalized.trim()
    val end = normalized.indexOf("\n---\n", startIndex = 4)
    return if (end < 0) "" else normalized.substring(end + 5).trim()
}

/** 新建笔记以名称命名；tuke 路径不允许的字符替换为连字符，并避开已有文件。 */
fun agentMemoryPathForName(name: String, taken: Collection<String>): String {
    val sanitized = name.trim()
        .replace(Regex("[/\\\\:\\s\\x00-\\x1f]+"), "-")
        .trimStart('.', '-')
        .trimEnd('-')
    val end = if (sanitized.codePointCount(0, sanitized.length) > 48) {
        sanitized.offsetByCodePoints(0, 48)
    } else {
        sanitized.length
    }
    val base = sanitized.substring(0, end).ifEmpty { "note" }
    var candidate = "notes/$base.md"
    var suffix = 2
    while (candidate in taken) {
        candidate = "notes/$base-$suffix.md"
        suffix += 1
    }
    return candidate
}

/** tuke 的记忆错误文案是英文，按状态码给出中文提示。 */
fun agentMemoryErrorMessage(statusCode: Int?, fallback: String): String = when (statusCode) {
    400 -> "内容不合法：名称、摘要、范围和正文都需要填写，项目类记忆不能使用 global 范围。"
    404 -> "这条记忆不存在或已被删除。"
    409 -> "这条记忆已被修改（可能是 AI 刚更新了它），列表已刷新，请基于最新内容重试。"
    413 -> "已达上限：最多 200 条记忆，每条不超过 32 KiB。请合并或删除部分记忆。"
    503 -> "长期记忆未启用。"
    else -> fallback
}

private fun String.utf8Size(): Int = toByteArray(Charsets.UTF_8).size
