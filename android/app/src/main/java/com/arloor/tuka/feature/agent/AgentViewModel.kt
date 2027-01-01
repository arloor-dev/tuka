package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.RunSnapshot
import com.arloor.tuka.core.agent.SideChatListItem
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.arloor.tuka.core.agent.AGENT_MODEL_DEEPSEEK
import com.arloor.tuka.core.agent.AgentChatModel
import com.arloor.tuka.core.agent.AgentEarlyToolResult
import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentFileInput
import com.arloor.tuka.core.agent.AgentImageInput
import com.arloor.tuka.core.agent.AgentModelInfo
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AgentPendingQuestion
import com.arloor.tuka.core.agent.AgentProject
import com.arloor.tuka.core.agent.AgentProviderCatalogResponse
import com.arloor.tuka.core.agent.AgentQuestionAnswer
import com.arloor.tuka.core.agent.AgentRepository
import com.arloor.tuka.core.agent.AgentSettings
import com.arloor.tuka.core.agent.AgentStreamKeepAlive
import com.arloor.tuka.core.agent.AgentStreamPacket
import com.arloor.tuka.core.agent.ChatSession
import com.arloor.tuka.core.agent.FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS
import com.arloor.tuka.core.agent.ONLINE_HEALTH_CHECK_INTERVAL_MS
import com.arloor.tuka.core.agent.RunEventsResponse
import com.arloor.tuka.core.agent.ImageDimension
import com.arloor.tuka.core.agent.SessionDetailResponse
import com.arloor.tuka.core.agent.SessionListResponse
import com.arloor.tuka.core.agent.TukaCapabilitiesResponse
import com.arloor.tuka.core.agent.TukaConnectionState as CoreTukaConnectionState
import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.core.agent.TukaTargetHealth
import com.arloor.tuka.core.agent.TukaTargetStore
import com.arloor.tuka.core.agent.unconfiguredTukaTarget
import com.arloor.tuka.core.agent.agentDocumentMimeType
import com.arloor.tuka.core.agent.agentModelSupportsFiles
import com.arloor.tuka.core.agent.agentModelSupportsImages
import com.arloor.tuka.core.agent.computeHealthRetryDelayMs
import com.arloor.tuka.core.agent.isConnectivityApiError
import com.arloor.tuka.core.agent.nextOnlineHealthCheckDelayMs
import com.arloor.tuka.core.agent.shouldRefreshOnlineHealth
import com.arloor.tuka.core.agent.tukaTargetHealthKey
import com.arloor.tuka.core.data.AppPreferences
import com.arloor.tuka.core.network.ApiException
import com.arloor.tuka.feature.PageRead
import com.arloor.tuka.feature.ReadIntent
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.MutableSharedFlow
import com.arloor.tuka.core.agent.AsyncTaskView
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonPrimitive

const val EMPTY_SESSION_TITLE = "新对话"

typealias TukaConnectionState = CoreTukaConnectionState

data class AgentUiState(
    val runSnapshot: RunSnapshot? = null,
    val uncreatedSessions: List<RunSnapshot> = emptyList(),
    val conflictingEdit: String? = null,
    val isSubmitting: Boolean = false,
    val steering: Boolean = false,
    val pendingEditId: String? = null,
    val editingQueuedItemId: String? = null,
    val dismissedRunErrorId: String? = null,
    val sideParent: String? = null,
    val sideChatTitle: String? = null,
    val sideChatForkTurnCount: Int = 0,
    val sides: List<SideChatListItem> = emptyList(),
    val sidesLoading: Boolean = false,
    val activeTarget: TukaTarget = unconfiguredTukaTarget(),
    val targets: List<TukaTarget> = emptyList(),
    val targetHealthById: Map<String, TukaTargetHealth> = emptyMap(),
    val connectionState: TukaConnectionState = TukaConnectionState.CHECKING,
    val connectionMessage: String? = null,
    val connectionReconnecting: Boolean = false,
    val capabilities: TukaCapabilitiesResponse? = null,
    val sessions: List<ChatSession> = emptyList(),
    /** Current main conversation (or side chat's parent), independent of the drawer filter/page. */
    val mainSession: ChatSession? = null,
    val sessionsLoading: Boolean = true,
    val sessionsLoadingMore: Boolean = false,
    val sessionsHasMore: Boolean = false,
    val sidebarError: String? = null,
    /** null 表示正在撰写新对话（默认状态）。 */
    val activeSessionId: String? = null,
    /** 仅在显式切换会话或新建对话时递增（草稿首次落库不递增），用于复位 Plan 开关。 */
    val conversationEpoch: Long = 0L,
    val events: List<AgentEvent> = emptyList(),
    val imageDimensions: Map<String, ImageDimension> = emptyMap(),
    val conversationLoading: Boolean = false,
    val running: Boolean = false,
    val earlyToolResults: List<AgentEarlyToolResult> = emptyList(),
    val subagentTaskUpdates: Map<String, SubagentTaskUpdate> = emptyMap(),
    val compacting: Boolean = false,
    val canCompact: Boolean? = null,
    /** 当前会话待用户确认的 ask_user 提问。 */
    val pendingQuestion: AgentPendingQuestion? = null,
    val answeringQuestion: Boolean = false,
    val questionError: String? = null,
    /** 已提交、等待当前回答结束后发送的消息，可在发送前编辑或删除。 */
    val queuedMessages: List<QueuedAgentMessage> = emptyList(),
    /** 原 SSE 已不可用，当前通过活动 run 的临时 event 流同步。 */
    val backgroundSyncing: Boolean = false,
    val streamError: String? = null,
    val sessionQuery: String = "",
    val starredOnly: Boolean = false,
    /** 本端流式生成或后台恢复的会话，不受列表快照覆盖。 */
    val runningSessionIds: Set<String> = emptySet(),
    val waitingSessionIds: Set<String> = emptySet(),
    /** 列表和全局 SSE 提供的运行状态，不为未打开的会话创建详情或同步任务。 */
    val remoteRunningSessionIds: Set<String> = emptySet(),
    val defaultModel: String = AGENT_MODEL_DEEPSEEK,
    val selectedModel: String = AGENT_MODEL_DEEPSEEK,
    /** 模型目录来自 Tuka `/api/chat/models`；加载前只兜底 DeepSeek。 */
    val availableModels: List<String> = listOf(AGENT_MODEL_DEEPSEEK),
    val modelInfos: List<AgentModelInfo> = emptyList(),
    val defaultChatModels: Map<String, AgentChatModel> = emptyMap(),
    val sessionChatModel: AgentChatModel? = null,
    val chatModelResetPending: Boolean = false,
    val modelCatalog: AgentProviderCatalogResponse? = null,
    val modelCatalogLoading: Boolean = false,
    val modelCatalogError: String? = null,
    val modelSettingsLoading: Boolean = false,
    /** true 表示已拿到服务端设置，或首次请求失败后已确定使用回退值。 */
    val modelSettingsInitialized: Boolean = false,
    val modelSettingsError: String? = null,
    val pendingImages: List<PendingAgentImage> = emptyList(),
    val pendingFiles: List<PendingAgentFile> = emptyList(),
    val imageUploadsInProgress: Int = 0,
    val imageUploadError: String? = null,
    /** 从其他页面（如人气股票「问 AI」）带入的新对话预填草稿，消费后清空。 */
    val pendingComposerPrompt: ComposerDraft? = null,
    val codingProgress: Map<SubagentProgressKey, CodingProgress> = emptyMap(),
    val subagentSteps: Map<SubagentProgressKey, Map<Int, SubagentStep>> = emptyMap(),
    val projects: List<AgentProject> = emptyList(),
    val selectedProjectId: String = "",
    val selectedProjectName: String = "",
) {
    internal fun sessionSummary(id: String?): ChatSession? =
        sessions.firstOrNull { it.id == id } ?: mainSession?.takeIf { it.id == id }

    val activeSession: ChatSession? get() = sessionSummary(activeSessionId)

    val activeSideParentTitle: String?
        get() = sessionSummary(sideParent)?.title?.ifBlank { null }

    internal fun withSessionTitle(id: String, title: String): AgentUiState {
        if (id.isBlank() || title.isBlank()) return this
        return copy(
            mainSession = if (id == (sideParent ?: activeSessionId)) {
                sessionSummary(id)?.copy(title = title) ?: ChatSession(id, title)
            } else mainSession,
            sideChatTitle = if (sideParent != null && activeSessionId == id) title else sideChatTitle,
            sides = sides.map { if (it.id == id) it.copy(title = title) else it },
            sessions = sessions.map { if (it.id == id) it.copy(title = title) else it },
        )
    }

    val modelEditable: Boolean
        get() = activeSessionId == null && sideParent == null && events.isEmpty() && !running

    /** 箭头是否展示只取决于设置已初始化及会话是否可编辑，不受后台刷新 loading 影响。 */
    val showModelDropdown: Boolean
        get() = modelSettingsInitialized && modelEditable

    val modelSelectorEnabled: Boolean
        get() = showModelDropdown && !modelSettingsLoading

    /** 已有会话也允许在同一 provider 下切换具体模型/思考强度。 */
    val chatModelSelectorEnabled: Boolean
        get() = modelSettingsInitialized && !modelSettingsLoading && !running && !conversationLoading

    val effectiveChatModel: AgentChatModel?
        get() = sessionChatModel ?: defaultChatModels[selectedModel]

    val projectEditable: Boolean get() = modelEditable

    val composerProjectId: String
        get() = activeSession?.projectId ?: selectedProjectId

    val composerProjectFallbackName: String
        get() = if (composerProjectId == selectedProjectId) selectedProjectName else ""

    val targetOfflineOrAuthError: Boolean
        get() = connectionState == TukaConnectionState.OFFLINE ||
            connectionState == TukaConnectionState.AUTH_ERROR

    val filteredSessions: List<ChatSession> get() = sessions

    fun isSessionRunning(id: String): Boolean = id in runningSessionIds || id in remoteRunningSessionIds

    internal fun withRemoteRun(id: String, running: Boolean): AgentUiState {
        if (id.isBlank() || running == (id in remoteRunningSessionIds)) return this
        return copy(remoteRunningSessionIds = if (running) remoteRunningSessionIds + id else remoteRunningSessionIds - id)
    }

    internal fun withSessionPage(page: SessionListResponse, append: Boolean = false): AgentUiState {
        // 只对账本页明确给出状态的会话。旧版服务端缺少 running 时保留 SSE 标记。
        val remote = remoteRunningSessionIds.toMutableSet()
        for (item in page.sessions) {
            val running = item.running ?: continue
            if (running) remote.add(item.id) else remote.remove(item.id)
        }
        val rows = if (append) (sessions + page.sessions).distinctBy { it.id } else page.sessions
        val main = sideParent ?: activeSessionId
        return copy(
            sessions = rows,
            mainSession = rows.firstOrNull { it.id == main } ?: sessionSummary(main),
            remoteRunningSessionIds = remote,
            sessionsLoading = false,
            sessionsLoadingMore = false,
            sessionsHasMore = page.hasMore,
            sidebarError = null,
        )
    }

    val queuedMessageCount: Int get() = queuedMessages.size

    fun supportsImages(model: String): Boolean {
        if (model == selectedModel && modelCatalog?.source == model) {
            val id = effectiveChatModel?.id
            modelCatalog.models.firstOrNull { it.id == id }?.supportsImages?.let { return it }
        }
        if (model.startsWith("responses-") && model == selectedModel && effectiveChatModel?.id != defaultChatModels[model]?.id) return false
        return modelInfos.firstOrNull { it.name == model }?.supportsImages ?: agentModelSupportsImages(model)
    }

    fun supportsFiles(model: String): Boolean =
        modelInfos.firstOrNull { it.name == model }?.supportsFiles ?: agentModelSupportsFiles(model)
}

data class PendingAgentImage(
    val localId: String,
    val name: String,
    val mimeType: String,
    val url: String,
    val size: Long,
    val order: Long = 0,
    val uri: String = "",
)

data class PendingAgentFile(
    val localId: String,
    val name: String,
    val mimeType: String,
    val url: String,
    val size: Long,
    val order: Long = 0,
    val uri: String = "",
)

private const val SESSION_KEY_PREFIX = "session:"
private const val DRAFT_KEY_PREFIX = "draft:"

data class ComposerDraft(val text: String, val mode: String? = null)

internal data class ConversationView(
    val compacting: Boolean = false,
    val dismissedRunErrorId: String? = null,
    val optimisticItemId: String? = null,
    val canCompact: Boolean? = null,
    val events: List<AgentEvent> = emptyList(),
    val imageDimensions: Map<String, ImageDimension> = emptyMap(),
    val earlyToolResults: List<AgentEarlyToolResult> = emptyList(),
    val subagentTaskUpdates: Map<String, SubagentTaskUpdate> = emptyMap(),
    val running: Boolean = false,
    val backgroundSyncing: Boolean = false,
    val streamError: String? = null,
    val detailLoadError: String? = null,
    val queuedMessages: List<QueuedAgentMessage> = emptyList(),
    val pendingQuestion: AgentPendingQuestion? = null,
    val answeringQuestion: Boolean = false,
    val questionError: String? = null,
) {
    fun answerResult(requestId: String, failure: String? = null): ConversationView {
        if (pendingQuestion?.requestId != requestId) return this
        return copy(
            pendingQuestion = if (failure == null) null else pendingQuestion,
            answeringQuestion = false,
            questionError = failure,
        )
    }
}

data class QueuedAgentMessage(
    val localId: String,
    val text: String,
    val mode: String? = null,
    val images: List<PendingAgentImage>,
    val files: List<PendingAgentFile>,
    val model: String,
    val chatModel: AgentChatModel? = null,
    val resetChatModel: Boolean = false,
    val isEditing: Boolean = false,
    val sharedItem: Boolean = false,
    val importOperation: String? = null,
    val importIssued: Long = 0,
)

/** 按稳定 key 隔离各会话的实时 View State；新会话收到服务端 ID 后可原子迁移。 */
internal class AgentConversationStore {
    private val views = mutableMapOf<String, ConversationView>()

    fun get(key: String): ConversationView = views[key] ?: ConversationView()

    fun ensure(key: String): ConversationView = views.getOrPut(key) { ConversationView() }

    fun put(key: String, view: ConversationView) {
        views[key] = view
    }

    fun clear() {
        views.clear()
    }

    fun update(key: String, transform: (ConversationView) -> ConversationView): ConversationView {
        val previous = get(key)
        val next = transform(previous)
        // A follow-up question can arrive before the preceding HTTP answer returns.
        val updated = if (next.pendingQuestion?.requestId != previous.pendingQuestion?.requestId) {
            next.copy(answeringQuestion = false, questionError = null)
        } else next
        views[key] = updated
        return updated
    }

    fun resetRuns() {
        views.replaceAll { _, view ->
            view.copy(
                running = false, compacting = false, backgroundSyncing = false,
                queuedMessages = view.queuedMessages.parkLegacy(), earlyToolResults = emptyList(),
                pendingQuestion = null, answeringQuestion = false, questionError = null, optimisticItemId = null,
                events = view.events.filterNot { it.partial || it.local },
            )
        }
    }

    fun keyForQueuedMessage(localId: String): String? {
        return views.entries.firstOrNull { (_, view) ->
            view.queuedMessages.any { it.localId == localId }
        }?.key
    }

    fun move(fromKey: String, toKey: String): ConversationView {
        val view = views.remove(fromKey) ?: ConversationView()
        views[toKey] = view
        return view
    }
}

private class SessionStream(
    var key: String,
    var sessionId: String?,
    val optimisticEventId: String?,
) {
    var job: Job? = null
    var coalescer: StreamEventCoalescer? = null
    var stopRequested: Boolean = false
    var suppressRecovery: Boolean = false
}

private fun sessionKey(sessionId: String): String = "$SESSION_KEY_PREFIX$sessionId"

private fun sessionIdFromKey(key: String): String? =
    key.takeIf { it.startsWith(SESSION_KEY_PREFIX) }?.removePrefix(SESSION_KEY_PREFIX)

/**
 * AI 助手单页 ViewModel：直连当前选中的 Tuka 目标，支持：
 * - 多 Tuka 目标动态切换与连通性探测
 * - SSE 流式生成 + 断线后 `run_events` fallback 恢复 + 持久 Session 对账
 * - 附件上传（本地内容寻址媒体）与认证图片展示
 * - `ask_user` 人机协同提问（全局 SSE + 工具触发 + `run_events`/`getSession` 三通道同步）
 */
