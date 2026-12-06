package com.anonymous.stocknative.nativeapp.feature.realtime

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.BuildConfig
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.data.MobileApiRepository
import com.anonymous.stocknative.nativeapp.core.model.RealtimePayload
import com.anonymous.stocknative.nativeapp.core.realtime.RealtimeRepository
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

data class RealtimeUiState(
    val noAuth: Boolean = false,
    val loading: Boolean = true,
    val refreshing: Boolean = false,
    val payload: RealtimePayload? = null,
    val lastUpdatedAtMs: Long? = null,
    val error: String? = null,
)

class RealtimeViewModel(
    private val authManager: AuthManager,
    private val mobileApiRepository: MobileApiRepository,
    private val realtimeRepository: RealtimeRepository,
) : ViewModel() {
    private val _uiState = MutableStateFlow(RealtimeUiState())
    val uiState: StateFlow<RealtimeUiState> = _uiState.asStateFlow()

    private val loadMutex = Mutex()
    private var pollingJob: Job? = null

    fun startPolling() {
        if (pollingJob?.isActive == true) {
            return
        }
        pollingJob = viewModelScope.launch {
            load(mode = LoadMode.Initial)
            while (true) {
                delay(BuildConfig.REALTIME_REFRESH_MS)
                load(mode = LoadMode.Silent)
            }
        }
    }

    fun stopPolling() {
        pollingJob?.cancel()
        pollingJob = null
    }

    fun refresh() {
        viewModelScope.launch {
            load(mode = LoadMode.Refresh)
        }
    }

    private suspend fun load(mode: LoadMode) {
        loadMutex.withLock {
            val auth = authManager.state.value
            if (auth.loading) {
                _uiState.update {
                    it.copy(
                        noAuth = false,
                        loading = true,
                        refreshing = false,
                        error = null,
                    )
                }
                return
            }
            val token = auth.token
            val user = auth.user
            if (token.isNullOrBlank() || user == null) {
                _uiState.value = RealtimeUiState(
                    noAuth = true,
                    loading = false,
                    refreshing = false,
                    payload = null,
                    error = null,
                )
                return
            }

            when (mode) {
                LoadMode.Initial -> {
                    _uiState.update { it.copy(loading = true, refreshing = false, noAuth = false, error = null) }
                }
                LoadMode.Refresh -> {
                    _uiState.update { it.copy(refreshing = true, noAuth = false, error = null) }
                }
                LoadMode.Silent -> {
                    _uiState.update { it.copy(noAuth = false) }
                }
            }

            runCatching {
                val stockEntries = mobileApiRepository.getStocks()
                realtimeRepository.loadRealtime(
                    userId = user.userId,
                    stockCells = stockEntries,
                )
            }.onSuccess { payload ->
                _uiState.value = RealtimeUiState(
                    noAuth = false,
                    loading = false,
                    refreshing = false,
                    payload = payload,
                    lastUpdatedAtMs = System.currentTimeMillis(),
                    error = null,
                )
            }.onFailure { error ->
                _uiState.update {
                    it.copy(
                        noAuth = false,
                        loading = false,
                        refreshing = false,
                        error = error.message ?: "获取实时数据失败",
                    )
                }
            }
        }
    }

    private enum class LoadMode {
        Initial,
        Refresh,
        Silent,
    }
}
