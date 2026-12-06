package com.anonymous.stocknative.nativeapp.feature.realtime

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Inbox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalViewConfiguration
import androidx.compose.ui.platform.ViewConfiguration
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.core.model.StockHqData
import com.anonymous.stocknative.nativeapp.core.util.parseSignedNumber
import com.anonymous.stocknative.nativeapp.core.util.stripStockCodePrefixForDisplay
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.Card
import com.anonymous.stocknative.nativeapp.ui.EmptyState
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.SectionCard
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary
import com.anonymous.stocknative.nativeapp.ui.TextSubtle
import com.anonymous.stocknative.nativeapp.ui.signedNumberColor
import java.math.BigDecimal
import java.math.RoundingMode

/** 横向滑动的触控阈值放大倍数，让上下滑动优先于左右滑动。 */
private const val HorizontalScrollSlopFactor = 2.5f

/** 横向滑动才能看到的额外列的宽度。 */
private val ExtraColumnWidth = 76.dp

private enum class RealtimeSortField { ChangePercent, Profit }
private enum class RealtimeSortDirection { Desc, Asc }

private data class RealtimeSortState(
    val field: RealtimeSortField,
    val direction: RealtimeSortDirection,
)

@Composable
internal fun StockRealtimeTable(
    stocks: List<StockHqData>,
    onOpenStock: (StockHqData) -> Unit,
    modifier: Modifier = Modifier,
) {
    var sortState by remember { mutableStateOf<RealtimeSortState?>(null) }

    val displayedStocks = remember(stocks, sortState) {
        val activeSort = sortState ?: return@remember stocks
        stocks.sortedWith { a, b ->
            val aVal = when (activeSort.field) {
                RealtimeSortField.ChangePercent -> parseSignedNumber(a.changePercent)
                RealtimeSortField.Profit -> parseSignedNumber(a.profit)
            }
            val bVal = when (activeSort.field) {
                RealtimeSortField.ChangePercent -> parseSignedNumber(b.changePercent)
                RealtimeSortField.Profit -> parseSignedNumber(b.profit)
            }
            when {
                aVal == null && bVal == null -> 0
                aVal == null -> 1
                bVal == null -> -1
                activeSort.direction == RealtimeSortDirection.Desc -> bVal.compareTo(aVal)
                else -> aVal.compareTo(bVal)
            }
        }
    }

    fun toggleSort(field: RealtimeSortField) {
        sortState = when {
            sortState?.field != field -> RealtimeSortState(field, RealtimeSortDirection.Desc)
            sortState?.direction == RealtimeSortDirection.Desc -> RealtimeSortState(field, RealtimeSortDirection.Asc)
            else -> null
        }
    }

    SectionCard(modifier = modifier) {
        BoxWithConstraints {
            val tableWidth = maxWidth
            val spacing = SpacingSm

            // 略微放宽“股票”列占比（1.15 : 0.95 : 1.0 : 1.0），减少 4-5 字股票名截断；
            // “股票”列固定不滑动，其余列位于横向滑动区域内。
            val stockColumnWidth = (tableWidth - spacing * 3) * 1.15f / 4.10f
            val scrollViewportWidth = tableWidth - stockColumnWidth - spacing
            val existingColumnUnit = (scrollViewportWidth - spacing * 2) / 2.95f
            val changePercentWidth = existingColumnUnit * 0.95f
            val profitWidth = existingColumnUnit * 1.0f
            val priceWidth = existingColumnUnit * 1.0f
            val scrollContentWidth = scrollViewportWidth + (ExtraColumnWidth + spacing) * 4

            val scrollState = rememberScrollState()
            val cardColor = Card
            val dividerColor = Border
            val showPinnedDivider = scrollState.value > 0
            val showRightFade = scrollState.canScrollForward

            // 放大横向滑动的触控阈值，降低左右滑动灵敏度，保证上下滑动优先。
            val defaultViewConfiguration = LocalViewConfiguration.current
            val tableViewConfiguration = remember(defaultViewConfiguration) {
                object : ViewConfiguration by defaultViewConfiguration {
                    override val touchSlop: Float
                        get() = defaultViewConfiguration.touchSlop * HorizontalScrollSlopFactor
                }
            }

            CompositionLocalProvider(LocalViewConfiguration provides tableViewConfiguration) {
                Column(verticalArrangement = Arrangement.spacedBy(spacing)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(spacing),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        TableHeaderCell(
                            label = "股票",
                            modifier = Modifier.width(stockColumnWidth),
                            textAlign = TextAlign.Start,
                        )
                        Box(modifier = Modifier.weight(1f)) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .horizontalScroll(scrollState)
                                    .drawScrollEdgeHints(
                                        showLeftDivider = showPinnedDivider,
                                        showRightFade = showRightFade,
                                        edgeColor = cardColor,
                                        dividerColor = dividerColor,
                                    ),
                            ) {
                                Row(
                                    modifier = Modifier.width(scrollContentWidth),
                                    horizontalArrangement = Arrangement.spacedBy(spacing),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    SortableHeaderCell(
                                        label = "涨跌幅",
                                        activeDirection = sortState?.takeIf { it.field == RealtimeSortField.ChangePercent }?.direction,
                                        onClick = { toggleSort(RealtimeSortField.ChangePercent) },
                                        modifier = Modifier
                                            .width(changePercentWidth)
                                            .testTag("realtime.sort.changePercent"),
                                    )
                                    SortableHeaderCell(
                                        label = "今日盈亏",
                                        activeDirection = sortState?.takeIf { it.field == RealtimeSortField.Profit }?.direction,
                                        onClick = { toggleSort(RealtimeSortField.Profit) },
                                        modifier = Modifier
                                            .width(profitWidth)
                                            .testTag("realtime.sort.profit"),
                                    )
                                    TableHeaderCell(
                                        label = if (showRightFade) "现价/持仓 ›" else "现价/持仓",
                                        modifier = Modifier.width(priceWidth),
                                    )
                                    TableHeaderCell(
                                        label = "涨跌额",
                                        modifier = Modifier.width(ExtraColumnWidth),
                                        textAlign = TextAlign.Center,
                                    )
                                    TableHeaderCell(
                                        label = "最高",
                                        modifier = Modifier.width(ExtraColumnWidth),
                                        textAlign = TextAlign.Center,
                                    )
                                    TableHeaderCell(
                                        label = "最低",
                                        modifier = Modifier.width(ExtraColumnWidth),
                                        textAlign = TextAlign.Center,
                                    )
                                    TableHeaderCell(
                                        label = "成交量",
                                        modifier = Modifier.width(ExtraColumnWidth),
                                        textAlign = TextAlign.Center,
                                    )
                                }
                            }
                        }
                    }

                    HorizontalDivider(color = Border)

                    if (displayedStocks.isEmpty()) {
                        EmptyState(
                            icon = Icons.Filled.Inbox,
                            message = "暂无持仓数据",
                        )
                    } else {
                        displayedStocks.forEachIndexed { index, stock ->
                            if (index > 0) {
                                HorizontalDivider(color = Border.copy(alpha = 0.7f))
                            }
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable(
                                        onClickLabel = "查看${stock.name}详情",
                                        role = Role.Button,
                                    ) { onOpenStock(stock) }
                                    .padding(vertical = 2.dp),
                                horizontalArrangement = Arrangement.spacedBy(spacing),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(
                                    modifier = Modifier.width(stockColumnWidth),
                                    verticalArrangement = Arrangement.spacedBy(2.dp),
                                ) {
                                    Text(
                                        text = stock.name,
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = TextPrimary,
                                        fontWeight = FontWeight.Bold,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                    Text(
                                        text = stripStockCodePrefixForDisplay(stock.code),
                                        style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                                        fontWeight = FontWeight.SemiBold,
                                        color = TextMuted,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }

                                Row(
                                    modifier = Modifier
                                        .weight(1f)
                                        .horizontalScroll(scrollState)
                                        .drawScrollEdgeHints(
                                            showLeftDivider = showPinnedDivider,
                                            showRightFade = showRightFade,
                                            edgeColor = cardColor,
                                            dividerColor = dividerColor,
                                        ),
                                ) {
                                    Row(
                                        modifier = Modifier.width(scrollContentWidth),
                                        horizontalArrangement = Arrangement.spacedBy(spacing),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        TableValueCell(
                                            value = formatSignedValue(stock.changePercent, "%"),
                                            color = signedNumberColor(stock.changePercent),
                                            modifier = Modifier.width(changePercentWidth),
                                            emphasized = true,
                                            large = true,
                                            textAlign = TextAlign.Center,
                                        )

                                        TableValueCell(
                                            value = formatSignedValue(stock.profit),
                                            color = signedNumberColor(stock.profit),
                                            modifier = Modifier.width(profitWidth),
                                            emphasized = isNormalValue(stock.profit),
                                            large = true,
                                            textAlign = TextAlign.Center,
                                        )

                                        Column(
                                            modifier = Modifier.width(priceWidth),
                                            horizontalAlignment = Alignment.End,
                                            verticalArrangement = Arrangement.spacedBy(2.dp),
                                        ) {
                                            Text(
                                                text = stock.priceFormatted,
                                                style = MaterialTheme.typography.titleSmall.copy(fontFeatureSettings = "tnum"),
                                                color = signedNumberColor(stock.changePercent),
                                                fontWeight = FontWeight.SemiBold,
                                                textAlign = TextAlign.End,
                                            )
                                            Text(
                                                text = formatPositionValueToInteger(stock.positionValue),
                                                style = MaterialTheme.typography.titleSmall.copy(fontFeatureSettings = "tnum"),
                                                color = TextPrimary,
                                                fontWeight = if (isNormalValue(stock.positionValue)) FontWeight.SemiBold else FontWeight.Normal,
                                                textAlign = TextAlign.End,
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis,
                                            )
                                        }

                                        TableValueCell(
                                            value = formatSignedValue(stock.priceChange),
                                            color = signedNumberColor(stock.priceChange),
                                            modifier = Modifier.width(ExtraColumnWidth),
                                            emphasized = isNormalValue(stock.priceChange),
                                            textAlign = TextAlign.Center,
                                        )

                                        TableValueCell(
                                            value = displayOrDash(stock.high),
                                            color = TextPrimary,
                                            modifier = Modifier.width(ExtraColumnWidth),
                                            textAlign = TextAlign.Center,
                                        )

                                        TableValueCell(
                                            value = displayOrDash(stock.low),
                                            color = TextPrimary,
                                            modifier = Modifier.width(ExtraColumnWidth),
                                            textAlign = TextAlign.Center,
                                        )

                                        TableValueCell(
                                            value = displayOrDash(stock.volume),
                                            color = TextPrimary,
                                            modifier = Modifier.width(ExtraColumnWidth),
                                            textAlign = TextAlign.Center,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

private fun Modifier.drawScrollEdgeHints(
    showLeftDivider: Boolean,
    showRightFade: Boolean,
    edgeColor: Color,
    dividerColor: Color,
): Modifier = drawWithContent {
    drawContent()
    if (showLeftDivider) {
        drawLine(
            color = dividerColor.copy(alpha = 0.8f),
            start = Offset(0f, 0f),
            end = Offset(0f, size.height),
            strokeWidth = 1.dp.toPx(),
        )
    }
    if (showRightFade) {
        val fadeWidth = 14.dp.toPx()
        drawRect(
            brush = Brush.horizontalGradient(
                colors = listOf(Color.Transparent, edgeColor.copy(alpha = 0.85f)),
                startX = size.width - fadeWidth,
                endX = size.width,
            ),
            topLeft = Offset(size.width - fadeWidth, 0f),
            size = Size(fadeWidth, size.height),
        )
    }
}

@Composable
private fun SortableHeaderCell(
    label: String,
    activeDirection: RealtimeSortDirection?,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val suffix = when (activeDirection) {
        RealtimeSortDirection.Desc -> " ↓"
        RealtimeSortDirection.Asc -> " ↑"
        null -> ""
    }
    Box(
        modifier = modifier
            .clip(RoundedCornerShape(6.dp))
            .clickable(onClick = onClick)
            .padding(vertical = 2.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = "$label$suffix",
            style = MaterialTheme.typography.labelSmall,
            color = if (activeDirection != null) Primary else TextMuted,
            fontWeight = if (activeDirection != null) FontWeight.SemiBold else FontWeight.Normal,
            textAlign = TextAlign.Center,
            maxLines = 1,
        )
    }
}

@Composable
private fun TableHeaderCell(
    label: String,
    modifier: Modifier = Modifier,
    textAlign: TextAlign = TextAlign.End,
) {
    Text(
        text = label,
        style = MaterialTheme.typography.labelSmall,
        color = TextMuted,
        modifier = modifier,
        textAlign = textAlign,
        maxLines = 1,
    )
}

@Composable
private fun TableValueCell(
    value: String,
    color: Color,
    modifier: Modifier = Modifier,
    emphasized: Boolean = false,
    large: Boolean = false,
    textAlign: TextAlign = TextAlign.End,
) {
    val baseStyle = when {
        large -> MaterialTheme.typography.titleMedium
        emphasized -> MaterialTheme.typography.bodyMedium
        else -> MaterialTheme.typography.bodySmall
    }
    Text(
        text = value,
        style = baseStyle.copy(fontFeatureSettings = "tnum"),
        color = color,
        fontWeight = if (emphasized) FontWeight.Bold else FontWeight.Medium,
        modifier = modifier,
        textAlign = textAlign,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
}

private fun isNormalValue(raw: String?): Boolean {
    val value = raw?.trim().orEmpty()
    return value.isNotBlank() && value != "-"
}

private fun displayOrDash(raw: String?): String {
    return raw?.trim().orEmpty().ifBlank { "-" }
}

private fun formatPositionValueToInteger(raw: String?): String {
    val normalized = raw?.trim().orEmpty()
    if (normalized.isBlank() || normalized == "-") {
        return "-"
    }
    val number = normalized.replace(",", "").toDoubleOrNull() ?: return normalized
    return BigDecimal(number).setScale(0, RoundingMode.HALF_UP).toPlainString()
}