class AgentViewModel(
    private val targetStore: TukaTargetStore,
    private val agentRepository: AgentRepository,
    private val keepAlive: AgentStreamKeepAlive,
    private val json: Json,
    private val appPreferences: AppPreferences,
    private val networkChanges: Flow<Unit> = emptyFlow(),
) : ViewModel() {
    private val _uiState = MutableStateFlow(
        AgentUiState(
            activeTarget = targetStore.currentTarget(),
            targets = targetStore.state.value.targets,
        ),
    )
    internal val composerMemory = ComposerMemory()
    private val shared = SessionRunState()
    private val editLeases = mutableMapOf<String, String>()
    private val submitting = mutableMapOf<String, String>()
    private var forkId: String? = null
    private class AttachmentDraft(
        var images: List<PendingAgentImage> = emptyList(),
        var files: List<PendingAgentFile> = emptyList(),
        var uploading: Int = 0,
        var reservedBytes: Long = 0,
        var error: String? = null,
    )
    private val draftAttachments = mutableMapOf<String, AttachmentDraft>()
    private var attachments = AttachmentDraft()
    private val automaticSessions = mutableSetOf<String>()
    internal data class InlineShellSignal(
        val sessionId: String,
        val invocationId: String,
        val callId: String,
        val status: String,
        val stdoutBytes: Long,
        val stderrBytes: Long,
    )

    internal val asyncUpdates = MutableStateFlow(0L)
    internal val asyncOutput = MutableSharedFlow<AsyncTaskView?>(
        extraBufferCapacity = 16, onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    internal val inlineShellOutput = MutableSharedFlow<InlineShellSignal?>(
        extraBufferCapacity = 16, onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    internal suspend fun readTasks(target: TukaTarget, sid: String) =
        json.decodeFromString<com.arloor.tuka.core.agent.AsyncTaskPage>(agentRepository.asyncTasks(target, sid)).tasks
    internal suspend fun readTaskTail(
        target: TukaTarget,
        sid: String,
        id: String,
        stderr: Boolean,
        cursor: Long? = null,
        before: Long? = null,
        limit: Int? = null,
        alignLine: Boolean = false,
    ) =
        json.decodeFromString<com.arloor.tuka.core.agent.AsyncTaskTail>(
            agentRepository.asyncTasks(
                target = target,
                sid = sid,
                id = id,
                stderr = stderr,
                cursor = cursor,
                before = before,
                limit = limit,
                alignLine = alignLine,
            ),
        )
    internal suspend fun readInlineShellOutput(
        target: TukaTarget,
        sid: String,
        invocationId: String,
        callId: String,
        stderr: Boolean,
        cursor: Long? = null,
        limit: Int = 65_536,
        alignLine: Boolean = true,
    ) = agentRepository.inlineShellOutput(
        target = target,
        sid = sid,
        invocationId = invocationId,
        callId = callId,
        stderr = stderr,
        cursor = cursor,
        limit = limit,
        alignLine = alignLine,
    )
    internal suspend fun stopTask(target: TukaTarget, sid: String, id: String) {
        agentRepository.asyncTasks(target, sid, id, stop = true)
        asyncUpdates.update { it + 1 }
    }

    val uiState: StateFlow<AgentUiState> = _uiState.asStateFlow()

    private var sessionSearchJob: Job? = null
    private val sessionList = PageRead<SessionPageKey>()
    private val sessionMore = PageRead<SessionPageKey>()
    private val titleReads = SessionTitleReads()
    private val questions = PageRead<TukaTarget>()
    private val displayedRun = PageRead<ChatReadKey>()
    private val detailRead = PageRead<ChatReadKey>()
    private val sideList = PageRead<ChatReadKey>()
    private val modelSettings = PageRead<ChatReadKey>()
    private val modelCatalogRead = PageRead<ChatReadKey>()
    private val sessionChatModels = mutableMapOf<String, AgentChatModel>()
    private val sessionChatModelResets = mutableSetOf<String>()
    private data class RejectedDraft(
        val text: String,
        val mode: String?,
        val images: List<PendingAgentImage>,
        val files: List<PendingAgentFile>,
    )
    private val sessionRejectedDrafts = mutableMapOf<String, RejectedDraft>()
    private val projectList = PageRead<TukaTarget>()
    private var globalEventsJob: Job? = null
    private var targetConnectJob: Job? = null
    private var healthRecoveryJob: Job? = null
    private var onlineHeartbeatJob: Job? = null
    private val targetProbes = PageRead<List<TukaTarget>>()
    private var networkRecheckJob: Job? = null
    private var isForeground: Boolean = false
    private var targetConnectStartedAtMs: Long = 0L
    private var lastAppliedHealthKey: String? = null
    private var lastAppliedHealthState: TukaConnectionState? = null
    private var lastAppliedHealthCheckedAtMs: Long? = null
    private var questionRevision = 0L
    private var sessionListGeneration = 0L
    private var sessionListCursor: String? = null
    private var sessionsLoadedSignature: String? = null
    private var projectsLoadedSignature: String? = null
    private var localEventSeq = 0L
    private var localDraftSeq = 0L
    private var keepAliveHolders = 0
    private var keepAliveGeneration = 0L
    private var lastTargetSignature: String = ""

    private val conversationStore = AgentConversationStore()
    private val sessionStreams = mutableMapOf<String, SessionStream>()
    private val syncJobs = mutableMapOf<String, Job>()
    private val compactJobs = mutableMapOf<String, Job>()
    private var activeConversationKey = newDraftKey().also {
        conversationStore.put(it, ConversationView())
    }

    /** 未收到 Done 的 session；切换会话后仍保留，以便切回来时继续对账。 */
    private val interruptedSessionIds = mutableSetOf<String>()

    /** 正在加载会话详情期间收到的外部 run_started；详情加载完成后再挂载同步，避免覆盖事件列表。 */
    private var pendingExternalRunSessionId: String? = null

    init {
        viewModelScope.launch {
            agentRepository.targetHealth.collect { healthMap ->
                _uiState.update { it.copy(targetHealthById = healthMap) }
                val active = targetStore.currentTarget()
                val expectedSig = lastTargetSignature
                if (expectedSig.isEmpty()) return@collect
                val activeHealth = healthMap[active.id]
                    ?.takeIf { it.targetKey == tukaTargetHealthKey(active) }
                    ?: return@collect
                if (activeHealth.state == TukaConnectionState.CHECKING) return@collect
                val checkedAt = activeHealth.checkedAtMs
                if (checkedAt != null && checkedAt < targetConnectStartedAtMs) return@collect
                applyTargetHealth(
                    target = active,
                    expectedSig = expectedSig,
                    health = activeHealth,
                    reloadSessionsOnOnline = true,
                )
            }
        }
        viewModelScope.launch {
            agentRepository.settingsUpdates.collect { update ->
                val active = targetStore.currentTarget()
                if (update.targetId == active.id && update.baseUrl == active.baseUrl) {
                    applySyncedModelSettings(update.settings, forceFollowDefault = true)
                }
            }
        }
        viewModelScope.launch {
            networkChanges.collect {
                if (!isForeground) return@collect
                networkRecheckJob?.cancel()
                networkRecheckJob = viewModelScope.launch {
                    delay(NETWORK_CHANGE_DEBOUNCE_MS)
                    if (!isForeground) return@launch
                    onNetworkChanged()
                }
            }
        }
        viewModelScope.launch {
            targetStore.state.collect { targetState ->
                val active = targetState.activeTarget
                _uiState.update {
                    it.copy(
                        activeTarget = active,
                        targets = targetState.targets,
                    )
                }
                val signature = targetSignature(active)
                if (signature != lastTargetSignature) {
                    lastTargetSignature = signature
                    connectToTarget(active, signature)
                }
            }
        }
    }

    private fun targetSignature(target: TukaTarget): String =
        "${target.id}|${target.baseUrl}|${target.token}"

    fun retryConnection() {
        val target = targetStore.currentTarget()
        val signature = targetSignature(target)
        lastTargetSignature = signature
        connectToTarget(target, signature)
    }

    fun probeAllTargets() {
        val list = targetStore.state.value.targets
        if (list.isEmpty()) return
        targetProbes.launch(viewModelScope, list) {
            agentRepository.probeAllTargets(list)
        }
    }

    fun cancelProbeAllTargets() {
        targetProbes.cancel()
    }

    private fun onNetworkChanged() {
        val state = _uiState.value
        val target = targetStore.currentTarget()
        val expectedSig = lastTargetSignature
        if (expectedSig.isEmpty() || !target.isConfigured) return
        when (state.connectionState) {
            TukaConnectionState.OFFLINE, TukaConnectionState.ONLINE -> {
                verifyTargetHealth(
                    target = target,
                    expectedSig = expectedSig,
                    quiet = true,
                    reloadSessionsOnOnline = state.connectionState == TukaConnectionState.OFFLINE,
                )
            }
            TukaConnectionState.AUTH_ERROR, TukaConnectionState.CHECKING -> Unit
        }
    }

    fun onAppResumed() {
        val state = _uiState.value
        val target = targetStore.currentTarget()
        val expectedSig = lastTargetSignature
        if (expectedSig.isEmpty() || !target.isConfigured) return
        when (state.connectionState) {
            TukaConnectionState.OFFLINE -> {
                verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = true)
            }
            TukaConnectionState.ONLINE -> {
                val lastCheckedAt = agentRepository.getTargetHealth(target)?.checkedAtMs
                if (
                    targetConnectJob?.isActive != true &&
                    shouldRefreshOnlineHealth(
                        lastCheckedAtMs = lastCheckedAt,
                        minAgeMs = FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
                    )
                ) {
                    verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = false)
                }
                if (
                    sessionsLoadedSignature != expectedSig &&
                    !sessionList.isActive
                ) {
                    loadSessions()
                }
                if (globalEventsJob?.isActive != true) {
                    startGlobalEventsSync(target, expectedSig)
                }
                if (isForeground) {
                    startOnlineHeartbeatIfNeeded(target, expectedSig)
                }
            }
            TukaConnectionState.AUTH_ERROR, TukaConnectionState.CHECKING -> Unit
        }
    }

    fun selectTarget(targetId: String) {
        if (targetId == targetStore.currentTarget().id) {
            val currentConn = _uiState.value.connectionState
            if (currentConn == TukaConnectionState.OFFLINE || currentConn == TukaConnectionState.AUTH_ERROR) {
                retryConnection()
            }
            return
        }
        targetStore.selectTarget(targetId)
    }

    fun upsertTarget(
        id: String?,
        name: String,
        baseUrl: String,
        token: String,
    ): Result<TukaTarget> = runCatching {
        targetStore.upsertTarget(
            name = name,
            baseUrl = baseUrl,
            token = token,
            id = id,
            makeActive = true,
        )
    }

    fun deleteTarget(targetId: String) {
        targetStore.deleteTarget(targetId)
    }

    suspend fun testTarget(baseUrl: String, token: String): Result<TukaCapabilitiesResponse> =
        runCatching { agentRepository.testTarget(baseUrl, token) }

    private fun cancelPageReads() {
        sessionSearchJob?.cancel()
        sessionSearchJob = null
        sessionList.cancel()
        sessionMore.cancel()
        displayedRun.cancel()
        detailRead.cancel()
        sideList.cancel()
        questions.cancel()
        modelSettings.cancel()
        modelCatalogRead.cancel()
        projectList.cancel()
    }

    private fun resetForTargetSwitch() {
        composerMemory.clear()
        shared.clear(); submitting.clear(); editLeases.clear(); draftAttachments.clear(); forkId = null
        automaticSessions.clear()
        sessionStreams.values.toSet().forEach {
            it.suppressRecovery = true
            it.coalescer?.discard()
            it.job?.cancel()
        }
        sessionStreams.clear()
        syncJobs.values.toSet().forEach { it.cancel() }
        syncJobs.clear()
        compactJobs.values.forEach { it.cancel() }
        compactJobs.clear()
        cancelPageReads()
        sessionChatModels.clear()
        sessionChatModelResets.clear()
        sessionRejectedDrafts.clear()
        targetProbes.cancel()
        globalEventsJob?.cancel()
        globalEventsJob = null
        targetConnectJob?.cancel()
        targetConnectJob = null
        healthRecoveryJob?.cancel()
        healthRecoveryJob = null
        onlineHeartbeatJob?.cancel()
        onlineHeartbeatJob = null
        networkRecheckJob?.cancel()
        networkRecheckJob = null
        targetConnectStartedAtMs = System.currentTimeMillis()
        lastAppliedHealthKey = null
        lastAppliedHealthState = null
        lastAppliedHealthCheckedAtMs = null
        interruptedSessionIds.clear()
        pendingExternalRunSessionId = null
        conversationStore.clear()
        attachments = AttachmentDraft()
        sessionListGeneration++
        sessionListCursor = null
        sessionsLoadedSignature = null
        projectsLoadedSignature = null
        if (keepAliveHolders > 0) {
            keepAliveHolders = 0
            keepAlive.release()
        }
        keepAliveGeneration++
        val key = newDraftKey()
        conversationStore.put(key, ConversationView())
        activeConversationKey = key
    }

    private fun connectToTarget(
        target: TukaTarget,
        expectedSig: String,
    ) {
        resetForTargetSwitch()
        val canConnect = target.isConfigured
        val initialConnectionState = if (canConnect) {
            TukaConnectionState.CHECKING
        } else {
            TukaConnectionState.OFFLINE
        }
        val initialMessage = if (!canConnect) {
            if (target.baseUrl.isBlank()) "尚未配置 Tuka 目标，请添加连接目标" else "尚未配置有效的 Tuka 地址或 Token"
        } else {
            null
        }
        val cachedProjectId = appPreferences.selectedProjectId(target.id)
        val cachedProjectName = if (cachedProjectId.isNotBlank()) {
            appPreferences.selectedProjectName(target.id)
        } else {
            ""
        }
        _uiState.update {
            it.copy(
                activeTarget = target,
                connectionState = initialConnectionState,
                connectionMessage = initialMessage,
                connectionReconnecting = false,
                capabilities = null, runSnapshot = null, sideParent = null, sideChatTitle = null, sideChatForkTurnCount = 0, sides = emptyList(), sidesLoading = false,
                uncreatedSessions = emptyList(), conflictingEdit = null,
                isSubmitting = false, steering = false, pendingEditId = null, editingQueuedItemId = null, dismissedRunErrorId = null,
                projects = emptyList(),
                selectedProjectId = cachedProjectId,
                selectedProjectName = cachedProjectName,
                sessions = emptyList(),
                mainSession = null,
                sessionsLoading = canConnect,
                sessionsLoadingMore = false,
                sessionsHasMore = false,
                sidebarError = null,
                activeSessionId = null,
                compacting = false,
                canCompact = null,
                pendingComposerPrompt = null,
                events = emptyList(),
                imageDimensions = emptyMap(),
                conversationLoading = false,
                running = false,
                earlyToolResults = emptyList(),
                pendingQuestion = null,
                answeringQuestion = false,
                questionError = null,
                queuedMessages = emptyList(),
                backgroundSyncing = false,
                streamError = null,
                runningSessionIds = emptySet(),
                waitingSessionIds = emptySet(),
                remoteRunningSessionIds = emptySet(),
                defaultModel = AGENT_MODEL_DEEPSEEK,
                selectedModel = AGENT_MODEL_DEEPSEEK,
                availableModels = listOf(AGENT_MODEL_DEEPSEEK),
                modelInfos = emptyList(),
                defaultChatModels = emptyMap(),
                sessionChatModel = null,
                chatModelResetPending = false,
                modelCatalog = null,
                modelCatalogLoading = false,
                modelCatalogError = null,
                modelSettingsLoading = false,
                modelSettingsInitialized = !canConnect,
                modelSettingsError = null,
                pendingImages = emptyList(),
                pendingFiles = emptyList(),
                imageUploadsInProgress = 0,
                imageUploadError = null,
                codingProgress = emptyMap(),
                subagentSteps = emptyMap(),
            )
        }
        if (!canConnect) return

        // 若刚刚在目标切换面板内确认过该节点在线，直接复用新鲜探活结果，避免切入后白等一轮 capabilities 往返。
        val recentOnline = agentRepository.getTargetHealth(target)?.takeIf { health ->
            health.state == TukaConnectionState.ONLINE &&
                !shouldRefreshOnlineHealth(
                    lastCheckedAtMs = health.checkedAtMs,
                    minAgeMs = FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
                )
        }
        if (recentOnline != null) {
            applyTargetHealth(
                target = target,
                expectedSig = expectedSig,
                health = recentOnline,
                reloadSessionsOnOnline = true,
            )
            return
        }

        verifyTargetHealth(target, expectedSig, quiet = false, reloadSessionsOnOnline = true)
    }

    private fun scheduleHealthRecovery(
        target: TukaTarget,
        expectedSig: String,
        consecutiveFailures: Int,
    ) {
        healthRecoveryJob?.cancel()
        val delayMs = computeHealthRetryDelayMs(consecutiveFailures)
        healthRecoveryJob = viewModelScope.launch {
            delay(delayMs)
            if (lastTargetSignature != expectedSig) return@launch
            verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = true)
        }
    }

    private fun startOnlineHeartbeatIfNeeded(
        target: TukaTarget,
        expectedSig: String,
    ) {
        if (!isForeground || !target.isConfigured) return
        if (_uiState.value.connectionState != TukaConnectionState.ONLINE) return
        if (onlineHeartbeatJob?.isActive == true) return
        onlineHeartbeatJob = viewModelScope.launch {
            while (
                isActive &&
                isForeground &&
                lastTargetSignature == expectedSig &&
                _uiState.value.connectionState == TukaConnectionState.ONLINE
            ) {
                val lastCheckedAt = agentRepository.getTargetHealth(target)?.checkedAtMs
                val waitMs = nextOnlineHealthCheckDelayMs(
                    lastCheckedAtMs = lastCheckedAt,
                    intervalMs = ONLINE_HEALTH_CHECK_INTERVAL_MS,
                )
                delay(waitMs)
                if (
                    !isActive ||
                    !isForeground ||
                    lastTargetSignature != expectedSig ||
                    _uiState.value.connectionState != TukaConnectionState.ONLINE
                ) {
                    break
                }
                val refreshedCheckedAt = agentRepository.getTargetHealth(target)?.checkedAtMs
                if (
                    targetConnectJob?.isActive != true &&
                    shouldRefreshOnlineHealth(
                        lastCheckedAtMs = refreshedCheckedAt,
                        minAgeMs = ONLINE_HEALTH_CHECK_INTERVAL_MS,
                    )
                ) {
                    verifyTargetHealth(
                        target = target,
                        expectedSig = expectedSig,
                        quiet = true,
                        reloadSessionsOnOnline = false,
                    )
                }
            }
        }
    }

    private fun triggerQuietHealthRecheckIfIdle(
        target: TukaTarget,
        expectedSig: String,
        reloadSessionsOnOnline: Boolean = false,
    ) {
        if (lastTargetSignature != expectedSig || !target.isConfigured) return
        if (targetConnectJob?.isActive == true) return
        verifyTargetHealth(
            target = target,
            expectedSig = expectedSig,
            quiet = true,
            reloadSessionsOnOnline = reloadSessionsOnOnline,
        )
    }

    private fun applyTargetHealth(
        target: TukaTarget,
        expectedSig: String,
        health: TukaTargetHealth,
        reloadSessionsOnOnline: Boolean,
    ) {
        if (lastTargetSignature != expectedSig) return
        if (health.targetKey != tukaTargetHealthKey(target)) return
        val previous = _uiState.value.capabilities
        val changedBoot = previous?.changedBoot(health.capabilities) == true
        val isDuplicate =
            !changedBoot && health.targetKey == lastAppliedHealthKey &&
                health.state == lastAppliedHealthState &&
                health.checkedAtMs != null &&
                health.checkedAtMs == lastAppliedHealthCheckedAtMs
        if (isDuplicate) return
        lastAppliedHealthKey = health.targetKey
        lastAppliedHealthState = health.state
        lastAppliedHealthCheckedAtMs = health.checkedAtMs

        when (health.state) {
            TukaConnectionState.ONLINE -> {
                healthRecoveryJob?.cancel()
                healthRecoveryJob = null
                if (changedBoot) {
                    cancelPageReads()
                    sessionListGeneration++
                    sessionListCursor = null
                    sessionsLoadedSignature = null
                    syncJobs.values.toList().forEach { it.cancel() }
                    syncJobs.clear()
                    if (previous?.instanceId != health.capabilities?.instanceId) composerMemory.clear()
                    shared.clear()
                    editLeases.clear()
                    compactJobs.values.toList().forEach { it.cancel() }
                    compactJobs.clear()
                    interruptedSessionIds.clear()
                    conversationStore.resetRuns()
                    updateConversation(activeConversationKey) { it }
                    _uiState.update {
                        it.copy(
                            sessionsHasMore = false, sidesLoading = false,
                            modelCatalog = null, modelCatalogLoading = false,
                            runSnapshot = null, uncreatedSessions = emptyList(), conversationLoading = false,
                            pendingEditId = null, editingQueuedItemId = null, runningSessionIds = emptySet(),
                            remoteRunningSessionIds = emptySet(), waitingSessionIds = emptySet(),
                        )
                    }
                }
                val wasOffline = changedBoot || _uiState.value.connectionState != TukaConnectionState.ONLINE
                _uiState.update {
                    it.copy(
                        connectionState = TukaConnectionState.ONLINE,
                        connectionMessage = null,
                        connectionReconnecting = false,
                        capabilities = health.capabilities ?: it.capabilities,
                    )
                }
                if (!_uiState.value.modelSettingsInitialized || wasOffline) {
                    loadModelSettings(target)
                }
                if (projectsLoadedSignature != expectedSig || wasOffline) {
                    loadProjects(target)
                }
                if (
                    sessionsLoadedSignature != expectedSig ||
                    (reloadSessionsOnOnline && wasOffline)
                ) {
                    loadSessions()
                }
                if (wasOffline) {
                    val sid = _uiState.value.activeSessionId
                    if (changedBoot && sid != null) {
                        // Restore durable history before attaching a stream from the new boot.
                        detailRead.launch(viewModelScope, _uiState.value.chatReadKey(target), ReadIntent.RELOAD) {
                            val result = runCatching { readDetail(sid, target) }
                            if (!isActive || expectedSig != lastTargetSignature || _uiState.value.activeSessionId != sid) return@launch
                            val detail = result.getOrNull()
                            when {
                                (result.exceptionOrNull() as? ApiException)?.statusCode == 404 -> startNewConversation()
                                detail != null && syncJobs[sessionKey(sid)]?.isActive != true -> applySessionDetail(sid, detail)
                                else -> refreshDisplayedRun(ReadIntent.RELOAD)
                            }
                        }
                    } else refreshDisplayedRun(ReadIntent.RELOAD)
                    reconcileOperations()
                    refreshPendingQuestions()
                }
                if (globalEventsJob?.isActive != true) {
                    startGlobalEventsSync(target, expectedSig)
                }
                if (isForeground) {
                    startOnlineHeartbeatIfNeeded(target, expectedSig)
                }
            }
            TukaConnectionState.AUTH_ERROR -> {
                healthRecoveryJob?.cancel()
                healthRecoveryJob = null
                onlineHeartbeatJob?.cancel()
                onlineHeartbeatJob = null
                sessionSearchJob?.cancel()
                sessionList.cancel()
                sessionMore.cancel()
                modelSettings.cancel()
                projectList.cancel()
                questions.cancel()
                globalEventsJob?.cancel()
                _uiState.update {
                    it.copy(
                        connectionState = TukaConnectionState.AUTH_ERROR,
                        connectionMessage = health.message ?: "目标 Tuka 鉴权失败，请检查 Token",
                        connectionReconnecting = false,
                        sessionsLoading = false,
                        sessionsLoadingMore = false,
                        sidebarError = null,
                        modelSettingsLoading = false,
                        modelSettingsInitialized = true,
                    )
                }
            }
            TukaConnectionState.OFFLINE, TukaConnectionState.CHECKING -> {
                onlineHeartbeatJob?.cancel()
                onlineHeartbeatJob = null
                sessionSearchJob?.cancel()
                sessionList.cancel()
                sessionMore.cancel()
                modelSettings.cancel()
                projectList.cancel()
                questions.cancel()
                globalEventsJob?.cancel()
                _uiState.update {
                    it.copy(
                        connectionState = TukaConnectionState.OFFLINE,
                        connectionMessage = health.message ?: "无法连接到 Tuka",
                        connectionReconnecting = false,
                        sessionsLoading = false,
                        sessionsLoadingMore = false,
                        sidebarError = null,
                        modelSettingsLoading = false,
                        modelSettingsInitialized = true,
                    )
                }
                scheduleHealthRecovery(target, expectedSig, health.consecutiveFailures)
            }
        }
    }

    private fun verifyTargetHealth(
        target: TukaTarget,
        expectedSig: String,
        quiet: Boolean,
        reloadSessionsOnOnline: Boolean,
    ) {
        healthRecoveryJob?.cancel()
        healthRecoveryJob = null
        targetConnectJob?.cancel()
        if (quiet && _uiState.value.connectionState == TukaConnectionState.OFFLINE) {
            _uiState.update { it.copy(connectionReconnecting = true) }
        }
        targetConnectJob = viewModelScope.launch {
            val health = try {
                agentRepository.probeTargetHealth(target, markChecking = !quiet)
            } catch (cancel: CancellationException) {
                throw cancel
            }
            applyTargetHealth(
                target = target,
                expectedSig = expectedSig,
                health = health,
                reloadSessionsOnOnline = reloadSessionsOnOnline,
            )
        }
    }

    private data class CodingDelta(val parentId: String, val childId: String, val event: AgentEvent)
    private val codingDeltas = MutableSharedFlow<CodingDelta?>()

    // Subscribe before loading history so deltas arriving during the GET are replayed in order.
    internal fun codingSession(target: TukaTarget, parentId: String, childId: String) =
        channelFlow<Result<CodingSessionSnapshot>> {
            val pending = Channel<AgentEvent?>(Channel.BUFFERED)
            launch(start = CoroutineStart.UNDISPATCHED) {
                codingDeltas.collect { delta ->
                    if (delta == null || (delta.parentId == parentId && delta.childId == childId)) {
                        pending.send(delta?.event)
                    }
                }
            }
            var snapshot = CodingSessionSnapshot()
            var delta: AgentEvent? = null
            while (isActive) {
                try {
                    if (delta == null) {
                        val detail = agentRepository.getSubagentSession(target, parentId, childId)
                        var events = detail.events
                        // A null item is a reconnect, not an empty channel. Coalesce
                        // the burst into one fresh GET after applying buffered deltas.
                        var reconnectRequested = false
                        while (true) {
                            val received = pending.tryReceive()
                            if (!received.isSuccess) break
                            val buffered = received.getOrNull()
                            if (buffered == null) reconnectRequested = true
                            else events = mergeIncomingEvent(events, buffered)
                        }
                        snapshot = CodingSessionSnapshot(
                            events = events,
                            model = detail.session?.model?.takeIf { it.isNotBlank() && it != "selected" }.orEmpty(),
                            changedFiles = detail.subagent?.changedFiles.orEmpty(),
                            usage = detail.usage,
                            status = detail.subagent?.status.orEmpty(),
                            taskId = detail.subagent?.taskId,
                            running = detail.running,
                        )
                        send(Result.success(snapshot))
                        if (reconnectRequested) continue
                    } else {
                        var events = mergeIncomingEvent(snapshot.events, delta)
                        var shouldCoalesce = delta.partial && !delta.reset
                        var reconnectRequested = false
                        if (shouldCoalesce) {
                            val deadline = System.currentTimeMillis() + 64L
                            while (shouldCoalesce) {
                                val remaining = deadline - System.currentTimeMillis()
                                if (remaining <= 0L) break
                                val received = withTimeoutOrNull(remaining) { pending.receiveCatching() } ?: break
                                if (!received.isSuccess) break
                                val nextEvent = received.getOrNull()
                                if (nextEvent == null) {
                                    reconnectRequested = true
                                    break
                                }
                                events = mergeIncomingEvent(events, nextEvent)
                                if (!nextEvent.partial || nextEvent.reset) {
                                    shouldCoalesce = false
                                }
                            }
                        } else {
                            // Still drain already-queued immediate deltas to avoid redundant snapshots.
                            while (true) {
                                val received = pending.tryReceive()
                                if (!received.isSuccess) break
                                val queued = received.getOrNull()
                                if (queued == null) {
                                    reconnectRequested = true
                                    break
                                }
                                events = mergeIncomingEvent(events, queued)
                            }
                        }
                        snapshot = snapshot.copy(events = events)
                        send(Result.success(snapshot))
                        if (reconnectRequested) {
                            delta = null
                            continue
                        }
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    send(Result.failure(e))
                }
                delta = pending.receive()
            }
        }

    private fun receiveSubagentUpdate(payload: JsonObject) {
        val sid = payload["sessionId"]?.jsonPrimitive?.contentOrNull ?: return
        val update = SubagentTaskUpdate(
            invocationId = payload["invocationId"]?.jsonPrimitive?.contentOrNull,
            callId = payload["callId"]?.jsonPrimitive?.contentOrNull.orEmpty(),
            taskId = payload["taskId"]?.jsonPrimitive?.contentOrNull,
            status = payload["status"]?.jsonPrimitive?.contentOrNull ?: return,
            completed = payload["completed"]?.jsonPrimitive?.booleanOrNull == true,
            result = (payload["result"] as? JsonObject)?.let { result ->
                payload["subagentSessionId"]?.let { JsonObject(result + ("subagent_session_id" to it)) } ?: result
            } ?: payload["result"],
            revision = payload["revision"]?.jsonPrimitive?.longOrNull ?: 0,
        )
        if (sid.isBlank() || (update.callId.isBlank() && update.taskId.isNullOrBlank())) return
        updateConversation(sessionKey(sid)) { view ->
            view.copy(
                subagentTaskUpdates = recordSubagentTaskUpdate(view.subagentTaskUpdates, update),
                events = applySubagentTaskUpdateToEvents(
                    view.events, update.invocationId, update.callId, update.taskId,
                    update.status, update.completed, update.result, update.revision,
                ),
            )
        }
    }

    private var subagentSyncJob: Job? = null

    // Reconcile only active receipts, even when run_sse is still streaming.
    private fun startSubagentSync() {
        subagentSyncJob?.cancel()
        if (!isForeground) return
        subagentSyncJob = viewModelScope.launch {
            while (isActive && isForeground) {
                val state = _uiState.value
                val sid = state.activeSessionId
                val signature = lastTargetSignature
                if (sid != null && state.connectionState == TukaConnectionState.ONLINE && rollbackSessionId != sid) {
                    val ids = activeBackgroundSubagentIds(state.events, state.subagentTaskUpdates)
                    for (batch in ids.chunked(32)) {
                        try {
                            val raw = agentRepository.asyncTasks(state.activeTarget, sid, subagentIds = batch)
                            if (!isActive || signature != lastTargetSignature ||
                                sid != _uiState.value.activeSessionId || rollbackSessionId == sid) break
                            val updates = (json.parseToJsonElement(raw) as? JsonObject)?.get("updates") as? JsonArray ?: break
                            for (item in updates) {
                                val obj = item as? JsonObject ?: continue
                                if (obj["sessionId"]?.jsonPrimitive?.contentOrNull == sid &&
                                    obj["taskId"]?.jsonPrimitive?.contentOrNull in batch) receiveSubagentUpdate(obj)
                            }
                        } catch (e: CancellationException) {
                            throw e
                        } catch (_: Exception) {
                            // Retry on the next foreground tick.
                            break
                        }
                    }
                }
                delay(15_000)
            }
        }
    }

    private fun startGlobalEventsSync(target: TukaTarget, expectedSig: String) {
        globalEventsJob?.cancel()
        globalEventsJob = viewModelScope.launch {
            var consecutiveErrors = 0
            var backoffMs = 2_000L
            var reconnecting = sessionsLoadedSignature == expectedSig
            while (isActive && lastTargetSignature == expectedSig) {
                var failed = false
                agentRepository.subscribeGlobalEvents(target)
                    .catch { err ->
                        if (err is CancellationException) throw err
                        failed = true
                        consecutiveErrors++
                        val code = (err as? ApiException)?.statusCode
                        if (code == 401 || code == 403 || isConnectivityApiError(err) || consecutiveErrors >= 2) {
                            triggerQuietHealthRecheckIfIdle(
                                target = target,
                                expectedSig = expectedSig,
                                reloadSessionsOnOnline = false,
                            )
                        }
                    }
                    .collect { evt ->
                        if (lastTargetSignature != expectedSig) return@collect
                        if (evt.type == "stream_connected") {
                            asyncUpdates.update { it + 1 }
                            asyncOutput.tryEmit(null)
                            inlineShellOutput.tryEmit(null)
                            if (reconnecting) {
                                verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = true)
                                loadSessions(quiet = true, intent = ReadIntent.CHANGED)
                                // The first drawer page cannot repair a missed notification
                                // for a filtered-out conversation or an open side chat.
                                val ui = _uiState.value
                                ui.activeSessionId?.let { id ->
                                    if (ui.sideParent != null || ui.sessions.none { it.id == id }) {
                                        refreshIdleUpdatedSession(id)
                                    }
                                }
                                refreshDisplayedRun(ReadIntent.CHANGED)
                                reconcileOperations()
                            }
                            codingDeltas.emit(null)
                            startSubagentSync()
                            refreshPendingQuestions(if (reconnecting) ReadIntent.CHANGED else ReadIntent.READ)
                            return@collect
                        }
                        consecutiveErrors = 0
                        backoffMs = 2_000L
                        val payloadObj = evt.payload as? JsonObject
                        when (evt.type) {
                            "session_run_changed" -> payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.let { sid ->
                                if (_uiState.value.activeSessionId == sid) refreshDisplayedRun(ReadIntent.CHANGED)
                                val parent = payloadObj["parentSessionId"]?.jsonPrimitive?.contentOrNull
                                if (parent != null && parent == _uiState.value.activeSessionId) loadSideChats(parent)
                            }
                            "user_question_requested" -> {
                                val questionElem = payloadObj?.get("question") ?: return@collect
                                val question = runCatching {
                                    json.decodeFromJsonElement<AgentPendingQuestion>(questionElem)
                                }.getOrNull() ?: return@collect
                                if (question.sessionId.isNotBlank()) {
                                    val key = sessionKey(question.sessionId)
                                    updateConversation(key) { it.copy(pendingQuestion = question) }
                                }
                            }
                            "session_deleted" -> {
                                val deletedId = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull.orEmpty()
                                val deletedParent = payloadObj?.get("parentSessionId")?.jsonPrimitive?.contentOrNull.orEmpty()
                                if (deletedId.isNotBlank()) {
                                    questionRevision++
                                    stopSessionSync(sessionKey(deletedId))
                                    updateConversation(sessionKey(deletedId)) { ConversationView() }
                                    _uiState.update { state -> state.withRemoteRun(deletedId, false).copy(
                                        sessions = state.sessions.filterNot { it.id == deletedId },
                                    ) }
                                    val current = _uiState.value
                                    when {
                                        current.sideParent == deletedId -> startNewConversation()
                                        current.activeSessionId == deletedId && current.sideParent != null -> sideAction("back", current.sideParent)
                                        current.activeSessionId == deletedId -> startNewConversation()
                                        current.activeSessionId == deletedParent -> loadSideChats(deletedParent)
                                    }
                                }
                            }
                            "user_question_resolved" -> {
                                questionRevision++
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull.orEmpty()
                                val reqId = payloadObj?.get("requestId")?.jsonPrimitive?.contentOrNull.orEmpty()
                                if (sid.isNotBlank()) {
                                    val key = sessionKey(sid)
                                    updateConversation(key) { view ->
                                        if (reqId.isNotBlank()) view.answerResult(reqId) else view
                                    }
                                }
                            }
                            "coding_agent_event" -> {
                                val parent = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull ?: return@collect
                                val child = payloadObj["subagentSessionId"]?.jsonPrimitive?.contentOrNull ?: return@collect
                                val raw = payloadObj["event"] ?: return@collect
                                val event = runCatching { json.decodeFromJsonElement<AgentEvent>(raw) }.getOrNull()
                                    ?: return@collect
                                codingDeltas.emit(CodingDelta(parent, child, event))
                            }
                            "coding_agent_usage", "coding_agent_compaction", "coding_agent_progress",
                            "browser_agent_usage", "browser_agent_compaction", "browser_agent_progress",
                            "computer_agent_usage", "computer_agent_compaction", "computer_agent_progress" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val invId = payloadObj?.get("invocationId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val callId = payloadObj?.get("callId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val step = payloadObj?.get("step")?.jsonPrimitive?.intOrNull ?: 0
                                val action = payloadObj?.get("action")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val shotPath = payloadObj?.get("screenshotPath")?.jsonPrimitive?.contentOrNull
                                    ?: payloadObj?.get("screenshot_path")?.jsonPrimitive?.contentOrNull
                                if (sid.isBlank() || invId.isBlank() || callId.isBlank()) return@collect
                                val child = payloadObj?.get("subagentSessionId")?.jsonPrimitive?.contentOrNull.orEmpty()
                                val incomingUsage = payloadObj?.get("usage") as? JsonObject
                                val incomingCompaction = payloadObj?.get("compaction") as? JsonObject
                                val incomingModel = payloadObj?.get("model")?.jsonPrimitive?.contentOrNull?.trim()
                                    ?.takeIf { it.isNotEmpty() && it != "selected" }
                                val shouldStoreProgress = (evt.type.startsWith("coding_agent_") && child.isNotBlank()) ||
                                    incomingUsage != null || incomingCompaction != null || incomingModel != null
                                if (shouldStoreProgress) {
                                    val key = SubagentProgressKey(sid, invId, callId)
                                    _uiState.update { state ->
                                        val previous = state.codingProgress[key]
                                        val progress = CodingProgress(
                                            subagentSessionId = child.ifBlank { previous?.subagentSessionId.orEmpty() },
                                            usage = incomingUsage ?: previous?.usage,
                                            compaction = incomingCompaction ?: previous?.compaction,
                                            action = action.ifBlank { previous?.action.orEmpty() },
                                            model = incomingModel ?: previous?.model.orEmpty(),
                                        )
                                        state.copy(codingProgress = state.codingProgress + (key to progress))
                                    }
                                }
                                if (step > 0 && action.isNotEmpty()) {
                                    val progressKey = SubagentProgressKey(sid, invId, callId)
                                    _uiState.update { current ->
                                        val updated = recordSubagentProgressStep(
                                            existing = current.subagentSteps[progressKey].orEmpty(),
                                            step = step,
                                            action = action,
                                            screenshotPath = shotPath,
                                        )
                                        current.copy(
                                            subagentSteps = current.subagentSteps + (progressKey to updated),
                                        )
                                    }
                                }
                            }
                            "session_navigation_updated" -> {
                                val parent = payloadObj?.get("parentSessionId")?.jsonPrimitive?.contentOrNull
                                if (parent == null) loadSessions(quiet = true, intent = ReadIntent.CHANGED) else loadSideChats(parent)
                            }
                            "session_title_updated" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val title = payloadObj?.get("title")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                if (sid.isNotEmpty() && title.isNotEmpty()) {
                                    titleReads.updated(sid, title)
                                    _uiState.update { it.withSessionTitle(sid, title) }
                                }
                                loadSessions(quiet = true, intent = ReadIntent.CHANGED)
                            }
                            "default_model_updated" -> {
                                val next = (
                                    payloadObj?.get("defaultModel")?.jsonPrimitive?.contentOrNull
                                        ?: payloadObj?.get("default_model")?.jsonPrimitive?.contentOrNull
                                ).orEmpty().trim().lowercase()
                                if (next.isNotEmpty()) {
                                    val state = _uiState.value
                                    val models = state.availableModels.ifEmpty { listOf(next) }
                                    if (next in models) {
                                        if (modelSettings.isActive) loadModelSettings(quiet = true, intent = ReadIntent.CHANGED)
                                        applySyncedModelSettings(
                                            settings = AgentSettings(
                                                defaultModel = next,
                                                models = models,
                                                modelInfos = state.modelInfos,
                                            ),
                                            forceFollowDefault = next != state.defaultModel,
                                        )
                                    }
                                }
                            }
                            "instance_settings_changed" -> {
                                modelCatalogRead.cancel()
                                _uiState.update { it.copy(modelCatalog = null, modelCatalogLoading = false) }
                                loadModelSettings(quiet = true, intent = ReadIntent.CHANGED)
                            }
                            "chat_model_updated" -> {
                                val provider = payloadObj?.get("provider")?.jsonPrimitive?.contentOrNull?.trim()?.lowercase().orEmpty()
                                val modelId = payloadObj?.get("model")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val level = payloadObj?.get("thinkingLevel")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val catalogProvider = payloadObj?.get("catalogProvider")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                if (provider.isNotEmpty() && modelId.isNotEmpty() && level.isNotEmpty()) {
                                    if (modelSettings.isActive || provider.startsWith("responses-")) {
                                        loadModelSettings(quiet = true, intent = ReadIntent.CHANGED)
                                    }
                                    _uiState.update { state ->
                                        val previous = state.defaultChatModels[provider]
                                        val updated = AgentChatModel(
                                            id = modelId,
                                            thinkingLevel = level,
                                            thinkingLevels = previous?.takeIf { it.id == modelId }?.thinkingLevels.orEmpty(),
                                            catalogProvider = catalogProvider.ifBlank { previous?.catalogProvider.orEmpty() },
                                        )
                                        state.copy(
                                            defaultChatModels = state.defaultChatModels + (provider to updated),
                                            modelCatalog = if (state.selectedModel == provider) null else state.modelCatalog,
                                        )
                                    }
                                }
                            }
                            "tool_completed" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                if (sid.isNotEmpty() && payloadObj != null) {
                                    val item = runCatching {
                                        json.decodeFromJsonElement<AgentEarlyToolResult>(payloadObj)
                                    }.getOrNull()
                                    if (item != null && item.callId.isNotBlank()) {
                                        val early = item.copy(
                                            callId = item.callId.trim(),
                                            invocationId = item.invocationId.trim(),
                                        )
                                        updateConversation(sessionKey(sid)) { view ->
                                            view.copy(
                                                earlyToolResults = upsertEarlyToolResult(
                                                    view.earlyToolResults,
                                                    early,
                                                ),
                                            )
                                        }
                                    }
                                }
                            }
                            "subagent_task_updated" -> payloadObj?.let { receiveSubagentUpdate(it) }
                            "async_task_updated", "async_task_output_available" -> {
                                val task = payloadObj?.get("task")?.let { value ->
                                    runCatching { json.decodeFromJsonElement<AsyncTaskView>(value) }.getOrNull()
                                } ?: return@collect
                                if (task.tool != "shell") return@collect
                                if (task.sessionId != _uiState.value.activeSessionId || target != _uiState.value.activeTarget) return@collect
                                asyncOutput.tryEmit(task)
                                if (evt.type == "async_task_updated") asyncUpdates.update { it + 1 }
                            }
                            "shell_task_output_available" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val invId = payloadObj?.get("invocationId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val callId = payloadObj?.get("callId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                if (sid.isEmpty() || invId.isEmpty() || callId.isEmpty()) return@collect
                                if (sid != _uiState.value.activeSessionId || target != _uiState.value.activeTarget) return@collect
                                val status = payloadObj?.get("status")?.jsonPrimitive?.contentOrNull?.trim().orEmpty().ifEmpty { "running" }
                                val stdoutBytes = payloadObj?.get("stdoutBytes")?.jsonPrimitive?.longOrNull ?: 0L
                                val stderrBytes = payloadObj?.get("stderrBytes")?.jsonPrimitive?.longOrNull ?: 0L
                                inlineShellOutput.tryEmit(
                                    InlineShellSignal(
                                        sessionId = sid,
                                        invocationId = invId,
                                        callId = callId,
                                        status = status,
                                        stdoutBytes = stdoutBytes,
                                        stderrBytes = stderrBytes,
                                    ),
                                )
                            }
                            "side_chat_created" -> {
                                val parentId = payloadObj?.get("parentSessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                if (parentId.isNotEmpty() && _uiState.value.activeSessionId == parentId && _uiState.value.sideParent == null) {
                                    loadSideChats(parentId)
                                }
                            }
                            "run_started", "run_finished" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val started = evt.type == "run_started"
                                _uiState.update { it.withRemoteRun(sid, started) }
                                if (_uiState.value.capabilities?.features?.sessionRunsV1 == true &&
                                    !payloadObj?.get("runId")?.jsonPrimitive?.contentOrNull.isNullOrEmpty()) {
                                    if (_uiState.value.activeSessionId == sid) refreshDisplayedRun(ReadIntent.CHANGED)
                                    _uiState.value.activeSessionId?.let { loadSideChats(it) }
                                    loadSessions(quiet = true, intent = ReadIntent.CHANGED)
                                    return@collect
                                }
                                if (started && payloadObj?.get("source")?.jsonPrimitive?.contentOrNull == "async_task") {
                                    automaticSessions.add(sid)
                                } else automaticSessions.remove(sid)
                                loadSessions(quiet = true, intent = ReadIntent.CHANGED)
                                if (started) {
                                    // The local POST owns recovery, even if the start event arrives first.
                                    if (!compactJobs.containsKey(sessionKey(sid))) followExternalRun(sid)
                                } else {
                                    val source = payloadObj?.get("source")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                    refreshSettledExternalRun(sid, source)
                                }
                            }
                            "session_updated" -> {
                                loadSessions(quiet = true, intent = ReadIntent.CHANGED)
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                refreshIdleUpdatedSession(sid)
                                val activeMain = _uiState.value.activeSessionId?.takeIf { _uiState.value.sideParent == null }
                                if (activeMain != null) loadSideChats(activeMain)
                            }
                        }
                    }
                if (!isActive || lastTargetSignature != expectedSig) break
                reconnecting = true
                delay(if (failed) backoffMs else 1_500L)
                if (failed) {
                    backoffMs = (backoffMs * 2).coerceAtMost(15_000L)
                }
            }
        }
    }

    private fun refreshPendingQuestions(intent: ReadIntent = ReadIntent.READ) {
        if (!hasTargetConfigured()) return
        val expectedSig = lastTargetSignature
        val target = _uiState.value.activeTarget
        questions.launch(viewModelScope, target, intent) {
            while (isActive && expectedSig == lastTargetSignature) {
                val revision = questionRevision
                val questions = runCatching { agentRepository.listPendingQuestions(target) }.getOrNull() ?: return@launch
                if (!isActive || expectedSig != lastTargetSignature) return@launch
                if (revision != questionRevision) continue
                val bySession = questions.associateBy { it.sessionId }
                // Reconcile inactive sessions too: another client may have answered while offline.
                for (sid in _uiState.value.waitingSessionIds + bySession.keys) {
                    val key = sessionKey(sid)
                    if (conversationStore.get(key).pendingQuestion != bySession[sid]) {
                        updateConversation(key) { it.copy(pendingQuestion = bySession[sid]) }
                    }
                }
                break
            }
        }
    }

    fun answerPendingQuestion(
        status: String,
        answers: List<AgentQuestionAnswer> = emptyList(),
        reason: String = "",
    ) {
        val ui = _uiState.value
        val question = ui.pendingQuestion ?: return
        if (ui.answeringQuestion || question.sessionId != ui.activeSessionId) return
        val key = sessionKey(question.sessionId)
        val expectedSig = lastTargetSignature
        updateConversation(key) { it.copy(answeringQuestion = true, questionError = null) }
        viewModelScope.launch {
            val failure = try {
                agentRepository.answerQuestion(
                    sessionId = question.sessionId,
                    requestId = question.requestId,
                    status = status,
                    answers = answers,
                    reason = reason,
                    target = ui.activeTarget,
                )
                null
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Exception) {
                error
            }
            if (lastTargetSignature != expectedSig) return@launch
            val code = (failure as? ApiException)?.statusCode
            val message = when {
                failure == null || code == 404 -> null
                code == 409 -> "提问状态已变化，请确认最新问题。"
                else -> failure.message ?: "提交回答失败，请重试。"
            }
            updateConversation(key) { it.answerResult(question.requestId, message) }
            // The winning answer may have come from another client while SSE was disconnected.
            if (code == 404 || code == 409) refreshPendingQuestions(ReadIntent.RELOAD)
        }
    }

    fun loadSessions() = loadSessions(quiet = false, intent = ReadIntent.READ)

    private suspend fun readDetail(id: String, target: TukaTarget = targetStore.currentTarget()) =
        titleReads.read { detail(agentRepository.getSession(id, target)) }

    private suspend fun readPage(key: SessionPageKey) = readSessionPage {
        titleReads.read {
            page(agentRepository.listSessions(key.query, key.cursor, key.limit, key.starredOnly, key.target))
        }
    }

    private fun loadSessions(quiet: Boolean, intent: ReadIntent) {
        if (!hasTargetConfigured()) return
        val state = _uiState.value
        val target = targetStore.currentTarget()
        val expectedSig = lastTargetSignature
        if (!quiet && !state.modelSettingsInitialized) loadModelSettings(target)
        val key = SessionPageKey(target, state.sessionQuery.trim(), state.starredOnly)
        if (!quiet) {
            _uiState.update { it.copy(sessionsLoading = true, sidebarError = null) }
        }
        sessionList.launch(viewModelScope, key, intent) {
            sessionMore.cancel()
            val generation = ++sessionListGeneration
            _uiState.update { it.copy(sessionsLoadingMore = false) }
            val result = readPage(key)
            if (!isActive || generation != sessionListGeneration || lastTargetSignature != expectedSig) return@launch
            result
                .onSuccess { response ->
                    sessionMore.cancel()
                    sessionListCursor = response.nextCursor
                    sessionsLoadedSignature = expectedSig
                    agentRepository.recordTargetOnline(target)
                    _uiState.update {
                        it.withSessionPage(response).copy(
                            connectionState = TukaConnectionState.ONLINE,
                            connectionMessage = null,
                            connectionReconnecting = false,
                        )
                    }
                }
                .onFailure { error ->
                    val statusCode = (error as? ApiException)?.statusCode
                    val isAuth = statusCode == 401 || statusCode == 403
                    if (isAuth) {
                        _uiState.update {
                            it.copy(
                                sessionsLoading = false,
                                sessionsLoadingMore = false,
                                sidebarError = null,
                            )
                        }
                        verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = false)
                        return@onFailure
                    }
                    if (_uiState.value.connectionState == TukaConnectionState.OFFLINE) {
                        _uiState.update {
                            it.copy(
                                sessionsLoading = false,
                                sessionsLoadingMore = false,
                                sidebarError = null,
                            )
                        }
                        return@onFailure
                    }
                    _uiState.update {
                        it.copy(
                            sessionsLoading = false,
                            sessionsLoadingMore = false,
                            sidebarError = error.message ?: "暂时无法加载会话。",
                        )
                    }
                    if (isConnectivityApiError(error)) {
                        verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = true)
                    }
                }
        }
    }

    private fun loadModelSettings(
        target: TukaTarget = targetStore.currentTarget(),
        quiet: Boolean = false,
        intent: ReadIntent = ReadIntent.READ,
    ) {
        if (!hasTargetConfigured()) return
        val expectedSig = lastTargetSignature
        if (!quiet) {
            _uiState.update { it.copy(modelSettingsLoading = true, modelSettingsError = null) }
        }
        val request = _uiState.value.chatReadKey(target)
        modelSettings.launch(viewModelScope, request, intent) {
            val result = try {
                Result.success(agentRepository.getSettings(target = target))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Result.failure(err)
            }
            if (!isActive || lastTargetSignature != expectedSig) {
                return@launch
            }
            result
                .onSuccess { settings ->
                    applySyncedModelSettings(
                        settings = settings,
                        forceFollowDefault = !_uiState.value.modelSettingsInitialized,
                    )
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(
                            modelSettingsLoading = false,
                            modelSettingsInitialized = true,
                            modelSettingsError = if (quiet && !it.modelSettingsLoading) it.modelSettingsError else (error.message ?: "无法加载模型设置。"),
                        )
                    }
                    val statusCode = (error as? ApiException)?.statusCode
                    if (statusCode == 401 || statusCode == 403 || isConnectivityApiError(error)) {
                        triggerQuietHealthRecheckIfIdle(
                            target = target,
                            expectedSig = expectedSig,
                            reloadSessionsOnOnline = false,
                        )
                    }
                }
        }
    }

    private fun applySyncedModelSettings(
        settings: AgentSettings,
        forceFollowDefault: Boolean,
    ) {
        val current = _uiState.value
        val resolvedModels = settings.models
        val resolvedInfos = settings.modelInfos.ifEmpty { current.modelInfos.filter { it.name in resolvedModels } }
        val resolvedDefault = settings.defaultModel
        val defaultChanged = resolvedDefault != current.defaultModel
        val shouldFollowDefault = current.modelEditable && (
            forceFollowDefault ||
                defaultChanged ||
                current.selectedModel.isBlank() ||
                current.selectedModel == current.defaultModel ||
                (resolvedModels.isNotEmpty() && current.selectedModel !in resolvedModels)
        )
        val nextSelected = when {
            !current.modelEditable && current.selectedModel.startsWith("responses-") -> current.selectedModel
            shouldFollowDefault -> resolvedDefault
            resolvedModels.isEmpty() || current.selectedModel in resolvedModels -> current.selectedModel
            else -> resolvedDefault
        }
        if (current.modelEditable && nextSelected != current.selectedModel) {
            val supportsImages = resolvedInfos.firstOrNull { it.name == nextSelected }?.supportsImages
                ?: agentModelSupportsImages(nextSelected)
            val supportsFiles = resolvedInfos.firstOrNull { it.name == nextSelected }?.supportsFiles
                ?: agentModelSupportsFiles(nextSelected)
            if (!supportsImages) {
                discardPendingAttachments()
            } else if (!supportsFiles) {
                discardPendingFiles()
            }
        }
        val nextChatModels = resolvedInfos.mapNotNull { info ->
            info.chatModel?.let { info.name to it }
        }.toMap()
        val providerChangedOnDraft = current.modelEditable && nextSelected != current.selectedModel
        if (providerChangedOnDraft) {
            modelCatalogRead.cancel()
        }
        _uiState.update { state ->
            state.copy(
                defaultModel = resolvedDefault,
                selectedModel = nextSelected,
                availableModels = resolvedModels,
                modelInfos = resolvedInfos,
                defaultChatModels = nextChatModels,
                sessionChatModel = if (providerChangedOnDraft) null else state.sessionChatModel,
                chatModelResetPending = if (providerChangedOnDraft) false else state.chatModelResetPending,
                modelCatalog = if (providerChangedOnDraft) null else state.modelCatalog,
                modelCatalogLoading = if (providerChangedOnDraft) false else state.modelCatalogLoading,
                modelCatalogError = if (providerChangedOnDraft) null else state.modelCatalogError,
                modelSettingsLoading = false,
                modelSettingsInitialized = true,
                modelSettingsError = null,
            )
        }
    }

    fun selectModel(model: String) {
        val current = _uiState.value
        if (current.activeSessionId != null || current.events.isNotEmpty() || current.running || model !in current.availableModels) {
            return
        }
        if (!current.supportsImages(model)) {
            discardPendingAttachments()
        } else if (!current.supportsFiles(model)) {
            discardPendingFiles()
        }
        modelCatalogRead.cancel()
        _uiState.update { state ->
            state.copy(
                selectedModel = model,
                sessionChatModel = null,
                chatModelResetPending = false,
                modelCatalog = null,
                modelCatalogLoading = false,
                modelCatalogError = null,
            )
        }
        loadModelCatalog()
    }

    fun loadModelCatalog() {
        val state = _uiState.value
        val provider = state.selectedModel
        if (provider.isBlank()) return
        val target = targetStore.currentTarget()
        val expectedSig = lastTargetSignature
        _uiState.update { current ->
            if (current.selectedModel != provider) current
            else current.copy(modelCatalogLoading = true, modelCatalogError = null)
        }
        modelCatalogRead.launch(viewModelScope, state.chatReadKey(target, provider)) {
            try {
                val catalog = agentRepository.getModelCatalog(provider, target)
                if (!isActive || lastTargetSignature != expectedSig || _uiState.value.conversationEpoch != state.conversationEpoch) return@launch
                _uiState.update { current ->
                    if (current.selectedModel != provider) return@update current
                    current.copy(
                        modelCatalog = catalog,
                        modelCatalogLoading = false,
                        modelCatalogError = null,
                    )
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                if (!isActive || lastTargetSignature != expectedSig || _uiState.value.conversationEpoch != state.conversationEpoch) return@launch
                _uiState.update { current ->
                    if (current.selectedModel != provider) return@update current
                    current.copy(
                        modelCatalog = null,
                        modelCatalogLoading = false,
                        modelCatalogError = error.message ?: "加载模型目录失败",
                    )
                }
            }
        }
    }

    fun selectChatModel(optionId: String) {
        val state = _uiState.value
        if (!state.chatModelSelectorEnabled) return
        if (optionId.isBlank()) {
            val sid = state.activeSessionId
            if (sid != null) {
                sessionChatModels.remove(sid)
                sessionChatModelResets.add(sid)
            }
            _uiState.update {
                it.copy(
                    sessionChatModel = null,
                    chatModelResetPending = it.activeSessionId != null,
                )
            }
            return
        }
        val base = state.effectiveChatModel
        val option = state.modelCatalog?.models?.firstOrNull { it.id == optionId }
        val level = option?.defaultThinking?.takeIf { it.isNotBlank() }
            ?: base?.thinkingLevel?.takeIf { it.isNotBlank() && !state.selectedModel.startsWith("responses-") }
            ?: if (state.selectedModel.startsWith("responses-")) "auto" else "high"
        val levels = option?.thinkingLevels ?: base?.thinkingLevels.orEmpty()
        val nextChoice = AgentChatModel(
            id = optionId,
            thinkingLevel = level,
            thinkingLevels = levels,
            catalogProvider = base?.catalogProvider.orEmpty(),
        )
        state.activeSessionId?.let { sid ->
            sessionChatModels[sid] = nextChoice
            sessionChatModelResets.remove(sid)
        }
        _uiState.update {
            it.copy(
                sessionChatModel = nextChoice,
                chatModelResetPending = false,
            )
        }
    }

    fun selectThinkingLevel(level: String) {
        val state = _uiState.value
        if (!state.chatModelSelectorEnabled || level.isBlank()) return
        val base = state.effectiveChatModel ?: return
        if (base.id.isBlank()) return
        val nextChoice = base.copy(thinkingLevel = level)
        state.activeSessionId?.let { sid ->
            sessionChatModels[sid] = nextChoice
            sessionChatModelResets.remove(sid)
        }
        _uiState.update {
            it.copy(
                sessionChatModel = nextChoice,
                chatModelResetPending = false,
            )
        }
    }

    fun selectProject(projectId: String) {
        val current = _uiState.value
        if (!current.projectEditable) return
        val next = projectId.trim()
        val nextName = current.projects.firstOrNull { it.id == next }?.name.orEmpty()
        appPreferences.setSelectedProjectId(current.activeTarget.id, next, nextName)
        _uiState.update { it.copy(selectedProjectId = next, selectedProjectName = nextName) }
    }

    private fun loadProjects(target: TukaTarget = targetStore.currentTarget()) {
        if (!hasTargetConfigured()) return
        val expectedSig = lastTargetSignature
        projectList.launch(viewModelScope, target) {
            val result = try {
                Result.success(agentRepository.listProjects(target = target))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Result.failure(err)
            }
            if (!isActive || lastTargetSignature != expectedSig) return@launch
            result
                .onSuccess { projects ->
                    projectsLoadedSignature = expectedSig
                    val stored = appPreferences.selectedProjectId(target.id)
                    val matched = projects.firstOrNull { it.id == stored }
                    val validStored = stored.isBlank() || matched != null
                    val nextSelected = if (validStored) stored else ""
                    val nextName = matched?.name.orEmpty()
                    if (!validStored) {
                        appPreferences.setSelectedProjectId(target.id, "", "")
                    } else if (nextSelected.isNotBlank() && nextName.isNotBlank()) {
                        appPreferences.setSelectedProjectId(target.id, nextSelected, nextName)
                    }
                    _uiState.update { state ->
                        state.copy(
                            projects = projects,
                            selectedProjectId = if (state.projectEditable) nextSelected else state.selectedProjectId,
                            selectedProjectName = if (state.projectEditable) nextName else state.selectedProjectName,
                        )
                    }
                }
        }
    }

    fun loadMoreSessions() {
        if (!hasTargetConfigured()) return
        val state = _uiState.value
        val cursor = sessionListCursor
        if (state.sessionsLoading || state.sessionsLoadingMore || !state.sessionsHasMore || cursor.isNullOrBlank()) {
            return
        }
        val generation = sessionListGeneration
        val expectedSig = lastTargetSignature
        val key = SessionPageKey(state.activeTarget, state.sessionQuery.trim(), state.starredOnly, cursor)
        _uiState.update { it.copy(sessionsLoadingMore = true) }
        sessionMore.launch(viewModelScope, key) {
            val result = readPage(key)
            if (!isActive || generation != sessionListGeneration || lastTargetSignature != expectedSig ||
                sessionListCursor != cursor
            ) return@launch
            result.onSuccess { response ->
                sessionListCursor = response.nextCursor
                _uiState.update { it.withSessionPage(response, append = true) }
            }.onFailure { error ->
                _uiState.update {
                    it.copy(
                        sessionsLoadingMore = false,
                        sidebarError = error.message ?: "暂时无法加载更多会话。",
                    )
                }
            }
        }
    }

    fun setSessionQuery(query: String) {
        if (query == _uiState.value.sessionQuery) return
        sessionSearchJob?.cancel()
        sessionMore.cancel()
        sessionList.cancel()
        sessionListGeneration++
        sessionListCursor = null
        val offline = _uiState.value.connectionState == TukaConnectionState.OFFLINE ||
            _uiState.value.connectionState == TukaConnectionState.AUTH_ERROR
        _uiState.update {
            it.copy(
                sessionQuery = query,
                sessions = emptyList(),
                sessionsLoading = !offline,
                sessionsLoadingMore = false,
                sessionsHasMore = false,
                sidebarError = null,
            )
        }
        if (offline) return
        sessionSearchJob = viewModelScope.launch {
            delay(SESSION_SEARCH_DEBOUNCE_MS)
            loadSessions()
        }
    }

    fun setStarredOnly(starredOnly: Boolean) {
        if (starredOnly == _uiState.value.starredOnly) return
        sessionSearchJob?.cancel()
        sessionMore.cancel()
        sessionList.cancel()
        sessionListGeneration++
        sessionListCursor = null
        val offline = _uiState.value.connectionState == TukaConnectionState.OFFLINE ||
            _uiState.value.connectionState == TukaConnectionState.AUTH_ERROR
        _uiState.update {
            it.copy(
                starredOnly = starredOnly,
                sessions = emptyList(),
                sessionsLoading = !offline,
                sessionsLoadingMore = false,
                sessionsHasMore = false,
                sidebarError = null,
            )
        }
        if (offline) return
        loadSessions()
    }

    private fun updateConversation(
        key: String,
        transform: (ConversationView) -> ConversationView,
    ): ConversationView {
        val previousQuestion = conversationStore.get(key).pendingQuestion
        val next = conversationStore.update(key, transform)
        if (next.pendingQuestion != previousQuestion) questionRevision++
        val sessionId = sessionIdFromKey(key)
        _uiState.update { current ->
            // 仅本端运行结束时清除对应快照；未打开会话收到提问或工具结果时不能误清。
            val state = if (!next.running && sessionId != null && sessionId in current.runningSessionIds) {
                current.withRemoteRun(sessionId, false)
            } else current
            val runningIds = when {
                sessionId == null -> state.runningSessionIds
                next.running -> state.runningSessionIds + sessionId
                else -> state.runningSessionIds - sessionId
            }
            val waitingIds = when {
                sessionId == null -> state.waitingSessionIds
                next.pendingQuestion != null && sessionId !in state.waitingSessionIds -> state.waitingSessionIds + sessionId
                next.pendingQuestion == null && sessionId in state.waitingSessionIds -> state.waitingSessionIds - sessionId
                else -> state.waitingSessionIds
            }
            if (activeConversationKey != key) {
                state.copy(runningSessionIds = runningIds, waitingSessionIds = waitingIds)
            } else {
                state.copy(
                    isSubmitting = key in submitting,
                    dismissedRunErrorId = next.dismissedRunErrorId,
                    events = next.events,
                    compacting = next.compacting,
                    canCompact = next.canCompact,
                    imageDimensions = next.imageDimensions,
                    earlyToolResults = next.earlyToolResults,
                    subagentTaskUpdates = next.subagentTaskUpdates,
                    running = next.running,
                    pendingQuestion = next.pendingQuestion,
                    answeringQuestion = next.answeringQuestion,
                    questionError = next.questionError,
                    queuedMessages = next.queuedMessages,
                    backgroundSyncing = next.backgroundSyncing,
                    streamError = next.streamError,
                    runningSessionIds = runningIds,
                    waitingSessionIds = waitingIds,
                )
            }
        }
        return next
    }

    private fun activateConversation(
        key: String,
        sessionId: String?,
        loading: Boolean,
        sideParent: String? = null,
    ) {
        sideList.cancel()
        displayedRun.cancel()
        detailRead.cancel()
        modelCatalogRead.cancel()
        activeConversationKey = key
        val view = conversationStore.ensure(key)
        _uiState.update {
            it.selectRunSession(sessionId, shared[sessionId], sideParent).copy(
                isSubmitting = key in submitting,
                dismissedRunErrorId = view.dismissedRunErrorId,
                conflictingEdit = null,
                compacting = view.compacting,
                canCompact = view.canCompact,
                pendingComposerPrompt = null,
                events = view.events,
                imageDimensions = view.imageDimensions,
                earlyToolResults = view.earlyToolResults,
                subagentTaskUpdates = view.subagentTaskUpdates,
                conversationLoading = loading,
                running = view.running,
                pendingQuestion = view.pendingQuestion,
                answeringQuestion = view.answeringQuestion,
                questionError = view.questionError,
                queuedMessages = view.queuedMessages,
                backgroundSyncing = view.backgroundSyncing,
                streamError = view.streamError,
            )
        }
    }

    private fun acquireStreamKeepAlive() {
        keepAliveHolders++
        if (keepAliveHolders == 1) keepAlive.acquire()
    }

    private fun releaseStreamKeepAlive() {
        if (keepAliveHolders == 0) return
        keepAliveHolders--
        if (keepAliveHolders == 0) keepAlive.release()
    }

    /** 回到新对话：只切换视图，其他会话的 SSE 继续在后台接收。 */
    fun startNewConversation() = startNewConversation(null)

    private fun startNewConversation(parentId: String?) {
        forkId = null
        switchAttachments(parentId?.let { "side-draft:$it" })
        val hadSearch = _uiState.value.sessionQuery.isNotEmpty()
        pendingExternalRunSessionId = null
        val key = newDraftKey()
        conversationStore.put(key, ConversationView())
        activateConversation(key, sessionId = null, loading = false, sideParent = parentId)
        if (hadSearch) {
            setSessionQuery("")
        } else {
            _uiState.update { it.copy(sessionQuery = "") }
        }

        _uiState.update {
            it.copy(
                selectedModel = it.defaultModel,
                sessionChatModel = null,
                chatModelResetPending = false,
                modelCatalog = null,
                modelCatalogError = null,
                modelCatalogLoading = false,
                conversationEpoch = it.conversationEpoch + 1,
            )
        }
    }

    /** 从其他页面带入提问草稿并切换到新对话，供用户确认或切换模型后发送。 */
    fun openNewConversationWithDraft(prompt: String) {
        val normalized = prompt.trim()
        if (normalized.isEmpty()) return
        startNewConversation()
        _uiState.update { it.copy(pendingComposerPrompt = ComposerDraft(normalized)) }
    }

    fun consumePendingComposerPrompt() {
        _uiState.update { it.copy(pendingComposerPrompt = null) }
    }

    /** 选中会话：已有实时流或 event 同步时直接切换缓存，不中断后台任务。 */
    fun selectSession(sessionId: String) = selectSession(sessionId, null)

    private fun selectSession(sessionId: String, sideParent: String?, adoptingDraft: Boolean = false) {
        val current = _uiState.value
        if (!adoptingDraft && sessionId == current.activeSessionId && sideParent == current.sideParent &&
            (detailRead.isActive || (!current.conversationLoading && conversationStore.get(activeConversationKey).detailLoadError == null))
        ) return
        if (!adoptingDraft) switchAttachments(sessionId)
        else conversationStore.move(activeConversationKey, sessionKey(sessionId))
        pendingExternalRunSessionId = null
        val key = sessionKey(sessionId)
        val hasLiveState = compactJobs.containsKey(key) || sessionStreams.containsKey(key) || syncJobs[key]?.isActive == true
        activateConversation(key, sessionId, loading = !hasLiveState, sideParent = sideParent)
        val rejectedDraft = sessionRejectedDrafts[sessionId]
        _uiState.update { current ->
            current.copy(
                conversationEpoch = current.conversationEpoch + 1,
                sessionChatModel = sessionChatModels[sessionId],
                chatModelResetPending = sessionId in sessionChatModelResets,
                modelCatalog = null,
                modelCatalogLoading = false,
                modelCatalogError = null,
                pendingComposerPrompt = if (rejectedDraft != null) {
                    ComposerDraft(rejectedDraft.text, rejectedDraft.mode)
                } else current.pendingComposerPrompt,
                pendingImages = if (rejectedDraft != null && current.pendingImages.isEmpty()) rejectedDraft.images else current.pendingImages,
                pendingFiles = if (rejectedDraft != null && current.pendingFiles.isEmpty()) rejectedDraft.files else current.pendingFiles,
            )
        }
        current.sessionSummary(sessionId)?.let { session ->
            val projectId = session.projectId.orEmpty()
            val projectName = current.projects.firstOrNull { it.id == projectId }?.name.orEmpty()
            appPreferences.setSelectedProjectId(current.activeTarget.id, projectId, projectName.takeIf { it.isNotBlank() })
            _uiState.update {
                it.copy(
                    selectedModel = session.model?.takeIf { model -> model.isNotBlank() } ?: it.selectedModel,
                    selectedProjectId = projectId,
                    selectedProjectName = projectName,
                )
            }
        }
        if (hasLiveState) {
            refreshRunState()
            return
        }
        val expectedSig = lastTargetSignature
        val request = _uiState.value.chatReadKey()
        detailRead.launch(viewModelScope, request) {
            runCatching { readDetail(sessionId, current.activeTarget) }
                .onSuccess { detail ->
                    if (!isActive || activeConversationKey != key || lastTargetSignature != expectedSig) return@onSuccess
                    applySessionDetail(sessionId, detail)
                    val deferredRun = pendingExternalRunSessionId == sessionId
                    if (deferredRun) {
                        pendingExternalRunSessionId = null
                    }
                    if ((detail.running || deferredRun) && current.capabilities?.features?.sessionRunsV1 != true) {
                        interruptedSessionIds += sessionId
                        startSessionSync(sessionId, pollImmediately = true)
                    } else {
                        interruptedSessionIds -= sessionId
                    }
                }
                .onFailure { error ->
                    if (lastTargetSignature != expectedSig || !isActive || activeConversationKey != key) return@onFailure
                    if ((error as? ApiException)?.statusCode == 404) {
                        startNewConversation()
                        loadSessions(quiet = true, intent = ReadIntent.RELOAD)
                    } else {
                        val message = error.message ?: "加载会话失败。"
                        updateConversation(key) { it.copy(streamError = message, detailLoadError = message) }
                        _uiState.update { it.copy(conversationLoading = false) }
                    }
                }
        }
    }

    fun addImage(name: String, mimeType: String, bytes: ByteArray) {
        val state = _uiState.value
        if (state.targetOfflineOrAuthError) {
            _uiState.update { it.copy(imageUploadError = "当前节点暂不可达，请重连或切换目标后再添加图片。") }
            return
        }
        val supportedMimeType = mimeType in setOf("image/jpeg", "image/png", "image/webp", "image/gif")
        val totalBytes = (state.pendingImages.sumOf { it.size } + state.pendingFiles.sumOf { it.size } +
            attachments.reservedBytes + bytes.size)
        if (!state.supportsImages(state.selectedModel) ||
            state.pendingImages.size + state.pendingFiles.size + state.imageUploadsInProgress >= 4 || !supportedMimeType ||
            bytes.isEmpty() || bytes.size > 10 * 1024 * 1024 || totalBytes > 20 * 1024 * 1024) {
            return
        }
        val order = ++localEventSeq
        val localId = "upload-$order"
        val draft = attachments
        draft.uploading++
        draft.reservedBytes += bytes.size
        _uiState.update { it.copy(imageUploadsInProgress = it.imageUploadsInProgress + 1, imageUploadError = null) }
        viewModelScope.launch {
            try {
                val uploaded = agentRepository.uploadMedia(name, mimeType, bytes)
                val pending = PendingAgentImage(
                    localId = localId,
                    name = uploaded.name,
                    mimeType = uploaded.mimeType,
                    url = uploaded.url,
                    size = uploaded.size,
                    order = order,
                    uri = uploaded.uri,
                )
                if (draft === attachments) {
                    _uiState.update { it.copy(pendingImages = (it.pendingImages + pending).sortedBy(PendingAgentImage::order)) }
                } else draft.images = (draft.images + pending).sortedBy(PendingAgentImage::order)
            } catch (error: Throwable) {
                if (error !is CancellationException) {
                    draft.error = error.message ?: "附件上传失败，请重试。"
                    if (draft === attachments) _uiState.update { it.copy(imageUploadError = draft.error) }
                }
            } finally {
                draft.reservedBytes -= bytes.size
                draft.uploading--
                if (draft === attachments) _uiState.update { it.copy(imageUploadsInProgress = draft.uploading) }
            }
        }
    }

    fun removeImage(localId: String) {
        _uiState.update { it.copy(pendingImages = it.pendingImages.filterNot { image -> image.localId == localId }, imageUploadError = null) }
    }

    fun addFile(name: String, bytes: ByteArray) {
        val state = _uiState.value
        if (state.targetOfflineOrAuthError) {
            _uiState.update { it.copy(imageUploadError = "当前节点暂不可达，请重连或切换目标后再添加附件。") }
            return
        }
        val mimeType = agentDocumentMimeType(name)
        val totalBytes = (state.pendingImages.sumOf { it.size } + state.pendingFiles.sumOf { it.size } +
            attachments.reservedBytes + bytes.size)
        if (!state.supportsFiles(state.selectedModel) || mimeType == null ||
            state.pendingImages.size + state.pendingFiles.size + state.imageUploadsInProgress >= 4 ||
            bytes.isEmpty() || bytes.size > 10 * 1024 * 1024 || totalBytes > 20 * 1024 * 1024) {
            val message = if (!state.supportsFiles(state.selectedModel)) {
                "当前模型仅支持上传图片。"
            } else {
                "文件格式不受支持，或附件数量/大小超过限制。"
            }
            _uiState.update { it.copy(imageUploadError = message) }
            return
        }
        val order = ++localEventSeq
        val localId = "upload-$order"
        val draft = attachments
        draft.uploading++
        draft.reservedBytes += bytes.size
        _uiState.update { it.copy(imageUploadsInProgress = it.imageUploadsInProgress + 1, imageUploadError = null) }
        viewModelScope.launch {
            try {
                val uploaded = agentRepository.uploadMedia(name, mimeType, bytes)
                val pending = PendingAgentFile(
                    localId = localId,
                    name = uploaded.name,
                    mimeType = uploaded.mimeType,
                    url = uploaded.url,
                    size = uploaded.size,
                    order = order,
                    uri = uploaded.uri,
                )
                if (draft === attachments) {
                    _uiState.update { it.copy(pendingFiles = (it.pendingFiles + pending).sortedBy(PendingAgentFile::order)) }
                } else draft.files = (draft.files + pending).sortedBy(PendingAgentFile::order)
            } catch (error: Throwable) {
                if (error !is CancellationException) {
                    draft.error = error.message ?: "附件上传失败，请重试。"
                    if (draft === attachments) _uiState.update { it.copy(imageUploadError = draft.error) }
                }
            } finally {
                draft.reservedBytes -= bytes.size
                draft.uploading--
                if (draft === attachments) _uiState.update { it.copy(imageUploadsInProgress = draft.uploading) }
            }
        }
    }

    fun removeFile(localId: String) {
        _uiState.update { it.copy(pendingFiles = it.pendingFiles.filterNot { file -> file.localId == localId }, imageUploadError = null) }
    }

    // Upload callbacks retain their draft even while another conversation is visible.
    private fun switchAttachments(destination: String?) {
        val ui = _uiState.value
        val source = ui.activeSessionId ?: ui.sideParent?.let { "side-draft:$it" }
        if (source != null && (ui.pendingImages.isNotEmpty() || ui.pendingFiles.isNotEmpty() || attachments.uploading > 0)) {
            attachments.images = ui.pendingImages
            attachments.files = ui.pendingFiles
            attachments.error = ui.imageUploadError
            draftAttachments[source] = attachments
        }
        attachments = draftAttachments.remove(destination) ?: AttachmentDraft()
        _uiState.update { it.copy(
            pendingImages = attachments.images, pendingFiles = attachments.files,
            imageUploadsInProgress = attachments.uploading, imageUploadError = attachments.error,
        ) }
    }

    private fun discardPendingAttachments() {
        attachments = AttachmentDraft()
        _uiState.update { it.copy(pendingImages = emptyList(), pendingFiles = emptyList(), imageUploadsInProgress = 0, imageUploadError = null) }
    }

    private fun discardPendingFiles() {
        attachments = AttachmentDraft()
        _uiState.update { it.copy(pendingFiles = emptyList(), imageUploadsInProgress = 0, imageUploadError = null) }
    }

    fun refreshRunState() = refreshDisplayedRun(ReadIntent.READ)

    // Only the active page's display refresh is shared. Command, lease and stream
    // reconciliation callers still await their own refreshRunState(sid) below.
    private fun refreshDisplayedRun(intent: ReadIntent) {
        val ui = _uiState.value
        val sid = ui.activeSessionId ?: return
        if (ui.capabilities?.features?.sessionRunsV1 != true) return
        if (ui.conversationLoading && intent == ReadIntent.CHANGED) {
            refreshIdleUpdatedSession(sid)
            return
        }
        displayedRun.launch(viewModelScope, ui.chatReadKey(), intent) {
            val old = shared[sid]
            val snap = runCatching { refreshRunState(sid) }.getOrNull() ?: return@launch
            val current = _uiState.value
            if (current.activeSessionId != sid || current.conversationLoading || rollbackSessionId == sid) return@launch
            if (snap.active != null) {
                startSessionSync(sid, pollImmediately = true)
            } else if ((old != null && (old.revision != snap.revision || old.historyEpoch != snap.historyEpoch)) ||
                (!current.isSubmitting && current.events.any { it.local })
            ) {
                refreshIdleUpdatedSession(sid)
            }
        }
    }

    // All snapshot reads, including edit leases and background streams, pass the same boot/CAS checks.
    private suspend fun refreshRunState(sid: String): RunSnapshot? {
        val target = _uiState.value.activeTarget
        val signature = lastTargetSignature
        val snap = agentRepository.runState(target, sid)
        currentCoroutineContext().ensureActive()
        val ui = _uiState.value
        val caps = ui.capabilities ?: return null
        if (signature != lastTargetSignature || sid != snap.sessionId || !caps.features.sessionRunsV1) return null
        val key = sessionKey(sid)
        if (!shared.apply(snap, caps.instanceId, caps.bootId)) {
            if (caps.bootId.isNotEmpty() && snap.bootId != caps.bootId) {
                triggerQuietHealthRecheckIfIdle(target, signature)
            }
            return null
        }
        if (ui.activeSessionId == sid) {
            ui.editingQueuedItemId?.let { id ->
                if (snap.queue.none { it.itemId == id && it.state == "editing" }) editLeases.remove(id)
            }
            _uiState.update { it.withRunSnapshot(snap) }
        }
        if (ui.activeSessionId == sid || key in syncJobs || key in compactJobs) {
            updateConversation(key) { view -> view.withRunSnapshot(snap, ui.selectedModel) }
        }
        return snap
    }

    private fun setConversationError(key: String, message: String) {
        updateConversation(key) { it.withActionError(message) }
    }

    private var recoveryGeneration = 0L

    fun reconcileOperations() {
        val ui = _uiState.value
        val caps = ui.capabilities ?: return
        if (!caps.features.sessionRunsV1) return
        val scope = ui.activeTarget.id + ":" + caps.instanceId
        val generation = ++recoveryGeneration
        viewModelScope.launch {
            val rows = runCatching { agentRepository.pendingSessions(ui.activeTarget) }.getOrNull() ?: return@launch
            if (generation == recoveryGeneration && rows.all { it.instanceId == caps.instanceId && it.bootId == caps.bootId }) {
                _uiState.update {
                    if (it.activeTarget == ui.activeTarget && it.capabilities == caps) it.copy(uncreatedSessions = rows) else it
                }
            }
        }
        viewModelScope.launch {
            for (id in appPreferences.pendingOperations(scope)) {
                val result = runCatching { agentRepository.lookupOperation(ui.activeTarget, id) }.getOrNull() ?: continue
                if (!result.sessionReady && result.state !in setOf("cancelled", "deleted", "rolled_back")) continue
                appPreferences.trackOperation(scope, id, false)
                if (_uiState.value.activeTarget == ui.activeTarget && result.sessionReady) loadSessions(quiet = true, intent = ReadIntent.RELOAD)
            }
        }
    }

    fun queueAction(action: String, id: String? = null, text: String? = null) {
        val ui = _uiState.value
        if (action == "begin_edit" && id != null) return beginEditQueuedItem(id)
        if (action == "dismiss_conflict") {
            _uiState.update { it.copy(conflictingEdit = null) }
            refreshDisplayedRun(ReadIntent.RELOAD)
            return
        }
        val legacy = ui.queuedMessages.firstOrNull { it.localId == id && !it.sharedItem }
        if (legacy != null && action in setOf("import", "remove")) {
            val key = activeConversationKey
            if (action == "remove") {
                updateConversation(key) { view -> view.copy(queuedMessages = view.queuedMessages.filterNot { it.localId == id }) }
                return
            }
            val op = legacy.importOperation ?: return
            val snap = ui.runSnapshot ?: return
            if (key in submitting || ui.capabilities?.features?.sessionRunsV1 != true) return
            submitting[key] = op
            _uiState.update { it.copy(isSubmitting = true) }
            val signature = lastTargetSignature
            viewModelScope.launch {
                try {
                    val scope = ui.activeTarget.id + ":" + ui.capabilities.instanceId
                    kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
                        targetStore.flushForSubmission()
                        appPreferences.trackOperation(scope, op, true)
                    }
                    if (signature != lastTargetSignature) return@launch
                    agentRepository.submitRun(ui.activeTarget, snap.sessionId, op, snap.historyEpoch,
                        legacy.text, legacy.mode, null, legacy.chatModel, legacy.resetChatModel, null,
                        legacy.images.map { AgentImageInput(it.name, it.mimeType, it.uri.ifBlank { it.url }) },
                        legacy.files.map { AgentFileInput(it.name, it.mimeType, it.uri.ifBlank { it.url }) },
                        issuedAt = legacy.importIssued)
                    appPreferences.trackOperation(scope, op, false)
                    if (signature != lastTargetSignature) return@launch
                    updateConversation(key) { view -> view.copy(queuedMessages = view.queuedMessages.filterNot { it.localId == id }) }
                    if (activeConversationKey == key) refreshDisplayedRun(ReadIntent.RELOAD)
                } catch (err: Exception) {
                    if (signature == lastTargetSignature) setConversationError(key, "导入未确认，原消息已保留：${err.message}")
                } finally {
                    if (submitting.remove(key, op) && activeConversationKey == key) _uiState.update { it.copy(isSubmitting = false) }
                }
            }
            return
        }
        val pending = ui.uncreatedSessions.firstOrNull { id != null && it.queue.firstOrNull()?.itemId == id }
        val snap = pending ?: ui.runSnapshot ?: return
        val signature = lastTargetSignature
        val key = activeConversationKey
        val editId = editLeases[id]
        if (action == "save_edit" || action == "abort_edit") {
            if (editId == null || snap.queue.none { it.itemId == id && it.state == "editing" }) return
            _uiState.update { it.copy(editingQueuedItemId = null) }
        }
        viewModelScope.launch {
            val result = runCatching { agentRepository.runAction(ui.activeTarget, snap, action, id, text, editId) }
            if (signature != lastTargetSignature || !isActive) return@launch
            if (pending != null) reconcileOperations()
            result.onSuccess {
                if (id != null && action in listOf("save_edit", "abort_edit", "remove")) editLeases.remove(id, editId)
                if (action == "retry_previous_model") {
                    sessionChatModels.remove(snap.sessionId)
                    sessionChatModelResets.remove(snap.sessionId)
                    if (_uiState.value.activeSessionId == snap.sessionId) {
                        _uiState.update { it.copy(sessionChatModel = null, chatModelResetPending = false) }
                    }
                }
            }.onFailure { err ->
                setConversationError(key, err.message ?: "队列操作失败")
                if (activeConversationKey == key && action == "save_edit") _uiState.update { it.copy(conflictingEdit = text) }
            }
            if (activeConversationKey == key) refreshDisplayedRun(ReadIntent.RELOAD)
        }
    }

    fun beginEditQueuedItem(itemId: String) {
        val ui = _uiState.value
        val snap = ui.runSnapshot ?: return
        val item = snap.queue.find { it.itemId == itemId } ?: return
        if (ui.pendingEditId != null || ui.editingQueuedItemId != null || "edit" !in snap.queueActions(item)) return
        val key = activeConversationKey
        val lease = UUID.randomUUID().toString()
        _uiState.update { it.copy(pendingEditId = itemId) }
        viewModelScope.launch {
            try {
                agentRepository.runAction(ui.activeTarget, snap, "begin_edit", itemId, null, lease)
                if (ui.activeTarget != _uiState.value.activeTarget) return@launch
                val updated = try {
                    refreshRunState(snap.sessionId) ?: shared[snap.sessionId]
                } catch (e: Exception) {
                    if (e is CancellationException) throw e
                    // The global change notification may already have delivered the lease.
                    shared[snap.sessionId]?.takeIf { it.hasEditLeaseFor(item) } ?: throw e
                }
                check(updated != null && updated.hasEditLeaseFor(item)) { "排队消息已变化，请重新选择" }
                if (key != activeConversationKey || _uiState.value.pendingEditId != itemId) {
                    agentRepository.runAction(ui.activeTarget, updated, "abort_edit", itemId, null, lease)
                    return@launch
                }
                editLeases[itemId] = lease
                _uiState.update { it.copy(editingQueuedItemId = itemId) }
            } catch (e: Exception) {
                if (e is CancellationException) throw e
                if (ui.activeTarget == _uiState.value.activeTarget) {
                    setConversationError(key, e.message ?: "无法编辑排队消息")
                    refreshDisplayedRun(ReadIntent.RELOAD)
                }
            } finally {
                if (key == activeConversationKey) _uiState.update { it.copy(pendingEditId = null) }
            }
        }
    }

    fun steerActiveRun(message: String, onSuccess: () -> Unit = {}) {
        val ui = _uiState.value
        val snap = ui.runSnapshot ?: return
        if (!ui.canSteer || !validSteerText(message, ui.hasSteerAttachments)) return
        val key = activeConversationKey
        val draft = attachments
        _uiState.update { it.copy(steering = true) }
        viewModelScope.launch {
            val result = runCatching {
                agentRepository.steer(
                    ui.activeTarget, snap, message.trim(),
                    ui.pendingImages.map { AgentImageInput(it.name, it.mimeType, it.uri.ifBlank { it.url }) },
                    ui.pendingFiles.map { AgentFileInput(it.name, it.mimeType, it.uri.ifBlank { it.url }) },
                )
            }
            if (ui.activeTarget != _uiState.value.activeTarget || !isActive) return@launch
            result.onFailure { setConversationError(key, it.message ?: "实时引导失败") }
            // A new upload or conversation switch may have happened in flight.
            if (result.isSuccess && draft !== attachments) {
                draft.images -= ui.pendingImages
                draft.files -= ui.pendingFiles
            }
            if (key == activeConversationKey) {
                _uiState.update { current ->
                    if (result.isSuccess) current.copy(
                        steering = false,
                        pendingImages = current.pendingImages - ui.pendingImages,
                        pendingFiles = current.pendingFiles - ui.pendingFiles,
                    ) else current.copy(steering = false)
                }
                if (result.isSuccess) onSuccess()
                refreshDisplayedRun(ReadIntent.RELOAD)
            }
        }
    }

    private fun loadSideChats(parentId: String, intent: ReadIntent = ReadIntent.CHANGED, visible: Boolean = false) {
        val ui = _uiState.value
        if (ui.capabilities?.features?.let { it.sessionRunsV1 && it.sideChatsV1 } != true) return
        if (ui.activeSessionId != parentId || ui.sideParent != null) return
        val target = ui.activeTarget
        val signature = lastTargetSignature
        val key = activeConversationKey
        if (visible) _uiState.update { it.copy(sidesLoading = true) }
        sideList.launch(viewModelScope, ui.chatReadKey(), intent) {
            val result = runCatching { titleReads.read { sides(agentRepository.sideChats(target, parentId)) } }
            val current = _uiState.value
            if (!isActive || signature != lastTargetSignature || current.activeSessionId != parentId ||
                current.sideParent != null || current.conversationEpoch != ui.conversationEpoch
            ) return@launch
            result.onSuccess { list ->
                _uiState.update { it.copy(sides = list, sidesLoading = false) }
            }.onFailure { error ->
                if (current.sidesLoading || visible) {
                    setConversationError(key, error.message ?: "侧聊操作失败")
                    _uiState.update { it.copy(sidesLoading = false) }
                }
            }
        }
    }

    fun sideAction(action: String, id: String, title: String = "") {
        val ui = _uiState.value
        val signature = lastTargetSignature
        if (action == "open" || action == "new" || action == "back") {
            if (action == "new") {
                if (!ui.canCreateSideChat || ui.activeSessionId != id) return
                val parentModel = ui.selectedModel
                val parentChatModel = ui.sessionChatModel
                val parentProjectId = ui.composerProjectId
                val parentProjectName = ui.composerProjectFallbackName
                startNewConversation(id)
                forkId = UUID.randomUUID().toString()
                _uiState.update {
                    it.copy(
                        sideParent = id,
                        sideChatTitle = null,
                        sideChatForkTurnCount = 0,
                        selectedModel = parentModel,
                        sessionChatModel = parentChatModel,
                        selectedProjectId = parentProjectId,
                        selectedProjectName = parentProjectName,
                    )
                }
            } else {
                val targetSide = if (action == "open") ui.sides.firstOrNull { it.id == id } else null
                selectSession(id, if (action == "open") ui.activeSessionId else null)
                _uiState.update {
                    it.copy(
                        sideParent = if (action == "open") ui.activeSessionId else null,
                        sideChatTitle = if (action == "open") targetSide?.title?.takeIf { t -> t.isNotBlank() } else null,
                        sideChatForkTurnCount = if (action == "open") targetSide?.forkTurnCount ?: 0 else 0,
                    )
                }
                if (action == "back") loadSideChats(id, ReadIntent.READ)
            }
            return
        }
        val parent = ui.activeSessionId ?: return
        val key = activeConversationKey
        if (action == "list") {
            loadSideChats(parent, ReadIntent.READ, visible = true)
            return
        }
        viewModelScope.launch {
            runCatching {
                when (action) {
                    "rename" -> agentRepository.renameSession(id, title, ui.activeTarget)
                    "delete" -> {
                        val item = ui.sides.first { it.id == id }
                        val snap = agentRepository.runState(ui.activeTarget, id)
                        check(snap.revision == item.revision && snap.historyEpoch == item.historyEpoch && snap.queue.size == item.queueDepth) { "侧聊队列已变化，请重新确认" }
                        agentRepository.deleteSession(id, ui.activeTarget, snap)
                    }
                }
            }.onSuccess {
                if (signature == lastTargetSignature && _uiState.value.conversationEpoch == ui.conversationEpoch) {
                    loadSideChats(parent, ReadIntent.RELOAD, visible = true)
                }
            }.onFailure { err ->
                if (signature == lastTargetSignature) {
                    setConversationError(key, err.message ?: "侧聊操作失败")
                    if (activeConversationKey == key) _uiState.update { it.copy(sidesLoading = false) }
                }
            }
        }
    }

    private fun submitShared(key: String, ui: AgentUiState, message: String, mode: String?): Boolean {
        if (key in submitting) return false
        val op = UUID.randomUUID().toString()
        val target = ui.activeTarget
        val signature = lastTargetSignature
        val scope = target.id + ":" + ui.capabilities?.instanceId.orEmpty()
        val fork = forkId
        submitting[key] = op
        val showOptimistic = !ui.running && ui.runSnapshot?.let {
            it.active == null && it.pauseReason.isEmpty() && it.queue.isEmpty() && it.gate == "ready"
        } != false
        val optimistic = if (showOptimistic) {
            AgentEvent(
                id = "local-$op", author = "user", local = true, mode = mode,
                parts = ui.pendingImages.map { AgentPart(type = "image", name = it.name, mimeType = it.mimeType, url = it.url.ifBlank { it.uri }) } +
                    ui.pendingFiles.map { AgentPart(type = "file", name = it.name, mimeType = it.mimeType, url = it.url.ifBlank { it.uri }) } +
                    listOfNotNull(message.takeIf { it.isNotEmpty() }?.let { AgentPart(type = "text", text = it) }),
            )
        } else null
        updateConversation(key) {
            it.copy(
                events = if (optimistic != null) it.events + optimistic else it.events,
                optimisticItemId = if (optimistic == null) it.optimisticItemId else null,
                streamError = null,
            )
        }
        _uiState.update { it.copy(pendingImages = emptyList(), pendingFiles = emptyList(), imageUploadError = null) }
        viewModelScope.launch {
            try {
                kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
                    targetStore.flushForSubmission()
                    appPreferences.trackOperation(scope, op, true)
                }
                if (signature != lastTargetSignature) return@launch
                val sid = ui.activeSessionId ?: ui.sideParent?.let { parent ->
                    agentRepository.fork(target, parent, shared[parent]?.historyEpoch ?: agentRepository.runState(target, parent).historyEpoch, requireNotNull(fork)).id
                }
                val epoch = if (sid == null) 0L else shared[sid]?.historyEpoch ?: agentRepository.runState(target, sid).historyEpoch
                val reply = agentRepository.submitRun(target, sid, op, epoch, message, mode, ui.selectedModel.takeIf { sid == null },
                    ui.sessionChatModel, ui.chatModelResetPending, ui.selectedProjectId.takeIf { sid == null },
                    ui.pendingImages.map { AgentImageInput(it.name, it.mimeType, it.uri.ifBlank { it.url }) },
                    ui.pendingFiles.map { AgentFileInput(it.name, it.mimeType, it.uri.ifBlank { it.url }) })
                if (reply.state == "cancelled" || ui.activeSessionId != null) appPreferences.trackOperation(scope, op, false)
                if (signature != lastTargetSignature) return@launch
                if (optimistic != null) {
                    updateConversation(key) { view ->
                        if (reply.state == "cancelled" || ui.running || activeConversationKey != key ||
                            view.queuedMessages.any { it.localId == reply.itemId } || optimistic !in view.events
                        ) view.copy(events = view.events - optimistic)
                        else view.copy(optimisticItemId = reply.itemId).confirmSubmittedInput(shared[reply.sessionId]?.active)
                    }
                }
                if (reply.state == "cancelled") return@launch
                sessionChatModelResets.remove(reply.sessionId)
                if (activeConversationKey != key) return@launch
                _uiState.update { it.copy(chatModelResetPending = false) }
                if (ui.activeSessionId == null) {
                    if (sid == null) {
                        var receipt = reply
                        while (!receipt.sessionReady && receipt.state in setOf("preparing", "queued", "claimed", "accepted", "executing")) {
                            if (signature != lastTargetSignature || activeConversationKey != key) return@launch
                            delay(500)
                            receipt = agentRepository.lookupOperation(target, op)
                        }
                        if (!receipt.sessionReady) {
                            reconcileOperations()
                            if (receipt.state == "cancelled") appPreferences.trackOperation(scope, op, false)
                            if (signature == lastTargetSignature && activeConversationKey == key) {
                                if (optimistic != null) updateConversation(key) { it.copy(events = it.events - optimistic) }
                                setConversationError(key, receipt.error?.message?.takeIf { it.isNotBlank() }
                                    ?: "新会话未就绪，${formatQueueState(receipt.state)}，未自动重发")
                            }
                            return@launch
                        }
                    }
                    if (signature != lastTargetSignature || activeConversationKey != key) return@launch
                    appPreferences.trackOperation(scope, op, false)
                    selectSession(reply.sessionId, ui.sideParent, adoptingDraft = true)
                    loadSessions(quiet = true, intent = ReadIntent.RELOAD)
                }
                refreshDisplayedRun(ReadIntent.RELOAD)
            } catch (err: Exception) {
                if (err is CancellationException) throw err
                val rejected = err is ApiException && err.statusCode != null && err.statusCode in 400..499
                if (rejected) appPreferences.trackOperation(scope, op, false)
                if (signature != lastTargetSignature) return@launch
                if (optimistic != null) updateConversation(key) { it.copy(events = it.events - optimistic) }
                setConversationError(key, if (rejected) err.message ?: "提交被拒绝" else "提交未确认，请先核对会话：${err.message}")
                if (activeConversationKey == key) {
                    _uiState.update { it.copy(
                        pendingComposerPrompt = ComposerDraft(message, mode),
                        pendingImages = ui.pendingImages + it.pendingImages, pendingFiles = ui.pendingFiles + it.pendingFiles,
                    ) }
                    refreshDisplayedRun(ReadIntent.RELOAD)
                } else ui.activeSessionId?.let { sessionRejectedDrafts[it] = RejectedDraft(message, mode, ui.pendingImages, ui.pendingFiles) }
            } finally {
                if (submitting.remove(key, op) && activeConversationKey == key) _uiState.update { it.copy(isSubmitting = false) }
            }
        }
        return true
    }

    fun send(rawText: String, mode: String? = null): Boolean {
        if (rollbackInProgress) return false
        val message = rawText.trim()
        val state = _uiState.value
        val images = state.pendingImages
        val files = state.pendingFiles
        val key = activeConversationKey
        val selectedModel = state.selectedModel
        state.activeSessionId?.let { sessionRejectedDrafts.remove(it) }
        val view = conversationStore.get(key)
        if ((message.isEmpty() && images.isEmpty() && files.isEmpty()) ||
            state.conversationLoading || state.imageUploadsInProgress > 0 || !hasTargetConfigured()) return false
        if (state.targetOfflineOrAuthError) {
            updateConversation(key) {
                it.copy(
                    streamError = state.connectionMessage ?: "当前目标 Tuka 已离线，请重连或切换目标后再发送。",
                )
            }
            return false
        }
        if (files.isNotEmpty() && !state.supportsFiles(selectedModel)) {
            _uiState.update { it.copy(imageUploadError = "当前模型仅支持上传图片。") }
            return false
        }
        if (state.capabilities?.features?.sessionRunsV1 == true) {
            return submitShared(key, state, message, mode)
        }
        val queuedMessage = QueuedAgentMessage(
            localId = "queue-${++localEventSeq}",
            text = message,
            mode = mode?.takeIf { it == "plan" },
            images = images,
            files = files,
            model = selectedModel,
            chatModel = state.sessionChatModel,
            resetChatModel = state.chatModelResetPending,
        )
        _uiState.update { it.copy(pendingImages = emptyList(), pendingFiles = emptyList(), imageUploadError = null) }
        if (view.pendingQuestion == null && !sessionStreams.containsKey(key) && automaticSessions.remove(sessionIdFromKey(key).orEmpty())) {
            syncJobs.remove(key)?.cancel()
            startMessage(key, queuedMessage)
            return true
        }
        if (view.compacting || syncJobs[key]?.isActive == true || view.running || view.queuedMessages.isNotEmpty()) {
            updateConversation(key) {
                it.copy(queuedMessages = it.queuedMessages + queuedMessage, streamError = null)
            }
            drainQueuedMessage(key)
            return true
        }
        startMessage(key, queuedMessage)
        return true
    }

    fun beginQueuedMessageEdit(localId: String) {
        if (_uiState.value.capabilities?.features?.sessionRunsV1 == true) return beginEditQueuedItem(localId)
        val key = conversationStore.keyForQueuedMessage(localId) ?: return
        updateConversation(key) { view ->
            view.copy(
                queuedMessages = view.queuedMessages.map { item ->
                    if (item.localId == localId) item.copy(isEditing = true) else item
                },
            )
        }
    }

    fun cancelQueuedMessageEdit(localId: String) {
        if (_uiState.value.capabilities?.features?.sessionRunsV1 == true) return queueAction("abort_edit", localId)
        val key = conversationStore.keyForQueuedMessage(localId) ?: return
        updateConversation(key) { view ->
            view.copy(
                queuedMessages = view.queuedMessages.map { item ->
                    if (item.localId == localId) item.copy(isEditing = false) else item
                },
            )
        }
        drainQueuedMessage(key)
    }

    fun updateQueuedMessage(localId: String, rawText: String) {
        if (_uiState.value.capabilities?.features?.sessionRunsV1 == true) return queueAction("save_edit", localId, rawText)
        val key = conversationStore.keyForQueuedMessage(localId) ?: return
        val queuedMessage = conversationStore.get(key).queuedMessages
            .firstOrNull { it.localId == localId } ?: return
        val message = rawText.trim()
        if (message.isEmpty() && queuedMessage.images.isEmpty() && queuedMessage.files.isEmpty()) return
        updateConversation(key) { view ->
            view.copy(
                queuedMessages = view.queuedMessages.map { item ->
                    if (item.localId == localId) {
                        item.copy(text = message, isEditing = false)
                    } else {
                        item
                    }
                },
            )
        }
        drainQueuedMessage(key)
    }

    fun deleteQueuedMessage(localId: String) {
        if (_uiState.value.capabilities?.features?.sessionRunsV1 == true) return queueAction("remove", localId)
        val key = conversationStore.keyForQueuedMessage(localId) ?: return
        updateConversation(key) { view ->
            view.copy(
                queuedMessages = view.queuedMessages.filterNot { it.localId == localId },
            )
        }
        drainQueuedMessage(key)
    }

    private fun startMessage(key: String, queuedMessage: QueuedAgentMessage) {
        val sessionId = sessionIdFromKey(key)
        val message = queuedMessage.text
        val images = queuedMessage.images
        val files = queuedMessage.files
        val selectedModel = queuedMessage.model
        val chatModel = queuedMessage.chatModel
        val resetChatModel = queuedMessage.resetChatModel
        val imageInputs = images.map { image ->
            AgentImageInput(
                name = image.name,
                mimeType = image.mimeType,
                url = image.uri.ifBlank { image.url },
            )
        }
        val imageParts = images.map { image ->
            AgentPart(type = "image", name = image.name, mimeType = image.mimeType, url = image.url.ifBlank { image.uri })
        }
        val fileInputs = files.map { file ->
            AgentFileInput(
                name = file.name,
                mimeType = file.mimeType,
                url = file.uri.ifBlank { file.url },
            )
        }
        val fileParts = files.map { file ->
            AgentPart(type = "file", name = file.name, mimeType = file.mimeType, url = file.url.ifBlank { file.uri })
        }
        val textParts = message.takeIf { it.isNotEmpty() }?.let { listOf(AgentPart(type = "text", text = it)) }.orEmpty()

        val previousCanCompact = conversationStore.get(key).canCompact
        val optimisticEvent = AgentEvent(
            id = newLocalId(),
            author = "user",
            mode = queuedMessage.mode,
            partial = false,
            parts = imageParts + fileParts + textParts,
            local = true,
        )
        updateConversation(key) {
            it.copy(
                events = it.events + optimisticEvent,
                canCompact = null,
                earlyToolResults = emptyList(),
                running = true,
                backgroundSyncing = false,
                streamError = null,
                pendingQuestion = null,
            )
        }
        val stream = SessionStream(
            key = key,
            sessionId = sessionId,
            optimisticEventId = optimisticEvent.id,
        )
        val coalescer = StreamEventCoalescer(
            scope = viewModelScope,
            onFlush = { batch ->
                if (!stream.stopRequested && sessionStreams[stream.key] === stream) {
                    mergeEvents(stream.key, batch)
                }
            },
        )
        stream.coalescer = coalescer
        sessionStreams[key] = stream
        stopSessionSync(key)
        var completed = false
        var waitingForUser = false
        var streamAccepted = false
        var streamReportedFailure = false
        var failureMessage: String? = null
        var modelRejected = false
        var rejectedFailure: AgentStreamPacket.Failure? = null
        sessionId?.let { interruptedSessionIds -= it }

        val expectedSig = lastTargetSignature
        // 流式期间前台服务 + wake lock 保活，切后台后流尽量实时继续。
        acquireStreamKeepAlive()
        stream.job = viewModelScope.launch {
            try {
                agentRepository.streamMessage(
                    sessionId = sessionId,
                    message = message,
                    mode = queuedMessage.mode,
                    model = selectedModel.takeIf { sessionId == null },
                    chatModel = chatModel,
                    resetChatModel = resetChatModel,
                    projectId = _uiState.value.selectedProjectId.takeIf { sessionId == null && it.isNotBlank() },
                    images = imageInputs,
                    files = fileInputs,
                ).collect { packet ->
                    streamAccepted = true
                    when (packet) {
                        is AgentStreamPacket.Session -> {
                            coalescer.flush()
                            adoptStreamSession(stream, packet, chatModel)
                            if (stream.stopRequested) {
                                cancelBoundStream(stream)
                                return@collect
                            }
                        }
                        is AgentStreamPacket.Event -> {
                            coalescer.enqueue(packet.event)
                            // 当模型发出 ask_user 工具调用时，主动补拉一次挂起问题，与全局 SSE 形成双保险。
                            if (packet.event.parts.any { it.isToolCall && it.name == "ask_user" }) {
                                if (stream.sessionId != null) viewModelScope.launch {
                                    delay(150)
                                    refreshPendingQuestions(ReadIntent.CHANGED)
                                }
                            }
                        }
                        is AgentStreamPacket.Failure -> {
                            coalescer.discard()
                            streamReportedFailure = true
                            failureMessage = packet.message
                            if (packet.code == "model_switch_context_exceeded") {
                                modelRejected = true
                                rejectedFailure = packet
                                updateConversation(stream.key) {
                                    it.copy(
                                        events = it.events.filter { event ->
                                            !event.partial && event.id != optimisticEvent.id
                                        },
                                        streamError = packet.message,
                                        pendingQuestion = null,
                                    )
                                }
                            } else {
                                updateConversation(stream.key) {
                                    it.copy(
                                        events = it.events.filter { event -> !event.partial },
                                        streamError = packet.message,
                                        pendingQuestion = null,
                                    )
                                }
                            }
                        }
                        is AgentStreamPacket.Done -> {
                            coalescer.flush()
                            completed = true
                            waitingForUser = packet.waitingForUser
                            if (resetChatModel) {
                                val sid = packet.sessionId ?: stream.sessionId ?: sessionId
                                if (sid != null) sessionChatModelResets.remove(sid)
                                if (activeConversationKey == stream.key ||
                                    (sid != null && _uiState.value.activeSessionId == sid)
                                ) {
                                    _uiState.update { current ->
                                        if (current.chatModelResetPending) current.copy(chatModelResetPending = false) else current
                                    }
                                }
                            }
                            (packet.sessionId ?: stream.sessionId)?.let { interruptedSessionIds -= it }
                        }
                    }
                }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Throwable) {
                failureMessage = streamErrorMessage(error)
                val statusCode = (error as? ApiException)?.statusCode
                if (!streamAccepted && (statusCode == 401 || statusCode == 403 || isConnectivityApiError(error))) {
                    triggerQuietHealthRecheckIfIdle(
                        target = targetStore.currentTarget(),
                        expectedSig = expectedSig,
                        reloadSessionsOnOnline = false,
                    )
                }
            } finally {
                if (completed && !stream.stopRequested && !stream.suppressRecovery) {
                    coalescer.flush()
                } else {
                    coalescer.discard()
                }
                if (sessionStreams[stream.key] === stream) {
                    sessionStreams.remove(stream.key)
                }
                if (lastTargetSignature == expectedSig) {
                    val shouldRecover =
                        streamAccepted &&
                            !streamReportedFailure &&
                            !completed &&
                            !stream.stopRequested &&
                            !stream.suppressRecovery &&
                            stream.sessionId != null
                    when {
                        shouldRecover -> {
                            val id = checkNotNull(stream.sessionId)
                            interruptedSessionIds += id
                            updateConversation(stream.key) {
                                it.copy(
                                    events = it.events.filter { event -> !event.partial },
                                    running = true,
                                    backgroundSyncing = true,
                                    // 已切换到 run_events 自动恢复，过程中无需打扰用户。
                                    streamError = null,
                                )
                            }
                            startSessionSync(id, pollImmediately = true)
                        }
                        !completed && !stream.stopRequested && !stream.suppressRecovery -> {
                            updateConversation(stream.key) {
                                it.copy(
                                    events = it.events.filter { event ->
                                        !event.partial &&
                                            (streamAccepted || event.id != optimisticEvent.id)
                                    },
                                    canCompact = if (streamAccepted) it.canCompact else previousCanCompact,
                                    earlyToolResults = emptyList(),
                                    running = false,
                                    backgroundSyncing = false,
                                    pendingQuestion = null,
                                    streamError = failureMessage
                                        ?: "连接意外中断，未完成的回答已丢弃，请重试。",
                                )
                            }
                            // 请求在服务端尚未受理即断线/超时：恢复用户输入与附件，避免草稿丢失。
                            if (!streamAccepted && activeConversationKey == stream.key) {
                                _uiState.update { current ->
                                    current.copy(
                                        pendingComposerPrompt = current.pendingComposerPrompt
                                            ?: ComposerDraft(message, queuedMessage.mode),
                                        pendingImages = if (current.pendingImages.isEmpty()) images else current.pendingImages,
                                        pendingFiles = if (current.pendingFiles.isEmpty()) files else current.pendingFiles,
                                    )
                                }
                            }
                            if (modelRejected) {
                                val failure = rejectedFailure
                                val sid = stream.sessionId ?: sessionId
                                val prevModel = failure?.previousModel?.takeIf { it.isNotBlank() }
                                val prevLevel = failure?.previousThinkingLevel
                                    ?.takeIf { it.isNotBlank() }
                                    ?: "high"
                                if (prevModel != null && sid != null) {
                                    val previousChoice = AgentChatModel(
                                        id = prevModel,
                                        thinkingLevel = prevLevel,
                                        thinkingLevels = _uiState.value.defaultChatModels[_uiState.value.selectedModel]?.thinkingLevels.orEmpty(),
                                        catalogProvider = _uiState.value.defaultChatModels[_uiState.value.selectedModel]?.catalogProvider.orEmpty(),
                                    )
                                    sessionChatModels[sid] = previousChoice
                                    sessionChatModelResets.remove(sid)
                                    _uiState.update { current ->
                                        if (current.activeSessionId == sid || activeConversationKey == stream.key) {
                                            current.copy(
                                                sessionChatModel = previousChoice,
                                                chatModelResetPending = false,
                                            )
                                        } else current
                                    }
                                }
                                if (activeConversationKey == stream.key ||
                                    (sid != null && _uiState.value.activeSessionId == sid)
                                ) {
                                    _uiState.update { current ->
                                        current.copy(
                                            pendingComposerPrompt = current.pendingComposerPrompt
                                                ?: ComposerDraft(message, queuedMessage.mode),
                                            pendingImages = if (current.pendingImages.isEmpty()) images else current.pendingImages,
                                            pendingFiles = if (current.pendingFiles.isEmpty()) files else current.pendingFiles,
                                            pendingQuestion = null,
                                        )
                                    }
                                } else if (sid != null) {
                                    sessionRejectedDrafts[sid] = RejectedDraft(
                                        text = message,
                                        mode = queuedMessage.mode,
                                        images = images,
                                        files = files,
                                    )
                                }
                                if (sid != null && lastTargetSignature == expectedSig) {
                                    val rejectedSessionId = sid
                                    viewModelScope.launch {
                                        runCatching { readDetail(rejectedSessionId) }
                                            .onSuccess { detail ->
                                                if (lastTargetSignature == expectedSig) {
                                                    applySessionDetail(rejectedSessionId, detail, drainQueue = false)
                                                }
                                            }
                                    }
                                }
                            } else {
                                drainQueuedMessage(stream.key)
                            }
                        }
                        completed && !stream.suppressRecovery -> {
                            updateConversation(stream.key) {
                                it.copy(
                                    running = false,
                                    backgroundSyncing = false,
                                    earlyToolResults = emptyList(),
                                    pendingQuestion = if (waitingForUser) it.pendingQuestion else null,
                                )
                            }
                            if (waitingForUser) {
                                stream.sessionId?.let { startSessionSync(it, pollImmediately = true) }
                            } else drainQueuedMessage(stream.key)
                        }
                    }
                    loadSessions(quiet = true, intent = ReadIntent.CHANGED)
                }
                releaseStreamKeepAlive()
            }
        }
    }

    private fun drainQueuedMessage(key: String) {
        if (_uiState.value.capabilities?.features?.sessionRunsV1 == true) return
        if (rollbackSessionId != null && sessionIdFromKey(key) == rollbackSessionId) return
        val view = conversationStore.get(key)
        if (view.pendingQuestion != null || view.compacting || view.running || sessionStreams.containsKey(key) || syncJobs[key]?.isActive == true) return
        val next = view.queuedMessages.firstOrNull() ?: return
        if (next.isEditing || next.sharedItem || next.importOperation != null) return
        updateConversation(key) { it.copy(queuedMessages = it.queuedMessages.drop(1)) }
        startMessage(key, next)
    }

    /**
     * 停止生成：先显式取消服务端 run，再中断流、丢弃 partial 事件，稍后与服务端对齐。
     */
    fun stopGeneration() {
        val ui = _uiState.value
        if (ui.capabilities?.features?.sessionRunsV1 == true) {
            if (ui.pendingQuestion != null) {
                val question = ui.pendingQuestion
                if (ui.runSnapshot?.questionId == question.requestId) queueAction("cancel_question")
                else viewModelScope.launch {
                    val key = sessionKey(question.sessionId)
                    val snap = runCatching { refreshRunState(question.sessionId) }.getOrNull()
                    if (activeConversationKey != key || ui.activeTarget != _uiState.value.activeTarget) return@launch
                    if (snap?.questionId == question.requestId) queueAction("cancel_question")
                    else refreshPendingQuestions(ReadIntent.RELOAD)
                }
                return
            }
            val op = submitting[activeConversationKey]
            if (ui.runSnapshot?.active != null) queueAction("stop")
            else if (op != null) {
                val key = activeConversationKey
                viewModelScope.launch {
                    runCatching { agentRepository.cancelOperation(ui.activeTarget, op) }
                        .onFailure { if (ui.activeTarget == _uiState.value.activeTarget) setConversationError(key, it.message ?: "取消提交失败") }
                    refreshDisplayedRun(ReadIntent.RELOAD)
                }
            }
            return
        }
        val key = activeConversationKey
        val sessionId = sessionIdFromKey(key)
        val stream = sessionStreams[key]
        val hadRun = stream != null || syncJobs[key]?.isActive == true ||
            conversationStore.get(key).running
        if (!hadRun) return

        stopSessionSync(key)
        stream?.coalescer?.discard()
        sessionId?.let { interruptedSessionIds -= it }
        updateConversation(key) {
            it.copy(
                running = false,
                backgroundSyncing = false,
                earlyToolResults = emptyList(),
                pendingQuestion = null,
                events = it.events.filter { event -> !event.partial },
                streamError = "已停止本次回答。",
            )
        }

        if (stream != null && stream.sessionId == null) {
            stream.stopRequested = true
            return
        }
        stream?.stopRequested = true
        stream?.let(::cancelBoundStream)
        if (stream == null && sessionId != null) {
            cancelServerRun(sessionId, key)
        }
    }

    /** 回前台时对齐服务端与挂起提问，并启动在线态前台健康心跳。 */
    fun onForeground() {
        isForeground = true
        refreshRunState()
        startSubagentSync()
        onAppResumed()
        if (!hasTargetConfigured()) return
        if (_uiState.value.connectionState == TukaConnectionState.ONLINE) {
            loadModelSettings(targetStore.currentTarget(), quiet = true)
        }
        for (sessionId in interruptedSessionIds.toList()) {
            val key = sessionKey(sessionId)
            if (!sessionStreams.containsKey(key)) {
                startSessionSync(sessionId, pollImmediately = true)
            }
        }
        refreshPendingQuestions()
    }

    /** 切出 AI 助手页或应用退后台时停止前台健康心跳，避免无谓耗电。 */
    fun onBackground() {
        isForeground = false
        subagentSyncJob?.cancel()
        onlineHeartbeatJob?.cancel()
        onlineHeartbeatJob = null
        networkRecheckJob?.cancel()
        networkRecheckJob = null
    }

    fun dismissStreamError() {
        val errorId = _uiState.value.runSnapshot?.lastRunError?.runId
        updateConversation(activeConversationKey) { it.copy(streamError = null, dismissedRunErrorId = errorId) }
    }

    private var rollbackInProgress = false
    private var rollbackSessionId: String? = null

    fun compactActiveSession(onResult: (Result<Unit>) -> Unit = {}) {
        val state = _uiState.value
        val sessionId = state.activeSessionId
        if (sessionId.isNullOrBlank() ||
            state.conversationLoading ||
            state.running ||
            state.pendingQuestion != null ||
            rollbackInProgress ||
            state.compacting ||
            state.capabilities?.features?.manualCompaction != true ||
            !(state.canCompact ?: hasCompactableHistory(state.events))
        ) {
            return
        }
        if (state.targetOfflineOrAuthError) {
            val err = IllegalStateException("当前节点暂不可达，请重连或切换目标后再试。")
            onResult(Result.failure(err))
            return
        }
        val expectedSig = lastTargetSignature
        val key = sessionKey(sessionId)
        if (sessionStreams.containsKey(key) || syncJobs[key]?.isActive == true) return
        updateConversation(key) { it.copy(compacting = true, streamError = null) }
        val job = viewModelScope.launch(start = CoroutineStart.LAZY) {
            val sharedMode = state.capabilities.features.sessionRunsV1
            val result = runCatching {
                val snap = state.runSnapshot ?: if (sharedMode) agentRepository.runState(state.activeTarget, sessionId) else null
                agentRepository.compactSession(sessionId, state.activeTarget, snap)
            }
            if (!isActive || lastTargetSignature != expectedSig) return@launch
            compactJobs.remove(key)
            if (result.isSuccess) {
                val snap = if (sharedMode) runCatching { refreshRunState(sessionId) }.getOrNull() else null
                if (!isActive || lastTargetSignature != expectedSig) return@launch
                if (snap != null && snap.active == null) {
                    updateConversation(key) { it.copy(compacting = false) }
                    refreshIdleUpdatedSession(sessionId, ReadIntent.RELOAD)
                } else {
                    updateConversation(key) { it.copy(compacting = snap == null || snap.active?.kind == "manual_compaction") }
                    interruptedSessionIds += sessionId
                    startSessionSync(sessionId, pollImmediately = true)
                }
            } else {
                val error = result.exceptionOrNull()?.message?.takeIf(String::isNotBlank) ?: "手动压缩上下文失败，请稍后重试。"
                updateConversation(key) { it.copy(compacting = false).withActionError(error) }
                drainQueuedMessage(key)
            }
            if (activeConversationKey == key) onResult(result)
        }
        compactJobs[key] = job
        job.start()
    }

    fun rollbackTurn(event: AgentEvent, onResult: (Result<Unit>) -> Unit) {
        val state = _uiState.value
        val sessionId = state.activeSessionId
        if (sessionId == null || rollbackInProgress || state.compacting || state.conversationLoading) {
            onResult(Result.failure(IllegalStateException("会话正在处理请求，请稍后重试")))
            return
        }
        rollbackInProgress = true
        rollbackSessionId = sessionId
        detailRead.cancel()
        displayedRun.cancel()
        val key = sessionKey(sessionId)
        stopSessionSync(key)
        interruptedSessionIds -= sessionId
        if (pendingExternalRunSessionId == sessionId) {
            pendingExternalRunSessionId = null
        }
        val oldStream = sessionStreams.remove(key)
        oldStream?.suppressRecovery = true
        oldStream?.coalescer?.discard()
        oldStream?.job?.cancel()
        updateConversation(key) {
            it.copy(
                running = false,
                backgroundSyncing = false,
                earlyToolResults = emptyList(),
                pendingQuestion = null,
            )
        }
        viewModelScope.launch {
            val result = runCatching {
                oldStream?.job?.join()
                val snap = state.runSnapshot ?: if (state.capabilities?.features?.sessionRunsV1 == true) {
                    agentRepository.runState(state.activeTarget, sessionId)
                } else null
                val detail = titleReads.read {
                    detail(agentRepository.rollbackSession(sessionId, event.id ?: error("消息尚未保存"), snap))
                }
                updateConversation(sessionKey(sessionId)) { it.copy(queuedMessages = emptyList()) }
                applySessionDetail(sessionId, detail, clearErrorOnSuccess = true)
                if (_uiState.value.activeSessionId == sessionId) {
                    _uiState.update { current ->
                        current.copy(
                            pendingImages = event.parts.filter { it.isImage && !it.url.isNullOrBlank() }.map {
                                PendingAgentImage(
                                    localId = UUID.randomUUID().toString(),
                                    name = it.name ?: "图片",
                                    mimeType = it.mimeType ?: "image/jpeg",
                                    url = it.url!!,
                                    size = 0,
                                    uri = it.url,
                                )
                            },
                            pendingFiles = event.parts.filter { it.isFile && !it.url.isNullOrBlank() }.map {
                                PendingAgentFile(
                                    localId = UUID.randomUUID().toString(),
                                    name = it.name ?: "文件",
                                    mimeType = it.mimeType ?: "application/octet-stream",
                                    url = it.url!!,
                                    size = 0,
                                    uri = it.url,
                                )
                            },
                        )
                    }
                }
                loadSessions(quiet = true, intent = ReadIntent.RELOAD)
            }
            rollbackInProgress = false
            rollbackSessionId = null
            if (result.isFailure && state.activeTarget == _uiState.value.activeTarget) {
                if (state.capabilities?.features?.sessionRunsV1 == true) {
                    val snap = runCatching { refreshRunState(sessionId) }.getOrNull()
                    if (snap?.active != null) startSessionSync(sessionId, pollImmediately = true)
                    else refreshIdleUpdatedSession(sessionId, ReadIntent.RELOAD)
                } else {
                    runCatching { readDetail(sessionId, state.activeTarget) }.onSuccess {
                        if (state.activeTarget != _uiState.value.activeTarget) return@onSuccess
                        applySessionDetail(sessionId, it)
                        if (it.running) startSessionSync(sessionId, pollImmediately = true)
                    }
                }
            }
            onResult(result)
        }
    }

    private fun reloadOverlappingSessions() {
        if (sessionList.isActive || sessionMore.isActive) {
            loadSessions(quiet = true, intent = ReadIntent.RELOAD)
        }
    }

    fun renameSession(sessionId: String, title: String) {
        val normalized = title.trim()
        if (normalized.isEmpty()) return
        val target = _uiState.value.activeTarget
        viewModelScope.launch {
            runCatching { agentRepository.renameSession(sessionId, normalized, target) }
                .onSuccess {
                    if (_uiState.value.activeTarget != target) return@onSuccess
                    reloadOverlappingSessions()
                    titleReads.updated(sessionId, normalized)
                    _uiState.update { it.withSessionTitle(sessionId, normalized).copy(sidebarError = null) }
                }
                .onFailure { error ->
                    if (_uiState.value.activeTarget != target) return@onFailure
                    _uiState.update {
                        it.copy(sidebarError = error.message ?: "重命名失败，请重试。")
                    }
                }
        }
    }

    fun setSessionStarred(sessionId: String, starred: Boolean) {
        val previous = _uiState.value.sessions.firstOrNull { it.id == sessionId } ?: return
        _uiState.update { state ->
            val sessions = state.sessions.map {
                if (it.id == sessionId) it.copy(starred = starred, pinned = starred) else it
            }.let { items ->
                if (state.starredOnly) items.filter { it.isPinned } else items
            }
            state.copy(sidebarError = null, sessions = sessions)
        }
        val target = _uiState.value.activeTarget
        viewModelScope.launch {
            runCatching { agentRepository.setSessionStarred(sessionId, starred, target) }
                .onSuccess { if (_uiState.value.activeTarget == target) reloadOverlappingSessions() }
                .onFailure { error ->
                    if (_uiState.value.activeTarget != target) return@onFailure
                    _uiState.update { state ->
                        val restored = state.sessions
                            .map { if (it.id == sessionId) previous else it }
                            .let { items ->
                                if (items.any { it.id == sessionId }) items else listOf(previous) + items
                            }
                        state.copy(
                            sessions = restored.distinctBy { it.id },
                            sidebarError = error.message ?: "更新置顶状态失败，请重试。",
                        )
                    }
                    loadSessions(quiet = true, intent = ReadIntent.RELOAD)
                }
        }
    }

    internal suspend fun deletionPreview(sessionId: String): Pair<RunSnapshot, List<SideChatListItem>> {
        val target = _uiState.value.activeTarget
        return agentRepository.runState(target, sessionId) to agentRepository.sideChats(target, sessionId)
    }

    fun deleteSession(sessionId: String, snapshot: RunSnapshot? = null) {
        val ui = _uiState.value
        if (ui.capabilities?.features?.sessionRunsV1 == true && snapshot == null) return
        val signature = lastTargetSignature
        viewModelScope.launch {
            runCatching { agentRepository.deleteSession(sessionId, ui.activeTarget, snapshot) }
                .onSuccess {
                    if (signature != lastTargetSignature) return@onSuccess
                    reloadOverlappingSessions()
                    _uiState.update { state ->
                        state.copy(
                            sidebarError = null,
                            sessions = state.sessions.filterNot { it.id == sessionId },
                            remoteRunningSessionIds = state.remoteRunningSessionIds - sessionId,
                        )
                    }
                    if (_uiState.value.activeSessionId == sessionId) {
                        startNewConversation()
                    }
                }
                .onFailure { error ->
                    if (signature != lastTargetSignature) return@onFailure
                    _uiState.update {
                        it.copy(sidebarError = error.message ?: "删除会话失败，请重试。")
                    }
                }
        }
    }

    /** 流式首帧携带会话 ID：新会话缓存和 Job 在此原子迁移到真实 session key。 */
    private fun adoptStreamSession(
        stream: SessionStream,
        packet: AgentStreamPacket.Session,
        chatModel: AgentChatModel? = null,
    ) {
        if (chatModel != null) {
            sessionChatModels[packet.sessionId] = chatModel
            sessionChatModelResets.remove(packet.sessionId)
        }
        val previousKey = stream.key
        val nextKey = sessionKey(packet.sessionId)
        stream.sessionId = packet.sessionId
        if (previousKey != nextKey) {
            conversationStore.move(previousKey, nextKey)
            if (sessionStreams[previousKey] === stream) {
                sessionStreams.remove(previousKey)
                sessionStreams[nextKey] = stream
            }
            stream.key = nextKey
            if (activeConversationKey == previousKey) {
                activeConversationKey = nextKey
            }
        }
        sessionList.cancel()
        sessionMore.cancel()
        sessionListGeneration++
        _uiState.update { state ->
            val existing = state.sessionSummary(packet.sessionId)
            val session = ChatSession(
                id = packet.sessionId,
                title = packet.title.ifBlank { existing?.title ?: EMPTY_SESSION_TITLE },
                source = existing?.source,
                updatedAt = existing?.updatedAt,
                model = packet.model ?: existing?.model ?: _uiState.value.selectedModel,
                starred = existing?.isPinned ?: false,
                pinned = existing?.isPinned ?: false,
                projectId = existing?.projectId ?: _uiState.value.selectedProjectId.takeIf { it.isNotBlank() },
            )
            state.copy(
                sessionsLoading = false,
                sessionsLoadingMore = false,
                mainSession = if (activeConversationKey == nextKey) session else state.mainSession,
                activeSessionId = if (activeConversationKey == nextKey) {
                    packet.sessionId
                } else {
                    state.activeSessionId
                },
                sessions = (listOf(session) + state.sessions.filterNot { it.id == packet.sessionId })
                    .let { items -> if (state.starredOnly) items.filter { it.isPinned } else items },
            )
        }
        updateConversation(nextKey) { it.copy(running = !stream.stopRequested) }
    }

    private fun mergeEvents(key: String, incoming: List<AgentEvent>) {
        if (incoming.isEmpty()) return
        updateConversation(key) { view ->
            val merged = incoming.fold(view.events, ::mergeIncomingEvent)
            view.copy(events = merged)
        }
    }

    private fun applySessionDetail(
        sessionId: String,
        detail: SessionDetailResponse,
        clearErrorOnSuccess: Boolean = false,
        drainQueue: Boolean = true,
        refreshSnapshot: Boolean = true,
    ) {
        val key = sessionKey(sessionId)
        if (_uiState.value.activeSessionId == sessionId) {
            val sideInfo = detail.sideChat
            _uiState.update {
                it.copy(
                    sideParent = sideInfo?.parentSessionId ?: it.sideParent,
                    sideChatTitle = if (sideInfo != null) {
                        detail.session?.title?.takeIf { t -> t.isNotBlank() } ?: it.sideChatTitle
                    } else it.sideChatTitle,
                    sideChatForkTurnCount = sideInfo?.forkTurnCount ?: it.sideChatForkTurnCount,
                )
            }
            if (refreshSnapshot) refreshRunState()
            if (sideInfo == null) loadSideChats(sessionId, ReadIntent.READ)
        }
        updateConversation(key) { view ->
            view.copy(
                events = normalizePersistedEvents(detail.events).ifEmpty {
                    if (detail.running || key in submitting) view.events.filter { it.local } else emptyList()
                },
                compacting = view.compacting && detail.running,
                canCompact = detail.canCompact,
                imageDimensions = detail.imageDimensions,
                earlyToolResults = if (detail.running) detail.earlyToolResults else emptyList(),
                running = detail.running,
                backgroundSyncing = detail.running,
                pendingQuestion = detail.pendingQuestion,
                detailLoadError = null,
                streamError = when {
                    clearErrorOnSuccess || (view.detailLoadError != null && view.streamError == view.detailLoadError) -> detail.lastRunError?.message
                    view.streamError != null -> view.streamError
                    _uiState.value.capabilities?.features?.sessionRunsV1 == true -> null
                    else -> detail.lastRunError?.message
                },
            )
        }
        _uiState.update { state ->
            val main = state.sideParent ?: state.activeSessionId
            val updated = state.withRemoteRun(sessionId, detail.running).copy(
                mainSession = detail.session?.takeIf { it.id == main } ?: state.mainSession,
                sessions = detail.session?.let { session ->
                    state.sessions.map {
                        if (it.id == session.id) {
                            session.copy(starred = it.isPinned, pinned = it.isPinned)
                        } else {
                            it
                        }
                    }
                } ?: state.sessions,
            )
            // A recovery job can outlive navigation to another session or draft.
            if (activeConversationKey != key) return@update updated
            detail.chatModel?.let { choice ->
                sessionChatModels[sessionId] = choice
            } ?: sessionChatModels.remove(sessionId)
            sessionChatModelResets.remove(sessionId)
            updated.copy(
                conversationLoading = false,
                selectedModel = detail.session?.model?.takeIf { it.isNotBlank() } ?: state.selectedModel,
                sessionChatModel = detail.chatModel,
                chatModelResetPending = false,
                selectedProjectId = detail.session?.projectId?.let { id ->
                    val name = state.projects.firstOrNull { it.id == id }?.name
                    appPreferences.setSelectedProjectId(state.activeTarget.id, id, name)
                    id
                } ?: state.selectedProjectId,
                selectedProjectName = detail.session?.projectId?.let { id ->
                    state.projects.firstOrNull { it.id == id }?.name ?: state.selectedProjectName
                } ?: state.selectedProjectName,
            )
        }
        if (!detail.running && drainQueue && detail.questionContinuation == null) drainQueuedMessage(key)
    }

    /**
     * 当前打开的会话收到外部 run_started（飞书、定时任务）时，按状态机决定是否立即跟上 run_events。
     * 本端已有 SSE、回滚中或已在同步时不污染 interruptedSessionIds；详情加载中则延后到加载完成再挂载。
     */
    private fun followExternalRun(sessionId: String) {
        val state = _uiState.value
        val key = sessionKey(sessionId)
        when (
            decideExternalRunFollow(
                sessionId = sessionId,
                activeSessionId = state.activeSessionId,
                conversationLoading = state.conversationLoading,
                rollbackSessionId = rollbackSessionId,
                hasLocalStream = sessionStreams.containsKey(key),
                hasActiveSync = syncJobs[key]?.isActive == true,
            )
        ) {
            ExternalRunFollowAction.IGNORE -> return
            ExternalRunFollowAction.DEFER_UNTIL_LOADED -> {
                pendingExternalRunSessionId = sessionId
            }
            ExternalRunFollowAction.START_SYNC -> {
                pendingExternalRunSessionId = null
                interruptedSessionIds += sessionId
                startSessionSync(sessionId, pollImmediately = true)
            }
        }
    }

    /**
     * 仅当外部渠道（飞书、微信、定时任务）结束且当前会话未挂同步（如重连期间错过 run_started）时，
     * 补拉一次持久会话详情完成对账；不干扰本端 SSE 正常结束流程。
     */
    private fun refreshSettledExternalRun(sessionId: String, source: String) {
        if (source != "feishu" && source != "weixin" && source != "schedule" && source != "manual_compaction" && source != "async_task") return
        refreshIdleUpdatedSession(sessionId)
    }

    private fun refreshIdleUpdatedSession(sessionId: String, intent: ReadIntent = ReadIntent.CHANGED) {
        val state = _uiState.value
        val key = sessionKey(sessionId)
        if (sessionId.isBlank() ||
            state.activeSessionId != sessionId ||
            rollbackSessionId == sessionId ||
            sessionStreams.containsKey(key) ||
            syncJobs[key]?.isActive == true
        ) {
            return
        }
        val expectedSig = lastTargetSignature
        // During initial load, queue one follow-up instead of dropping the notification.
        val request = state.chatReadKey()
        detailRead.launch(viewModelScope, request, intent) {
            if (_uiState.value.chatReadKey() != request || rollbackSessionId == sessionId ||
                sessionStreams.containsKey(key) || syncJobs[key]?.isActive == true
            ) return@launch
            runCatching { readDetail(sessionId, state.activeTarget) }
                .onSuccess { detail ->
                    if (!isActive || activeConversationKey != key || lastTargetSignature != expectedSig) return@onSuccess
                    if (_uiState.value.activeSessionId != sessionId || _uiState.value.conversationEpoch != state.conversationEpoch) return@onSuccess
                    if (rollbackSessionId == sessionId ||
                        sessionStreams.containsKey(key) ||
                        syncJobs[key]?.isActive == true
                    ) {
                        return@onSuccess
                    }
                    applySessionDetail(sessionId, detail)
                    if (detail.running && state.capabilities?.features?.sessionRunsV1 != true) {
                        interruptedSessionIds += sessionId
                        startSessionSync(sessionId, pollImmediately = true)
                    } else {
                        interruptedSessionIds -= sessionId
                    }
                }
        }
    }

    private suspend fun syncSharedRun(sessionId: String, target: TukaTarget) {
        val key = sessionKey(sessionId)
        fun applyContinuation(page: RunEventsResponse) {
            updateConversation(key) { it.copy(
                pendingQuestion = page.pendingQuestion, earlyToolResults = page.earlyToolResults,
            ) }
        }
        var source = RunSyncSource.STREAM
        var initialCursor = 0L
        var snapshot = shared[sessionId]
        while (currentCoroutineContext().isActive) {
            val bound = snapshot
            val active = bound?.active
            var reset = source == RunSyncSource.HISTORY
            var failureCode = ""
            if (bound != null && active != null) {
                if (reset) {
                    delay(SESSION_SYNC_INTERVAL_MS)
                } else {
                    val exit = followSharedRun(
                        bound = bound,
                        initialCursor = initialCursor,
                        startPolling = source == RunSyncSource.POLL,
                        isCurrent = { shared[sessionId]?.sameRun(bound) == true },
                        subscribe = { cursor ->
                            agentRepository.subscribeRunStream(target, sessionId, bound.bootId, active.runId, cursor)
                        },
                        poll = { cursor -> agentRepository.getRunEvents(sessionId, cursor, bound, target) },
                        onEvents = { mergeEvents(key, it) },
                        onInput = { eventId -> updateConversation(key) { it.confirmInput(eventId, active.itemId) } },
                        onPage = ::applyContinuation,
                        log = { android.util.Log.i("TukaRunSync", "relay=${target.isRelayTarget} $it") },
                    )
                    reset = exit.reset
                    failureCode = exit.failureCode
                }
            }
            // A history replacement invalidates the in-memory cursor, even for the same run.
            try {
                refreshRunState(sessionId) ?: shared[sessionId] ?: error("运行状态已过期")
                val detail = readDetail(sessionId, target)
                currentCoroutineContext().ensureActive()
                val latest = shared[sessionId] ?: return
                applySessionDetail(sessionId, detail.copy(running = latest.active != null), refreshSnapshot = false)
                if (latest.active == null) {
                    if (failureCode.isNotBlank() && latest.lastRunError == null && conversationStore.get(key).streamError == null) {
                        setConversationError(key, failureCode)
                    }
                    interruptedSessionIds -= sessionId
                    loadSessions(quiet = true, intent = ReadIntent.CHANGED)
                    return
                }
                val previousSource = source
                source = if (bound == null) RunSyncSource.STREAM else latest.nextSyncSource(bound, reset)
                initialCursor = 0L
                if (source == RunSyncSource.HISTORY && previousSource != RunSyncSource.HISTORY) {
                    val tail = agentRepository.getRunEvents(sessionId, 0L, target = target)
                    currentCoroutineContext().ensureActive()
                    if (tail.canResume(latest) && shared[sessionId]?.sameRun(latest) == true) {
                        mergeEvents(key, tail.events)
                        applyContinuation(tail)
                        initialCursor = tail.nextCursor
                        source = RunSyncSource.STREAM
                    }
                }
                snapshot = latest
            } catch (e: Exception) {
                if (e is CancellationException) throw e
                if (e is ApiException && e.statusCode == 404) {
                    updateConversation(key) { ConversationView() }
                    if (activeConversationKey == key) startNewConversation()
                    return
                }
                if (e is ApiException && e.statusCode in setOf(401, 403)) {
                    updateConversation(key) { it.copy(running = false, compacting = false, backgroundSyncing = false) }
                    setConversationError(key, e.message ?: "当前设备无权读取会话")
                    return
                }
                snapshot = null
                delay(SESSION_SYNC_INTERVAL_MS)
            }
        }
    }

    private fun startSessionSync(sessionId: String, pollImmediately: Boolean = false) {
        if (rollbackSessionId == sessionId) return
        val key = sessionKey(sessionId)
        if (sessionStreams.containsKey(key) || syncJobs[key]?.isActive == true) return
        val expectedSig = lastTargetSignature
        val sharedMode = _uiState.value.capabilities?.features?.sessionRunsV1 == true
        if (!sharedMode) updateConversation(key) { it.copy(running = true, backgroundSyncing = true) }
        lateinit var job: Job
        job = viewModelScope.launch(start = CoroutineStart.LAZY) {
            try {
                val boundTarget = _uiState.value.activeTarget
                if (sharedMode) {
                    val kaGen = keepAliveGeneration
                    acquireStreamKeepAlive()
                    try {
                        syncSharedRun(sessionId, boundTarget)
                    } finally {
                        if (keepAliveGeneration == kaGen) releaseStreamKeepAlive()
                    }
                    return@launch
                }
                val shouldContinue = {
                    hasTargetConfigured() && lastTargetSignature == expectedSig && !sessionStreams.containsKey(key)
                }
                val onFailure: (Throwable) -> Unit = { _ ->
                    updateConversation(key) {
                        it.copy(
                            running = true,
                            backgroundSyncing = true,
                            streamError = null,
                        )
                    }
                }
                var lastBatchError: String? = null
                runSessionRecoveryLoop(
                    pollImmediately = pollImmediately,
                    intervalMs = SESSION_SYNC_INTERVAL_MS,
                    shouldContinue = shouldContinue,
                    fetchEvents = { cursor ->
                        agentRepository.getRunEvents(sessionId, cursor, target = boundTarget)
                    },
                    fetchSession = { readDetail(sessionId, boundTarget) },
                    onFailure = onFailure,
                    onBatch = { batch, replayFromStart ->
                        val batchError = (batch.error as? JsonObject)
                            ?.get("message")
                            ?.jsonPrimitive
                            ?.contentOrNull
                            ?.trim()
                            ?.takeIf { it.isNotEmpty() }
                        lastBatchError = if (batch.running) null else batchError
                        updateConversation(key) { view ->
                            val base = if (replayFromStart) view.events.filterNot { it.partial } else view.events
                            val merged = batch.events.fold(base) { events, event ->
                                mergeIncomingEvent(events, event)
                            }
                            view.copy(
                                events = merged,
                                running = batch.running,
                                earlyToolResults = if (batch.running) batch.earlyToolResults else emptyList(),
                                backgroundSyncing = batch.running,
                                pendingQuestion = batch.pendingQuestion,
                                streamError = if (!batch.running) batchError else null,
                            )
                        }
                    },
                    onSessionDetail = { finalDetail ->
                        applySessionDetail(sessionId, finalDetail, clearErrorOnSuccess = true)
                        if (!finalDetail.running) {
                            lastBatchError?.let { msg ->
                                updateConversation(key) { it.copy(streamError = msg) }
                            }
                            interruptedSessionIds -= sessionId
                            loadSessions(quiet = true, intent = ReadIntent.CHANGED)
                        }
                    },
                )
            } finally {
                if (syncJobs[key] === job) {
                    syncJobs.remove(key)
                    if (lastTargetSignature == expectedSig && !conversationStore.get(key).running) {
                        drainQueuedMessage(key)
                    }
                }
            }
        }
        syncJobs[key] = job
        job.start()
    }

    private fun streamErrorMessage(error: Throwable): String {
        if (error is ApiException) return error.message ?: "发送消息失败，请重试。"
        return "网络连接中断，正在尝试恢复…"
    }

    private fun cancelBoundStream(stream: SessionStream) {
        val sessionId = stream.sessionId ?: return
        sessionStreams.remove(stream.key, stream)
        stream.coalescer?.discard()
        stream.job?.cancel()
        cancelServerRun(sessionId, stream.key)
    }

    private fun cancelServerRun(sessionId: String, key: String) {
        viewModelScope.launch {
            runCatching { agentRepository.cancelRun(sessionId) }
            delay(150)
            runCatching { agentRepository.getSession(sessionId) }
                .onSuccess { detail ->
                    updateConversation(key) { view ->
                        view.copy(
                            events = normalizePersistedEvents(detail.events),
                            imageDimensions = detail.imageDimensions,
                            earlyToolResults = emptyList(),
                            running = false,
                            backgroundSyncing = false,
                            pendingQuestion = null,
                            streamError = "已停止本次回答。",
                        )
                    }
                    drainQueuedMessage(key)
                }
        }
    }

    private fun stopSessionSync(key: String) {
        syncJobs.remove(key)?.cancel()
    }

    private fun hasTargetConfigured(): Boolean =
        targetStore.currentTarget().isConfigured

    private fun newLocalId(): String = "local-${++localEventSeq}"

    private fun newDraftKey(): String = "$DRAFT_KEY_PREFIX${++localDraftSeq}"

    override fun onCleared() {
        sessionStreams.values.toSet().forEach {
            it.suppressRecovery = true
            it.coalescer?.discard()
            it.job?.cancel()
        }
        sessionStreams.clear()
        syncJobs.values.toSet().forEach { it.cancel() }
        syncJobs.clear()
        compactJobs.values.forEach { it.cancel() }
        compactJobs.clear()
        cancelPageReads()
        targetProbes.cancel()
        globalEventsJob?.cancel()
        targetConnectJob?.cancel()
        healthRecoveryJob?.cancel()
        onlineHeartbeatJob?.cancel()
        networkRecheckJob?.cancel()
        if (keepAliveHolders > 0) {
            keepAliveHolders = 0
            keepAlive.release()
        }
        keepAliveGeneration++
    }

    companion object {
        private const val SESSION_SEARCH_DEBOUNCE_MS = 300L
        private const val NETWORK_CHANGE_DEBOUNCE_MS = 600L
    }
}

