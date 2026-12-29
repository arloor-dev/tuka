package com.arloor.tuka.feature.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.arloor.tuka.core.agent.AGENT_MODEL_DEEPSEEK
import com.arloor.tuka.core.agent.AgentChatModel
import com.arloor.tuka.core.agent.AgentProviderCatalogResponse
import com.arloor.tuka.core.agent.AgentRepository
import com.arloor.tuka.core.agent.FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS
import com.arloor.tuka.core.agent.TukaCapabilitiesResponse
import com.arloor.tuka.core.agent.TukaConnectionState
import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.core.agent.TukaTargetHealth
import com.arloor.tuka.core.agent.TukaTargetStore
import com.arloor.tuka.core.agent.unconfiguredTukaTarget
import com.arloor.tuka.core.agent.shouldRefreshOnlineHealth
import com.arloor.tuka.core.agent.tukaTargetHealthKey
import com.arloor.tuka.core.data.AppPreferences
import com.arloor.tuka.core.data.AuthManager
import com.arloor.tuka.core.data.HomeTab
import com.arloor.tuka.core.model.AppReleaseCheckResult
import com.arloor.tuka.core.update.AppUpdateChecker
import com.arloor.tuka.core.update.UpdateChannel
import com.arloor.tuka.feature.PageRead
import com.arloor.tuka.feature.ReadIntent
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class SettingsUiState(
    val homeTab: HomeTab = HomeTab.Realtime,
    val activeTarget: TukaTarget = unconfiguredTukaTarget(),
    val targets: List<TukaTarget> = emptyList(),
    val targetHealthById: Map<String, TukaTargetHealth> = emptyMap(),
    val targetConnectionState: TukaConnectionState = TukaConnectionState.CHECKING,
    val targetConnectionMessage: String? = null,
    val loggingOut: Boolean = false,
    val accountError: String? = null,
    val updateChannel: UpdateChannel = UpdateChannel.Stable,
    val checkingUpdate: Boolean = false,
    val updateError: String? = null,
    val updateInfo: AppReleaseCheckResult? = null,
    val defaultModel: String = AGENT_MODEL_DEEPSEEK,
    /** 模型目录来自 Tuka `/api/chat/models`；加载前只兜底 DeepSeek。 */
    val modelNames: Map<String, String> = emptyMap(),
    val availableModels: List<String> = listOf(AGENT_MODEL_DEEPSEEK),
    val modelLoading: Boolean = false,
    val modelSaving: Boolean = false,
    val modelError: String? = null,
    val defaultChatModel: AgentChatModel? = null,
    val selectedChatModelId: String = "",
    val selectedThinkingLevel: String = "high",
    val modelCatalog: AgentProviderCatalogResponse? = null,
    val catalogLoading: Boolean = false,
    val catalogError: String? = null,
    val feishuLoading: Boolean = false,
    val feishuBound: Boolean = false,
    val feishuOpenId: String? = null,
    val feishuBoundAt: String? = null,
    val feishuUnbinding: Boolean = false,
    val feishuError: String? = null,
)

