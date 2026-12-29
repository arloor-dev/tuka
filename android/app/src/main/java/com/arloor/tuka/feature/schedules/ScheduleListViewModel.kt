package com.arloor.tuka.feature.schedules

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.arloor.tuka.core.agent.AgentRepository
import com.arloor.tuka.core.agent.AgentSchedule
import com.arloor.tuka.core.agent.AgentScheduleDraft
import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.core.agent.TukaTargetStore
import com.arloor.tuka.feature.PageRead
import com.arloor.tuka.feature.ReadIntent
import com.arloor.tuka.core.util.nextMinuteTimeOfDay
import kotlinx.coroutines.isActive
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
    private val targetStore: TukaTargetStore,
    private val agentRepository: AgentRepository,
) : ViewModel() {
    private val _uiState = MutableStateFlow(ScheduleListUiState())
    val uiState: StateFlow<ScheduleListUiState> = _uiState.asStateFlow()
    private val bindRead = PageRead<TukaTarget>()
    private val listRead = PageRead<TukaTarget>()
    private var loadedTargetKey: String? = null

    init {
        viewModelScope.launch {
            targetStore.state.collect { state ->
                val active = state.activeTarget
                val key = "${active.id}|${active.baseUrl}|${active.token}"
                if (loadedTargetKey != null && loadedTargetKey != key) {
                    listRead.cancel()
                    bindRead.cancel()
                    loadedTargetKey = key
                    _uiState.value = ScheduleListUiState()
                    reload()
                } else if (loadedTargetKey == null) {
                    loadedTargetKey = key
                }
            }
        }
    }

    // A repeated user refresh may join the current read. Writes and target changes
    // call reload() directly and must never join a pre-change snapshot.
    fun load(force: Boolean = false) {
        if (!force && _uiState.value.loaded) return
        reload(ReadIntent.READ)
    }

    private fun reload(intent: ReadIntent = ReadIntent.RELOAD) {
        val target = targetStore.currentTarget()
        val expectedKey = "${target.id}|${target.baseUrl}|${target.token}"
        if (!target.isConfigured) {
            _uiState.update { it.copy(loading = false, feishuLoading = false, error = "尚未配置有效的 Tuka 连接目标") }
            return
        }
        // The binding may finish before or after the schedule list. Saving a
        // schedule invalidates its list, not a pending binding lookup.
        bindRead.launch(viewModelScope, target) {
            _uiState.update { it.copy(feishuLoading = true) }
            val bind = runCatching { agentRepository.getFeishuBind(target) }
            if (!isActive || loadedTargetKey != expectedKey) return@launch
            _uiState.update { it.copy(feishuLoading = false, feishuBound = bind.getOrNull()?.bound ?: it.feishuBound) }
        }
        listRead.launch(viewModelScope, target, intent) {
            _uiState.update { it.copy(loading = true, error = null) }
            val list = runCatching { agentRepository.listSchedules(target) }
            if (!isActive || loadedTargetKey != expectedKey) return@launch
            _uiState.update { current ->
                current.copy(
                    loading = false,
                    loaded = list.isSuccess,
                    schedules = list.getOrNull()?.schedules ?: current.schedules,
                    error = list.exceptionOrNull()?.message,
                )
            }
        }
    }

    fun openCreate() {
        _uiState.update {
            it.copy(
                formOpen = true,
                formEpoch = it.formEpoch + 1,
                editingId = null,
                form = ScheduleFormState(enabled = true, timeOfDay = nextMinuteTimeOfDay()),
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
                    enabled = item.enabled,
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
                    reload()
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
                reload()
            }.onFailure { error ->
                _uiState.update { it.copy(error = error.message ?: "更新失败") }
            }
            _uiState.update { it.copy(togglingId = null) }
        }
    }

    fun runNow(item: AgentSchedule) {
        val state = _uiState.value
        if (state.runningId != null || item.lastStatus == "running") return
        viewModelScope.launch {
            _uiState.update { it.copy(runningId = item.id, error = null, notice = null) }
            try {
                val started = agentRepository.runSchedule(item.id)
                _uiState.update { current ->
                    current.copy(
                        schedules = current.schedules.map { schedule ->
                            if (schedule.id == started.id) started else schedule
                        },
                        notice = if (current.feishuBound) {
                            "已开始执行「${item.name}」，完成后会写入会话并推送到飞书"
                        } else {
                            "已开始执行「${item.name}」，完成后可在会话列表中查看"
                        },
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
                    reload()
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
