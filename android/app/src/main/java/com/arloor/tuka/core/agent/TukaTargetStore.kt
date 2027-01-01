package com.arloor.tuka.core.agent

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

private const val LEGACY_DEFAULT_CLOUD_TARGET_ID = "default-cloud-tuka"
const val MIN_TUKA_TOKEN_LENGTH = 32
const val UNCONFIGURED_TUKA_TARGET_NAME = "尚未配置 Tuka 目标"

internal fun String.isRelayCredential() = startsWith("t2.") || startsWith("t3.")

@Serializable
data class TukaTarget(
    val id: String = UUID.randomUUID().toString(),
    val name: String,
    val baseUrl: String,
    val token: String,
) {
    val isRelayTarget: Boolean
        get() = token.trim().isRelayCredential() || parseRelayEndpointInfo(baseUrl) != null

    val isConfigured: Boolean
        get() = normalizeTukaBaseUrl(baseUrl).isNotEmpty() &&
            token.trim().length >= MIN_TUKA_TOKEN_LENGTH

    fun resolveBearerToken(): String? =
        token.trim().takeIf { it.length >= MIN_TUKA_TOKEN_LENGTH }
}

fun unconfiguredTukaTarget(): TukaTarget = TukaTarget(
    id = "",
    name = UNCONFIGURED_TUKA_TARGET_NAME,
    baseUrl = "",
    token = "",
)

data class RelayEndpointInfo(
    val host: String,
    val fingerprint: String,
)

fun parseRelayEndpointInfo(baseUrl: String): RelayEndpointInfo? {
    val trimmed = baseUrl.trim()
    if (trimmed.isEmpty()) return null
    return runCatching {
        val uri = URI(trimmed)
        if (uri.scheme?.lowercase() != "https") return null
        val host = uri.host?.takeIf { it.isNotBlank() } ?: return null
        val authority = if (uri.port != -1) "$host:${uri.port}" else host
        val match = Regex("^/i/([a-f0-9]{64})$").matchEntire((uri.rawPath ?: "").trimEnd('/'))
            ?: return null
        RelayEndpointInfo(host = authority, fingerprint = match.groupValues[1])
    }.getOrNull()
}

fun shortRelayFingerprint(fingerprint: String): String =
    if (fingerprint.length >= 12) {
        "${fingerprint.substring(0, 8)}…${fingerprint.takeLast(4)}"
    } else {
        fingerprint
    }

fun displayTukaTargetEndpoint(target: TukaTarget): String =
    when {
        target.baseUrl.isBlank() -> "尚未配置地址"
        target.isRelayTarget -> {
            parseRelayEndpointInfo(target.baseUrl)?.let { info ->
                "${info.host} · 指纹 ${shortRelayFingerprint(info.fingerprint)}"
            } ?: target.baseUrl
        }
        else -> target.baseUrl
    }

/** 面向列表与设置摘要的连接方式文案（不暴露中继或服务域名）。 */
fun displayTukaTargetConnectionSummary(target: TukaTarget): String =
    when {
        !target.isConfigured -> "尚未配置"
        target.isRelayTarget -> "端到端加密 · 公网中继"
        else -> "自定义直连"
    }

data class TukaTargetState(
    val targets: List<TukaTarget> = emptyList(),
    val activeTargetId: String = "",
) {
    val activeTarget: TukaTarget
        get() = targets.firstOrNull { it.id == activeTargetId }
            ?: targets.firstOrNull()
            ?: unconfiguredTukaTarget()
}

data class ParsedTukaConnectUri(
    val baseUrl: String,
    val token: String,
    val name: String,
    val version: String = "1",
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
 * 只接受 V1 直连 Token 或 V3 中继的一次性配对码。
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
        if (params.put(key, value) != null) return null
    }

    val baseUrl = normalizeTukaBaseUrl(params["url"].orEmpty())
    val version = params["v"] ?: "1"
    val token = when (version) {
        "1" -> params["token"].orEmpty().trim().takeUnless { "pair" in params || it.isRelayCredential() } ?: return null
        "3" -> {
            val pin = Regex("https://[^/]+/i/([a-f0-9]{64})").matchEntire(baseUrl)?.groupValues?.get(1) ?: return null
            val pair = params["pair"] ?: return null
            if ("token" in params || params["url"] != baseUrl || !pair.matches(Regex("[a-f0-9]{64}"))) return null
            val bytes = ByteArray(32).also { java.security.SecureRandom().nextBytes(it) }
            "t3.$pin.$pair." + bytes.joinToString("") { "%02x".format(it) }
        }
        else -> return null
    }
    val name = params["name"].orEmpty().trim()
    if (baseUrl.isEmpty() || token.length < MIN_TUKA_TOKEN_LENGTH) return null
    val fallbackName = if (version == "3") {
        parseRelayEndpointInfo(baseUrl)?.host ?: hostLabelFromTukaUrl(baseUrl)
    } else {
        hostLabelFromTukaUrl(baseUrl)
    }
    return ParsedTukaConnectUri(
        baseUrl = baseUrl,
        token = token,
        name = name.ifEmpty { fallbackName },
        version = version,
    )
}