internal fun isUserEvent(event: AgentEvent): Boolean = event.isUser

internal fun eventText(event: AgentEvent): String = event.text

internal suspend fun runEventSyncLoop(
    pollImmediately: Boolean,
    intervalMs: Long,
    shouldContinue: () -> Boolean,
    fetch: suspend () -> RunEventsResponse,
    onFailure: (Throwable) -> Unit,
    onBatch: (RunEventsResponse) -> Unit,
) {
    var waitBeforeAttempt = !pollImmediately
    while (shouldContinue()) {
        if (waitBeforeAttempt) delay(intervalMs)
        waitBeforeAttempt = true
        if (!shouldContinue()) break

        val batch = try {
            fetch()
        } catch (error: CancellationException) {
            throw error
        } catch (error: Throwable) {
            onFailure(error)
            continue
        }
        if (!shouldContinue()) break
        onBatch(batch)
        if (batch.resetRequired || (!batch.running && !batch.hasMore)) break
        waitBeforeAttempt = !batch.hasMore
    }
}

internal suspend fun runSessionRecoveryLoop(
    pollImmediately: Boolean,
    intervalMs: Long,
    shouldContinue: () -> Boolean,
    fetchEvents: suspend (cursor: Long) -> RunEventsResponse,
    fetchSession: suspend () -> SessionDetailResponse,
    onFailure: (Throwable) -> Unit,
    onBatch: (RunEventsResponse, replayFromStart: Boolean) -> Unit,
    onSessionDetail: (SessionDetailResponse) -> Unit,
) {
    var cursor = 0L
    var immediate = pollImmediately
    while (shouldContinue()) {
        var reset = false
        runEventSyncLoop(
            pollImmediately = immediate,
            intervalMs = intervalMs,
            shouldContinue = shouldContinue,
            fetch = { fetchEvents(cursor) },
            onFailure = onFailure,
            onBatch = { batch ->
                reset = batch.resetRequired
                if (!reset) {
                    onBatch(batch, cursor == 0L)
                    cursor = batch.nextCursor
                }
            },
        )
        if (!shouldContinue()) break

        val detail = try {
            fetchSession()
        } catch (error: CancellationException) {
            throw error
        } catch (error: Throwable) {
            onFailure(error)
            delay(intervalMs)
            immediate = true
            continue
        }
        if (!shouldContinue()) break
        onSessionDetail(detail)
        if (!detail.running) break

        cursor = 0
        immediate = !reset
    }
}

