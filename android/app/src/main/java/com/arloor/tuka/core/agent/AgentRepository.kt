package com.arloor.tuka.core.agent

import com.arloor.tuka.core.network.ApiException
import java.io.EOFException
import java.io.IOException
import java.net.SocketTimeoutException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.channels.trySendBlocking
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.add
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import okio.BufferedSource
import okhttp3.Call
import okhttp3.Callback
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.MultipartBody
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response

/**
 * AI 助手接口仓库：直连当前选中的 Tuka 目标（`/api/chat/` 与 `/healthz`）。
 */
class AgentRepository(
    httpClient: OkHttpClient,
    private val json: Json,
    private val targetStore: TukaTargetStore,
) {
    private val httpClient = httpClient.newBuilder()
        .connectTimeout(10, TimeUnit.SECONDS)
        // Rollback may wait up to 15 seconds for the active run to stop.
        .readTimeout(35, TimeUnit.SECONDS)
        .writeTimeout(120, TimeUnit.SECONDS)
        .build()

    /** 快速健康探测客户端：离线目标在 8s 内快速失败，不长时间阻塞切换体验。 */
    private val probeClient = httpClient.newBuilder()
        .connectTimeout(5, TimeUnit.SECONDS)
        .readTimeout(8, TimeUnit.SECONDS)
        .callTimeout(10, TimeUnit.SECONDS)
        .build()

    /** SSE 需要无限读取超时，单独派生一个 client（用于 /api/chat/run_sse）。 */
    private val sseClient = httpClient.newBuilder()
        .connectTimeout(10, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.SECONDS)
        .build()

    /**
     * 全局事件流（/api/chat/events）服务端每 25s 发送 `: ping` 保活；
     * 超过 55s 无任何字节即判定连接失效，避免远端离线/休眠导致半开 TCP 永久挂死。
     */
    private val globalSseClient = httpClient.newBuilder()
        .connectTimeout(10, TimeUnit.SECONDS)
        .readTimeout(GLOBAL_SSE_READ_TIMEOUT_SECONDS, TimeUnit.SECONDS)
        .build()

    private val healthRegistry = TukaTargetHealthRegistry()
    val targetHealth: StateFlow<Map<String, TukaTargetHealth>> = healthRegistry.healthByTargetId

    fun getTargetHealth(target: TukaTarget): TukaTargetHealth? = healthRegistry.get(target)

    data class TargetSettingsUpdate(
        val targetId: String,
        val baseUrl: String,
        val settings: AgentSettings,
    )

    private val _settingsUpdates = MutableSharedFlow<TargetSettingsUpdate>(extraBufferCapacity = 8)
    val settingsUpdates: SharedFlow<TargetSettingsUpdate> = _settingsUpdates.asSharedFlow()

    fun recordTargetOnline(
        target: TukaTarget,
        capabilities: TukaCapabilitiesResponse? = null,
        latencyMs: Long? = null,
    ) {
        healthRegistry.recordOnline(target, capabilities = capabilities, latencyMs = latencyMs)
    }

    /** 探测指定 TukaTarget 的健康状态与延迟，并同步写入共享健康缓存。 */
    suspend fun probeTargetHealth(
        target: TukaTarget,
        markChecking: Boolean = true,
    ): TukaTargetHealth = withContext(Dispatchers.IO) {
        val normalizedUrl = normalizeTukaBaseUrl(target.baseUrl)
        if (normalizedUrl.isEmpty()) {
            return@withContext healthRegistry.recordFailure(
                target = target,
                state = TukaConnectionState.OFFLINE,
                message = "尚未配置有效的 Tuka 连接地址",
            )
        }
        if (!target.isConfigured) {
            return@withContext healthRegistry.recordFailure(
                target = target,
                state = TukaConnectionState.OFFLINE,
                message = "尚未配置有效的 Tuka 地址或 Token",
            )
        }
        val bearer = try {
            resolveBearerToken(target)
        } catch (err: ApiException) {
            val isAuth = err.statusCode == 401 || err.statusCode == 403
            return@withContext healthRegistry.recordFailure(
                target = target,
                state = if (isAuth) TukaConnectionState.AUTH_ERROR else TukaConnectionState.OFFLINE,
                message = err.message,
            )
        }
        if (markChecking) {
            healthRegistry.markChecking(target)
        }
        val startedNs = System.nanoTime()
        try {
            val request = Request.Builder()
                .url("$normalizedUrl/api/chat/capabilities")
                .header("Authorization", "Bearer $bearer")
                .get()
                .build()
            val body = execute(request, client = probeClient)
            val latencyMs = ((System.nanoTime() - startedNs) / 1_000_000L).coerceAtLeast(1L)
            val caps = json.decodeFromString<TukaCapabilitiesResponse>(body)
            healthRegistry.recordOnline(target, capabilities = caps, latencyMs = latencyMs)
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (err: Throwable) {
            val latencyMs = ((System.nanoTime() - startedNs) / 1_000_000L).coerceAtLeast(1L)
            val statusCode = (err as? ApiException)?.statusCode
            val isAuth = statusCode == 401 || statusCode == 403
            val msg = when {
                isAuth -> err.message ?: "目标 Tuka 鉴权失败，请检查 Token"
                err is ApiException -> err.message ?: "无法连接到目标 Tuka"
                else -> "无法连接到目标 Tuka"
            }
            healthRegistry.recordFailure(
                target = target,
                state = if (isAuth) TukaConnectionState.AUTH_ERROR else TukaConnectionState.OFFLINE,
                message = msg,
                latencyMs = latencyMs,
            )
        }
    }

    /** 并发探测所有已配置目标的健康状态，每个目标独立回调更新 targetHealth。 */
    suspend fun probeAllTargets(targets: List<TukaTarget>) = coroutineScope {
        targets.map { target ->
            async {
                runCatching { probeTargetHealth(target, markChecking = true) }
            }
        }.awaitAll()
        Unit
    }

    private fun resolveBearerToken(target: TukaTarget): String {
        return target.resolveBearerToken()
            ?: throw ApiException("尚未配置有效的 Tuka 连接目标，请先设置地址与 Token。")
    }

    private fun requireTarget(): TukaTarget {
        val target = targetStore.currentTarget()
        if (normalizeTukaBaseUrl(target.baseUrl).isEmpty()) {
            throw ApiException("尚未配置有效的 Tuka 连接目标，请先设置地址。")
        }
        resolveBearerToken(target)
        return target
    }

    private fun Request.Builder.withTukaAuth(target: TukaTarget): Request.Builder =
        header("Authorization", "Bearer ${resolveBearerToken(target)}")

    /** 探测指定 Tuka 目标的连通性与能力（用于新增/编辑目标时的“测试连接”）。 */
    suspend fun testTarget(baseUrl: String, token: String): TukaCapabilitiesResponse =
        withContext(Dispatchers.IO) {
            val normalized = normalizeTukaBaseUrl(baseUrl)
            if (normalized.isEmpty()) {
                throw ApiException("请输入有效的 http:// 或 https:// 地址")
            }
            val trimmedToken = token.trim()
            if (trimmedToken.length < MIN_TUKA_TOKEN_LENGTH) {
                throw ApiException("Token 至少需要 $MIN_TUKA_TOKEN_LENGTH 位字符")
            }
            val probeTarget = TukaTarget(
                id = "probe",
                name = "probe",
                baseUrl = normalized,
                token = trimmedToken,
            )
            val isRelayV2 = trimmedToken.startsWith("t2.")
            try {
                if (!isRelayV2) execute(Request.Builder().url("${probeTarget.baseUrl}/healthz").get().build(), client = probeClient)
                val capReq = Request.Builder()
                    .url("${probeTarget.baseUrl}/api/chat/capabilities")
                    .withTukaAuth(probeTarget)
                    .get()
                    .build()
                json.decodeFromString<TukaCapabilitiesResponse>(execute(capReq, client = probeClient))
            } catch (e: ApiException) {
                if (isRelayV2 && e.statusCode == 401) {
                    throw ApiException("配对码已过期、已被使用或授权已撤销，请在目标端重新生成配对码", statusCode = 401)
                }
                throw e
            }
        }

    suspend fun getCapabilities(target: TukaTarget = requireTarget()): TukaCapabilitiesResponse =
        withContext(Dispatchers.IO) {
            val request = Request.Builder()
                .url("${target.baseUrl}/api/chat/capabilities")
                .withTukaAuth(target)
                .get()
                .build()
            try {
                json.decodeFromString<TukaCapabilitiesResponse>(execute(request, client = probeClient))
            } catch (e: ApiException) {
                if (target.isRelayV2 && e.statusCode == 401) {
                    throw ApiException("本设备授权已被目标端撤销，请编辑该目标并粘贴新配对码重新配对", statusCode = 401)
                }
                throw e
            }
        }

    suspend fun listSessions(
        query: String = "",
        cursor: String? = null,
        limit: Int = 20,
        starredOnly: Boolean = false,
        target: TukaTarget = requireTarget(),
    ): SessionListResponse = withContext(Dispatchers.IO) {
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addQueryParameter("limit", limit.toString())
            .addQueryParameter("archived", "false")
            .apply {
                if (query.isNotBlank()) addQueryParameter("q", query.trim())
                if (!cursor.isNullOrBlank()) addQueryParameter("cursor", cursor)
            }
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .get()
            .build()
        val body = execute(request)
        val parsed = json.decodeFromString<SessionListResponse>(body)
        val normalized = parsed.sessions.map { item ->
            item.copy(starred = item.isPinned, pinned = item.isPinned)
        }
        val filtered = if (starredOnly) normalized.filter { it.isPinned } else normalized
        parsed.copy(
            sessions = filtered,
            nextCursor = parsed.nextCursor?.takeIf { it.isNotBlank() },
        )
    }

    suspend fun getSession(sessionId: String, target: TukaTarget = requireTarget()): SessionDetailResponse =
        getSessionDetail(target, sessionId, null)

    suspend fun getSubagentSession(target: TukaTarget, sessionId: String, subagentSessionId: String): SessionDetailResponse =
        getSessionDetail(target, sessionId, subagentSessionId)

    private suspend fun getSessionDetail(target: TukaTarget, sessionId: String, childId: String?) = withContext(Dispatchers.IO) {
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .apply {
                if (childId != null) addPathSegment("subagent-sessions").addPathSegment(childId)
            }
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .get()
            .build()
        val body = execute(request)
        json.decodeFromString<SessionDetailResponse>(body)
    }

    suspend fun listProjects(target: TukaTarget = requireTarget()): List<AgentProject> =
        withContext(Dispatchers.IO) {
            val request = Request.Builder()
                .url("${target.baseUrl}/api/chat/projects")
                .withTukaAuth(target)
                .get()
                .build()
            json.decodeFromString<AgentProjectListResponse>(execute(request)).projects
        }

    suspend fun getSettings(target: TukaTarget = requireTarget()): AgentSettings = withContext(Dispatchers.IO) {
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/models")
            .withTukaAuth(target)
            .get()
            .build()
        val catalog = json.decodeFromString<AgentModelCatalogResponse>(execute(request))
        val names = catalog.models.map { it.name }
        val defaultModel = catalog.defaultModel.takeIf { it.isNotBlank() && it in names }
            ?: names.firstOrNull().orEmpty()
        AgentSettings(
            defaultModel = defaultModel,
            models = names,
            modelInfos = catalog.models,
        )
    }

    suspend fun updateDefaultModel(model: String): AgentSettings = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("defaultModel", model) }.toString()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/settings")
            .withTukaAuth(target)
            .put(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        val updated = getSettings(target = target)
        _settingsUpdates.tryEmit(
            TargetSettingsUpdate(
                targetId = target.id,
                baseUrl = target.baseUrl,
                settings = updated,
            ),
        )
        updated
    }

    suspend fun getModelCatalog(
        provider: String,
        target: TukaTarget = requireTarget(),
    ): AgentProviderCatalogResponse = withContext(Dispatchers.IO) {
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/model-catalog?provider=${provider.trim()}")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<AgentProviderCatalogResponse>(execute(request)).also { catalog ->
            require(!provider.startsWith("responses-") || catalog.source == provider) { "模型目录连接已变更，请重新加载" }
        }
    }

    suspend fun updateModelChoice(
        provider: String,
        model: String,
        thinkingLevel: String,
    ): AgentSettings = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject {
            put("provider", provider)
            put("model", model)
            put("thinkingLevel", thinkingLevel)
        }.toString()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/settings/model-choice")
            .withTukaAuth(target)
            .put(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        val updated = getSettings(target = target)
        _settingsUpdates.tryEmit(
            TargetSettingsUpdate(
                targetId = target.id,
                baseUrl = target.baseUrl,
                settings = updated,
            ),
        )
        updated
    }

    suspend fun listSkills(): AgentSkillListResponse = AgentSkillListResponse(emptyList())

    suspend fun getSkill(name: String): AgentSkillDetailResponse = AgentSkillDetailResponse(null)

    suspend fun listSchedules(): AgentScheduleListResponse = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/schedules")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<AgentScheduleListResponse>(execute(request))
    }

    suspend fun createSchedule(draft: AgentScheduleDraft): AgentSchedule = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/schedules")
            .withTukaAuth(target)
            .post(json.encodeToString(draft).toRequestBody(JSON_MEDIA_TYPE))
            .build()
        json.decodeFromString<AgentScheduleResponse>(execute(request)).schedule
            ?: throw ApiException("创建定时任务失败")
    }

    suspend fun updateSchedule(id: Long, draft: AgentScheduleDraft): AgentSchedule =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val request = Request.Builder()
                .url("${target.baseUrl}/api/chat/schedules/$id")
                .withTukaAuth(target)
                .put(json.encodeToString(draft).toRequestBody(JSON_MEDIA_TYPE))
                .build()
            json.decodeFromString<AgentScheduleResponse>(execute(request)).schedule
                ?: throw ApiException("更新定时任务失败")
        }

    suspend fun deleteSchedule(id: Long) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/schedules/$id")
            .withTukaAuth(target)
            .delete()
            .build()
        execute(request)
        Unit
    }

    suspend fun runSchedule(id: Long): AgentSchedule = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/schedules/$id/run")
            .withTukaAuth(target)
            .post("".toRequestBody(JSON_MEDIA_TYPE))
            .build()
        json.decodeFromString<AgentScheduleResponse>(execute(request)).schedule
            ?: throw ApiException("执行定时任务失败")
    }

    /** 当前 Tuka 目标的全部长期记忆（元数据，不含正文）。 */
    suspend fun listMemories(): AgentMemoryListResponse = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/memories")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<AgentMemoryListResponse>(execute(request))
    }

    suspend fun readMemory(path: String): AgentMemoryFile = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url(memoryFileUrl(target, path))
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<AgentMemoryFile>(execute(request))
    }

    /** 新建时 expectedRevision 为空；修改必须带上读取到的 revision，过期返回 409。 */
    suspend fun writeMemory(path: String, content: String, expectedRevision: String) =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val payload = buildJsonObject {
                put("content", content)
                put("expectedRevision", expectedRevision)
            }.toString()
            val request = Request.Builder()
                .url(memoryFileUrl(target, path))
                .withTukaAuth(target)
                .put(payload.toRequestBody(JSON_MEDIA_TYPE))
                .build()
            execute(request)
            Unit
        }

    suspend fun deleteMemory(path: String, expectedRevision: String) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("expectedRevision", expectedRevision) }.toString()
        val request = Request.Builder()
            .url(memoryFileUrl(target, path))
            .withTukaAuth(target)
            .delete(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    private fun memoryFileUrl(target: TukaTarget, path: String) =
        "${target.baseUrl}/api/chat/memories/files/notes".toHttpUrl().newBuilder()
            .addPathSegment(path.removePrefix("notes/"))
            .build()

    suspend fun getFeishuBind(): FeishuBindStatus = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/feishu/bind")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<FeishuBindStatus>(execute(request))
    }

    suspend fun confirmFeishuBind(code: String): FeishuBindStatus = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("code", code.trim()) }.toString()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/feishu/bind")
            .withTukaAuth(target)
            .post(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        json.decodeFromString<FeishuBindStatus>(execute(request))
    }

    suspend fun unbindFeishu() = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/feishu/bind")
            .withTukaAuth(target)
            .delete()
            .build()
        execute(request)
        Unit
    }

    fun subscribeRunStream(
        target: TukaTarget, sessionId: String, bootId: String, runId: String, cursor: Long,
    ): Flow<RunStreamEvent> = callbackFlow {
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId).addPathSegment("run-stream")
            .addQueryParameter("bootId", bootId)
            .addQueryParameter("runId", runId)
            .addQueryParameter("cursor", cursor.toString())
            .build()
        val request = Request.Builder().url(url).withTukaAuth(target)
            .header("Accept", "text/event-stream").build()
        val call = globalSseClient.tukaCall(request)
        val reader = kotlin.concurrent.thread(name = "tuka-run-stream") {
            try {
                call.execute().use { response ->
                    if (!response.isSuccessful) {
                        throw ApiException(errorMessage(response.body?.string().orEmpty(), response.code), statusCode = response.code)
                    }
                    val source = response.body?.source() ?: throw EOFException("运行事件流为空")
                    readRunStream(source, json) { frame ->
                        // Never drop deltas when the UI is slower than a replayed page.
                        trySendBlocking(frame).getOrThrow()
                    }
                }
                close()
            } catch (error: Exception) {
                if (call.isCanceled()) close() else close(error)
            }
        }
        awaitClose {
            call.cancel()
            reader.interrupt()
        }
    }.flowOn(Dispatchers.IO)

    suspend fun getRunEvents(sessionId: String, cursor: Long, snapshot: RunSnapshot? = null, target: TukaTarget = requireTarget()): RunEventsResponse =
        withContext(Dispatchers.IO) {
            val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
                .addPathSegment(sessionId)
                .addPathSegment("run_events")
                .apply { snapshot?.active?.let { addQueryParameter("runId", it.runId); addQueryParameter("bootId", snapshot.bootId) } }
                .addQueryParameter("cursor", cursor.toString())
                .build()
            val request = Request.Builder()
                .url(url)
                .withTukaAuth(target)
                .get()
                .build()
            val body = execute(request)
            val page = json.decodeFromString<RunEventsResponse>(body)
            val wrongRun = snapshot != null && (page.bootId != snapshot.bootId || page.runId != snapshot.active?.runId)
            if (wrongRun || page.resetRequired || (snapshot != null && page.nextCursor < cursor) ||
                (page.hasMore && page.nextCursor <= cursor)
            ) RunEventsResponse(resetRequired = true, error = page.error) else page
        }

    suspend fun listPendingQuestions(target: TukaTarget = requireTarget()): List<AgentPendingQuestion> = withContext(Dispatchers.IO) {
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/questions")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<PendingQuestionsResponse>(execute(request)).questions
    }

    suspend fun answerQuestion(
        sessionId: String,
        requestId: String,
        status: String,
        answers: List<AgentQuestionAnswer> = emptyList(),
        reason: String = "",
        target: TukaTarget = requireTarget(),
    ) = withContext(Dispatchers.IO) {
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .addPathSegment("questions")
            .addPathSegment(requestId)
            .addPathSegment("answer")
            .build()
        val payload = buildJsonObject {
            put("status", status)
            if (reason.isNotBlank()) put("reason", reason)
            if (answers.isNotEmpty()) {
                putJsonArray("answers") {
                    answers.forEach { ans ->
                        add(
                            buildJsonObject {
                                put("questionId", ans.questionId)
                                if (ans.question.isNotBlank()) put("question", ans.question)
                                if (ans.selected.isNotEmpty()) {
                                    putJsonArray("selected") {
                                        ans.selected.forEach { add(it) }
                                    }
                                }
                                if (ans.customText.isNotBlank()) put("customText", ans.customText)
                            },
                        )
                    }
                }
            }
        }.toString()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .post(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    suspend fun renameSession(sessionId: String, title: String, target: TukaTarget = requireTarget()) = withContext(Dispatchers.IO) {

        val payload = buildJsonObject { put("title", title) }.toString()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .patch(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    suspend fun setSessionStarred(sessionId: String, starred: Boolean) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("pinned", starred) }.toString()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .addPathSegment("navigation")
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .patch(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    suspend fun deleteSession(sessionId: String, target: TukaTarget = requireTarget(), snapshot: RunSnapshot? = null) = withContext(Dispatchers.IO) {

        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .apply {
                snapshot?.let {
                    require(it.sessionId == sessionId)
                    addQueryParameter("operationId", java.util.UUID.randomUUID().toString())
                    addQueryParameter("issuedAt", System.currentTimeMillis().toString())
                    addQueryParameter("expectedRevision", it.revision.toString())
                    addQueryParameter("historyEpoch", it.historyEpoch.toString())
                }
            }.build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .delete()
            .build()
        execute(request)
        Unit
    }

    suspend fun rollbackSession(sessionId: String, eventId: String, snapshot: RunSnapshot? = null): SessionDetailResponse =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val payload = buildJsonObject {
                put("eventId", eventId)
                snapshot?.let { put("issuedAt", System.currentTimeMillis()); put("expectedRevision", it.revision); put("historyEpoch", it.historyEpoch); put("operationId", java.util.UUID.randomUUID().toString()) }
            }.toString()
            val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
                .addPathSegment(sessionId)
                .addPathSegment("rollback")
                .build()
            val request = Request.Builder()
                .url(url)
                .withTukaAuth(target)
                .post(payload.toRequestBody(JSON_MEDIA_TYPE))
                .build()
            json.decodeFromString<SessionDetailResponse>(execute(request))
        }

    suspend fun asyncTasks(
        target: TukaTarget,
        sid: String,
        id: String? = null,
        stop: Boolean = false,
        stderr: Boolean = false,
        cursor: Long? = null,
        before: Long? = null,
        limit: Int? = null,
        alignLine: Boolean = false,
        subagentIds: List<String>? = null,
    ): String =
        withContext(Dispatchers.IO) {
            check(target == requireTarget())
            val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
                .addPathSegment(sid).addPathSegment("async-tasks")
            if (subagentIds != null) url.addQueryParameter("subagentIds", subagentIds.joinToString(","))
            if (id != null) {
                url.addPathSegment(id).addPathSegment(if (stop) "cancel" else "output")
                if (!stop) {
                    if (stderr) url.addQueryParameter("stream", "stderr")
                    if (cursor != null) url.addQueryParameter("cursor", cursor.toString())
                    else if (before != null) url.addQueryParameter("before", before.toString())
                    if (limit != null && limit > 0) url.addQueryParameter("limit", limit.toString())
                    if (alignLine) url.addQueryParameter("alignLine", "1")
                }
            }
            val request = Request.Builder().url(url.build()).withTukaAuth(target)
            if (stop) request.post("".toRequestBody(null))
            execute(request.build())
        }

    suspend fun inlineShellOutput(
        target: TukaTarget,
        sid: String,
        invocationId: String,
        callId: String,
        stderr: Boolean = false,
        cursor: Long? = null,
        limit: Int = 65_536,
        alignLine: Boolean = true,
    ): InlineShellOutputResponse =
        withContext(Dispatchers.IO) {
            check(target == requireTarget())
            val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
                .addPathSegment(sid)
                .addPathSegment("shell-output")
                .addQueryParameter("invocationId", invocationId)
                .addQueryParameter("callId", callId)
                .apply {
                    if (stderr) addQueryParameter("stream", "stderr")
                    if (cursor != null) addQueryParameter("cursor", cursor.toString())
                    if (limit > 0) addQueryParameter("limit", limit.toString())
                    if (alignLine) addQueryParameter("alignLine", "1")
                }
                .build()
            val request = Request.Builder().url(url).withTukaAuth(target).get().build()
            json.decodeFromString<InlineShellOutputResponse>(execute(request))
        }

    suspend fun cancelRun(sessionId: String) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .addPathSegment("cancel")
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .post("".toRequestBody(null))
            .build()
        execute(request)
        Unit
    }

    suspend fun compactSession(sessionId: String, target: TukaTarget, snapshot: RunSnapshot? = null) = withContext(Dispatchers.IO) {
        val body = snapshot?.let {
            buildJsonObject {
                put("operationId", java.util.UUID.randomUUID().toString()); put("issuedAt", System.currentTimeMillis())
                put("historyEpoch", it.historyEpoch); put("expectedRevision", it.revision)
            }.toString()
        }.orEmpty()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .addPathSegment("compact")
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .post(body.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    suspend fun uploadMedia(name: String, mimeType: String, bytes: ByteArray): UploadedAgentMedia =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val body = MultipartBody.Builder()
                .setType(MultipartBody.FORM)
                .addFormDataPart("file", name, bytes.toRequestBody(mimeType.toMediaType()))
                .build()
            val request = Request.Builder()
                .url("${target.baseUrl}/api/chat/media")
                .withTukaAuth(target)
                .post(body)
                .build()
            val media = json.decodeFromString<TukaUploadMediaResponse>(execute(request)).media
            UploadedAgentMedia(
                name = media.name.ifBlank { name },
                mimeType = media.mimeType.ifBlank { mimeType },
                url = media.url.ifBlank { media.uri },
                uri = media.uri.ifBlank { media.url },
                size = if (media.size > 0L) media.size else bytes.size.toLong(),
                sha256 = media.id,
            )
        }

    /** 订阅 Tuka 全局 SSE 事件流（实时接收 user_question_requested / user_question_resolved / run_started / run_finished）。 */
    fun subscribeGlobalEvents(target: TukaTarget): Flow<AgentGlobalEvent> = callbackFlow {
        val bearer = try {
            resolveBearerToken(target)
        } catch (err: Throwable) {
            close(err)
            return@callbackFlow
        }
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/events")
            .header("Authorization", "Bearer $bearer")
            .header("Accept", "text/event-stream")
            .get()
            .build()
        val call = globalSseClient.tukaCall(request)
        val thread = Thread {
            try {
                call.execute().use { response ->
                    if (!response.isSuccessful) {
                        val err = runCatching { response.body?.string().orEmpty() }.getOrDefault("")
                        close(ApiException(errorMessage(err, response.code), statusCode = response.code))
                        return@Thread
                    }
                    val source = response.body?.source()
                    if (source == null) {
                        close(ApiException("事件流为空"))
                        return@Thread
                    }
                    // 本地连接信号：重连后即使没有新事件，也能补齐断线期间的状态变化。
                    // These notifications include one-shot question resolutions.
                    // Backpressure belongs on the reader thread, never the UI.
                    trySendBlocking(AgentGlobalEvent(type = "stream_connected")).getOrThrow()
                    readRawSseFrames(source) { _, data ->
                        val evt = runCatching { json.decodeFromString<AgentGlobalEvent>(data) }.getOrNull()
                        if (evt != null && evt.type.isNotBlank()) {
                            trySendBlocking(evt).getOrThrow()
                        }
                    }
                    close()
                }
            } catch (error: Exception) {
                if (call.isCanceled()) close() else close(error)
            }
        }
        thread.start()
        awaitClose {
            call.cancel()
            thread.interrupt()
        }
    }.flowOn(Dispatchers.IO)

    /**
     * 发送消息并流式返回 SSE 帧。sessionId 为空时开启新会话，首帧 Session 携带服务端分配的会话 ID。
     */
    private fun turnJson(target: TukaTarget, op: String?, epoch: Long,
        sessionId: String?,
        message: String,
        mode: String? = null,
        model: String? = null,
        chatModel: AgentChatModel? = null,
        resetChatModel: Boolean = false,
        projectId: String? = null,
        images: List<AgentImageInput> = emptyList(),
        files: List<AgentFileInput> = emptyList(),
        issuedAt: Long = System.currentTimeMillis(),
    ): String {
        return buildJsonObject {
            if (op != null) { put("operationId", op); put("historyEpoch", epoch); put("issuedAt", issuedAt) }
            if (getTargetHealth(target)?.capabilities?.features?.asyncTasksV1 == true) put("asyncTasksV1", true)
            sessionId?.let { put("sessionId", it) }
            put("message", message)
            mode?.takeIf { it.isNotBlank() }?.let { put("mode", it) }
            model?.let { put("model", it) }
            if (chatModel != null && chatModel.id.isNotBlank()) {
                put("chatModel", buildJsonObject {
                    put("id", chatModel.id)
                    put("thinkingLevel", chatModel.thinkingLevel)
                })
            } else if (resetChatModel) {
                put("chatModel", buildJsonObject {
                    put("id", "")
                    put("thinkingLevel", "")
                })
            }
            projectId?.takeIf { it.isNotBlank() && sessionId == null }?.let { put("projectId", it) }
            if (images.isNotEmpty()) {
                putJsonArray("images") {
                    images.forEach { image ->
                        add(buildJsonObject {
                            put("name", image.name)
                            put("mimeType", image.mimeType)
                            put("url", image.url)
                        })
                    }
                }
            }
            if (files.isNotEmpty()) {
                putJsonArray("files") {
                    files.forEach { file ->
                        add(buildJsonObject {
                            put("name", file.name)
                            put("mimeType", file.mimeType)
                            put("url", file.url)
                        })
                    }
                }
            }
        }.toString()
    }

    private suspend fun runRpc(target: TukaTarget, path: String, body: String? = null): String {
        val builder = Request.Builder().url("${target.baseUrl}/api/chat/$path").withTukaAuth(target)
        if (body != null) builder.post(body.toRequestBody(JSON_MEDIA_TYPE))
        return execute(builder.build())
    }

    suspend fun runState(target: TukaTarget, sid: String): RunSnapshot =
        json.decodeFromString(runRpc(target, "sessions/$sid/run-state"))

    suspend fun pendingSessions(target: TukaTarget): List<RunSnapshot> =
        json.decodeFromString(runRpc(target, "pending-sessions"))

    suspend fun runAction(target: TukaTarget, snapshot: RunSnapshot, action: String, id: String?, message: String?, editId: String? = null) {
        val item = snapshot.queue.find { it.itemId == id }
        val body = buildJsonObject {
            put("operationId", if (action == "begin_edit") requireNotNull(editId) else java.util.UUID.randomUUID().toString())
            put("issuedAt", System.currentTimeMillis())
            if (action == "save_edit" || action == "abort_edit") put("editId", requireNotNull(editId))
            put("historyEpoch", snapshot.historyEpoch); put("expectedRevision", snapshot.revision); put("action", action)
            if (item != null) { put("itemId", item.itemId); put("itemVersion", item.itemVersion) }
            if (message != null) put("message", message)
            if (action == "cancel_question") put("targetQuestionId", requireNotNull(snapshot.questionId))
            if (action == "stop" || action == "convert_to_steer") put("targetRunId", requireNotNull(snapshot.active).runId)
        }
        runRpc(target, "sessions/${snapshot.sessionId}/queue-actions", body.toString())
    }

    suspend fun steer(target: TukaTarget, snapshot: RunSnapshot, message: String) {
        val active = requireNotNull(snapshot.active)
        require(active.canSteer && snapshot.questionId.isNullOrEmpty())
        val body = buildJsonObject {
            put("targetRunId", active.runId)
            put("historyEpoch", snapshot.historyEpoch)
            put("operationId", java.util.UUID.randomUUID().toString())
            put("issuedAt", System.currentTimeMillis())
            put("message", message)
        }
        runRpc(target, "sessions/${snapshot.sessionId}/steer", body.toString())
    }

    suspend fun cancelOperation(target: TukaTarget, op: String) {
        runRpc(target, "operations/$op/cancel", buildJsonObject {
            put("operationId", java.util.UUID.randomUUID().toString()); put("issuedAt", System.currentTimeMillis())
        }.toString())
    }
    suspend fun lookupOperation(target: TukaTarget, op: String): OperationReceipt = json.decodeFromString(runRpc(target, "operations/$op"))
    suspend fun submitRun(target: TukaTarget, sid: String?, op: String, epoch: Long, message: String, mode: String?, model: String?,
                          chatModel: AgentChatModel?, reset: Boolean, project: String?, images: List<AgentImageInput>, files: List<AgentFileInput>,
                          issuedAt: Long = System.currentTimeMillis()): OperationReceipt {
        val body = turnJson(target, op, epoch, sid, message, mode, model, chatModel, reset, project, images, files, issuedAt)
        return try { json.decodeFromString<OperationReceipt>(runRpc(target, "submissions", body)) }
        catch (e: ApiException) { if (e.statusCode != null) throw e; lookupOperation(target, op) }
    }
    suspend fun sideChats(target: TukaTarget, parent: String): List<SideChatListItem> =
        json.decodeFromString<SideChatResult>(runRpc(target, "sessions/$parent/side-chats")).sideChats
    suspend fun fork(target: TukaTarget, parent: String, epoch: Long, op: String): SideChatListItem {
        val body = buildJsonObject { put("operationId", op); put("issuedAt", System.currentTimeMillis()); put("historyEpoch", epoch) }.toString()
        return try {
            requireNotNull(json.decodeFromString<SideChatResult>(runRpc(target, "sessions/$parent/side-chats", body)).sideChat)
        } catch (e: ApiException) {
            if (e.statusCode != null) throw e
            val receipt = lookupOperation(target, op)
            sideChats(target, parent).firstOrNull { it.id == receipt.sessionId } ?: throw e
        }
    }

    fun streamMessage(
        sessionId: String?,
        message: String,
        mode: String? = null,
        model: String? = null,
        chatModel: AgentChatModel? = null,
        resetChatModel: Boolean = false,
        projectId: String? = null,
        images: List<AgentImageInput> = emptyList(),
        files: List<AgentFileInput> = emptyList(),
    ): Flow<AgentStreamPacket> = callbackFlow {
        val target = try {
            requireTarget()
        } catch (err: Throwable) {
            close(err)
            return@callbackFlow
        }
        val payload = turnJson(target, null, 0, sessionId, message, mode, model, chatModel, resetChatModel, projectId, images, files)
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/run_sse")
            .withTukaAuth(target)
            .header("Accept", "text/event-stream")
            .post(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()

        val call = sseClient.tukaCall(request)
        val thread = Thread {
            try {
                call.execute().use { response ->
                    if (!response.isSuccessful) {
                        val body = runCatching { response.body?.string().orEmpty() }.getOrDefault("")
                        close(ApiException(errorMessage(body, response.code), statusCode = response.code))
                        return@Thread
                    }
                    val source = response.body?.source()
                    if (source == null) {
                        close(ApiException("响应为空"))
                        return@Thread
                    }
                    readAgentSse(source, json) { packet -> trySendBlocking(packet).getOrThrow() }
                    close()
                }
            } catch (error: Exception) {
                if (call.isCanceled()) {
                    close()
                } else {
                    close(error)
                }
            }
        }
        thread.start()
        awaitClose {
            call.cancel()
            thread.interrupt()
        }
    }.flowOn(Dispatchers.IO)

    private suspend fun execute(
        request: Request,
        client: OkHttpClient = httpClient,
    ): String = suspendCancellableCoroutine { continuation ->
        val call = client.tukaCall(request)
        continuation.invokeOnCancellation {
            call.cancel()
        }
        call.enqueue(
            object : Callback {
                override fun onFailure(call: Call, e: IOException) {
                    if (!continuation.isActive) return
                    val message = when (e) {
                        is SocketTimeoutException -> "连接目标 Tuka 超时，请检查目标是否在线"
                        else -> "网络请求失败：${e.message ?: "无法连接到 Tuka"}"
                    }
                    continuation.resumeWithException(ApiException(message, e))
                }

                override fun onResponse(call: Call, response: Response) {
                    try {
                        response.use { res ->
                            val body = res.body?.string().orEmpty()
                            if (!continuation.isActive) return
                            if (!res.isSuccessful) {
                                continuation.resumeWithException(
                                    ApiException(errorMessage(body, res.code), statusCode = res.code),
                                )
                            } else {
                                continuation.resume(body)
                            }
                        }
                    } catch (e: IOException) {
                        if (!continuation.isActive) return
                        val message = when (e) {
                            is SocketTimeoutException -> "读取目标 Tuka 响应超时，请稍后重试"
                            else -> "网络请求失败：${e.message ?: "无法连接到 Tuka"}"
                        }
                        continuation.resumeWithException(ApiException(message, e))
                    } catch (e: Throwable) {
                        if (!continuation.isActive) return
                        continuation.resumeWithException(e)
                    }
                }
            },
        )
    }

    private fun errorMessage(body: String, code: Int): String =
        parseTukaErrorMessage(json, body, code)

    companion object {
        private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()
    }
}

internal fun parseTukaErrorMessage(json: Json, body: String, code: Int): String {
    val root = runCatching { json.parseToJsonElement(body) }.getOrNull()
    val errorObject = (root as? JsonObject)?.get("error") as? JsonObject
    val errorCode = (errorObject?.get("code") as? JsonPrimitive)?.contentOrNull
    if (errorCode == "instance_offline") {
        return "目标 Tuka 实例离线"
    }
    val fromBody = extractErrorMessage(root)
    return fromBody ?: when (code) {
        401 -> "Tuka Token 无效或已过期（401）"
        404 -> "目标资源不存在（404）"
        else -> "请求失败($code)"
    }
}

private fun extractErrorMessage(element: JsonElement?): String? {
    if (element == null) return null
    if (element is JsonPrimitive) {
        return element.takeIf { it.isString }?.contentOrNull?.takeIf { it.isNotBlank() }
    }
    if (element !is JsonObject) return null
    for (key in listOf("message", "error", "detail", "msg")) {
        val text = element[key]?.let(::extractErrorMessage)?.takeIf { it.isNotBlank() }
        if (text != null) return text
    }
    return null
}

internal fun readRunStream(source: BufferedSource, json: Json, emit: (RunStreamEvent) -> Unit) {
    // The daemon encodes a nil earlyToolResults slice as null on terminal frames.
    val wire = if (json.configuration.coerceInputValues) json else Json(json) { coerceInputValues = true }
    readRawSseFrames(source) { name, data ->
        val frame = when (name) {
            "session" -> wire.decodeFromString<RunStreamEvent.Session>(data)
            "input_committed" -> wire.decodeFromString<RunStreamEvent.InputCommitted>(data)
            "event" -> RunStreamEvent.Event(wire.decodeFromString(data))
            "cursor" -> {
                // A bare cursor only acknowledges deltas. Explicit null/[] clears the previous cards.
                val raw = wire.parseToJsonElement(data).jsonObject
                require("nextCursor" in raw && "revision" in raw)
                val page = wire.decodeFromJsonElement<RunEventsResponse>(raw)
                RunStreamEvent.Cursor(page.nextCursor, page.revision,
                    page.takeIf { "pendingQuestion" in raw || "earlyToolResults" in raw })
            }
            "done" -> RunStreamEvent.Done(wire.decodeFromString(data))
            "error" -> RunStreamEvent.Error(wire.decodeFromString(data))
            "reset" -> RunStreamEvent.Reset(wire.decodeFromString(data))
            else -> return@readRawSseFrames
        }
        emit(frame)
    }
}

internal fun readRawSseFrames(
    source: BufferedSource,
    onFrame: (eventName: String, data: String) -> Unit,
) {
    var eventName = "message"
    val dataLines = mutableListOf<String>()

    fun flush() {
        val name = eventName
        val data = dataLines.joinToString("\n")
        eventName = "message"
        dataLines.clear()
        if (data.isNotEmpty()) {
            onFrame(name, data)
        }
    }

    while (true) {
        val rawLine = try {
            source.readUtf8Line()
        } catch (_: EOFException) {
            null
        } ?: break
        val line = rawLine.removeSuffix("\r")
        when {
            line.isEmpty() -> flush()
            line.startsWith(":") -> Unit
            line.startsWith("event:") -> eventName = line.removePrefix("event:").trim().ifEmpty { "message" }
            line.startsWith("data:") -> {
                val payload = line.removePrefix("data:")
                dataLines += if (payload.startsWith(" ")) payload.substring(1) else payload
            }
        }
    }
    flush()
}

/**
 * 按 SSE 帧解析 `/api/chat/run_sse` 响应，事件分发与 Tuka/Web 端对齐：
 * 命名事件(session/event/error/done)按名分发；无名 message 帧若内嵌 type 字段则按内嵌类型分发。
 */
internal fun readAgentSse(
    source: BufferedSource,
    json: Json,
    onPacket: (AgentStreamPacket) -> Unit,
) {
    readRawSseFrames(source) { name, data ->
        if (data == "[DONE]") {
            onPacket(AgentStreamPacket.Done(null))
            return@readRawSseFrames
        }
        val record = runCatching { json.parseToJsonElement(data).jsonObject }.getOrNull()

        var type = name
        var payload = record
        if (type == "message" && record != null) {
            val embedded = record["type"]?.jsonPrimitive?.contentOrNull
                ?: record["event"]?.jsonPrimitive?.contentOrNull
            if (!embedded.isNullOrBlank()) {
                type = embedded
                payload = (record["data"] ?: record["payload"])?.jsonObject ?: record
            }
        }

        when (type) {
            "session" -> {
                val sessionPayload = payload
                val sessionId = sessionPayload?.get("sessionId")?.jsonPrimitive?.contentOrNull
                    ?: sessionPayload?.get("session_id")?.jsonPrimitive?.contentOrNull
                    ?: sessionPayload?.get("id")?.jsonPrimitive?.contentOrNull
                if (!sessionId.isNullOrBlank() && sessionPayload != null) {
                    onPacket(
                        AgentStreamPacket.Session(
                            sessionId = sessionId,
                            title = sessionPayload["title"]?.jsonPrimitive?.contentOrNull.orEmpty(),
                            isNew = sessionPayload["isNew"]?.jsonPrimitive?.contentOrNull == "true",
                            model = sessionPayload["model"]?.jsonPrimitive?.contentOrNull,
                        ),
                    )
                }
            }
            "event", "message" -> {
                val eventJson = payload?.toString() ?: data
                val event = runCatching { json.decodeFromString<AgentEvent>(eventJson) }.getOrNull()
                if (event != null) {
                    onPacket(AgentStreamPacket.Event(event))
                }
            }
            "error" -> {
                val nested = payload?.get("error") as? JsonObject
                val message = extractErrorMessage(payload) ?: if (payload == null) data else "Agent 执行失败"
                val code = payload?.get("code")?.jsonPrimitive?.contentOrNull
                    ?: payload?.get("errorCode")?.jsonPrimitive?.contentOrNull
                    ?: nested?.get("code")?.jsonPrimitive?.contentOrNull
                    ?: nested?.get("type")?.jsonPrimitive?.contentOrNull
                val previousModel = payload?.get("previousModel")?.jsonPrimitive?.contentOrNull
                    ?: payload?.get("previous_model")?.jsonPrimitive?.contentOrNull
                    ?: nested?.get("previousModel")?.jsonPrimitive?.contentOrNull
                val previousThinkingLevel = payload?.get("previousThinkingLevel")?.jsonPrimitive?.contentOrNull
                    ?: payload?.get("previous_thinking_level")?.jsonPrimitive?.contentOrNull
                    ?: nested?.get("previousThinkingLevel")?.jsonPrimitive?.contentOrNull
                onPacket(
                    AgentStreamPacket.Failure(
                        message = message.ifBlank { "Agent 执行失败" },
                        code = code,
                        previousModel = previousModel,
                        previousThinkingLevel = previousThinkingLevel,
                    ),
                )
            }
            "done" -> {
                val sessionId = payload?.get("sessionId")?.jsonPrimitive?.contentOrNull
                    ?: payload?.get("session_id")?.jsonPrimitive?.contentOrNull
                onPacket(AgentStreamPacket.Done(sessionId, payload?.get("status")?.jsonPrimitive?.contentOrNull == "waiting_for_user"))
            }
        }
    }
}
