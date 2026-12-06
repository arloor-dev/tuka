package com.anonymous.stocknative.nativeapp.feature.stockmanager

import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.QueryStats
import androidx.compose.material.pullrefresh.PullRefreshIndicator
import androidx.compose.material.pullrefresh.pullRefresh
import androidx.compose.material.pullrefresh.rememberPullRefreshState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.util.formatPositionValue
import com.anonymous.stocknative.nativeapp.ui.BannerTone
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.Card
import com.anonymous.stocknative.nativeapp.ui.Danger
import com.anonymous.stocknative.nativeapp.ui.EmptyState
import com.anonymous.stocknative.nativeapp.ui.LoadingState
import com.anonymous.stocknative.nativeapp.ui.LoginCard
import com.anonymous.stocknative.nativeapp.ui.MinTouchTargetSize
import com.anonymous.stocknative.nativeapp.ui.NoticeBanner
import com.anonymous.stocknative.nativeapp.ui.PageHorizontalPadding
import com.anonymous.stocknative.nativeapp.ui.PageTopBar
import com.anonymous.stocknative.nativeapp.ui.RequireAuth
import com.anonymous.stocknative.nativeapp.ui.SectionCard
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary

@OptIn(ExperimentalComposeUiApi::class, ExperimentalMaterialApi::class)
@Composable
fun StockManagerScreen(
    viewModel: StockManagerViewModel,
    authManager: AuthManager,
    onBack: () -> Unit,
) {
    val uiState = viewModel.uiState.collectAsStateWithLifecycle().value
    val authState = authManager.state.collectAsStateWithLifecycle().value
    val context = LocalContext.current
    val hapticFeedback = LocalHapticFeedback.current
    val listState = rememberLazyListState()
    var listViewportTop by remember { mutableFloatStateOf(0f) }
    var listViewportBottom by remember { mutableFloatStateOf(0f) }
    var discardConfirmOpen by remember { mutableStateOf(false) }

    val handleBack: () -> Unit = {
        if (uiState.hasEntryEdits && !uiState.saving) {
            discardConfirmOpen = true
        } else {
            onBack()
        }
    }

    BackHandler(enabled = uiState.hasEntryEdits && !uiState.saving) {
        discardConfirmOpen = true
    }

    LaunchedEffect(authState.token, authState.user?.id) {
        viewModel.load()
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .semantics { testTagsAsResourceId = true }
            .imePadding(),
    ) {
        PageTopBar(
            title = "持仓管理",
            onBack = handleBack,
            backTestTag = "stockManager.backButton",
        )

        RequireAuth(
            isLoggedIn = !uiState.noAuth,
            isRestoring = authState.loading,
            loginContent = {
                LoginCard(
                    authenticating = authState.authenticating,
                    error = uiState.error,
                    onLogin = { username, password ->
                        authManager.login(username, password)
                        viewModel.load()
                    },
                )
            },
        ) {
            // 仅首次加载（列表为空）时整屏 Loading；已有数据时刷新不遮挡内容。
            if (uiState.loading && uiState.entries.isEmpty()) {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(PageHorizontalPadding),
                    verticalArrangement = Arrangement.Center,
                ) {
                    LoadingState("加载中...")
                }
                return@RequireAuth
            }

            val pullRefreshState = rememberPullRefreshState(
                refreshing = uiState.loading && uiState.entries.isNotEmpty(),
                onRefresh = viewModel::load,
            )

            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth()
                    .pullRefresh(pullRefreshState),
            ) {
                LazyColumn(
                    state = listState,
                    modifier = Modifier
                        .fillMaxSize()
                        .onGloballyPositioned { coordinates ->
                            val top = coordinates.positionInWindow().y
                            listViewportTop = top
                            listViewportBottom = top + coordinates.size.height
                        }
                        .padding(horizontal = PageHorizontalPadding),
                    contentPadding = PaddingValues(top = SpacingMd, bottom = SpacingMd),
                    verticalArrangement = Arrangement.spacedBy(SpacingMd),
                ) {
                    item {
                        SectionCard(contentPadding = SpacingMd) {
                            Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                                Text(
                                    "添加新股票",
                                    style = MaterialTheme.typography.titleSmall,
                                    color = TextPrimary,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                StockCodeInput(
                                    value = uiState.newCode,
                                    onValueChange = viewModel::updateNewCode,
                                    searching = uiState.searchingStockCode,
                                    suggestions = uiState.stockCodeSuggestions,
                                    expanded = uiState.stockCodeSuggestionExpanded,
                                    searchError = uiState.stockCodeSearchError,
                                    onDismiss = viewModel::dismissStockCodeSuggestions,
                                    onSuggestionSelected = viewModel::selectStockCodeSuggestion,
                                )
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    OutlinedTextField(
                                        modifier = Modifier
                                            .weight(1f)
                                            .heightIn(min = MinTouchTargetSize)
                                            .testTag("stockManager.countInput"),
                                        value = uiState.newCount,
                                        onValueChange = viewModel::updateNewCount,
                                        label = { Text("数量（可选）") },
                                        textStyle = MaterialTheme.typography.bodyMedium,
                                        singleLine = true,
                                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                    )
                                    Button(
                                        modifier = Modifier
                                            .heightIn(min = MinTouchTargetSize)
                                            .testTag("stockManager.addButton"),
                                        enabled = !uiState.searchingStockCode && !uiState.saving,
                                        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
                                        onClick = viewModel::addEntry,
                                    ) {
                                        Text(
                                            when {
                                                uiState.searchingStockCode -> "搜索中..."
                                                uiState.saving -> "保存中..."
                                                else -> "添加"
                                            },
                                            style = MaterialTheme.typography.bodyMedium,
                                        )
                                    }
                                }
                                if (!uiState.addEntryMessage.isNullOrBlank()) {
                                    NoticeBanner(
                                        modifier = Modifier.testTag("stockManager.addSuccess"),
                                        text = uiState.addEntryMessage.orEmpty(),
                                        tone = BannerTone.Success,
                                    )
                                }
                                if (!uiState.addEntryError.isNullOrBlank()) {
                                    NoticeBanner(
                                        modifier = Modifier.testTag("stockManager.addError"),
                                        text = uiState.addEntryError.orEmpty(),
                                        tone = BannerTone.Error,
                                    )
                                }
                            }
                        }
                    }

                    item {
                        SectionCard {
                            Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text(
                                        "当前股票列表",
                                        style = MaterialTheme.typography.titleMedium,
                                        color = TextPrimary,
                                    )
                                    Text(
                                        "${uiState.entries.size} 项",
                                        color = TextMuted,
                                        style = MaterialTheme.typography.bodySmall,
                                    )
                                }
                                Text(
                                    text = "长按股票行并上下拖动，可调整显示顺序。",
                                    color = TextMuted,
                                    style = MaterialTheme.typography.bodySmall,
                                )

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            OutlinedButton(
                                modifier = Modifier
                                    .weight(1f)
                                    .testTag("stockManager.sortAsc"),
                                onClick = { viewModel.sortByPositionValue(SortOrder.Asc) },
                                contentPadding = PaddingValues(horizontal = SpacingSm, vertical = 6.dp),
                            ) {
                                Text(
                                    text = "持仓升序",
                                    style = MaterialTheme.typography.bodyMedium.copy(fontWeight = FontWeight.SemiBold),
                                    maxLines = 1,
                                    softWrap = false,
                                )
                            }
                            OutlinedButton(
                                modifier = Modifier
                                    .weight(1f)
                                    .testTag("stockManager.sortDesc"),
                                onClick = { viewModel.sortByPositionValue(SortOrder.Desc) },
                                contentPadding = PaddingValues(horizontal = SpacingSm, vertical = 6.dp),
                            ) {
                                Text(
                                    text = "持仓降序",
                                    style = MaterialTheme.typography.bodyMedium.copy(fontWeight = FontWeight.SemiBold),
                                    maxLines = 1,
                                    softWrap = false,
                                )
                            }
                            OutlinedButton(
                                modifier = Modifier
                                    .weight(1f)
                                    .testTag("stockManager.resetEdits"),
                                onClick = viewModel::resetEntries,
                                enabled = uiState.hasEntryEdits && !uiState.saving,
                                contentPadding = PaddingValues(horizontal = SpacingSm, vertical = 6.dp),
                            ) {
                                Text(
                                    text = "重置编辑",
                                    style = MaterialTheme.typography.bodyMedium.copy(fontWeight = FontWeight.SemiBold),
                                    maxLines = 1,
                                    softWrap = false,
                                )
                            }
                        }
                        HorizontalDivider(color = Border)

                        if (uiState.entries.isEmpty()) {
                            EmptyState(
                                icon = Icons.Filled.QueryStats,
                                message = "暂无股票，请先添加",
                            )
                        } else {
                            StockManagerTableHeader()
                            HorizontalDivider(color = Border)

                            val fallbackRowDragStepPx = with(LocalDensity.current) { STOCK_MANAGER_ROW_DRAG_STEP_DP.dp.toPx() }
                            val autoScrollEdgePx = with(LocalDensity.current) { STOCK_MANAGER_AUTO_SCROLL_EDGE_DP.dp.toPx() }
                            val autoScrollStepPx = with(LocalDensity.current) { STOCK_MANAGER_AUTO_SCROLL_STEP_DP.dp.toPx() }
                            var rowDragStepPx by remember { mutableFloatStateOf(fallbackRowDragStepPx) }
                            var draggingCode by remember { mutableStateOf<String?>(null) }
                            var dragStartIndex by remember { mutableIntStateOf(-1) }
                            var dragInsertionIndex by remember { mutableIntStateOf(-1) }
                            var dragStartFingerY by remember { mutableFloatStateOf(0f) }
                            var dragOffset by remember { mutableFloatStateOf(0f) }
                            var dragScrollOffset by remember { mutableFloatStateOf(0f) }
                            val rowBounds = remember { mutableMapOf<String, StockManagerRowBounds>() }
                            var dragRowBounds by remember { mutableStateOf<Map<String, StockManagerRowBounds>>(emptyMap()) }

                            LaunchedEffect(draggingCode) {
                                while (draggingCode != null) {
                                    val fingerY = dragStartFingerY + dragOffset - dragScrollOffset
                                    val scrollDelta = stockManagerAutoScrollDelta(
                                        fingerY = fingerY,
                                        viewportTop = listViewportTop,
                                        viewportBottom = listViewportBottom,
                                        edgeThresholdPx = autoScrollEdgePx,
                                        maxScrollStepPx = autoScrollStepPx,
                                    )
                                    if (scrollDelta != 0f) {
                                        val consumed = listState.scrollBy(scrollDelta)
                                        if (consumed != 0f) {
                                            dragOffset += consumed
                                            dragScrollOffset += consumed
                                            val nextFingerY = dragStartFingerY + dragOffset - dragScrollOffset
                                            dragInsertionIndex = resolveStockManagerDragInsertionIndex(
                                                fingerY = nextFingerY,
                                                entries = uiState.entries,
                                                rowBounds = dragRowBounds.ifEmpty { rowBounds },
                                                scrollOffset = dragScrollOffset,
                                            ) ?: (dragStartIndex + ((dragOffset - dragScrollOffset) / rowDragStepPx).toInt())
                                                .coerceIn(0, uiState.entries.size)
                                        }
                                    }
                                    withFrameNanos { }
                                }
                            }

                            uiState.entries.forEachIndexed { index, entry ->
                                val showDropIndicator = draggingCode != null &&
                                    stockManagerInsertionChangesOrder(dragStartIndex, dragInsertionIndex)
                                val rowDisplacement = stockManagerRowDisplacement(
                                    index = index,
                                    dragStartIndex = dragStartIndex,
                                    dragInsertionIndex = dragInsertionIndex,
                                    rowDragStepPx = rowDragStepPx,
                                    isReordering = draggingCode != null,
                                )
                                if (showDropIndicator && dragInsertionIndex == 0 && index == 0) {
                                    StockManagerDropIndicator()
                                }
                                key(entry.code) {
                                    val key = entry.code.lowercase()
                                    val positionValue = uiState.positionMap[key]
                                    val name = uiState.nameMap[key] ?: "未匹配名称"
                                    StockManagerTableRow(
                                        modifier = Modifier
                                            .testTag("stockManager.row.${entry.code.uppercase()}")
                                            .stockManagerDragReorder(
                                            code = entry.code,
                                            rowDisplacement = rowDisplacement,
                                            draggingCode = draggingCode,
                                            dragOffset = dragOffset,
                                            onDragStart = { touchOffsetY ->
                                                val boundsSnapshot = rowBounds.toMap()
                                                dragRowBounds = boundsSnapshot
                                                hapticFeedback.performHapticFeedback(HapticFeedbackType.LongPress)
                                                draggingCode = entry.code
                                                dragStartIndex = index
                                                dragScrollOffset = 0f
                                                rowDragStepPx = stockManagerRowStepPx(
                                                    index = index,
                                                    entries = uiState.entries,
                                                    rowBounds = boundsSnapshot.ifEmpty { rowBounds },
                                                    fallback = fallbackRowDragStepPx,
                                                )
                                                dragStartFingerY = (boundsSnapshot[entry.code]?.top ?: rowBounds[entry.code]?.top ?: 0f) + touchOffsetY
                                                dragInsertionIndex = resolveStockManagerDragInsertionIndex(
                                                    fingerY = dragStartFingerY,
                                                    entries = uiState.entries,
                                                    rowBounds = boundsSnapshot.ifEmpty { rowBounds },
                                                ) ?: index
                                                dragOffset = 0f
                                            },
                                            onDragMove = { deltaY ->
                                                if (draggingCode == entry.code) {
                                                    dragOffset += deltaY
                                                    val fingerY = dragStartFingerY + dragOffset - dragScrollOffset
                                                    dragInsertionIndex = resolveStockManagerDragInsertionIndex(
                                                        fingerY = fingerY,
                                                        entries = uiState.entries,
                                                        rowBounds = dragRowBounds.ifEmpty { rowBounds },
                                                        scrollOffset = dragScrollOffset,
                                                    ) ?: (dragStartIndex + ((dragOffset - dragScrollOffset) / rowDragStepPx).toInt())
                                                        .coerceIn(0, uiState.entries.size)
                                                }
                                            },
                                            onDragEnd = {
                                                if (dragStartIndex in uiState.entries.indices) {
                                                    viewModel.moveEntryToInsertionIndex(dragStartIndex, dragInsertionIndex)
                                                }
                                                draggingCode = null
                                                dragStartIndex = -1
                                                dragInsertionIndex = -1
                                                dragRowBounds = emptyMap()
                                                dragOffset = 0f
                                                dragScrollOffset = 0f
                                            },
                                        ),
                                        onMeasuredHeight = { heightPx ->
                                            if (heightPx > 0 && draggingCode == null) {
                                                rowDragStepPx = heightPx.toFloat()
                                            }
                                        },
                                        onPositioned = { top, bottom ->
                                            if (draggingCode == null) {
                                                rowBounds[entry.code] = StockManagerRowBounds(
                                                    index = index,
                                                    top = top,
                                                    bottom = bottom,
                                                )
                                            }
                                        },
                                        name = name,
                                        code = entry.code.uppercase(),
                                        positionValueText = if (positionValue != null) formatPositionValue(positionValue) else "-",
                                        countText = entry.count?.toString().orEmpty(),
                                        isDragging = draggingCode == entry.code,
                                        onUpdateCount = { viewModel.updateCount(index, it) },
                                        onRemove = {
                                            viewModel.removeEntry(index)
                                            Toast.makeText(context, "已删除 $name", Toast.LENGTH_SHORT).show()
                                        },
                                    )
                                }
                                if (index < uiState.entries.lastIndex) {
                                    val dropIndicatorReplacesDivider = draggingCode != null &&
                                        stockManagerInsertionChangesOrder(dragStartIndex, dragInsertionIndex) &&
                                        dragInsertionIndex == index + 1
                                    if (dropIndicatorReplacesDivider) {
                                        StockManagerDropIndicator(
                                            modifier = Modifier.graphicsLayer {
                                                translationY = rowDisplacement
                                            },
                                        )
                                    } else {
                                        HorizontalDivider(
                                            modifier = Modifier.graphicsLayer {
                                                translationY = rowDisplacement
                                            },
                                            color = Border.copy(alpha = 0.7f),
                                        )
                                    }
                                } else if (showDropIndicator && dragInsertionIndex == uiState.entries.size) {
                                    StockManagerDropIndicator(
                                        modifier = Modifier.graphicsLayer {
                                            translationY = rowDisplacement
                                        },
                                    )
                                }
                            }
                        }
                    }
                }
            }

                    // 消息/错误横幅展示在列表末尾，吸底保存栏始终可见。
                    if (!uiState.message.isNullOrBlank()) {
                        item {
                            NoticeBanner(
                                modifier = Modifier.testTag("stockManager.saveSuccess"),
                                text = uiState.message.orEmpty(),
                                tone = BannerTone.Success,
                            )
                        }
                    }

                    if (!uiState.error.isNullOrBlank()) {
                        item {
                            NoticeBanner(
                                modifier = Modifier.testTag("stockManager.saveError"),
                                text = uiState.error.orEmpty(),
                                tone = BannerTone.Error,
                            )
                        }
                    }
                }

                PullRefreshIndicator(
                    refreshing = uiState.loading && uiState.entries.isNotEmpty(),
                    state = pullRefreshState,
                    modifier = Modifier.align(Alignment.TopCenter),
                )
            }

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(Card),
            ) {
                HorizontalDivider(color = Border.copy(alpha = 0.7f))
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = PageHorizontalPadding, vertical = SpacingSm),
                    verticalArrangement = Arrangement.spacedBy(SpacingSm),
                ) {
                    Button(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = MinTouchTargetSize)
                            .testTag("stockManager.saveButton"),
                        enabled = !uiState.saving,
                        onClick = viewModel::save,
                    ) {
                        Text(
                            when {
                                uiState.saving -> "保存中..."
                                uiState.hasEntryEdits -> "保存更改（有未保存修改）"
                                else -> "保存更改"
                            },
                        )
                    }
                }
            }
        }
    }

    if (discardConfirmOpen) {
        AlertDialog(
            onDismissRequest = { discardConfirmOpen = false },
            modifier = Modifier.semantics { testTagsAsResourceId = true },
            title = { Text("有未保存的修改") },
            text = { Text("当前持仓列表的编辑尚未保存，离开后修改将被丢弃。") },
            confirmButton = {
                TextButton(
                    onClick = {
                        discardConfirmOpen = false
                        onBack()
                    },
                    modifier = Modifier.testTag("stockManager.discardConfirm"),
                ) {
                    Text("放弃修改", color = Danger)
                }
            },
            dismissButton = {
                TextButton(onClick = { discardConfirmOpen = false }) {
                    Text("继续编辑")
                }
            },
        )
    }
}
