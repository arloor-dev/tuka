package com.anonymous.stocknative.nativeapp.feature.stockmanager

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.data.MobileApiRepository
import com.anonymous.stocknative.nativeapp.core.model.StockEntry
import com.anonymous.stocknative.nativeapp.core.model.StockSearchResult
import com.anonymous.stocknative.nativeapp.core.realtime.RealtimeRepository
import com.anonymous.stocknative.nativeapp.core.util.isValidStockCode
import com.anonymous.stocknative.nativeapp.core.util.normalizeStockCode
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class StockManagerUiState(
    val noAuth: Boolean = false,
    val entries: List<StockEntry> = emptyList(),
    val savedEntriesSnapshot: List<StockEntry> = emptyList(),
    val preSortOrderCodes: List<String>? = null,
    val positionMap: Map<String, Double?> = emptyMap(),
    val nameMap: Map<String, String> = emptyMap(),
    val newCode: String = "",
    val newCount: String = "",
    val loading: Boolean = true,
    val saving: Boolean = false,
    val searchingStockCode: Boolean = false,
    val stockCodeSuggestions: List<StockSearchResult> = emptyList(),
    val stockCodeSuggestionExpanded: Boolean = false,
    val stockCodeSearchError: String? = null,
    val selectedNewCodeName: String? = null,
    val addEntryMessage: String? = null,
    val addEntryError: String? = null,
    val message: String? = null,
    val error: String? = null,
    val sortOrder: SortOrder? = null,
) {
    val hasEntryEdits: Boolean
        get() = entries != savedEntriesSnapshot
}

enum class SortOrder { Asc, Desc }

private const val STOCK_CODE_SEARCH_DEBOUNCE_MS = 350L