internal enum class ExternalRunFollowAction {
    IGNORE,
    DEFER_UNTIL_LOADED,
    START_SYNC,
}

internal fun decideExternalRunFollow(
    sessionId: String,
    activeSessionId: String?,
    conversationLoading: Boolean,
    rollbackSessionId: String?,
    hasLocalStream: Boolean,
    hasActiveSync: Boolean,
): ExternalRunFollowAction {
    if (sessionId.isBlank() || activeSessionId != sessionId) return ExternalRunFollowAction.IGNORE
    if (rollbackSessionId == sessionId || hasLocalStream || hasActiveSync) return ExternalRunFollowAction.IGNORE
    if (conversationLoading) return ExternalRunFollowAction.DEFER_UNTIL_LOADED
    return ExternalRunFollowAction.START_SYNC
}

private fun sameResponse(current: AgentEvent, incoming: AgentEvent): Boolean {
    val responseId = current.responseId ?: return false
    if (responseId != incoming.responseId) return false
    if (!current.author.equals(incoming.author, ignoreCase = true)) return false
    if (
        current.invocationId != null &&
        incoming.invocationId != null &&
        current.invocationId != incoming.invocationId
    ) {
        return false
    }
    return true
}

private fun matchesHostedToolStatus(part: AgentPart, status: AgentPart): Boolean {
    if (!part.isHostedToolStatus) return false
    if (!part.callId.isNullOrEmpty() || !status.callId.isNullOrEmpty()) {
        return part.callId == status.callId
    }
    return part.name == status.name
}

