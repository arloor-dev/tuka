package com.anonymous.stocknative.nativeapp.feature.memories

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.core.agent.AgentMemoryDraft
import com.anonymous.stocknative.nativeapp.core.agent.AgentMemoryNote
import com.anonymous.stocknative.nativeapp.core.agent.AgentRepository
import com.anonymous.stocknative.nativeapp.core.agent.agentMemoryBody
import com.anonymous.stocknative.nativeapp.core.agent.agentMemoryErrorMessage
import com.anonymous.stocknative.nativeapp.core.agent.agentMemoryPathForName
import com.anonymous.stocknative.nativeapp.core.agent.buildAgentMemoryContent
import com.anonymous.stocknative.nativeapp.core.agent.validateAgentMemoryDraft
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetStore
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.network.ApiException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class MemoryViewState(
    val note: AgentMemoryNote,
    val body: String? = null,
    val error: String? = null,
)

private data class CurrentMemory(val note: AgentMemoryNote, val body: String)

private class StaleMemoryException : Exception()

data class MemoryListUiState(
    val loading: Boolean = false,
    val loaded: Boolean = false,
    val enabled: Boolean = true,
    val error: String? = null,
    val actionError: String? = null,
    val notice: String? = null,
    val notes: List<AgentMemoryNote> = emptyList(),
    val category: String? = null,
    val query: String = "",
    val viewing: MemoryViewState? = null,
    val viewEpoch: Int = 0,
    val loadingPath: String? = null,
    val formOpen: Boolean = false,
    val formEpoch: Int = 0,
    val editingPath: String? = null,
    val editingRevision: String = "",
    val form: AgentMemoryDraft = emptyMemoryDraft(),
    val submitting: Boolean = false,
    val formError: String? = null,
    val deleteTarget: AgentMemoryNote? = null,
    val deleting: Boolean = false,
) {
    val visibleNotes: List<AgentMemoryNote>
        get() {
            val keyword = query.trim().lowercase()
            return notes
                .filter { category == null || it.category == category }
                .filter { note ->
                    keyword.isEmpty() ||
                        listOf(note.name, note.summary, note.scope).any { it.lowercase().contains(keyword) }
                }
                .sortedByDescending { it.updatedAt.orEmpty() }
        }
}

internal fun emptyMemoryDraft() = AgentMemoryDraft(
    name = "",
    summary = "",
    category = "preference",
    scope = "global",
    body = "",
)