class SettingsViewModel(
    private val authManager: AuthManager,
    private val targetStore: TukaTargetStore,
    private val agentRepository: AgentRepository,
    private val appUpdateChecker: AppUpdateChecker,
    private val appPreferences: AppPreferences,
) : ViewModel() {
    private val _uiState = MutableStateFlow(
        SettingsUiState(
            homeTab = appPreferences.homeTab,
            updateChannel = appUpdateChecker.state.value.channel,
            activeTarget = targetStore.currentTarget(),
            targets = targetStore.state.value.targets,
        ),
    )
    val uiState: StateFlow<SettingsUiState> = _uiState.asStateFlow()

    private var lastTargetSignature: String = ""
    private var targetRefreshStartedAtMs: Long = 0L
    private var targetHealthJob: Job? = null
    private val defaultRead = PageRead<TukaTarget>()
    private val catalogRead = PageRead<Pair<TukaTarget, String>>()
    private val bindRead = PageRead<TukaTarget>()
    private val targetProbes = PageRead<List<TukaTarget>>()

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
                if (checkedAt != null && checkedAt < targetRefreshStartedAtMs) return@collect
                applyTargetHealth(activeHealth, expectedSig)
            }
        }
        viewModelScope.launch {
            appUpdateChecker.state.collect { checker ->
                _uiState.update {
                    it.copy(
                        updateChannel = checker.channel,
                        checkingUpdate = checker.checking,
                        updateInfo = checker.info,
                        updateError = checker.error,
                    )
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
                val sig = targetSignature(active)
                if (sig != lastTargetSignature) {
                    lastTargetSignature = sig
                    refreshActiveTarget(active, sig)
                }
            }
        }
    }

    private fun applyTargetHealth(health: TukaTargetHealth, expectedSig: String) {
        if (lastTargetSignature != expectedSig) return
        val wasOnline = _uiState.value.targetConnectionState == TukaConnectionState.ONLINE
        _uiState.update {
            it.copy(
                targetConnectionState = health.state,
                targetConnectionMessage = health.message,
            )
        }
        if (health.state == TukaConnectionState.ONLINE && !wasOnline) {
            loadDefaultModel(force = true)
            loadFeishuBind(force = true)
        }
    }

    private fun refreshActiveTarget(
        target: TukaTarget,
        expectedSig: String,
    ) {
        targetHealthJob?.cancel()
        defaultRead.cancel()
        catalogRead.cancel()
        bindRead.cancel()
        targetProbes.cancel()
        targetRefreshStartedAtMs = System.currentTimeMillis()
        val accessible = target.isConfigured
        _uiState.update {
            it.copy(
                targetConnectionState = if (accessible) TukaConnectionState.CHECKING else TukaConnectionState.OFFLINE,
                targetConnectionMessage = when {
                    !target.isConfigured && target.baseUrl.isBlank() -> "尚未配置 Tuka 目标，请添加连接目标"
                    !target.isConfigured -> "尚未配置有效的 Tuka 地址或 Token"
                    else -> null
                },
                defaultModel = AGENT_MODEL_DEEPSEEK,
                modelNames = emptyMap(),
                availableModels = listOf(AGENT_MODEL_DEEPSEEK),
                modelLoading = false,
                modelSaving = false,
                modelError = null,
                defaultChatModel = null,
                selectedChatModelId = "",
                selectedThinkingLevel = "high",
                modelCatalog = null,
                catalogLoading = false,
                catalogError = null,
                feishuLoading = false,
                feishuError = null,
                feishuBound = false,
                feishuOpenId = null,
                feishuBoundAt = null,
            )
        }
        if (!accessible) return

        val recentOnline = agentRepository.getTargetHealth(target)?.takeIf { health ->
            health.state == TukaConnectionState.ONLINE &&
                !shouldRefreshOnlineHealth(
                    lastCheckedAtMs = health.checkedAtMs,
                    minAgeMs = FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
                )
        }
        if (recentOnline != null) {
            applyTargetHealth(recentOnline, expectedSig)
            return
        }

        targetHealthJob = viewModelScope.launch {
            val health = try {
                agentRepository.probeTargetHealth(target, markChecking = true)
            } catch (cancel: CancellationException) {
                throw cancel
            }
            applyTargetHealth(health, expectedSig)
        }
    }

    fun onForeground() {
        val target = targetStore.currentTarget()
        val expectedSig = lastTargetSignature
        if (expectedSig.isEmpty() || !canAccessCurrentTarget(target)) return
        if (targetHealthJob?.isActive == true) return
        val lastCheckedAt = agentRepository.getTargetHealth(target)?.checkedAtMs
        if (!shouldRefreshOnlineHealth(lastCheckedAt, minAgeMs = FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS)) {
            return
        }
        targetHealthJob = viewModelScope.launch {
            val health = try {
                agentRepository.probeTargetHealth(target, markChecking = false)
            } catch (cancel: CancellationException) {
                throw cancel
            }
            applyTargetHealth(health, expectedSig)
        }
    }

    fun retryActiveTarget() {
        val target = targetStore.currentTarget()
        val sig = targetSignature(target)
        lastTargetSignature = sig
        refreshActiveTarget(target, sig)
    }

    fun probeAllTargets() {
        val targets = targetStore.state.value.targets
        if (targets.isEmpty()) return
        targetProbes.launch(viewModelScope, targets) {
            agentRepository.probeAllTargets(targets)
        }
    }

    fun cancelProbeAllTargets() {
        targetProbes.cancel()
    }

    private fun canAccessCurrentTarget(
        target: TukaTarget = targetStore.currentTarget(),
    ): Boolean = target.isConfigured

    private fun targetSignature(target: TukaTarget): String =
        "${target.id}|${target.baseUrl}|${target.token}"

    fun selectTarget(targetId: String) {
        if (targetId == targetStore.currentTarget().id) {
            if (_uiState.value.targetConnectionState != TukaConnectionState.ONLINE) {
                retryActiveTarget()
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

    fun setHomeTab(tab: HomeTab) {
        appPreferences.homeTab = tab
        _uiState.update { it.copy(homeTab = tab) }
    }

    fun loadDefaultModel(force: Boolean = false) {
        if (!canAccessCurrentTarget()) return
        val expectedSig = lastTargetSignature
        val target = targetStore.currentTarget()
        val intent = if (force) ReadIntent.RELOAD else ReadIntent.READ
        defaultRead.launch(viewModelScope, target, intent) {
            _uiState.update { it.copy(modelLoading = true, modelError = null) }
            val result = try {
                Result.success(agentRepository.getSettings(target = target))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Result.failure(err)
            }
            if (lastTargetSignature != expectedSig) return@launch
            result
                .onSuccess { settings ->
                    val choice = settings.chatModelFor(settings.defaultModel)
                    _uiState.update {
                        it.copy(
                            defaultModel = settings.defaultModel,
                            availableModels = settings.models,
                            modelNames = settings.modelInfos.filter { info -> info.displayName.isNotBlank() }.associate { info -> info.name to info.displayName },
                            defaultChatModel = choice,
                            selectedChatModelId = choice?.id.orEmpty(),
                            selectedThinkingLevel = choice?.thinkingLevel?.takeIf { level -> level.isNotBlank() } ?: "high",
                            modelCatalog = null,
                            modelLoading = false,
                            modelError = if (settings.models.isEmpty()) "请在桌面端配置模型连接" else null,
                        )
                    }
                    loadModelCatalog(settings.defaultModel, target)
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(modelLoading = false, modelError = error.message ?: "加载默认模型失败")
                    }
                }
        }
    }

    fun setDefaultModel(model: String) {
        val state = _uiState.value
        if (state.modelSaving || model !in state.availableModels || model == state.defaultModel) return
        viewModelScope.launch {
            _uiState.update { it.copy(modelSaving = true, modelError = null) }
            runCatching { agentRepository.updateDefaultModel(model) }
                .onSuccess { settings ->
                    if (state.activeTarget != _uiState.value.activeTarget) return@onSuccess
                    defaultRead.cancel()
                    val choice = settings.chatModelFor(settings.defaultModel)
                    _uiState.update {
                        it.copy(
                            defaultModel = settings.defaultModel,
                            availableModels = settings.models,
                            modelNames = settings.modelInfos.filter { info -> info.displayName.isNotBlank() }.associate { info -> info.name to info.displayName },
                            defaultChatModel = choice,
                            selectedChatModelId = choice?.id.orEmpty(),
                            selectedThinkingLevel = choice?.thinkingLevel?.takeIf { level -> level.isNotBlank() } ?: "high",
                            modelCatalog = null,
                            catalogError = null,
                            modelLoading = false,
                            modelSaving = false,
                        )
                    }
                    catalogRead.cancel()
                    loadModelCatalog(settings.defaultModel)
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(modelSaving = false, modelError = error.message ?: "保存默认模型失败")
                    }
                }
        }
    }

    fun loadModelCatalog(
        provider: String = _uiState.value.defaultModel,
        target: TukaTarget = targetStore.currentTarget(),
    ) {
        if (provider.isBlank()) return
        val expectedSig = lastTargetSignature
        catalogRead.launch(viewModelScope, target to provider) {
            _uiState.update { it.copy(catalogLoading = true, catalogError = null) }
            runCatching { agentRepository.getModelCatalog(provider, target) }
                .onSuccess { catalog ->
                    if (lastTargetSignature != expectedSig) return@onSuccess
                    _uiState.update { current ->
                        if (current.defaultModel != provider) return@update current
                        current.copy(
                            modelCatalog = catalog,
                            catalogLoading = false,
                        )
                    }
                }
                .onFailure { error ->
                    if (lastTargetSignature != expectedSig || error is CancellationException) return@onFailure
                    _uiState.update {
                        if (it.defaultModel != provider) return@update it
                        it.copy(
                            modelCatalog = null,
                            catalogLoading = false,
                            catalogError = error.message ?: "加载模型目录失败",
                        )
                    }
                }
        }
    }

    fun setChatModel(modelId: String) {
        val state = _uiState.value
        if (state.modelSaving || modelId.isBlank()) return
        val option = state.modelCatalog?.models?.firstOrNull { it.id == modelId }
        val level = option?.defaultThinking?.takeIf { it.isNotBlank() }
            ?: if (state.defaultModel.startsWith("responses-")) "auto" else state.selectedThinkingLevel
        persistModelChoice(modelId, level)
    }

    fun setThinkingLevel(level: String) {
        val state = _uiState.value
        if (state.modelSaving || level.isBlank() || state.selectedChatModelId.isBlank()) return
        persistModelChoice(state.selectedChatModelId, level)
    }

    private fun persistModelChoice(modelId: String, thinkingLevel: String) {
        val provider = _uiState.value.defaultModel
        val expectedSig = lastTargetSignature
        viewModelScope.launch {
            _uiState.update { it.copy(modelSaving = true, modelError = null) }
            runCatching {
                agentRepository.updateModelChoice(
                    provider = provider,
                    model = modelId,
                    thinkingLevel = thinkingLevel,
                )
            }
                .onSuccess { settings ->
                    if (lastTargetSignature != expectedSig) return@onSuccess
                    val choice = settings.chatModelFor(settings.defaultModel)
                    _uiState.update {
                        it.copy(
                            modelNames = settings.modelInfos.filter { info -> info.displayName.isNotBlank() }.associate { info -> info.name to info.displayName },
                            defaultChatModel = choice,
                            selectedChatModelId = choice?.id ?: modelId,
                            selectedThinkingLevel = choice?.thinkingLevel ?: thinkingLevel,
                            modelSaving = false,
                        )
                    }
                }
                .onFailure { error ->
                    if (lastTargetSignature != expectedSig) return@onFailure
                    _uiState.update {
                        it.copy(
                            modelSaving = false,
                            modelError = error.message ?: "保存模型设置失败",
                        )
                    }
                }
        }
    }

    fun loadFeishuBind(force: Boolean = false) {
        if (!canAccessCurrentTarget()) return
        val expectedSig = lastTargetSignature
        val target = targetStore.currentTarget()
        val intent = if (force) ReadIntent.RELOAD else ReadIntent.READ
        bindRead.launch(viewModelScope, target, intent) {
            _uiState.update { it.copy(feishuLoading = true, feishuError = null) }
            val result = try {
                Result.success(agentRepository.getFeishuBind(target))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Result.failure(err)
            }
            if (lastTargetSignature != expectedSig) return@launch
            result
                .onSuccess { status ->
                    _uiState.update {
                        it.copy(
                            feishuLoading = false,
                            feishuBound = status.bound,
                            feishuOpenId = status.openId?.takeIf { id -> id.isNotBlank() },
                            feishuBoundAt = status.boundAt?.takeIf { at -> at.isNotBlank() },
                        )
                    }
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(feishuLoading = false, feishuError = error.message ?: "加载飞书绑定状态失败")
                    }
                }
        }
    }

    fun unbindFeishu() {
        if (_uiState.value.feishuUnbinding) return
        val target = _uiState.value.activeTarget
        viewModelScope.launch {
            _uiState.update { it.copy(feishuUnbinding = true, feishuError = null) }
            runCatching { agentRepository.unbindFeishu() }
                .onSuccess {
                    if (target != _uiState.value.activeTarget) return@onSuccess
                    bindRead.cancel()
                    _uiState.update {
                        it.copy(
                            feishuLoading = false,
                            feishuUnbinding = false,
                            feishuBound = false,
                            feishuOpenId = null,
                            feishuBoundAt = null,
                        )
                    }
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(feishuUnbinding = false, feishuError = error.message ?: "解除飞书绑定失败")
                    }
                }
        }
    }

    fun logout() {
        viewModelScope.launch {
            _uiState.update { it.copy(loggingOut = true, accountError = null) }
            runCatching {
                authManager.logout()
            }.onSuccess {
                _uiState.update { it.copy(loggingOut = false, accountError = null) }
            }.onFailure { err ->
                _uiState.update {
                    it.copy(
                        loggingOut = false,
                        accountError = err.message ?: "退出登录失败",
                    )
                }
            }
        }
    }

    fun setUpdateChannel(channel: UpdateChannel) = appUpdateChecker.setChannel(channel)

    fun checkUpdate() {
        appUpdateChecker.checkNow()
    }
}