private fun mergeParts(current: List<AgentPart>, incoming: List<AgentPart>): List<AgentPart> {
    val parts = current.toMutableList()

    fun trailingActivityIndex(predicate: (AgentPart) -> Boolean): Int {
        var matchingIndex = -1
        for (index in parts.lastIndex downTo 0) {
            val candidate = parts[index]
            val isActivity = candidate.isThinking || candidate.isHostedToolStatus
            if (!isActivity) break
            if (predicate(candidate)) matchingIndex = index
        }
        return matchingIndex
    }

    for (part in incoming) {
        if (part.isThinking) {
            val hasHostedToolStatus = parts.any { it.isHostedToolStatus }
            val thinkingIndex = if (hasHostedToolStatus) {
                parts.indexOfLast { it.isThinking }
            } else {
                trailingActivityIndex { it.isThinking }
            }
            if (thinkingIndex >= 0) {
                val thinking = parts[thinkingIndex]
                parts[thinkingIndex] = thinking.copy(
                    text = (thinking.text ?: "") + (part.text ?: ""),
                )
            } else {
                parts += part
            }
            continue
        }
        if (part.isText) {
            val last = parts.lastOrNull()
            if (last != null && last.type == part.type) {
                parts[parts.lastIndex] = last.copy(text = (last.text ?: "") + (part.text ?: ""))
            } else {
                parts += part
            }
            continue
        }
        if (part.isHostedToolStatus) {
            val hostedToolIndex = parts.indexOfLast {
                matchesHostedToolStatus(it, part)
            }
            if (hostedToolIndex >= 0) {
                parts[hostedToolIndex] = part
            } else {
                val thinkingIndex = parts.indexOfLast { it.isThinking }
                if (thinkingIndex >= 0) {
                    var insertIndex = thinkingIndex + 1
                    while (insertIndex < parts.size && parts[insertIndex].isHostedToolStatus) {
                        insertIndex += 1
                    }
                    parts.add(insertIndex, part)
                } else {
                    parts += part
                }
            }
            continue
        }
        val matchIndex = parts.indexOfFirst {
            it.type == part.type && part.callId != null && it.callId == part.callId
        }
        if (matchIndex >= 0) {
            parts[matchIndex] = part
        } else {
            parts += part
        }
    }
    return aggregateTurnParts(parts)
}

