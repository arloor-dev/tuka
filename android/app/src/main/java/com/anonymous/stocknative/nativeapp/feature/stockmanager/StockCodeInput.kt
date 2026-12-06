package com.anonymous.stocknative.nativeapp.feature.stockmanager

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.core.model.StockSearchResult
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.CardCornerRadius
import com.anonymous.stocknative.nativeapp.ui.MinTouchTargetSize
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingXs
import com.anonymous.stocknative.nativeapp.ui.TextMuted

@Composable
internal fun StockCodeInput(
    value: String,
    searching: Boolean,
    suggestions: List<StockSearchResult>,
    expanded: Boolean,
    searchError: String?,
    onValueChange: (String) -> Unit,
    onDismiss: () -> Unit,
    onSuggestionSelected: (StockSearchResult) -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        OutlinedTextField(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = MinTouchTargetSize)
                .testTag("stockManager.searchInput"),
            value = value,
            onValueChange = onValueChange,
            label = { Text("股票代码或名称") },
            placeholder = { Text("例如 000001、1952 或 平安银行") },
            textStyle = MaterialTheme.typography.bodyMedium,
            singleLine = true,
        )
        if (expanded) {
            StockCodeSuggestionPanel(
                searching = searching,
                suggestions = suggestions,
                searchError = searchError,
                onDismiss = onDismiss,
                onSuggestionSelected = onSuggestionSelected,
            )
        }
    }
}

@Composable
private fun StockCodeSuggestionPanel(
    searching: Boolean,
    suggestions: List<StockSearchResult>,
    searchError: String?,
    onDismiss: () -> Unit,
    onSuggestionSelected: (StockSearchResult) -> Unit,
) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .testTag("stockManager.suggestionPanel"),
        shape = RoundedCornerShape(CardCornerRadius),
        color = MaterialTheme.colorScheme.surface,
        tonalElevation = 2.dp,
        shadowElevation = 6.dp,
        border = BorderStroke(1.dp, Border),
    ) {
        Column(modifier = Modifier.padding(vertical = SpacingXs)) {
            when {
                searching -> StockCodeSuggestionStatus(
                    text = "搜索中...",
                    loading = true,
                )

                !searchError.isNullOrBlank() -> StockCodeSuggestionStatus(
                    text = searchError,
                    isError = true,
                )

                suggestions.isEmpty() -> StockCodeSuggestionStatus(
                    text = "未找到匹配股票",
                )

                else -> {
                    val visibleSuggestions = suggestions.take(6)
                    visibleSuggestions.forEachIndexed { index, suggestion ->
                        StockCodeSuggestionRow(
                            suggestion = suggestion,
                            onClick = {
                                onDismiss()
                                onSuggestionSelected(suggestion)
                            },
                        )
                        if (index < visibleSuggestions.lastIndex) {
                            HorizontalDivider(
                                modifier = Modifier.padding(start = 58.dp),
                                color = Border.copy(alpha = 0.72f),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun StockCodeSuggestionStatus(
    text: String,
    loading: Boolean = false,
    isError: Boolean = false,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .testTag("stockManager.suggestionStatus")
            .padding(SpacingMd),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (loading) {
            CircularProgressIndicator(
                modifier = Modifier.size(18.dp),
                strokeWidth = 2.dp,
            )
        } else {
            Box(
                modifier = Modifier
                    .size(18.dp)
                    .background(
                        color = if (isError) {
                            MaterialTheme.colorScheme.error.copy(alpha = 0.12f)
                        } else {
                            MaterialTheme.colorScheme.primary.copy(alpha = 0.12f)
                        },
                        shape = CircleShape,
                    ),
            )
        }
        Text(
            text = text,
            color = if (isError) MaterialTheme.colorScheme.error else TextMuted,
            style = MaterialTheme.typography.bodyMedium,
        )
    }
}

@Composable
private fun StockCodeSuggestionRow(
    suggestion: StockSearchResult,
    onClick: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .testTag("stockManager.suggestion.${suggestion.code.uppercase()}")
            .clickable(onClick = onClick)
            .padding(horizontal = SpacingMd, vertical = 10.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            modifier = Modifier
                .size(36.dp)
                .background(MaterialTheme.colorScheme.primary.copy(alpha = 0.1f), CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = Icons.Filled.Search,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.primary,
                modifier = Modifier.size(18.dp),
            )
        }

        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = suggestion.name,
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = suggestion.code.uppercase(),
                color = TextMuted,
                style = MaterialTheme.typography.bodySmall,
                maxLines = 1,
            )
        }

        Box(
            modifier = Modifier
                .background(
                    MaterialTheme.colorScheme.primary.copy(alpha = 0.1f),
                    RoundedCornerShape(999.dp),
                )
                .padding(horizontal = 10.dp, vertical = SpacingXs),
        ) {
            Text(
                text = suggestion.code.take(2).uppercase(),
                color = MaterialTheme.colorScheme.primary,
                style = MaterialTheme.typography.labelSmall,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}
