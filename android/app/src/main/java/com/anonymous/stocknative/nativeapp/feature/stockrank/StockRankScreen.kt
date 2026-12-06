package com.anonymous.stocknative.nativeapp.feature.stockrank

import android.app.DatePickerDialog
import android.content.Context
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.DateRange
import androidx.compose.material.icons.filled.Inbox
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.pullrefresh.PullRefreshIndicator
import androidx.compose.material.pullrefresh.pullRefresh
import androidx.compose.material.pullrefresh.rememberPullRefreshState
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.anonymous.stocknative.nativeapp.core.model.StockRankItem
import com.anonymous.stocknative.nativeapp.core.util.openAppUrlOrWeb
import com.anonymous.stocknative.nativeapp.core.util.resolveEastmoneyPostAppUrl
import com.anonymous.stocknative.nativeapp.core.util.resolveEastmoneyPostWebUrl
import com.anonymous.stocknative.nativeapp.core.util.resolveEastmoneyStockQuoteAppUrl
import com.anonymous.stocknative.nativeapp.core.util.resolveEastmoneyStockQuoteWebUrl
import com.anonymous.stocknative.nativeapp.ui.Background
import com.anonymous.stocknative.nativeapp.ui.BannerTone
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.Card
import com.anonymous.stocknative.nativeapp.ui.EmptyState
import com.anonymous.stocknative.nativeapp.ui.LoadingState
import com.anonymous.stocknative.nativeapp.ui.NoticeBanner
import com.anonymous.stocknative.nativeapp.ui.PageHorizontalPadding
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.PrimaryContainer
import com.anonymous.stocknative.nativeapp.ui.SectionCard
import com.anonymous.stocknative.nativeapp.ui.SpacingLg
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.SpacingXs
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary
import com.anonymous.stocknative.nativeapp.ui.TextSubtle
import kotlinx.coroutines.launch
import java.util.Calendar
import java.util.Locale