private fun aggregateTurnParts(parts: List<AgentPart>): List<AgentPart> {
    val thinkingText = StringBuilder()
    val bodyText = StringBuilder()
    val hostedStatuses = mutableListOf<AgentPart>()
    val toolCalls = mutableListOf<AgentPart>()
    val otherParts = mutableListOf<AgentPart>()
    for (part in parts) {
        when {
            part.isThinking -> thinkingText.append(part.text.orEmpty())
            part.isHostedToolStatus -> {
                val index = hostedStatuses.indexOfFirst { matchesHostedToolStatus(it, part) }
                if (index >= 0) hostedStatuses[index] = part else hostedStatuses += part
            }
            part.isToolCall -> toolCalls += part
            part.isText -> bodyText.append(part.text.orEmpty())
            else -> otherParts += part
        }
    }
    return buildList {
        if (thinkingText.isNotEmpty()) add(AgentPart(type = "thinking", text = thinkingText.toString()))
        addAll(hostedStatuses)
        addAll(toolCalls)
        if (bodyText.isNotEmpty()) add(AgentPart(type = "text", text = bodyText.toString()))
        addAll(otherParts)
    }
}

internal fun normalizePersistedEvents(events: List<AgentEvent>): List<AgentEvent> =
    events.map(::normalizeCompletedEvent)