class StockManagerViewModel(
    private val authManager: AuthManager,
    private val mobileApiRepository: MobileApiRepository,
    private val realtimeRepository: RealtimeRepository,
) : ViewModel() {
    private val _uiState = MutableStateFlow(StockManagerUiState())
    val uiState: StateFlow<StockManagerUiState> = _uiState.asStateFlow()
    private var stockCodeSearchJob: Job? = null

    fun load() {
        viewModelScope.launch {
            val auth = authManager.state.value
            val token = auth.token
            val user = auth.user
            if (token.isNullOrBlank() || user == null) {
                _uiState.value = StockManagerUiState(noAuth = true, loading = false)
                return@launch
            }

            _uiState.update {
                it.copy(
                    loading = true,
                    error = null,
                    message = null,
                    addEntryError = null,
                    addEntryMessage = null,
                    noAuth = false,
                )
            }

            runCatching {
                val entries = mobileApiRepository.getStocks()
                val realtime = realtimeRepository.loadRealtime(user.userId, entries)
                Triple(entries, realtime.allStocksData, user.userId)
            }.onSuccess { (entries, stocksData, _) ->
                val positionMap = mutableMapOf<String, Double?>()
                val nameMap = mutableMapOf<String, String>()
                stocksData.forEach { stock ->
                    if (stock != null) {
                        val key = "${stock.market}${stock.code}".lowercase()
                        positionMap[key] = stock.positionValue?.toDoubleOrNull()
                        if (stock.name.isNotBlank()) {
                            nameMap[key] = stock.name
                        }
                    }
                }

                _uiState.value = StockManagerUiState(
                    noAuth = false,
                    entries = entries.map { it.copy() },
                    savedEntriesSnapshot = entries.map { it.copy() },
                    preSortOrderCodes = null,
                    positionMap = positionMap,
                    nameMap = nameMap,
                    loading = false,
                )
            }.onFailure { err ->
                _uiState.update {
                    it.copy(
                        loading = false,
                        error = err.message ?: "加载股票列表失败",
                    )
                }
            }
        }
    }

    fun updateNewCode(value: String) {
        stockCodeSearchJob?.cancel()
        val shouldSearch = value.containsHanCharacter()
        _uiState.update {
            it.copy(
                newCode = value,
                searchingStockCode = false,
                stockCodeSuggestions = emptyList(),
                stockCodeSuggestionExpanded = false,
                stockCodeSearchError = null,
                selectedNewCodeName = null,
                addEntryMessage = null,
                addEntryError = null,
                error = null,
                message = null,
            )
        }
        if (shouldSearch) {
            scheduleStockCodeSearch(value)
        }
    }

    fun dismissStockCodeSuggestions() {
        _uiState.update { it.copy(stockCodeSuggestionExpanded = false) }
    }

    fun selectStockCodeSuggestion(result: StockSearchResult) {
        stockCodeSearchJob?.cancel()
        _uiState.update {
            it.copy(
                newCode = result.code,
                searchingStockCode = false,
                stockCodeSuggestions = emptyList(),
                stockCodeSuggestionExpanded = false,
                stockCodeSearchError = null,
                selectedNewCodeName = result.name,
                addEntryMessage = null,
                addEntryError = null,
                error = null,
                message = null,
            )
        }
    }

    fun updateNewCount(value: String) {
        _uiState.update { it.copy(newCount = value) }
    }

    fun addEntry() {
        val state = _uiState.value
        if (state.searchingStockCode || state.saving) {
            return
        }

        val rawCode = state.newCode.trim()
        val code = normalizeStockCode(rawCode)
        if (code.isBlank()) {
            _uiState.update { it.copy(addEntryError = "请输入股票代码", addEntryMessage = null, error = null, message = null) }
            return
        }
        if (rawCode.containsHanCharacter()) {
            val shouldStartSearch = state.stockCodeSuggestions.isEmpty() && !state.searchingStockCode
            _uiState.update {
                it.copy(
                    addEntryError = "请先从候选列表中选择股票",
                    addEntryMessage = null,
                    error = null,
                    message = null,
                    searchingStockCode = it.searchingStockCode || shouldStartSearch,
                    stockCodeSuggestionExpanded = true,
                )
            }
            if (shouldStartSearch) {
                scheduleStockCodeSearch(rawCode)
            }
            return
        }
        if (!isValidStockCode(code)) {
            _uiState.update { it.copy(addEntryError = "代码格式不正确，例如 000001、600000、1952", addEntryMessage = null, error = null, message = null) }
            return
        }
        if (state.entries.any { it.code.lowercase() == code }) {
            _uiState.update { it.copy(addEntryError = "该股票代码已存在", addEntryMessage = null, error = null, message = null) }
            return
        }

        val count = when (val parsedCount = parseCountOrUpdateError(state.newCount)) {
            CountParseResult.Invalid -> return
            is CountParseResult.Valid -> parsedCount.value
        }

        addResolvedEntry(code = code, count = count, resolvedName = state.selectedNewCodeName)
        save(showAddResult = true)
    }

    fun updateCount(index: Int, text: String) {
        _uiState.update { state ->
            val next = state.entries.toMutableList()
            if (index !in next.indices) {
                return@update state
            }
            val normalized = text.trim()
            val nextCount = if (normalized.isBlank()) {
                null
            } else {
                val parsed = normalized.toIntOrNull() ?: return@update state
                if (parsed < 0) return@update state
                parsed
            }
            next[index] = next[index].copy(count = nextCount)
            state.copy(entries = next)
        }
    }

    fun removeEntry(index: Int) {
        _uiState.update { state ->
            val next = state.entries.filterIndexed { i, _ -> i != index }
            state.copy(entries = next, sortOrder = null, preSortOrderCodes = null)
        }
    }

    fun moveEntry(index: Int, direction: Int) {
        _uiState.update { state ->
            val target = index + direction
            if (index !in state.entries.indices || target !in state.entries.indices) {
                return@update state
            }
            val next = state.entries.toMutableList()
            val item = next.removeAt(index)
            next.add(target, item)
            state.copy(entries = next, sortOrder = null, preSortOrderCodes = null)
        }
    }

    fun moveEntryTo(fromIndex: Int, toIndex: Int) {
        _uiState.update { state ->
            if (fromIndex !in state.entries.indices || toIndex !in state.entries.indices || fromIndex == toIndex) {
                return@update state
            }
            val next = state.entries.toMutableList()
            val item = next.removeAt(fromIndex)
            next.add(toIndex, item)
            state.copy(entries = next, sortOrder = null, preSortOrderCodes = null)
        }
    }

    fun moveEntryToInsertionIndex(fromIndex: Int, insertionIndex: Int) {
        _uiState.update { state ->
            if (fromIndex !in state.entries.indices) {
                return@update state
            }

            val boundedInsertionIndex = insertionIndex.coerceIn(0, state.entries.size)
            val targetIndex = if (boundedInsertionIndex > fromIndex) {
                boundedInsertionIndex - 1
            } else {
                boundedInsertionIndex
            }
            if (targetIndex == fromIndex) {
                return@update state
            }

            val next = state.entries.toMutableList()
            val item = next.removeAt(fromIndex)
            next.add(targetIndex.coerceIn(0, next.size), item)
            state.copy(entries = next, sortOrder = null, preSortOrderCodes = null)
        }
    }

    fun sortByPositionValue(order: SortOrder) {
        _uiState.update { state ->
            if (state.sortOrder == order) {
                return@update restoreSortOrder(state)
            }

            val snapshot = state.preSortOrderCodes ?: state.entries.map { it.code.lowercase() }
            val valuedSlots = state.entries.mapIndexedNotNull { index, entry ->
                val value = state.positionMap[entry.code.lowercase()]
                if (value == null) null else Triple(entry, index, value)
            }

            if (valuedSlots.size <= 1) {
                return@update state.copy(sortOrder = order, preSortOrderCodes = snapshot)
            }

            val sorted = valuedSlots.sortedWith { a, b ->
                if (a.third == b.third) {
                    a.second.compareTo(b.second)
                } else {
                    if (order == SortOrder.Asc) a.third.compareTo(b.third) else b.third.compareTo(a.third)
                }
            }

            val nextEntries = state.entries.toMutableList()
            valuedSlots.forEachIndexed { slotIndex, slot ->
                nextEntries[slot.second] = sorted[slotIndex].first
            }

            state.copy(
                entries = nextEntries,
                sortOrder = order,
                preSortOrderCodes = snapshot,
            )
        }
    }

    fun resetEntries() {
        _uiState.update {
            it.copy(
                entries = it.savedEntriesSnapshot.map { entry -> entry.copy() },
                error = null,
                message = null,
                addEntryError = null,
                addEntryMessage = null,
                sortOrder = null,
                preSortOrderCodes = null,
            )
        }
    }

    fun save() {
        save(showAddResult = false)
    }

    private fun save(showAddResult: Boolean) {
        if (_uiState.value.saving) {
            return
        }

        _uiState.update {
            it.copy(
                saving = true,
                error = null,
                message = null,
                addEntryError = null,
                addEntryMessage = null,
            )
        }
        viewModelScope.launch {
            val auth = authManager.state.value
            val token = auth.token
            val user = auth.user
            if (token.isNullOrBlank() || user == null) {
                _uiState.update {
                    if (showAddResult) {
                        it.copy(noAuth = true, saving = false, addEntryError = "请先登录")
                    } else {
                        it.copy(noAuth = true, saving = false, error = "请先登录")
                    }
                }
                return@launch
            }

            val entries = _uiState.value.entries
            runCatching {
                val saved = mobileApiRepository.saveStocks(entries)
                val realtime = realtimeRepository.loadRealtime(user.userId, saved)
                saved to realtime.allStocksData
            }.onSuccess { (saved, stocksData) ->
                val positionMap = mutableMapOf<String, Double?>()
                val nameMap = mutableMapOf<String, String>()
                stocksData.forEach { stock ->
                    if (stock != null) {
                        val key = "${stock.market}${stock.code}".lowercase()
                        positionMap[key] = stock.positionValue?.toDoubleOrNull()
                        if (stock.name.isNotBlank()) {
                            nameMap[key] = stock.name
                        }
                    }
                }
                _uiState.update {
                    it.copy(
                        entries = saved.map { entry -> entry.copy() },
                        savedEntriesSnapshot = saved.map { entry -> entry.copy() },
                        positionMap = positionMap,
                        nameMap = nameMap,
                        saving = false,
                        addEntryMessage = if (showAddResult) "添加成功" else null,
                        addEntryError = null,
                        message = if (showAddResult) null else "保存成功",
                        error = null,
                        sortOrder = null,
                        preSortOrderCodes = null,
                    )
                }
            }.onFailure { err ->
                _uiState.update {
                    if (showAddResult) {
                        it.copy(
                            saving = false,
                            addEntryError = err.message ?: "添加失败",
                            addEntryMessage = null,
                        )
                    } else {
                        it.copy(
                            saving = false,
                            error = err.message ?: "保存失败",
                        )
                    }
                }
            }
        }
    }

    private fun restoreSortOrder(state: StockManagerUiState): StockManagerUiState {
        val originalOrder = state.preSortOrderCodes ?: return state.copy(sortOrder = null)
        val orderMap = originalOrder.withIndex().associate { it.value to it.index }
        val sorted = state.entries.sortedWith { left, right ->
            val leftIndex = orderMap[left.code.lowercase()] ?: Int.MAX_VALUE
            val rightIndex = orderMap[right.code.lowercase()] ?: Int.MAX_VALUE
            leftIndex.compareTo(rightIndex)
        }
        return state.copy(
            entries = sorted,
            sortOrder = null,
            preSortOrderCodes = null,
        )
    }

    private fun scheduleStockCodeSearch(query: String) {
        stockCodeSearchJob?.cancel()
        val normalizedQuery = query.trim()
        stockCodeSearchJob = viewModelScope.launch {
            delay(STOCK_CODE_SEARCH_DEBOUNCE_MS)
            _uiState.update { state ->
                if (state.newCode.trim() != normalizedQuery) {
                    state
                } else {
                    state.copy(
                        searchingStockCode = true,
                        stockCodeSuggestionExpanded = true,
                        stockCodeSearchError = null,
                    )
                }
            }

            try {
                val results = realtimeRepository.searchStockCodes(normalizedQuery)
                _uiState.update { state ->
                    if (state.newCode.trim() != normalizedQuery) {
                        state
                    } else {
                        state.copy(
                            searchingStockCode = false,
                            stockCodeSuggestions = results,
                            stockCodeSearchError = null,
                        )
                    }
                }
            } catch (err: CancellationException) {
                throw err
            } catch (err: Exception) {
                _uiState.update { state ->
                    if (state.newCode.trim() != normalizedQuery) {
                        state
                    } else {
                        state.copy(
                            searchingStockCode = false,
                            stockCodeSuggestions = emptyList(),
                            stockCodeSearchError = err.message ?: "搜索股票代码失败",
                        )
                    }
                }
            }
        }
    }

    private fun parseCountOrUpdateError(text: String): CountParseResult {
        if (text.trim().isEmpty()) {
            return CountParseResult.Valid(null)
        }
        val parsed = text.trim().toIntOrNull()
        if (parsed == null || parsed < 0) {
            _uiState.update { it.copy(addEntryError = "持仓数量必须是非负整数", addEntryMessage = null, error = null, message = null) }
            return CountParseResult.Invalid
        }
        return CountParseResult.Valid(parsed)
    }

    private fun addResolvedEntry(
        code: String,
        count: Int?,
        resolvedName: String?,
        message: String? = null,
    ) {
        _uiState.update { state ->
            if (state.entries.any { it.code.lowercase() == code }) {
                return@update state.copy(
                    searchingStockCode = false,
                    stockCodeSuggestions = emptyList(),
                    stockCodeSuggestionExpanded = false,
                    stockCodeSearchError = null,
                    addEntryError = "该股票代码已存在",
                    addEntryMessage = null,
                    error = null,
                    message = null,
                )
            }

            val nextNameMap = if (resolvedName.isNullOrBlank()) {
                state.nameMap
            } else {
                state.nameMap + (code.lowercase() to resolvedName)
            }
            state.copy(
                entries = state.entries + StockEntry(code = code, count = count),
                nameMap = nextNameMap,
                newCode = "",
                newCount = "",
                searchingStockCode = false,
                stockCodeSuggestions = emptyList(),
                stockCodeSuggestionExpanded = false,
                stockCodeSearchError = null,
                selectedNewCodeName = null,
                addEntryError = null,
                addEntryMessage = message,
                error = null,
                message = null,
                sortOrder = null,
                preSortOrderCodes = null,
            )
        }
    }

    private fun String.containsHanCharacter(): Boolean {
        return any { char ->
            Character.UnicodeScript.of(char.code) == Character.UnicodeScript.HAN
        }
    }

    private sealed class CountParseResult {
        data class Valid(val value: Int?) : CountParseResult()
        data object Invalid : CountParseResult()
    }
}