/**
 * 持久化管理多个 Tuka 连接目标；未配置任何目标时 activeTarget 返回未配置占位对象供 UI 展示。
 */
class TukaTargetStore(
    context: Context,
    private val json: Json,
) {
    private val prefs = context.applicationContext
        .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private val _state = MutableStateFlow(loadInitialState())
    val state: StateFlow<TukaTargetState> = _state.asStateFlow()

    fun currentTarget(): TukaTarget = _state.value.activeTarget

    fun selectTarget(targetId: String) {
        val current = _state.value
        val matched = current.targets.firstOrNull { it.id == targetId } ?: return
        if (current.activeTargetId == matched.id) return
        val next = current.copy(activeTargetId = matched.id)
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
            current.targets.firstOrNull { it.baseUrl == normalizedUrl }
        } else {
            null
        }
        val targetId = existingById?.id ?: existingByUrl?.id ?: UUID.randomUUID().toString()
        val saved = TukaTarget(
            id = targetId,
            name = resolvedName,
            baseUrl = normalizedUrl,
            token = trimmedToken,
        )
        val updatedList = if (current.targets.any { it.id == targetId }) {
            current.targets.map { if (it.id == targetId) saved else it }
        } else {
            current.targets + saved
        }
        val nextActiveId = when {
            makeActive -> saved.id
            current.activeTargetId in updatedList.map { it.id } -> current.activeTargetId
            else -> saved.id
        }
        val next = TukaTargetState(
            targets = updatedList,
            activeTargetId = nextActiveId,
        )
        persist(next)
        _state.value = next
        return saved
    }

    fun importConnectUri(raw: String, makeActive: Boolean = true): TukaTarget? {
        val parsed = parseTukaConnectUri(raw) ?: return null
        if (parsed.token.startsWith("t3.")) {
            val existing = _state.value.targets.firstOrNull {
                it.baseUrl == parsed.baseUrl && it.token.substringBeforeLast('.') == parsed.token.substringBeforeLast('.')
            }
            if (existing != null) {
                if (makeActive) selectTarget(existing.id)
                return existing
            }
        }
        return upsertTarget(
            name = parsed.name,
            baseUrl = parsed.baseUrl,
            token = parsed.token,
            makeActive = makeActive,
        )
    }

    fun deleteTarget(targetId: String) {
        val current = _state.value
        val remaining = current.targets.filterNot { it.id == targetId }
        if (remaining.size == current.targets.size) return
        val activeId = if (current.activeTargetId == targetId) {
            remaining.firstOrNull()?.id.orEmpty()
        } else {
            current.activeTargetId
        }
        val next = TukaTargetState(
            targets = remaining,
            activeTargetId = activeId,
        )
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
        // 旧版本内置云端默认目标已被移除，启动时清理该条目。
        val targets = storedTargets.filterNot { it.id == LEGACY_DEFAULT_CLOUD_TARGET_ID }
        val storedActive = prefs.getString(KEY_ACTIVE_TARGET_ID, null)
        val activeId = targets.firstOrNull { it.id == storedActive }?.id
            ?: targets.firstOrNull()?.id
            ?: ""
        val initial = TukaTargetState(targets = targets, activeTargetId = activeId)
        if (storedTargets != targets) {
            persist(initial)
        }
        return initial
    }

    // A newly paired target may still be waiting for SharedPreferences.apply.
    // Drain that file on the IO dispatcher before persisting a dependent receipt.
    internal fun flushForSubmission() {
        check(prefs.edit().commit()) { "未能保存连接目标" }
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
