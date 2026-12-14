package com.anonymous.stocknative.nativeapp.feature.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.core.agent.AGENT_MODEL_DEEPSEEK
import com.anonymous.stocknative.nativeapp.core.agent.AgentChatModel
import com.anonymous.stocknative.nativeapp.core.agent.AgentProviderCatalogResponse
import com.anonymous.stocknative.nativeapp.core.agent.AgentRepository
import com.anonymous.stocknative.nativeapp.core.agent.BUILTIN_TUKA_TARGET_ID
import com.anonymous.stocknative.nativeapp.core.agent.FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS
import com.anonymous.stocknative.nativeapp.core.agent.TukaCapabilitiesResponse
import com.anonymous.stocknative.nativeapp.core.agent.TukaConnectionState
import com.anonymous.stocknative.nativeapp.core.agent.TukaTarget
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetHealth
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetStore
import com.anonymous.stocknative.nativeapp.core.agent.shouldRefreshOnlineHealth
import com.anonymous.stocknative.nativeapp.core.agent.tukaTargetHealthKey
import com.anonymous.stocknative.nativeapp.core.data.AppPreferences
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.data.AuthState
import com.anonymous.stocknative.nativeapp.core.data.HomeTab
import com.anonymous.stocknative.nativeapp.core.model.AppReleaseCheckResult
import com.anonymous.stocknative.nativeapp.core.update.AppUpdateChecker
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class SettingsUiState(
    val homeTab: HomeTab = HomeTab.Realtime,
    val activeTarget: TukaTarget = TukaTarget(
        id = BUILTIN_TUKA_TARGET_ID,
        name = "云端 Tuka（默认）",
        baseUrl = "",
        token = "",
        isBuiltIn = true,
    ),
    val targets: List<TukaTarget> = emptyList(),
    val targetHealthById: Map<String, TukaTargetHealth> = emptyMap(),
    val targetConnectionState: TukaConnectionState = TukaConnectionState.CHECKING,
    val targetConnectionMessage: String? = null,
    val loggingOut: Boolean = false,
    val accountError: String? = null,
    val checkingUpdate: Boolean = false,
    val updateError: String? = null,
    val updateInfo: AppReleaseCheckResult? = null,
    val defaultModel: String = AGENT_MODEL_DEEPSEEK,
    /** 模型目录来自 Tuka `/api/chat/models`；加载前只兜底 DeepSeek。 */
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
            activeTarget = targetStore.currentTarget(),
            targets = targetStore.state.value.targets,
        ),
    )
    val uiState: StateFlow<SettingsUiState> = _uiState.asStateFlow()

    private var lastTargetSignature: String = ""
    private var targetRefreshStartedAtMs: Long = 0L
    private var targetHealthJob: Job? = null
    private var modelLoadJob: Job? = null
    private var modelCatalogJob: Job? = null
    private var feishuLoadJob: Job? = null
    private var probeAllTargetsJob: Job? = null

    init {
        viewModelScope.launch {
            agentRepository.targetHealth.collect { healthMap ->
                _uiState.update { it.copy(targetHealthById = healthMap) }
                val active = targetStore.currentTarget()
                val expectedSig = lastTargetSignature
                if (expectedSig.isEmpty()) return@collect
                if (active.usesMobileSessionAuth && authManager.state.value.loading) return@collect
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
                        checkingUpdate = checker.checking,
                        updateInfo = checker.info,
                        updateError = checker.error,
                    )
                }
            }
        }
        viewModelScope.launch {
            combine(targetStore.state, authManager.state) { targetState, authState ->
                targetState to authState
            }.collect { (targetState, authState) ->
                val active = targetState.activeTarget
                _uiState.update {
                    it.copy(
                        activeTarget = active,
                        targets = targetState.targets,
                    )
                }
                val sig = targetSignature(active, authState)
                if (sig != lastTargetSignature) {
                    lastTargetSignature = sig
                    refreshActiveTarget(active, authState, sig)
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
        authState: AuthState,
        expectedSig: String,
    ) {
        targetHealthJob?.cancel()
        modelLoadJob?.cancel()
        modelCatalogJob?.cancel()
        modelCatalogJob = null
        feishuLoadJob?.cancel()
        probeAllTargetsJob?.cancel()
        probeAllTargetsJob = null
        targetRefreshStartedAtMs = System.currentTimeMillis()
        val awaitingAuth = target.usesMobileSessionAuth && authState.loading
        val needsLogin = target.usesMobileSessionAuth && !authState.loading && !isLoggedIn(authState)
        val accessible = target.isConfigured && !awaitingAuth && !needsLogin
        _uiState.update {
            it.copy(
                targetConnectionState = when {
                    awaitingAuth -> TukaConnectionState.CHECKING
                    needsLogin -> TukaConnectionState.AUTH_ERROR
                    !target.isConfigured -> TukaConnectionState.OFFLINE
                    else -> TukaConnectionState.CHECKING
                },
                targetConnectionMessage = when {
                    needsLogin -> "请先登录账号后再使用云端默认 Tuka"
                    !target.isConfigured -> "尚未配置有效的 Tuka 地址或 Token"
                    else -> null
                },
                defaultModel = AGENT_MODEL_DEEPSEEK,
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
        val authState = authManager.state.value
        val sig = targetSignature(target, authState)
        lastTargetSignature = sig
        refreshActiveTarget(target, authState, sig)
    }

    fun probeAllTargets() {
        val targets = targetStore.state.value.targets
        if (targets.isEmpty()) return
        probeAllTargetsJob?.cancel()
        probeAllTargetsJob = viewModelScope.launch {
            agentRepository.probeAllTargets(targets)
        }
    }

    fun cancelProbeAllTargets() {
        probeAllTargetsJob?.cancel()
        probeAllTargetsJob = null
    }

    private fun isLoggedIn(authState: AuthState = authManager.state.value): Boolean =
        !authState.token.isNullOrBlank() && authState.user != null

    private fun canAccessCurrentTarget(
        target: TukaTarget = targetStore.currentTarget(),
        authState: AuthState = authManager.state.value,
    ): Boolean = target.isConfigured && (!target.usesMobileSessionAuth || (!authState.loading && isLoggedIn(authState)))

    private fun targetSignature(target: TukaTarget, authState: AuthState): String =
        if (target.usesMobileSessionAuth) {
            val authPart = when {
                authState.loading -> "loading"
                isLoggedIn(authState) -> "user:${authState.user?.id}"
                else -> "anonymous"
            }
            "${target.id}|${target.baseUrl}|$authPart"
        } else {
            "${target.id}|${target.baseUrl}|${target.token}"
        }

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
        if ((!force && _uiState.value.modelLoading) || !canAccessCurrentTarget()) return
        val expectedSig = lastTargetSignature
        val target = targetStore.currentTarget()
        modelLoadJob?.cancel()
        modelLoadJob = viewModelScope.launch {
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
                            availableModels = settings.models.ifEmpty { it.availableModels },
                            defaultChatModel = choice,
                            selectedChatModelId = choice?.id.orEmpty(),
                            selectedThinkingLevel = choice?.thinkingLevel?.takeIf { level -> level.isNotBlank() } ?: "high",
                            modelLoading = false,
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
                    val choice = settings.chatModelFor(settings.defaultModel)
                    _uiState.update {
                        it.copy(
                            defaultModel = settings.defaultModel,
                            availableModels = settings.models.ifEmpty { it.availableModels },
                            defaultChatModel = choice,
                            selectedChatModelId = choice?.id.orEmpty(),
                            selectedThinkingLevel = choice?.thinkingLevel?.takeIf { level -> level.isNotBlank() } ?: "high",
                            modelCatalog = null,
                            catalogError = null,
                            modelSaving = false,
                        )
                    }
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
        modelCatalogJob?.cancel()
        modelCatalogJob = viewModelScope.launch {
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
                    if (lastTargetSignature != expectedSig) return@onFailure
                    _uiState.update {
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
            ?: state.selectedThinkingLevel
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
        if ((!force && _uiState.value.feishuLoading) || !canAccessCurrentTarget()) return
        val expectedSig = lastTargetSignature
        feishuLoadJob?.cancel()
        feishuLoadJob = viewModelScope.launch {
            _uiState.update { it.copy(feishuLoading = true, feishuError = null) }
            val result = try {
                Result.success(agentRepository.getFeishuBind())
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
        viewModelScope.launch {
            _uiState.update { it.copy(feishuUnbinding = true, feishuError = null) }
            runCatching { agentRepository.unbindFeishu() }
                .onSuccess {
                    _uiState.update {
                        it.copy(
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

    fun checkUpdate() {
        appUpdateChecker.checkNow()
    }
}
