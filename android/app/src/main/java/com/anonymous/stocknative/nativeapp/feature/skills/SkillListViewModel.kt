package com.anonymous.stocknative.nativeapp.feature.skills

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.core.agent.AgentRepository
import com.anonymous.stocknative.nativeapp.core.agent.AgentSkillDetail
import com.anonymous.stocknative.nativeapp.core.agent.AgentSkillMetadata
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class SkillListUiState(
    val loading: Boolean = false,
    val error: String? = null,
    val skills: List<AgentSkillMetadata> = emptyList(),
    val loaded: Boolean = false,
    /** 展开的技能名;详情懒加载后缓存在 details。 */
    val expandedName: String? = null,
    val details: Map<String, AgentSkillDetail> = emptyMap(),
    val detailError: String? = null,
)

/** 自定义技能只读列表:数据来自 stock-mobile-api 的只读转发接口。 */
class SkillListViewModel(
    private val authManager: AuthManager,
    private val agentRepository: AgentRepository,
) : ViewModel() {
    private val _uiState = MutableStateFlow(SkillListUiState())
    val uiState: StateFlow<SkillListUiState> = _uiState.asStateFlow()

    fun load(force: Boolean = false) {
        val state = _uiState.value
        if (state.loading || (state.loaded && !force)) return
        if (authManager.state.value.token.isNullOrBlank()) return
        viewModelScope.launch {
            _uiState.update { it.copy(loading = true, error = null) }
            runCatching { agentRepository.listSkills() }
                .onSuccess { response ->
                    _uiState.update {
                        it.copy(loading = false, loaded = true, skills = response.skills)
                    }
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(loading = false, error = error.message ?: "加载技能列表失败")
                    }
                }
        }
    }

    fun toggleDetail(name: String) {
        val state = _uiState.value
        if (state.expandedName == name) {
            _uiState.update { it.copy(expandedName = null, detailError = null) }
            return
        }
        _uiState.update { it.copy(expandedName = name, detailError = null) }
        if (state.details.containsKey(name)) return
        viewModelScope.launch {
            runCatching { agentRepository.getSkill(name) }
                .onSuccess { response ->
                    val detail = response.skill ?: return@onSuccess
                    _uiState.update {
                        it.copy(details = it.details + (name to detail))
                    }
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(detailError = error.message ?: "加载技能详情失败")
                    }
                }
        }
    }
}