internal fun upsertEarlyToolResult(
    current: List<AgentEarlyToolResult>,
    incoming: AgentEarlyToolResult,
): List<AgentEarlyToolResult> {
    if (incoming.callId.isBlank()) return current
    val index = current.indexOfFirst {
        it.callId == incoming.callId && it.invocationId == incoming.invocationId
    }
    if (index >= 0) {
        return current.toMutableList().also { it[index] = incoming }
    }
    return current + incoming
}

private fun normalizeCompletedEvent(event: AgentEvent): AgentEvent {
    if (event.partial || event.isUser) return event
    return event.copy(parts = aggregateTurnParts(event.parts))
}

private fun completeResponseEvent(current: AgentEvent, incoming: AgentEvent): AgentEvent {
    val parts = incoming.parts.toMutableList()
    current.parts.filter { it.isHostedToolStatus }.forEach { status ->
        if (parts.none { matchesHostedToolStatus(it, status) }) {
            parts += status.copy(status = "completed")
        }
    }
    return normalizeCompletedEvent(incoming.copy(id = current.id, parts = parts))
}

// After a full duplicate/response lookup has verified the tail, subsequent deltas
// with the same identity share an immutable prefix. Never chain list wrappers.
internal class StreamingEvents(
    val history: List<AgentEvent>,
    private val tail: AgentEvent,
    private val checkedId: String?,
    private val checkedInvocation: String?,
) : AbstractList<AgentEvent>(), RandomAccess {
    override val size = history.size + 1
    override fun get(index: Int) = if (index == history.size) tail else history[index]

    fun appendDelta(delta: AgentEvent): StreamingEvents? {
        if (delta.id != checkedId || delta.invocationId != checkedInvocation || !sameResponse(tail, delta)) return null
        return StreamingEvents(history, mergePartial(tail, delta), checkedId, checkedInvocation)
    }
}