class MemoryListViewModel(
    private val authManager: AuthManager,
    private val targetStore: TukaTargetStore,
    private val agentRepository: AgentRepository,
) : ViewModel() {
    private val _uiState = MutableStateFlow(MemoryListUiState())
    val uiState: StateFlow<MemoryListUiState> = _uiState.asStateFlow()
    private var loadJob: Job? = null
    private var viewJob: Job? = null
    private var memoryReadToken: Any? = null
    private var loadedTargetKey: String? = null

    init {
        viewModelScope.launch {
            targetStore.state.collect { state ->
                val active = state.activeTarget
                val key = "${active.id}|${active.baseUrl}|${active.token}"
                if (loadedTargetKey != null && loadedTargetKey != key) {
                    loadJob?.cancel()
                    viewJob?.cancel()
                    loadedTargetKey = key
                    _uiState.update {
                        MemoryListUiState(category = it.category)
                    }
                    load(force = true)
                } else if (loadedTargetKey == null) {
                    loadedTargetKey = key
                }
            }
        }
    }

    fun load(force: Boolean = false) {
        val state = _uiState.value
        if ((!force && state.loading) || (state.loaded && !force)) return
        val target = targetStore.currentTarget()
        val expectedKey = "${target.id}|${target.baseUrl}|${target.token}"
        if (!target.isConfigured) {
            _uiState.update { it.copy(loading = false, error = "尚未配置有效的 Tuka 连接目标") }
            return
        }
        val auth = authManager.state.value
        if (target.usesMobileSessionAuth && (auth.loading || auth.token.isNullOrBlank() || auth.user == null)) {
            _uiState.update { it.copy(loading = false, error = "请先登录账号后再使用云端默认 Tuka") }
            return
        }
        loadJob?.cancel()
        loadJob = viewModelScope.launch {
            _uiState.update { it.copy(loading = true, error = null) }
            val result = try {
                Result.success(agentRepository.listMemories())
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Result.failure(err)
            }
            if (loadedTargetKey != expectedKey) return@launch
            result
                .onSuccess { response ->
                    _uiState.update {
                        it.copy(loading = false, loaded = true, enabled = true, notes = response.notes)
                    }
                }
                .onFailure { error ->
                    val disabled = (error as? ApiException)?.statusCode == 503
                    _uiState.update {
                        it.copy(
                            loading = false,
                            loaded = disabled,
                            enabled = !disabled,
                            error = if (disabled) null else error.message ?: "长期记忆加载失败",
                        )
                    }
                }
        }
    }

    fun setCategory(category: String?) {
        _uiState.update { it.copy(category = category) }
    }

    fun setQuery(query: String) {
        _uiState.update { it.copy(query = query) }
    }

    fun openView(note: AgentMemoryNote) {
        // An edit owns its read; only a previous detail read can be replaced.
        if (_uiState.value.loadingPath != null && viewJob?.isActive != true) return
        viewJob?.cancel()
        _uiState.update {
            it.copy(
                viewing = MemoryViewState(note),
                viewEpoch = it.viewEpoch + 1,
                notice = null,
                actionError = null,
            )
        }
        val viewEpoch = _uiState.value.viewEpoch
        viewJob = viewModelScope.launch {
            val result = readCurrentMemory(note)
            _uiState.update { current ->
                val viewing = current.viewing
                if (current.viewEpoch != viewEpoch || viewing?.note?.path != note.path) return@update current
                result.fold(
                    onSuccess = { current.copy(viewing = MemoryViewState(it.note, it.body)) },
                    onFailure = { current.copy(viewing = viewing.copy(error = memoryError(it, "读取记忆失败"))) },
                )
            }
        }
    }

    fun closeView(viewEpoch: Int? = null) {
        // A delayed dismissal must neither close nor cancel the new detail.
        if (viewEpoch != null && _uiState.value.viewEpoch != viewEpoch) return
        val cancellingRead = viewJob?.isActive == true
        if (cancellingRead) memoryReadToken = null
        viewJob?.cancel()
        viewJob = null
        _uiState.update { current ->
            if (viewEpoch != null && current.viewEpoch != viewEpoch) {
                current
            } else {
                current.copy(
                    viewing = null,
                    loadingPath = if (cancellingRead) null else current.loadingPath,
                )
            }
        }
    }

    fun openCreate() {
        _uiState.update {
            it.copy(
                formOpen = true,
                formEpoch = it.formEpoch + 1,
                editingPath = null,
                editingRevision = "",
                form = emptyMemoryDraft(),
                formError = null,
                notice = null,
                actionError = null,
            )
        }
    }

    fun openEdit(note: AgentMemoryNote) {
        if (_uiState.value.loadingPath != null) return
        viewModelScope.launch {
            val current = readCurrentMemory(note).getOrElse { error ->
                _uiState.update { it.copy(actionError = memoryError(error, "读取记忆失败")) }
                return@launch
            }
            val fresh = current.note
            viewJob?.cancel()
            _uiState.update {
                it.copy(
                    viewing = null,
                    formOpen = true,
                    formEpoch = it.formEpoch + 1,
                    editingPath = fresh.path,
                    editingRevision = fresh.revision,
                    form = AgentMemoryDraft(
                        name = fresh.name,
                        summary = fresh.summary,
                        category = fresh.category,
                        scope = fresh.scope,
                        body = current.body,
                    ),
                    formError = null,
                )
            }
        }
    }

    fun closeForm(formEpoch: Int? = null) {
        if (_uiState.value.submitting) return
        _uiState.update { current ->
            if (formEpoch != null && current.formEpoch != formEpoch) {
                current
            } else {
                current.copy(formOpen = false, editingPath = null, formError = null)
            }
        }
    }

    fun updateForm(transform: (AgentMemoryDraft) -> AgentMemoryDraft) {
        _uiState.update { it.copy(form = transform(it.form), formError = null) }
    }

    fun submit() {
        val state = _uiState.value
        if (state.submitting) return
        validateAgentMemoryDraft(state.form)?.let { invalid ->
            _uiState.update { it.copy(formError = invalid) }
            return
        }
        val path = state.editingPath ?: agentMemoryPathForName(state.form.name, state.notes.map { it.path })
        viewModelScope.launch {
            _uiState.update { it.copy(submitting = true, formError = null) }
            runCatching {
                agentRepository.writeMemory(path, buildAgentMemoryContent(state.form), state.editingRevision)
            }.onSuccess {
                _uiState.update {
                    it.copy(
                        submitting = false,
                        formOpen = false,
                        editingPath = null,
                        notice = if (state.editingPath == null) "记忆已添加" else "记忆已更新",
                    )
                }
                load(force = true)
            }.onFailure { error ->
                _uiState.update {
                    it.copy(submitting = false, formError = memoryError(error, "保存失败"))
                }
                if ((error as? ApiException)?.statusCode == 409) load(force = true)
            }
        }
    }

    fun askDelete(note: AgentMemoryNote) {
        _uiState.update { it.copy(deleteTarget = note, notice = null, actionError = null) }
    }

    fun cancelDelete() {
        if (_uiState.value.deleting) return
        _uiState.update { it.copy(deleteTarget = null) }
    }

    fun confirmDelete() {
        val target = _uiState.value.deleteTarget ?: return
        if (_uiState.value.deleting) return
        viewModelScope.launch {
            _uiState.update { it.copy(deleting = true) }
            val result = runCatching { agentRepository.deleteMemory(target.path, target.revision) }
            val status = (result.exceptionOrNull() as? ApiException)?.statusCode
            if (result.isSuccess || status == 404) {
                _uiState.update {
                    it.copy(deleting = false, deleteTarget = null, viewing = null, notice = "记忆已删除")
                }
            } else {
                _uiState.update {
                    it.copy(
                        deleting = false,
                        deleteTarget = null,
                        actionError = memoryError(result.exceptionOrNull(), "删除失败"),
                    )
                }
            }
            load(force = true)
        }
    }

    /**
     * Edits and deletes must carry the revision of the content the user saw.
     * The AI rewrites notes in the background, so a cached list entry can be
     * stale; the refreshed list supplies metadata that matches the file read.
     */
    private suspend fun readCurrentMemory(note: AgentMemoryNote): Result<CurrentMemory> {
        val readToken = Any()
        memoryReadToken = readToken
        _uiState.update { it.copy(loadingPath = note.path, notice = null, actionError = null) }
        val result = try {
            runCatching {
                val file = agentRepository.readMemory(note.path)
                val current = if (file.revision == note.revision) {
                    note
                } else {
                    val notes = agentRepository.listMemories().notes
                    _uiState.update { it.copy(notes = notes, loaded = true, enabled = true) }
                    notes.firstOrNull { it.path == note.path && it.revision == file.revision }
                        ?: throw StaleMemoryException()
                }
                CurrentMemory(current, agentMemoryBody(file.content))
            }
        } finally {
            // A cancelled request for the same path may finish after its replacement starts.
            if (memoryReadToken === readToken) {
                memoryReadToken = null
                _uiState.update { it.copy(loadingPath = null) }
            }
        }
        result.exceptionOrNull()?.let { error ->
            if (error is CancellationException) throw error
            load(force = true)
        }
        return result
    }

    private fun memoryError(error: Throwable?, fallback: String): String {
        if (error is StaleMemoryException) return "这条记忆刚被更新，请重试。"
        val api = error as? ApiException
        return agentMemoryErrorMessage(api?.statusCode, error?.message ?: fallback)
    }
}
