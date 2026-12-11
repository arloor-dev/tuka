package com.anonymous.stocknative.nativeapp.feature.schedules

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.core.agent.AgentRepository
import com.anonymous.stocknative.nativeapp.core.agent.AgentSchedule
import com.anonymous.stocknative.nativeapp.core.agent.AgentScheduleDraft
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetStore
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.util.nextMinuteTimeOfDay
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

data class ScheduleFormState(
    val name: String = "",
    val prompt: String = "",
    val scheduleKind: String = "weekdays",
    val timeOfDay: String = "08:30",
    val weekday: Int = 1,
    val enabled: Boolean = true,
    val timeEdited: Boolean = false,
)

data class ScheduleListUiState(
    val loading: Boolean = false,
    val loaded: Boolean = false,
    val error: String? = null,
    val schedules: List<AgentSchedule> = emptyList(),
    val feishuBound: Boolean = false,
    val feishuLoading: Boolean = false,
    val formOpen: Boolean = false,
    val formEpoch: Int = 0,
    val editingId: Long? = null,
    val form: ScheduleFormState = ScheduleFormState(),
    val submitting: Boolean = false,
    val formError: String? = null,
    val deleteTarget: AgentSchedule? = null,
    val deleting: Boolean = false,
    val togglingId: Long? = null,
    val runningId: Long? = null,
    val notice: String? = null,
)

