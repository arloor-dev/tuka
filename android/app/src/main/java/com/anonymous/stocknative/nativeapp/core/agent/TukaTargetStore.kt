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
    /** 内置云端默认目标由 android-bff 服务端代理，复用意图登录态鉴权，客户端不保存静态 daemon Token。 */
    val usesMobileSessionAuth: Boolean
        get() = isBuiltIn

    val isRelayV2: Boolean
        get() = token.startsWith("t2.") || parseRelayEndpointInfo(baseUrl) != null

    val isConfigured: Boolean
        get() = normalizeTukaBaseUrl(baseUrl).isNotEmpty() &&
            (usesMobileSessionAuth || token.trim().length >= MIN_TUKA_TOKEN_LENGTH)

    fun resolveBearerToken(sessionToken: String?): String? =
        if (usesMobileSessionAuth) {
            sessionToken?.trim()?.takeIf { it.isNotEmpty() }
        } else {
            token.trim().takeIf { it.length >= MIN_TUKA_TOKEN_LENGTH }
        }
}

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
        "${fingerprint.take(8)}…${fingerprint.takeLast(4)}"
    } else {
        fingerprint
    }

fun displayTukaTargetEndpoint(target: TukaTarget): String =
    if (target.usesMobileSessionAuth) {
        "云端无头 Tuka（服务端代理，需登录）"
    } else if (target.isRelayV2) {
        parseRelayEndpointInfo(target.baseUrl)?.let { info ->
            "${info.host} · 指纹 ${shortRelayFingerprint(info.fingerprint)}"
        } ?: target.baseUrl.ifBlank { "未配置地址" }
    } else {
        target.baseUrl.ifBlank { "未配置地址" }
    }

/** 面向列表与设置摘要的连接方式文案（不暴露中继或服务域名）。 */
fun displayTukaTargetConnectionSummary(target: TukaTarget): String =
    when {
        target.usesMobileSessionAuth -> "云端服务端代理"
        target.isRelayV2 -> "端到端加密 · 公网中继"
        else -> "自定义直连"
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
        if (params.put(key, value) != null) return null
    }

    val baseUrl = normalizeTukaBaseUrl(params["url"].orEmpty())
    val version = params["v"] ?: "1"
    val token = when (version) {
        "1" -> params["token"].orEmpty().trim().takeUnless { "pair" in params || it.startsWith("t2.") } ?: return null
        "2" -> {
            val pin = Regex("https://[^/]+/i/([a-f0-9]{64})").matchEntire(baseUrl)?.groupValues?.get(1) ?: return null
            val pair = params["pair"] ?: return null
            if ("token" in params || params["url"] != baseUrl || !pair.matches(Regex("[a-f0-9]{64}"))) return null
            val bytes = ByteArray(32).also { java.security.SecureRandom().nextBytes(it) }
            "t2.$pin.$pair." + bytes.joinToString("") { "%02x".format(it) }
        }
        else -> return null
    }
    val name = params["name"].orEmpty().trim()
    if (baseUrl.isEmpty() || token.length < MIN_TUKA_TOKEN_LENGTH) return null
    val fallbackName = if (version == "2") {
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
 * 持久化管理多个 Tuka 连接目标，内置云端无头 Tuka 作为默认目标（经 android-bff 登录态代理，不保存静态 Token）。
 */
class TukaTargetStore(
    context: Context,
    private val json: Json,
    defaultProxyBaseUrl: String,
) {
    private val prefs = context.applicationContext
        .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private val builtInDefault = TukaTarget(
        id = BUILTIN_TUKA_TARGET_ID,
        name = "云端 Tuka（默认）",
        baseUrl = normalizeTukaBaseUrl(defaultProxyBaseUrl)
            .ifEmpty { "https://tuke.arloor.com/mobile-api/api/agent/tuka" },
        token = "",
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
        require(id != BUILTIN_TUKA_TARGET_ID) { "内置云端默认目标由服务端代理托管，不可修改" }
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
        if (parsed.token.startsWith("t2.")) {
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
        val initial = TukaTargetState(targets = targets, activeTargetId = activeId)
        // 若旧版本在本地持久化过内置默认目标的静态 Token 或直连地址，启动时立即覆写清理。
        if (storedTargets != targets) {
            persist(initial)
        }
        return initial
    }

    private fun ensureBuiltIn(list: List<TukaTarget>): List<TukaTarget> {
        val customs = list.filterNot { it.id == BUILTIN_TUKA_TARGET_ID }
            .map { it.copy(isBuiltIn = false) }
        return listOf(builtInDefault) + customs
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
