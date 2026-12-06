package com.anonymous.stocknative.nativeapp.feature.settings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.core.agent.AGENT_MODEL_DEEPSEEK
import com.anonymous.stocknative.nativeapp.core.agent.AgentRepository
import com.anonymous.stocknative.nativeapp.core.agent.BUILTIN_TUKA_TARGET_ID
import com.anonymous.stocknative.nativeapp.core.agent.TukaCapabilitiesResponse
import com.anonymous.stocknative.nativeapp.core.agent.TukaTarget
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetStore
import com.anonymous.stocknative.nativeapp.core.data.AppPreferences
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.data.AuthState
import com.anonymous.stocknative.nativeapp.core.data.HomeTab
import com.anonymous.stocknative.nativeapp.core.model.AppReleaseCheckResult
import com.anonymous.stocknative.nativeapp.core.update.AppUpdateChecker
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

    init {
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
                    _uiState.update {
                        it.copy(
                            modelError = null,
                            feishuError = null,
                            feishuBound = false,
                            feishuOpenId = null,
                            feishuBoundAt = null,
                        )
                    }
                    if (canAccessCurrentTarget(active, authState)) {
                        loadDefaultModel()
                        loadFeishuBind()
                    }
                }
            }
        }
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

    fun loadDefaultModel() {
        if (_uiState.value.modelLoading || !canAccessCurrentTarget()) return
        val expectedSig = lastTargetSignature
        viewModelScope.launch {
            _uiState.update { it.copy(modelLoading = true, modelError = null) }
            runCatching { agentRepository.getSettings() }
                .onSuccess { settings ->
                    if (lastTargetSignature != expectedSig) return@onSuccess
                    _uiState.update {
                        it.copy(
                            defaultModel = settings.defaultModel,
                            availableModels = settings.models.ifEmpty { it.availableModels },
                            modelLoading = false,
                        )
                    }
                }
                .onFailure { error ->
                    if (lastTargetSignature != expectedSig) return@onFailure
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
                    _uiState.update {
                        it.copy(
                            defaultModel = settings.defaultModel,
                            availableModels = settings.models.ifEmpty { it.availableModels },
                            modelSaving = false,
                        )
                    }
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(modelSaving = false, modelError = error.message ?: "保存默认模型失败")
                    }
                }
        }
    }

    fun loadFeishuBind() {
        if (_uiState.value.feishuLoading || !canAccessCurrentTarget()) return
        val expectedSig = lastTargetSignature
        viewModelScope.launch {
            _uiState.update { it.copy(feishuLoading = true, feishuError = null) }
            runCatching { agentRepository.getFeishuBind() }
                .onSuccess { status ->
                    if (lastTargetSignature != expectedSig) return@onSuccess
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
                    if (lastTargetSignature != expectedSig) return@onFailure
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