private fun mergePartial(current: AgentEvent, incoming: AgentEvent): AgentEvent {
    val old = current.parts.singleOrNull()
    val delta = incoming.parts.singleOrNull()
    val parts = if (old?.isText == true && delta?.isText == true && delta.callId == null && !delta.text.isNullOrEmpty()) {
        val body = old.text.orEmpty()
        listOf(AgentPart(type = "text", text = buildString(body.length + delta.text.length) {
            append(body)
            append(delta.text)
        }))
    } else mergeParts(current.parts, incoming.parts)
    return current.copy(
        parts = parts,
        partial = true,
        timestamp = incoming.timestamp ?: current.timestamp,
        usage = incoming.usage ?: current.usage,
        error = incoming.error ?: current.error,
        local = false,
    )
}

internal fun mergeIncomingEvent(
    currentEvents: List<AgentEvent>,
    incoming: AgentEvent,
): List<AgentEvent> {
    if (incoming.reset) {
        return currentEvents.filterNot { it.partial && sameResponse(it, incoming) }
    }
    if (incoming.partial && currentEvents is StreamingEvents) {
        currentEvents.appendDelta(incoming)?.let { return it }
    }
    val duplicateIndex = currentEvents.indexOfFirst {
        it.id != null && it.id == incoming.id &&
            !(it.partial && incoming.partial && sameResponse(it, incoming))
    }
    if (duplicateIndex >= 0) {
        val current = currentEvents[duplicateIndex]
        if (current.partial && !incoming.partial) {
            return currentEvents.toMutableList().also {
                it[duplicateIndex] = completeResponseEvent(current, incoming)
            }
        }
        if (!current.partial && !incoming.partial && !incoming.responseId.isNullOrEmpty()) {
            val completed = incoming.parts.firstOrNull { it.isCompaction && it.status == "completed" }
            val storedIndex = current.parts.indexOfFirst { it.isCompaction && it.status == "completed" }
            if (completed != null && storedIndex >= 0) {
                // Keep the history position; replay links the durable ID to the live attempt.
                val parts = current.parts.toMutableList()
                val stored = parts[storedIndex]
                val liveDetails = completed.result as? JsonObject
                parts[storedIndex] = stored.copy(
                    text = stored.text?.takeIf { it.isNotEmpty() } ?: completed.text,
                    result = if (liveDetails == null) stored.result else {
                        JsonObject((stored.result as? JsonObject).orEmpty() + liveDetails)
                    },
                )
                return currentEvents.mapIndexedNotNull { index, event ->
                    when {
                        index == duplicateIndex -> current.copy(
                            responseId = incoming.responseId,
                            invocationId = incoming.invocationId ?: current.invocationId,
                            parts = parts,
                        )
                        event.partial && sameResponse(event, incoming) -> null
                        else -> event
                    }
                }
            }
        }
        return currentEvents
    }

    val responseIndex = currentEvents.indexOfFirst { sameResponse(it, incoming) }
    if (responseIndex >= 0) {
        val current = currentEvents[responseIndex]
        if (!current.partial && incoming.partial) return currentEvents
        val merged = if (incoming.partial) mergePartial(current, incoming) else completeResponseEvent(current, incoming)
        if (incoming.partial && responseIndex == currentEvents.lastIndex) {
            val history = (currentEvents as? StreamingEvents)?.history ?: currentEvents.subList(0, responseIndex)
            return StreamingEvents(history, merged, incoming.id, incoming.invocationId)
        }
        return currentEvents.toMutableList().also { it[responseIndex] = merged }
    }

    if (isUserEvent(incoming)) {
        val incomingText = eventText(incoming).trim()
        val incomingImages = incoming.parts.filter { it.isImage }.map { "${it.name}|${it.mimeType}" }
        val incomingFiles = incoming.parts.filter { it.isFile }.map { "${it.name}|${it.mimeType}" }
        val optimisticIndex = currentEvents.indexOfLast {
            it.local && isUserEvent(it) && eventText(it).trim() == incomingText &&
                it.parts.filter { part -> part.isImage }.map { part -> "${part.name}|${part.mimeType}" } == incomingImages &&
                it.parts.filter { part -> part.isFile }.map { part -> "${part.name}|${part.mimeType}" } == incomingFiles
        }
        if (optimisticIndex >= 0) {
            return currentEvents.toMutableList().also { it[optimisticIndex] = incoming }
        }
    }

    return currentEvents + normalizeCompletedEvent(incoming)
}

internal fun formatSessionTime(value: String?, now: Long = System.currentTimeMillis()): String {
    if (value.isNullOrBlank()) return ""
    val time = runCatching {
        val parser = SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss", Locale.US)
        parser.timeZone = TimeZone.getTimeZone("UTC")
        val text = value.substringBefore('.').ifBlank { value }
        parser.parse(text)?.time
    }.getOrNull() ?: return ""
    val elapsed = now - time
    if (elapsed in 0 until 60_000) return "刚刚"
    if (elapsed in 0 until 60 * 60_000) return "${(elapsed / 60_000).coerceAtLeast(1)} 分钟前"
    val sameDay = run {
        val fmt = SimpleDateFormat("yyyyMMdd", Locale.US)
        fmt.format(Date(time)) == fmt.format(Date(now))
    }
    return if (sameDay) {
        SimpleDateFormat("HH:mm", Locale.US).format(Date(time))
    } else {
        SimpleDateFormat("M月d日", Locale.US).format(Date(time))
    }
}