@OptIn(
    ExperimentalMaterialApi::class,
    ExperimentalMaterial3Api::class,
    ExperimentalComposeUiApi::class,
)
@Composable
fun StockRankScreen(
    viewModel: StockRankViewModel,
    onAskAi: (StockRankItem) -> Unit = {},
) {
    val uiState = viewModel.uiState.collectAsStateWithLifecycle().value
    val listState = rememberLazyListState()
    val scope = rememberCoroutineScope()
    var transientError by remember { mutableStateOf<String?>(null) }

    val lifecycleOwner = LocalLifecycleOwner.current
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_START) {
                viewModel.onScreenVisible()
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
        }
    }

    if (uiState.loading && !uiState.hasCompletedInitialLoad) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .semantics { testTagsAsResourceId = true }
                .padding(PageHorizontalPadding),
            verticalArrangement = Arrangement.Center,
        ) {
            LoadingState("正在加载人气股票...")
        }
        return
    }

    val pullRefreshState = rememberPullRefreshState(
        refreshing = uiState.refreshing,
        onRefresh = viewModel::refresh,
    )

    val context = LocalContext.current
    val openDatePicker = {
        showDatePickerDialog(
            context = context,
            initialDate = uiState.dateInput.ifBlank { uiState.queryDate },
            onDateSelected = viewModel::onDateInputChange,
        )
    }
    val showScrollTopButton by remember {
        derivedStateOf {
            listState.firstVisibleItemIndex > 2 || listState.firstVisibleItemScrollOffset > 420
        }
    }
    val shortDateLabel = remember(uiState.queryDate) {
        formatShortQueryDate(uiState.queryDate)
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .semantics { testTagsAsResourceId = true }
            .pullRefresh(pullRefreshState),
    ) {
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = PageHorizontalPadding),
            state = listState,
            verticalArrangement = Arrangement.spacedBy(SpacingMd),
        ) {
            item { Spacer(modifier = Modifier.height(SpacingSm)) }

            item {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                    color = Card,
                    border = BorderStroke(1.dp, Border),
                ) {
                    Row(
                        modifier = Modifier
                            .height(54.dp)
                            .padding(horizontal = 6.dp, vertical = 4.dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Row(
                            modifier = Modifier
                                .weight(1f)
                                .fillMaxHeight()
                                .background(Background, RoundedCornerShape(10.dp))
                                .padding(start = 10.dp, end = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Icon(
                                modifier = Modifier.size(18.dp),
                                imageVector = Icons.Filled.Search,
                                contentDescription = null,
                                tint = TextSubtle,
                            )
                            BasicTextField(
                                modifier = Modifier
                                    .weight(1f)
                                    .fillMaxHeight()
                                    .testTag("stockRank.nameFilter"),
                                value = uiState.searchInput,
                                onValueChange = viewModel::onSearchInputChange,
                                singleLine = true,
                                textStyle = MaterialTheme.typography.bodyMedium.copy(color = TextPrimary),
                                cursorBrush = SolidColor(Primary),
                                decorationBox = { innerTextField ->
                                    Box(
                                        modifier = Modifier.fillMaxSize(),
                                        contentAlignment = Alignment.CenterStart,
                                    ) {
                                        if (uiState.searchInput.isBlank()) {
                                            Text(
                                                text = "搜索股票名",
                                                style = MaterialTheme.typography.bodyMedium,
                                                color = TextSubtle,
                                                maxLines = 1,
                                            )
                                        }
                                        innerTextField()
                                    }
                                },
                            )
                            if (uiState.searchInput.isNotEmpty()) {
                                IconButton(
                                    onClick = { viewModel.onSearchInputChange("") },
                                    modifier = Modifier
                                        .size(28.dp)
                                        .testTag("stockRank.clearSearch"),
                                ) {
                                    Icon(
                                        imageVector = Icons.Filled.Close,
                                        contentDescription = "清除搜索",
                                        tint = TextSubtle,
                                        modifier = Modifier.size(16.dp),
                                    )
                                }
                            }
                        }
                        Row(
                            modifier = Modifier
                                .fillMaxHeight()
                                .clip(RoundedCornerShape(8.dp))
                                .toggleable(
                                    value = uiState.distinctCode,
                                    role = Role.Checkbox,
                                    onValueChange = viewModel::onToggleDistinct,
                                )
                                .testTag("stockRank.distinctCode")
                                .padding(end = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Checkbox(
                                modifier = Modifier
                                    .size(32.dp)
                                    .scale(0.76f),
                                checked = uiState.distinctCode,
                                onCheckedChange = null,
                            )
                            Text(
                                text = "去重",
                                style = MaterialTheme.typography.labelLarge,
                                color = TextPrimary,
                            )
                        }
                        Box(
                            modifier = Modifier
                                .width(1.dp)
                                .height(22.dp)
                                .background(Border),
                        )
                        Row(
                            modifier = Modifier
                                .fillMaxHeight()
                                .clip(RoundedCornerShape(10.dp))
                                .background(PrimaryContainer.copy(alpha = 0.65f))
                                .clickable(onClick = openDatePicker)
                                .testTag("stockRank.datePicker")
                                .padding(horizontal = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                        ) {
                            Icon(
                                modifier = Modifier.size(16.dp),
                                imageVector = Icons.Filled.DateRange,
                                contentDescription = "选择日期，当前 ${uiState.queryDate}",
                                tint = Primary,
                            )
                            Text(
                                text = shortDateLabel,
                                style = MaterialTheme.typography.labelMedium,
                                fontWeight = FontWeight.SemiBold,
                                color = Primary,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }

            if (!uiState.error.isNullOrBlank()) {
                item {
                    NoticeBanner(text = uiState.error.orEmpty(), tone = BannerTone.Error)
                }
            }

            if (!transientError.isNullOrBlank()) {
                item {
                    NoticeBanner(text = transientError.orEmpty(), tone = BannerTone.Error)
                }
            }

            if (uiState.items.isEmpty()) {
                item {
                    SectionCard {
                        EmptyState(
                            icon = Icons.Filled.Inbox,
                            message = "暂无数据",
                        )
                    }
                }
            } else {
                items(uiState.items, key = { "${it.market}${it.code}-${it.calcTime}" }) { item ->
                    StockRankCard(
                        item = item,
                        queryDate = uiState.queryDate,
                        onOpenStock = {
                            val opened = openAppUrlOrWeb(
                                context = context,
                                appUrl = resolveEastmoneyStockQuoteAppUrl(item.market, item.code),
                                webUrl = resolveEastmoneyStockQuoteWebUrl(item.market, item.code),
                            )
                            if (!opened) {
                                transientError = "打开股票链接失败"
                            }
                        },
                        onOpenPost = { post ->
                            val opened = openAppUrlOrWeb(
                                context = context,
                                appUrl = resolveEastmoneyPostAppUrl(post),
                                webUrl = resolveEastmoneyPostWebUrl(post),
                            )
                            if (!opened) {
                                transientError = "打开资讯/公告链接失败"
                            }
                        },
                        onAskAi = { onAskAi(item) },
                    )
                }
            }

            item { Spacer(modifier = Modifier.height(18.dp)) }
        }

        PullRefreshIndicator(
            refreshing = uiState.refreshing,
            state = pullRefreshState,
            modifier = Modifier.align(Alignment.TopCenter),
        )

        if (showScrollTopButton) {
            SmallFloatingActionButton(
                modifier = Modifier
                    .align(Alignment.BottomEnd)
                    .padding(SpacingLg)
                    .testTag("stockRank.scrollTop"),
                shape = CircleShape,
                containerColor = Primary,
                contentColor = MaterialTheme.colorScheme.onPrimary,
                onClick = {
                    scope.launch {
                        listState.animateScrollToItem(0)
                    }
                },
            ) {
                Icon(
                    imageVector = Icons.Filled.KeyboardArrowUp,
                    contentDescription = "回到顶部",
                )
            }
        }
    }
}

private fun formatShortQueryDate(queryDate: String): String {
    val parts = queryDate.trim().split("-")
    return if (parts.size == 3) "${parts[1]}-${parts[2]}" else queryDate
}

private fun showDatePickerDialog(
    context: Context,
    initialDate: String?,
    onDateSelected: (String) -> Unit,
) {
    val calendar = Calendar.getInstance()
    parseDateParts(initialDate)?.let { (year, month, day) ->
        calendar.set(year, month - 1, day)
    }
    DatePickerDialog(
        context,
        { _, year, month, dayOfMonth ->
            onDateSelected(
                String.format(Locale.US, "%04d-%02d-%02d", year, month + 1, dayOfMonth),
            )
        },
        calendar.get(Calendar.YEAR),
        calendar.get(Calendar.MONTH),
        calendar.get(Calendar.DAY_OF_MONTH),
    ).show()
}

private fun parseDateParts(value: String?): Triple<Int, Int, Int>? {
    val normalized = value?.trim().orEmpty()
    val parts = normalized.split("-")
    if (parts.size != 3) {
        return null
    }
    val year = parts[0].toIntOrNull() ?: return null
    val month = parts[1].toIntOrNull() ?: return null
    val day = parts[2].toIntOrNull() ?: return null
    if (month !in 1..12 || day !in 1..31) {
        return null
    }
    return Triple(year, month, day)
}
