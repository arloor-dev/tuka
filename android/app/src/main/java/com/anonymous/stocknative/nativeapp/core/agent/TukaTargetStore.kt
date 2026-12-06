package com.anonymous.stocknative.nativeapp.core.agent

import android.content.Context
import java.net.URI
import java.net.URLDecoder
import java.util.UUID
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json

const val BUILTIN_TUKA_TARGET_ID = "default-cloud-tuka"
const val MIN_TUKA_TOKEN_LENGTH = 32

@Serializable
data class TukaTarget(
    val id: String = UUID.randomUUID().toString(),
    val name: String,
    val baseUrl: String,
    val token: String,
    val isBuiltIn: Boolean = false,
) {
    val isConfigured: Boolean
        get() = normalizeTukaBaseUrl(baseUrl).isNotEmpty() && token.trim().length >= MIN_TUKA_TOKEN_LENGTH
}

data class TukaTargetState(
    val targets: List<TukaTarget> = emptyList(),
    val activeTargetId: String = BUILTIN_TUKA_TARGET_ID,
) {
    val activeTarget: TukaTarget
        get() = targets.firstOrNull { it.id == activeTargetId }
            ?: targets.first()
}

data class ParsedTukaConnectUri(
    val baseUrl: String,
    val token: String,
    val name: String,
)

fun normalizeTukaBaseUrl(raw: String): String {
    val trimmed = raw.trim().trimEnd('/')
    if (trimmed.isEmpty()) return ""
    return try {
        val uri = URI(trimmed)
        val scheme = uri.scheme?.lowercase() ?: return ""
        if (scheme != "http" && scheme != "https") return ""
        val host = uri.host?.takeIf { it.isNotBlank() } ?: return ""
        val portPart = if (uri.port != -1) ":${uri.port}" else ""
        val pathPart = (uri.rawPath ?: "").trimEnd('/')
        "$scheme://$host$portPart$pathPart"
    } catch (_: Exception) {
        ""
    }
}

fun hostLabelFromTukaUrl(baseUrl: String): String {
    return try {
        val uri = URI(baseUrl)
        val host = uri.host ?: return "Tuka 目标"
        val port = if (uri.port != -1) ":${uri.port}" else ""
        val path = (uri.rawPath ?: "").trimEnd('/')
        "$host$port$path"
    } catch (_: Exception) {
        "Tuka 目标"
    }
}

/**
 * 解析 `tuka://connect?v=1&url=...&token=...&name=...`（与 Tuka 桌面端远程接入二维码/复制链接对齐）。
 */
fun parseTukaConnectUri(raw: String): ParsedTukaConnectUri? {
    val trimmed = raw.trim()
    if (!trimmed.lowercase().startsWith("tuka://connect")) return null
    val query = trimmed.substringAfter('?', "")
    if (query.isEmpty()) return null

    val params = mutableMapOf<String, String>()
    for (pair in query.split('&')) {
        val idx = pair.indexOf('=')
        if (idx <= 0) continue
        val key = runCatching { URLDecoder.decode(pair.substring(0, idx), "UTF-8") }.getOrNull() ?: continue
        val value = runCatching { URLDecoder.decode(pair.substring(idx + 1), "UTF-8") }.getOrNull() ?: continue
        params[key] = value
    }

    val baseUrl = normalizeTukaBaseUrl(params["url"].orEmpty())
    val token = params["token"].orEmpty().trim()
    val name = params["name"].orEmpty().trim()
    if (baseUrl.isEmpty() || token.length < MIN_TUKA_TOKEN_LENGTH) return null
    return ParsedTukaConnectUri(
        baseUrl = baseUrl,
        token = token,
        name = name.ifEmpty { hostLabelFromTukaUrl(baseUrl) },
    )
}

/**
 * 持久化管理多个 Tuka 连接目标，内置 k3s 无头 Tuka 作为默认目标。
 */
