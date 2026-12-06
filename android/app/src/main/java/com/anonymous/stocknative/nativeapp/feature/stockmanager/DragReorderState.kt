package com.anonymous.stocknative.nativeapp.feature.stockmanager

import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectDragGesturesAfterLongPress
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.composed
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.unit.dp
import androidx.compose.ui.zIndex
import com.anonymous.stocknative.nativeapp.core.model.StockEntry

internal const val STOCK_MANAGER_ROW_DRAG_STEP_DP = 46
internal const val STOCK_MANAGER_AUTO_SCROLL_EDGE_DP = 78
internal const val STOCK_MANAGER_AUTO_SCROLL_STEP_DP = 14

internal data class StockManagerRowBounds(
    val index: Int,
    val top: Float,
    val bottom: Float,
)

@Composable
internal fun StockManagerDropIndicator(
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(7.dp),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(2.dp)
                .background(
                    color = MaterialTheme.colorScheme.primary,
                    shape = RoundedCornerShape(999.dp),
                ),
        )
    }
}

internal fun Modifier.stockManagerDragReorder(
    code: String,
    rowDisplacement: Float,
    draggingCode: String?,
    dragOffset: Float,
    onDragStart: (Float) -> Unit,
    onDragMove: (Float) -> Unit,
    onDragEnd: () -> Unit,
): Modifier {
    return composed {
        val currentOnDragStart by rememberUpdatedState(onDragStart)
        val currentOnDragMove by rememberUpdatedState(onDragMove)
        val currentOnDragEnd by rememberUpdatedState(onDragEnd)
        val isDragging = draggingCode == code

        zIndex(if (isDragging) 1f else 0f)
            .graphicsLayer {
                translationY = if (isDragging) dragOffset else rowDisplacement
                alpha = if (isDragging) 0.96f else 1f
                scaleX = if (isDragging) 1.01f else 1f
                scaleY = if (isDragging) 1.01f else 1f
            }
            .pointerInput(code) {
            detectDragGesturesAfterLongPress(
                onDragStart = { offset -> currentOnDragStart(offset.y) },
                onDragEnd = { currentOnDragEnd() },
                onDragCancel = { currentOnDragEnd() },
                onDrag = { change, dragAmount ->
                    change.consume()
                    currentOnDragMove(dragAmount.y)
                },
            )
        }
    }
}

internal fun stockManagerInsertionChangesOrder(
    dragStartIndex: Int,
    dragInsertionIndex: Int,
): Boolean {
    return dragStartIndex >= 0 &&
        dragInsertionIndex >= 0 &&
        dragInsertionIndex != dragStartIndex &&
        dragInsertionIndex != dragStartIndex + 1
}

internal fun stockManagerRowDisplacement(
    index: Int,
    dragStartIndex: Int,
    dragInsertionIndex: Int,
    rowDragStepPx: Float,
    isReordering: Boolean,
): Float {
    if (!isReordering || dragStartIndex < 0 || dragInsertionIndex < 0) {
        return 0f
    }

    return when {
        dragInsertionIndex > dragStartIndex && index > dragStartIndex && index < dragInsertionIndex -> -rowDragStepPx
        dragInsertionIndex < dragStartIndex && index >= dragInsertionIndex && index < dragStartIndex -> rowDragStepPx
        else -> 0f
    }
}

internal fun stockManagerRowStepPx(
    index: Int,
    entries: List<StockEntry>,
    rowBounds: Map<String, StockManagerRowBounds>,
    fallback: Float,
): Float {
    val current = entries.getOrNull(index)?.let { rowBounds[it.code] } ?: return fallback
    val next = entries.getOrNull(index + 1)?.let { rowBounds[it.code] }
    if (next != null) {
        return (next.top - current.top).takeIf { it > 0f } ?: fallback
    }

    val previous = entries.getOrNull(index - 1)?.let { rowBounds[it.code] }
    if (previous != null) {
        return (current.top - previous.top).takeIf { it > 0f } ?: fallback
    }

    return (current.bottom - current.top).takeIf { it > 0f } ?: fallback
}

internal fun stockManagerAutoScrollDelta(
    fingerY: Float,
    viewportTop: Float,
    viewportBottom: Float,
    edgeThresholdPx: Float,
    maxScrollStepPx: Float,
): Float {
    if (viewportBottom <= viewportTop || edgeThresholdPx <= 0f) {
        return 0f
    }

    val topEdge = viewportTop + edgeThresholdPx
    val bottomEdge = viewportBottom - edgeThresholdPx
    return when {
        fingerY < topEdge -> {
            val intensity = ((topEdge - fingerY) / edgeThresholdPx).coerceIn(0f, 1f)
            -maxScrollStepPx * intensity
        }

        fingerY > bottomEdge -> {
            val intensity = ((fingerY - bottomEdge) / edgeThresholdPx).coerceIn(0f, 1f)
            maxScrollStepPx * intensity
        }

        else -> 0f
    }
}

internal fun resolveStockManagerDragInsertionIndex(
    fingerY: Float,
    entries: List<StockEntry>,
    rowBounds: Map<String, StockManagerRowBounds>,
    scrollOffset: Float = 0f,
): Int? {
    val visibleBounds = entries.mapNotNull { entry -> rowBounds[entry.code] }
        .map { bounds ->
            bounds.copy(
                top = bounds.top - scrollOffset,
                bottom = bounds.bottom - scrollOffset,
            )
        }
        .sortedBy { it.top }
    if (visibleBounds.isEmpty()) {
        return null
    }

    visibleBounds.forEach { bounds ->
        if (fingerY < bounds.top) {
            return bounds.index
        }
        if (fingerY <= bounds.bottom) {
            val center = (bounds.top + bounds.bottom) / 2f
            return if (fingerY < center) bounds.index else bounds.index + 1
        }
    }

    return (visibleBounds.last().index + 1).coerceAtMost(entries.size)
}
