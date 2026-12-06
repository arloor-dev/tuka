package com.anonymous.stocknative.nativeapp.feature.stockmanager

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.DragIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.SmallCornerRadius
import com.anonymous.stocknative.nativeapp.ui.SpacingXs
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary
import com.anonymous.stocknative.nativeapp.ui.TextSubtle

/** 行内删除按钮的触摸目标尺寸：行高有限，取 40dp（低于 48dp 标准，但明显大于原 26dp）。 */
private val RowActionTouchTarget = 40.dp

@Composable
internal fun StockManagerTableHeader() {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(SpacingXs),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        StockManagerHeaderCell(
            label = "股票",
            modifier = Modifier.weight(1.06f),
            textAlign = TextAlign.Start,
        )
        StockManagerHeaderCell(
            label = "持仓金额",
            modifier = Modifier.weight(0.78f),
            textAlign = TextAlign.End,
        )
        StockManagerHeaderCell(
            label = "数量",
            modifier = Modifier.weight(0.88f),
            textAlign = TextAlign.End,
        )
        StockManagerHeaderCell(
            label = "操作",
            modifier = Modifier.width(RowActionTouchTarget),
            textAlign = TextAlign.End,
        )
    }
}

@Composable
private fun StockManagerHeaderCell(
    label: String,
    modifier: Modifier,
    textAlign: TextAlign,
) {
    Text(
        text = label,
        modifier = modifier,
        color = TextMuted,
        style = MaterialTheme.typography.labelMedium,
        textAlign = textAlign,
    )
}

@Composable
internal fun StockManagerTableRow(
    modifier: Modifier = Modifier,
    onMeasuredHeight: (Int) -> Unit = {},
    onPositioned: (top: Float, bottom: Float) -> Unit = { _, _ -> },
    name: String,
    code: String,
    positionValueText: String,
    countText: String,
    isDragging: Boolean,
    onUpdateCount: (String) -> Unit,
    onRemove: () -> Unit,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .onSizeChanged { size -> onMeasuredHeight(size.height) }
            .onGloballyPositioned { coordinates ->
                val top = coordinates.positionInWindow().y
                onPositioned(top, top + coordinates.size.height)
            }
            .background(
                color = if (isDragging) MaterialTheme.colorScheme.primary.copy(alpha = 0.10f) else MaterialTheme.colorScheme.surface,
                shape = RoundedCornerShape(SmallCornerRadius),
            )
            .padding(vertical = 2.dp),
        horizontalArrangement = Arrangement.spacedBy(SpacingXs),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Row(
            modifier = Modifier.weight(1.06f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Icon(
                imageVector = Icons.Filled.DragIndicator,
                contentDescription = "长按拖动排序",
                tint = TextSubtle.copy(alpha = 0.7f),
                modifier = Modifier.size(14.dp),
            )
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = name,
                    style = MaterialTheme.typography.bodyMedium,
                    color = TextPrimary,
                    fontWeight = FontWeight.Bold,
                    maxLines = 1,
                )
                Text(
                    text = code,
                    color = TextMuted,
                    style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                    maxLines = 1,
                )
            }
        }

        Text(
            text = positionValueText,
            modifier = Modifier.weight(0.78f),
            style = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum"),
            color = TextPrimary,
            textAlign = TextAlign.End,
            maxLines = 1,
        )

        Box(
            modifier = Modifier
                .weight(0.88f)
                .heightIn(min = RowActionTouchTarget)
                .border(1.dp, Border, RoundedCornerShape(SmallCornerRadius))
                .padding(horizontal = SpacingXs, vertical = 3.dp),
            contentAlignment = Alignment.CenterEnd,
        ) {
            BasicTextField(
                value = countText,
                onValueChange = onUpdateCount,
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                textStyle = MaterialTheme.typography.bodyMedium.copy(
                    color = MaterialTheme.colorScheme.onSurface,
                    textAlign = TextAlign.End,
                ),
                decorationBox = { innerTextField ->
                    if (countText.isBlank()) {
                        Text(
                            text = "-",
                            modifier = Modifier.fillMaxWidth(),
                            color = TextMuted,
                            style = MaterialTheme.typography.bodyMedium,
                            textAlign = TextAlign.End,
                        )
                    }
                    innerTextField()
                },
            )
        }

        Row(
            modifier = Modifier.width(RowActionTouchTarget),
            horizontalArrangement = Arrangement.End,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(
                onClick = onRemove,
                modifier = Modifier.size(RowActionTouchTarget),
            ) {
                Icon(
                    imageVector = Icons.Filled.Delete,
                    contentDescription = "删除",
                    modifier = Modifier.size(24.dp),
                    tint = MaterialTheme.colorScheme.error,
                )
            }
        }
    }
}