class TukaTargetStore(
    context: Context,
    private val json: Json,
    defaultUrl: String,
    defaultToken: String,
) {
    private val prefs = context.applicationContext
        .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private val builtInDefault = TukaTarget(
        id = BUILTIN_TUKA_TARGET_ID,
        name = "云端 Tuka（默认）",
        baseUrl = normalizeTukaBaseUrl(defaultUrl).ifEmpty { "https://tuke.arloor.com/tuka" },
        token = defaultToken.trim(),
        isBuiltIn = true,
    )

    private val _state = MutableStateFlow(loadInitialState())
    val state: StateFlow<TukaTargetState> = _state.asStateFlow()

    fun currentTarget(): TukaTarget = _state.value.activeTarget

    fun selectTarget(targetId: String) {
        val current = _state.value
        if (current.targets.none { it.id == targetId } || current.activeTargetId == targetId) return
        val next = current.copy(activeTargetId = targetId)
        persist(next)
        _state.value = next
    }

    fun upsertTarget(
        name: String,
        baseUrl: String,
        token: String,
        id: String? = null,
        makeActive: Boolean = true,
    ): TukaTarget {
        val normalizedUrl = normalizeTukaBaseUrl(baseUrl)
        require(normalizedUrl.isNotEmpty()) { "请输入有效的 http:// 或 https:// 地址" }
        val trimmedToken = token.trim()
        require(trimmedToken.length >= MIN_TUKA_TOKEN_LENGTH) { "Token 至少需要 $MIN_TUKA_TOKEN_LENGTH 位字符" }
        val resolvedName = name.trim().ifEmpty { hostLabelFromTukaUrl(normalizedUrl) }

        val current = _state.value
        val existingById = id?.let { targetId -> current.targets.firstOrNull { it.id == targetId } }
        val existingByUrl = if (existingById == null) {
            current.targets.firstOrNull { !it.isBuiltIn && it.baseUrl == normalizedUrl }
        } else {
            null
        }
        val targetId = existingById?.id ?: existingByUrl?.id ?: UUID.randomUUID().toString()
        val isBuiltIn = existingById?.isBuiltIn == true
        val saved = TukaTarget(
            id = targetId,
            name = resolvedName,
            baseUrl = normalizedUrl,
            token = trimmedToken,
            isBuiltIn = isBuiltIn,
        )
        val updatedList = if (current.targets.any { it.id == targetId }) {
            current.targets.map { if (it.id == targetId) saved else it }
        } else {
            current.targets + saved
        }
        val next = TukaTargetState(
            targets = updatedList,
            activeTargetId = if (makeActive) saved.id else current.activeTargetId,
        )
        persist(next)
        _state.value = next
        return saved
    }

    fun importConnectUri(raw: String, makeActive: Boolean = true): TukaTarget? {
        val parsed = parseTukaConnectUri(raw) ?: return null
        return upsertTarget(
            name = parsed.name,
            baseUrl = parsed.baseUrl,
            token = parsed.token,
            makeActive = makeActive,
        )
    }

    fun deleteTarget(targetId: String) {
        if (targetId == BUILTIN_TUKA_TARGET_ID) return
        val current = _state.value
        val remaining = current.targets.filterNot { it.id == targetId }
        if (remaining.size == current.targets.size) return
        val activeId = if (current.activeTargetId == targetId) {
            remaining.firstOrNull()?.id ?: BUILTIN_TUKA_TARGET_ID
        } else {
            current.activeTargetId
        }
        val next = TukaTargetState(
            targets = ensureBuiltIn(remaining),
            activeTargetId = activeId,
        )
        persist(next)
        _state.value = next
    }

    fun resetBuiltInDefault() {
        val current = _state.value
        val updated = current.targets.map {
            if (it.id == BUILTIN_TUKA_TARGET_ID) builtInDefault else it
        }
        val next = current.copy(targets = ensureBuiltIn(updated))
        persist(next)
        _state.value = next
    }

    private fun loadInitialState(): TukaTargetState {
        val rawList = prefs.getString(KEY_TARGETS, null)
        val storedTargets = if (!rawList.isNullOrBlank()) {
            runCatching { json.decodeFromString<List<TukaTarget>>(rawList) }.getOrDefault(emptyList())
        } else {
            emptyList()
        }
        val targets = ensureBuiltIn(storedTargets)
        val storedActive = prefs.getString(KEY_ACTIVE_TARGET_ID, null)
        val activeId = targets.firstOrNull { it.id == storedActive }?.id ?: BUILTIN_TUKA_TARGET_ID
        return TukaTargetState(targets = targets, activeTargetId = activeId)
    }

    private fun ensureBuiltIn(list: List<TukaTarget>): List<TukaTarget> {
        val existing = list.firstOrNull { it.id == BUILTIN_TUKA_TARGET_ID }
        if (existing == null) {
            return listOf(builtInDefault) + list
        }
        // 如果内置默认目标尚未配置有效 token，但新构建已下发默认 token，则自动补齐。
        val patchedBuiltIn = if (!existing.isConfigured && builtInDefault.isConfigured) {
            builtInDefault
        } else {
            existing.copy(isBuiltIn = true)
        }
        return list.map { if (it.id == BUILTIN_TUKA_TARGET_ID) patchedBuiltIn else it }
    }

    private fun persist(state: TukaTargetState) {
        prefs.edit()
            .putString(KEY_TARGETS, json.encodeToString(state.targets))
            .putString(KEY_ACTIVE_TARGET_ID, state.activeTargetId)
            .apply()
    }

    companion object {
        private const val PREFS_NAME = "tuka_targets_v1"
        private const val KEY_TARGETS = "targets_json"
        private const val KEY_ACTIVE_TARGET_ID = "active_target_id"
    }
}
