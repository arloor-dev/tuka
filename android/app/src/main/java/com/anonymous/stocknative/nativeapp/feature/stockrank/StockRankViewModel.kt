package com.anonymous.stocknative.nativeapp.feature.stockrank

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.core.data.MobileApiRepository
import com.anonymous.stocknative.nativeapp.core.model.StockRankItem
import com.anonymous.stocknative.nativeapp.core.util.resolveAutoRankDateString
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class StockRankUiState(
    val items: List<StockRankItem> = emptyList(),
    val queryDate: String = resolveAutoRankDateString(),
    val distinctCode: Boolean = true,
    val dateInput: String = "",
    val searchInput: String = "",
    val queryName: String = "",
    val loading: Boolean = true,
    val hasCompletedInitialLoad: Boolean = false,
    val refreshing: Boolean = false,
    val error: String? = null,
)

class StockRankViewModel(
    private val mobileApiRepository: MobileApiRepository,
) : ViewModel() {
    private val _uiState = MutableStateFlow(StockRankUiState())
    val uiState: StateFlow<StockRankUiState> = _uiState.asStateFlow()

    private var lastVisitedAt: Long? = null
    private var searchDebounceJob: Job? = null
    private var loadJob: Job? = null

    init {
        loadRank(refresh = false)
    }

    fun onDateInputChange(value: String) {
        _uiState.update { it.copy(dateInput = value) }
        submitQuery()
    }

    fun onSearchInputChange(value: String) {
        _uiState.update { it.copy(searchInput = value) }
        searchDebounceJob?.cancel()
        searchDebounceJob = viewModelScope.launch {
            delay(SEARCH_DEBOUNCE_MS)
            val normalizedName = _uiState.value.searchInput.trim()
            if (normalizedName == _uiState.value.queryName) {
                return@launch
            }
            _uiState.update { it.copy(queryName = normalizedName) }
            loadRank(refresh = false)
        }
    }

    fun onToggleDistinct(nextDistinct: Boolean) {
        val state = _uiState.value
        val nextDate = if (state.dateInput.trim().isEmpty()) resolveAutoRankDateString() else state.queryDate
        _uiState.update {
            it.copy(
                distinctCode = nextDistinct,
                queryDate = nextDate,
            )
        }
        loadRank(refresh = false)
    }

    fun submitQuery() {
        val normalizedDate = _uiState.value.dateInput.trim()
        if (normalizedDate.isBlank()) {
            _uiState.update { it.copy(queryDate = resolveAutoRankDateString(), error = null) }
            loadRank(refresh = false)
            return
        }

        if (!Regex("^\\d{4}-\\d{2}-\\d{2}$").matches(normalizedDate)) {
            _uiState.update { it.copy(error = "日期格式应为 YYYY-MM-DD") }
            return
        }

        _uiState.update { it.copy(queryDate = normalizedDate, error = null) }
        loadRank(refresh = false)
    }

    fun refresh() {
        val state = _uiState.value
        if (state.dateInput.trim().isEmpty()) {
            _uiState.update { it.copy(queryDate = resolveAutoRankDateString()) }
        }
        loadRank(refresh = true)
    }

    fun onScreenVisible() {
        val now = System.currentTimeMillis()
        val previous = lastVisitedAt
        if (previous != null && now - previous >= REVISIT_AUTO_REFRESH_MS) {
            refresh()
        }
        lastVisitedAt = now
    }

    private fun loadRank(refresh: Boolean) {
        loadJob?.cancel()
        loadJob = viewModelScope.launch {
            if (refresh) {
                _uiState.update { it.copy(refreshing = true, error = null) }
            } else {
                _uiState.update { it.copy(loading = true, error = null) }
            }

            val state = _uiState.value
            try {
                val items = mobileApiRepository.getStockRank(
                    date = state.queryDate,
                    distinctCode = state.distinctCode,
                    name = state.queryName,
                )
                _uiState.update {
                    it.copy(
                        items = items,
                        loading = false,
                        hasCompletedInitialLoad = true,
                        refreshing = false,
                        error = null,
                    )
                }
            } catch (error: CancellationException) {
                // A newer filter request superseded this one. It must not publish an error or
                // loading state, otherwise the screen can briefly change layout while typing.
                throw error
            } catch (error: Exception) {
                _uiState.update {
                    it.copy(
                        loading = false,
                        hasCompletedInitialLoad = true,
                        refreshing = false,
                        error = error.message ?: "获取人气股票失败",
                    )
                }
            }
        }
    }

    companion object {
        private const val REVISIT_AUTO_REFRESH_MS = 20 * 60 * 1000L
        private const val SEARCH_DEBOUNCE_MS = 350L
    }
}