class ScheduleListViewModel(
    private val authManager: AuthManager,
    private val targetStore: TukaTargetStore,
    private val agentRepository: AgentRepository,
) : ViewModel() {
    private val _uiState = MutableStateFlow(ScheduleListUiState())
    val uiState: StateFlow<ScheduleListUiState> = _uiState.asStateFlow()
    private var loadJob: Job? = null
    private var loadedTargetKey: String? = null

    init {
        viewModelScope.launch {
            targetStore.state.collect { state ->
                val active = state.activeTarget
                val key = "${active.id}|${active.baseUrl}|${active.token}"
                if (loadedTargetKey != null && loadedTargetKey != key) {
                    loadJob?.cancel()
                    loadedTargetKey = key
                    _uiState.value = ScheduleListUiState()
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
            _uiState.update { it.copy(loading = false, feishuLoading = false, error = "尚未配置有效的 Tuka 连接目标") }
            return
        }
        val auth = authManager.state.value
        if (target.usesMobileSessionAuth && (auth.loading || auth.token.isNullOrBlank() || auth.user == null)) {
            _uiState.update { it.copy(loading = false, feishuLoading = false, error = "请先登录账号后再使用云端默认 Tuka") }
            return
        }
        loadJob?.cancel()
        loadJob = viewModelScope.launch {
            _uiState.update { it.copy(loading = true, feishuLoading = true, error = null) }
            val (bind, list) = coroutineScope {
                val bindDeferred = async {
                    try {
                        Result.success(agentRepository.getFeishuBind())
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (err: Throwable) {
                        Result.failure(err)
                    }
                }
                val listDeferred = async {
                    try {
                        Result.success(agentRepository.listSchedules())
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (err: Throwable) {
                        Result.failure(err)
                    }
                }
                bindDeferred.await() to listDeferred.await()
            }
            if (loadedTargetKey != expectedKey) return@launch
            _uiState.update { current ->
                current.copy(
                    loading = false,
                    feishuLoading = false,
                    loaded = list.isSuccess,
                    schedules = list.getOrNull()?.schedules ?: current.schedules,
                    feishuBound = bind.getOrNull()?.bound == true,
                    error = list.exceptionOrNull()?.message ?: bind.exceptionOrNull()?.message,
                )
            }
        }
    }

    fun openCreate() {
        val bound = _uiState.value.feishuBound
        _uiState.update {
            it.copy(
                formOpen = true,
                formEpoch = it.formEpoch + 1,
                editingId = null,
                form = ScheduleFormState(enabled = bound, timeOfDay = nextMinuteTimeOfDay()),
                formError = null,
            )
        }
    }

    fun openEdit(item: AgentSchedule) {
        _uiState.update {
            it.copy(
                formOpen = true,
                formEpoch = it.formEpoch + 1,
                editingId = item.id,
                form = ScheduleFormState(
                    name = item.name,
                    prompt = item.prompt,
                    scheduleKind = item.scheduleKind,
                    timeOfDay = item.timeOfDay,
                    weekday = item.weekday ?: 1,
                    enabled = item.enabled,
                    timeEdited = true,
                ),
                formError = null,
            )
        }
    }

    fun openCopy(item: AgentSchedule) {
        val bound = _uiState.value.feishuBound
        _uiState.update {
            it.copy(
                formOpen = true,
                formEpoch = it.formEpoch + 1,
                editingId = null,
                form = ScheduleFormState(
                    name = copiedScheduleName(item.name),
                    prompt = item.prompt,
                    scheduleKind = item.scheduleKind,
                    timeOfDay = item.timeOfDay,
                    weekday = item.weekday ?: 1,
                    enabled = bound && item.enabled,
                    timeEdited = true,
                ),
                formError = null,
            )
        }
    }

    fun closeForm(formEpoch: Int? = null) {
        if (_uiState.value.submitting) return
        _uiState.update { current ->
            if (formEpoch != null && current.formEpoch != formEpoch) {
                current
            } else {
                current.copy(formOpen = false, editingId = null, formError = null)
            }
        }
    }

    fun updateForm(transform: (ScheduleFormState) -> ScheduleFormState) {
        _uiState.update { it.copy(form = transform(it.form), formError = null) }
    }

    fun submit() {
        val state = _uiState.value
        if (state.submitting) return
        val name = state.form.name.trim()
        val prompt = state.form.prompt.trim()
        if (name.isEmpty() || prompt.isEmpty()) {
            _uiState.update { it.copy(formError = "请填写任务名称和指令") }
            return
        }
        if (state.form.enabled && !state.feishuBound) {
            _uiState.update { it.copy(formError = "启用前请先绑定飞书") }
            return
        }
        val draft = AgentScheduleDraft(
            name = name,
            prompt = prompt,
            scheduleKind = state.form.scheduleKind,
            timeOfDay = if (state.editingId == null && !state.form.timeEdited) {
                nextMinuteTimeOfDay()
            } else {
                state.form.timeOfDay
            },
            weekday = if (state.form.scheduleKind == "weekly") state.form.weekday else null,
            enabled = state.form.enabled,
        )
        viewModelScope.launch {
            _uiState.update { it.copy(submitting = true, formError = null) }
            val result = if (state.editingId == null) {
                runCatching { agentRepository.createSchedule(draft) }
            } else {
                runCatching { agentRepository.updateSchedule(state.editingId, draft) }
            }
            result
                .onSuccess {
                    _uiState.update { it.copy(submitting = false, formOpen = false, editingId = null) }
                    load(force = true)
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(submitting = false, formError = error.message ?: "保存失败")
                    }
                }
        }
    }

    fun toggleEnabled(item: AgentSchedule, enabled: Boolean) {
        val state = _uiState.value
        if (state.togglingId != null) return
        if (enabled && !state.feishuBound) {
            _uiState.update { it.copy(error = "请先绑定飞书，结果会发送到飞书私聊") }
            return
        }
        viewModelScope.launch {
            _uiState.update { it.copy(togglingId = item.id, error = null) }
            runCatching {
                agentRepository.updateSchedule(
                    item.id,
                    AgentScheduleDraft(
                        name = item.name,
                        prompt = item.prompt,
                        scheduleKind = item.scheduleKind,
                        timeOfDay = item.timeOfDay,
                        weekday = if (item.scheduleKind == "weekly") item.weekday else null,
                        enabled = enabled,
                    ),
                )
            }.onSuccess {
                load(force = true)
            }.onFailure { error ->
                _uiState.update { it.copy(error = error.message ?: "更新失败") }
            }
            _uiState.update { it.copy(togglingId = null) }
        }
    }

    fun runNow(item: AgentSchedule) {
        val state = _uiState.value
        if (state.runningId != null || item.lastStatus == "running") return
        if (!state.feishuBound) {
            _uiState.update { it.copy(error = "请先绑定飞书，结果会发送到飞书私聊") }
            return
        }
        viewModelScope.launch {
            _uiState.update { it.copy(runningId = item.id, error = null, notice = null) }
            try {
                val started = agentRepository.runSchedule(item.id)
                _uiState.update { current ->
                    current.copy(
                        schedules = current.schedules.map { schedule ->
                            if (schedule.id == started.id) started else schedule
                        },
                        notice = "已开始执行「${item.name}」，完成后会发到飞书",
                    )
                }
                repeat(120) {
                    delay(5_000)
                    val schedules = agentRepository.listSchedules().schedules
                    val current = schedules.firstOrNull { schedule -> schedule.id == item.id }
                    _uiState.update { it.copy(schedules = schedules) }
                    if (current == null || current.lastStatus != "running") {
                        if (current?.lastStatus == "success") {
                            _uiState.update { it.copy(notice = "「${item.name}」执行完成") }
                        } else if (current != null) {
                            _uiState.update {
                                it.copy(error = current.lastError ?: "「${item.name}」执行失败", notice = null)
                            }
                        }
                        return@launch
                    }
                }
                _uiState.update { it.copy(notice = "任务仍在执行，可稍后刷新查看状态") }
            } catch (error: Exception) {
                _uiState.update {
                    it.copy(error = error.message ?: "执行失败", notice = null)
                }
            } finally {
                _uiState.update { it.copy(runningId = null) }
            }
        }
    }

    fun askDelete(item: AgentSchedule) {
        _uiState.update { it.copy(deleteTarget = item) }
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
            runCatching { agentRepository.deleteSchedule(target.id) }
                .onSuccess {
                    _uiState.update { it.copy(deleting = false, deleteTarget = null) }
                    load(force = true)
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(deleting = false, error = error.message ?: "删除失败")
                    }
                }
        }
    }
}

internal const val SCHEDULE_NAME_MAX = 40
internal const val COPY_NAME_SUFFIX = " 副本"

internal fun copiedScheduleName(name: String, maxLength: Int = SCHEDULE_NAME_MAX): String {
    val keep = (maxLength - COPY_NAME_SUFFIX.length).coerceAtLeast(0)
    return name.take(keep) + COPY_NAME_SUFFIX
}
