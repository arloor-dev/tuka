package com.anonymous.stocknative.nativeapp.feature.realtime

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.Card
import com.anonymous.stocknative.nativeapp.ui.CardCornerRadius
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary
import com.anonymous.stocknative.nativeapp.ui.TextSubtle
import com.anonymous.stocknative.nativeapp.ui.signedNumberColor
import java.text.DecimalFormat

@Composable
internal fun OverviewTopRow(
    totalProfit: String,
    totalProfitRate: String,
    onCopyMetric: (label: String, value: String) -> Unit,
) {
    val totalProfitRateValue = formatSignedValue(totalProfitRate, "%")
    val totalProfitValue = formatGroupedAmount(totalProfit, decimals = 2, signed = true)
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OverviewMetricCapsule(
            label = "收益率",
            value = totalProfitRateValue,
            valueColor = signedNumberColor(totalProfitRate),
            onClick = { onCopyMetric("收益率", totalProfitRateValue) },
            modifier = Modifier.weight(1f),
        )
        OverviewMetricCapsule(
            label = "今日盈亏",
            value = totalProfitValue,
            valueColor = signedNumberColor(totalProfit),
            onClick = { onCopyMetric("今日盈亏", totalProfitValue) },
            modifier = Modifier.weight(1f),
        )
    }
}

@Composable
internal fun OverviewMetricCapsule(
    label: String,
    value: String,
    valueColor: Color = TextPrimary,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .clip(RoundedCornerShape(CardCornerRadius))
            .background(Card, RoundedCornerShape(CardCornerRadius))
            .border(
                width = 1.dp,
                color = Border,
                shape = RoundedCornerShape(CardCornerRadius),
            )
            .clickable(onClick = onClick)
            .padding(horizontal = SpacingMd, vertical = 10.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = label,
            color = TextMuted,
            style = MaterialTheme.typography.bodyMedium,
            fontWeight = FontWeight.SemiBold,
        )
        Text(
            text = value,
            color = valueColor,
            style = MaterialTheme.typography.titleSmall.copy(fontFeatureSettings = "tnum"),
            fontWeight = FontWeight.Bold,
            modifier = Modifier.weight(1f),
            textAlign = TextAlign.End,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Icon(
            imageVector = Icons.Outlined.ContentCopy,
            contentDescription = null,
            tint = TextSubtle.copy(alpha = 0.55f),
            modifier = Modifier.size(13.dp),
        )
    }
}

internal fun formatSignedValue(raw: String?, suffix: String = ""): String {
    val normalized = raw?.trim().orEmpty()
    if (normalized.isBlank()) {
        return "-"
    }
    val number = normalized.toDoubleOrNull()
    if (number == null) {
        return "$normalized$suffix"
    }
    val withoutPlus = normalized.removePrefix("+")
    val unsigned = withoutPlus.removePrefix("-")
    return when {
        number < 0 -> "-$unsigned$suffix"
        number > 0 -> "+$unsigned$suffix"
        else -> "$unsigned$suffix"
    }
}

internal fun formatGroupedAmount(
    raw: String?,
    decimals: Int = 2,
    signed: Boolean = false,
): String {
    val normalized = raw?.trim().orEmpty()
    if (normalized.isBlank() || normalized == "-") return "-"
    val number = normalized.replace(",", "").toDoubleOrNull() ?: return normalized
    val pattern = if (decimals <= 0) "#,##0" else "#,##0.${"0".repeat(decimals)}"
    val formatted = DecimalFormat(pattern).format(kotlin.math.abs(number))
    return when {
        number < 0 -> "-$formatted"
        signed && number > 0 -> "+$formatted"
        else -> formatted
    }
}
