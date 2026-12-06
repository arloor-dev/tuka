package com.anonymous.stocknative.nativeapp.feature.stockrank

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.core.model.Post
import com.anonymous.stocknative.nativeapp.core.model.StockRankItem
import com.anonymous.stocknative.nativeapp.core.util.formatFloatMarketCap
import com.anonymous.stocknative.nativeapp.core.util.formatRate
import com.anonymous.stocknative.nativeapp.core.util.formatVolume
import com.anonymous.stocknative.nativeapp.core.util.stripStockCodePrefixForDisplay
import com.anonymous.stocknative.nativeapp.ui.BannerTone
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.CardVariant
import com.anonymous.stocknative.nativeapp.ui.NoticeBanner
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.PrimaryContainer
import com.anonymous.stocknative.nativeapp.ui.SectionCard
import com.anonymous.stocknative.nativeapp.ui.SmallCornerRadius
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.SpacingXs
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary
import com.anonymous.stocknative.nativeapp.ui.TextSubtle
import com.anonymous.stocknative.nativeapp.ui.signedNumberColor
import java.util.Locale

@Composable
fun StockRankCard(
    item: StockRankItem,
    queryDate: String = "",
    onOpenStock: () -> Unit,
    onOpenPost: (Post) -> Unit,
    onAskAi: () -> Unit = {},
) {
    val realtime = item.realtimeData
    val dayChange = formatDayChange(item.dayChange)
    val dayChangeColor = signedNumberColor(item.dayChange)
    val displayTime = formatCompactCalcTime(item.calcTime, queryDate)

    SectionCard(modifier = Modifier.clickable { onOpenStock() }) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = item.name,
                        modifier = Modifier.weight(1f, fill = false),
                        color = Primary,
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = stripStockCodePrefixForDisplay(item.code),
                        color = TextMuted,
                        style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                        fontWeight = FontWeight.SemiBold,
                    )
                    realtime?.bankuai
                        ?.trim()
                        ?.takeIf { it.isNotEmpty() }
                        ?.let { sector ->
                            Box(
                                modifier = Modifier
                                    .clip(RoundedCornerShape(999.dp))
                                    .background(CardVariant)
                                    .padding(horizontal = 8.dp, vertical = 2.dp),
                            ) {
                                Text(
                                    text = sector,
                                    color = TextMuted,
                                    style = MaterialTheme.typography.labelSmall,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                }
                Text(
                    text = "排名 ${item.currentRank}",
                    color = TextPrimary,
                    style = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum"),
                    fontWeight = FontWeight.Bold,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .padding(end = SpacingSm),
                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = displayTime,
                        color = TextSubtle,
                        style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                        maxLines = 1,
                    )
                    Text(
                        text = "·",
                        color = TextSubtle,
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "日变",
                            color = TextMuted,
                            style = MaterialTheme.typography.bodySmall,
                            fontWeight = FontWeight.Medium,
                        )
                        Text(
                            text = dayChange,
                            color = dayChangeColor,
                            style = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum"),
                            fontWeight = FontWeight.Bold,
                        )
                    }
                }

                Row(
                    modifier = Modifier
                        .clip(RoundedCornerShape(999.dp))
                        .background(PrimaryContainer.copy(alpha = 0.72f))
                        .clickable(onClick = onAskAi)
                        .testTag("stockRank.askAi.${stripStockCodePrefixForDisplay(item.code)}")
                        .padding(horizontal = 10.dp, vertical = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        imageVector = Icons.Filled.AutoAwesome,
                        contentDescription = null,
                        tint = Primary,
                        modifier = Modifier.size(14.dp),
                    )
                    Text(
                        text = "问 AI",
                        color = Primary,
                        style = MaterialTheme.typography.labelMedium,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }

            if (realtime != null) {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(SpacingSm),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        StockRankMetricCell(
                            modifier = Modifier.weight(1f),
                            label = "涨跌幅",
                            value = formatRate(realtime.priceChangeRate),
                            valueColor = signedNumberColor(realtime.priceChangeRate),
                        )
                        StockRankMetricCell(
                            modifier = Modifier.weight(1f),
                            label = "换手率",
                            value = formatRate(realtime.turnoverRate),
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        StockRankMetricCell(
                            modifier = Modifier.weight(1f),
                            label = "流通市值",
                            value = formatFloatMarketCap(realtime.floatMarketCapitalization),
                        )
                        StockRankMetricCell(
                            modifier = Modifier.weight(1f),
                            label = "成交量",
                            value = formatVolume(realtime.tradingVolume),
                        )
                    }
                }
            }

            if (!item.todayPostsFetchErr.isNullOrBlank()) {
                NoticeBanner(text = item.todayPostsFetchErr, tone = BannerTone.Error)
            }

            if (item.todayPosts.isNotEmpty()) {
                HorizontalDivider(color = Border.copy(alpha = 0.65f))
                Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                    item.todayPosts.forEachIndexed { index, post ->
                        if (index > 0) {
                            HorizontalDivider(color = Border.copy(alpha = 0.45f))
                        }
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable { onOpenPost(post) }
                                .padding(vertical = 2.dp),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = post.postTitle,
                                style = MaterialTheme.typography.bodyMedium,
                                color = TextPrimary,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    text = post.postDisplayTime.ifBlank { post.postPublishTime },
                                    style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                                    color = TextSubtle,
                                )
                                Text(
                                    text = "阅 ${post.postClickCount}  评 ${post.postCommentCount}  转 ${post.postForwardCount}",
                                    style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                                    color = TextSubtle,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun StockRankMetricCell(
    modifier: Modifier = Modifier,
    label: String,
    value: String,
    valueColor: Color = TextPrimary,
) {
    Row(
        modifier = modifier
            .clip(RoundedCornerShape(SmallCornerRadius + 2.dp))
            .background(CardVariant)
            .padding(horizontal = SpacingMd, vertical = 8.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = label,
            color = TextMuted,
            style = MaterialTheme.typography.bodySmall,
            fontWeight = FontWeight.Medium,
        )
        Text(
            text = value,
            color = valueColor,
            style = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum"),
            fontWeight = FontWeight.Bold,
            maxLines = 1,
        )
    }
}

private fun formatCompactCalcTime(calcTime: String, queryDate: String): String {
    val trimmed = calcTime.trim()
    if (trimmed.isEmpty()) return "-"
    val parts = trimmed.split(" ")
    if (parts.size == 2) {
        val datePart = parts[0]
        val timePart = parts[1].take(5)
        if (queryDate.isNotBlank() && datePart == queryDate) {
            return "$timePart 更新"
        }
        val dateSegments = datePart.split("-")
        if (dateSegments.size == 3) {
            return "${dateSegments[1]}-${dateSegments[2]} $timePart"
        }
    }
    return trimmed
}

private fun formatDayChange(value: Double?): String {
    if (value == null || !value.isFinite()) {
        return "-"
    }
    val wholePart = value.toLong()
    return if (kotlin.math.abs(value - wholePart.toDouble()) < 0.000001) {
        if (wholePart > 0) "+$wholePart" else wholePart.toString()
    } else {
        if (value > 0) String.format(Locale.US, "+%.2f", value) else String.format(Locale.US, "%.2f", value)
    }
}
