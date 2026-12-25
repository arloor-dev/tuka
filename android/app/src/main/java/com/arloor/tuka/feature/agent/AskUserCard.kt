package com.arloor.tuka.feature.agent

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.HelpOutline
import androidx.compose.material.icons.automirrored.outlined.LiveHelp
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.AgentPendingQuestion
import com.arloor.tuka.core.agent.AgentQuestionAnswer
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import com.arloor.tuka.ui.BannerTone
import com.arloor.tuka.ui.Border
import com.arloor.tuka.ui.Card
import com.arloor.tuka.ui.CardVariant
import com.arloor.tuka.ui.LoadingSpinner
import com.arloor.tuka.ui.NoticeBanner
import com.arloor.tuka.ui.PageHorizontalPadding
import com.arloor.tuka.ui.Primary
import com.arloor.tuka.ui.PrimaryContainer
import com.arloor.tuka.ui.SpacingMd
import com.arloor.tuka.ui.SpacingSm
import com.arloor.tuka.ui.SpacingXs
import com.arloor.tuka.ui.TextMuted
import com.arloor.tuka.ui.TextPrimary
import com.arloor.tuka.ui.TextSubtle

/**
 * Tuka `ask_user` 人机协同提问交互面板：头部与底部操作栏固定可见，仅中间题目与选项区滚动。
 */
@OptIn(ExperimentalComposeUiApi::class, ExperimentalLayoutApi::class)
@Composable
internal fun AskUserPanel(
    question: AgentPendingQuestion,
    submitting: Boolean,
    error: String?,
    onSubmit: (List<AgentQuestionAnswer>) -> Unit,
    onDismiss: () -> Unit,
) {
    val selectedMap = remember(question.requestId) { mutableStateMapOf<Int, List<String>>() }
    val customMap = remember(question.requestId) { mutableStateMapOf<Int, String>() }
    var localError by remember(question.requestId) { mutableStateOf<String?>(null) }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs)
            .clip(RoundedCornerShape(16.dp))
            .background(Card)
            .border(1.5.dp, Primary.copy(alpha = 0.7f), RoundedCornerShape(16.dp))
            .heightIn(max = 380.dp)
            .padding(SpacingMd)
            .semantics { testTagsAsResourceId = true }
            .testTag("agent.askUser.card"),
        verticalArrangement = Arrangement.spacedBy(SpacingSm),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(SpacingXs),
        ) {
            Icon(
                imageVector = Icons.AutoMirrored.Filled.HelpOutline,
                contentDescription = null,
                tint = Primary,
                modifier = Modifier.size(18.dp),
            )
            Text(
                text = "AI 需要你的确认",
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.SemiBold,
                color = Primary,
            )
        }

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f, fill = false)
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            question.questions.forEachIndexed { qIdx, item ->
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (item.header.isNotBlank()) {
                        Text(
                            text = item.header,
                            style = MaterialTheme.typography.labelSmall,
                            color = Primary,
                            fontWeight = FontWeight.SemiBold,
                            modifier = Modifier
                                .clip(RoundedCornerShape(6.dp))
                                .background(PrimaryContainer)
                                .padding(horizontal = 6.dp, vertical = 2.dp),
                        )
                    }
                    Text(
                        text = item.question,
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium,
                        color = TextPrimary,
                    )

                    if (item.options.isNotEmpty()) {
                        val selected = selectedMap[qIdx].orEmpty()
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                            verticalArrangement = Arrangement.spacedBy(SpacingXs),
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            item.options.forEachIndexed { oIdx, option ->
                                val isSelected = option.label in selected
                                val shape = RoundedCornerShape(10.dp)
                                Row(
                                    modifier = Modifier
                                        .clip(shape)
                                        .background(if (isSelected) PrimaryContainer else CardVariant)
                                        .border(
                                            width = 1.dp,
                                            color = if (isSelected) Primary else Border,
                                            shape = shape,
                                        )
                                        .clickable(enabled = !submitting) {
                                            localError = null
                                            selectedMap[qIdx] = if (item.multiSelect) {
                                                if (isSelected) selected - option.label else selected + option.label
                                            } else {
                                                if (isSelected) emptyList() else listOf(option.label)
                                            }
                                        }
                                        .padding(horizontal = 10.dp, vertical = 7.dp)
                                        .testTag("agent.askUser.option.$qIdx.$oIdx"),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                ) {
                                    if (isSelected) {
                                        Icon(
                                            imageVector = Icons.Default.Check,
                                            contentDescription = null,
                                            tint = Primary,
                                            modifier = Modifier.size(14.dp),
                                        )
                                    }
                                    Column {
                                        Text(
                                            text = option.label,
                                            style = MaterialTheme.typography.labelLarge,
                                            color = if (isSelected) Primary else TextPrimary,
                                            fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Normal,
                                        )
                                        if (option.description.isNotBlank()) {
                                            Text(
                                                text = option.description,
                                                style = MaterialTheme.typography.labelSmall,
                                                color = TextMuted,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }

                    OutlinedTextField(
                        value = customMap[qIdx].orEmpty(),
                        onValueChange = {
                            localError = null
                            customMap[qIdx] = it
                        },
                        enabled = !submitting,
                        placeholder = {
                            Text(
                                text = item.placeholder.ifBlank {
                                    if (item.options.isEmpty()) "请输入你的回答…" else "或输入补充说明…"
                                },
                                style = MaterialTheme.typography.bodySmall,
                                color = TextSubtle,
                            )
                        },
                        singleLine = true,
                        modifier = Modifier
                            .fillMaxWidth()
                            .testTag("agent.askUser.custom.$qIdx"),
                    )
                }
            }
        }

        val shownError = localError ?: error
        if (!shownError.isNullOrBlank()) {
            NoticeBanner(text = shownError, tone = BannerTone.Error)
        }

        HorizontalDivider(color = Border.copy(alpha = 0.7f))
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.End,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedButton(
                onClick = onDismiss,
                enabled = !submitting,
                border = BorderStroke(1.dp, Border),
                contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                modifier = Modifier.testTag("agent.askUser.dismiss"),
            ) {
                Text("跳过", style = MaterialTheme.typography.labelLarge, color = TextMuted)
            }
            Spacer(Modifier.width(SpacingSm))
            Button(
                onClick = {
                    val answers = question.questions.mapIndexed { qIdx, item ->
                        AgentQuestionAnswer(
                            questionId = item.id.ifBlank { "q${qIdx + 1}" },
                            question = item.question,
                            selected = selectedMap[qIdx].orEmpty(),
                            customText = customMap[qIdx].orEmpty().trim(),
                        )
                    }
                    val hasAnyAnswer = answers.any { it.selected.isNotEmpty() || it.customText.isNotBlank() }
                    if (!hasAnyAnswer) {
                        localError = "请至少选择一项或填写回答"
                        return@Button
                    }
                    onSubmit(answers)
                },
                enabled = !submitting,
                contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                modifier = Modifier.testTag("agent.askUser.submit"),
            ) {
                if (submitting) {
                    Box(modifier = Modifier.size(16.dp), contentAlignment = Alignment.Center) {
                        LoadingSpinner(
                            modifier = Modifier.size(14.dp),
                            strokeWidth = 2.dp,
                            color = MaterialTheme.colorScheme.onPrimary,
                        )
                    }
                    Spacer(Modifier.width(6.dp))
                }
                Text("提交回答", style = MaterialTheme.typography.labelLarge)
            }
        }
    }
}

internal data class AnsweredAskUserItem(
    val id: String,
    val question: String,
    val selected: List<String>,
    val customText: String,
)

internal data class AnsweredAskUserView(
    val items: List<AnsweredAskUserItem>,
)

private fun JsonObject.firstNonBlankString(vararg keys: String): String {
    for (key in keys) {
        val primitive = this[key] as? JsonPrimitive ?: continue
        if (primitive.isString) {
            val trimmed = primitive.content.trim()
            if (trimmed.isNotEmpty()) return trimmed
        }
    }
    return ""
}

internal fun parseAnsweredAskUser(execution: ToolExecution): AnsweredAskUserView? {
    val toolName = (execution.call?.name ?: execution.result?.name)?.trim().orEmpty()
    if (toolName != "ask_user") return null
    val resultPart = execution.result ?: return null
    if (toolExecutionHasError(execution) || toolExecutionIsInterrupted(execution)) return null

    val resultObj = resultPart.result as? JsonObject ?: return null
    val status = resultObj.firstNonBlankString("status").lowercase()
    val rawAnswers = resultObj["answers"] as? JsonArray ?: JsonArray(emptyList())
    if (status != "answered" && !(status.isEmpty() && rawAnswers.isNotEmpty())) {
        return null
    }

    data class NormalizedAnswer(
        val questionId: String,
        val question: String,
        val selected: List<String>,
        val customText: String,
    )

    val normalizedAnswers = rawAnswers.mapNotNull { elem ->
        val obj = elem as? JsonObject ?: return@mapNotNull null
        val selected = (obj["selected"] as? JsonArray)
            ?.mapNotNull { item ->
                val primitive = item as? JsonPrimitive
                if (primitive != null && primitive.isString) primitive.content.trim().takeIf { it.isNotEmpty() } else null
            }
            .orEmpty()
        NormalizedAnswer(
            questionId = obj.firstNonBlankString("question_id", "questionId"),
            question = obj.firstNonBlankString("question"),
            selected = selected,
            customText = obj.firstNonBlankString("custom_text", "customText"),
        )
    }

    val argsObj = execution.call?.args as? JsonObject
    val rawQuestions = argsObj?.get("questions") as? JsonArray ?: JsonArray(emptyList())
    val items = mutableListOf<AnsweredAskUserItem>()

    if (rawQuestions.isNotEmpty()) {
        val claimed = mutableSetOf<Int>()
        rawQuestions.forEachIndexed { idx, elem ->
            val obj = elem as? JsonObject
            val qId = obj?.firstNonBlankString("id").orEmpty().ifEmpty { "q${idx + 1}" }
            val qText = obj?.firstNonBlankString("question").orEmpty()
            var matchedIndex = normalizedAnswers.withIndex().firstOrNull { (ansIdx, ans) ->
                ansIdx !in claimed && ans.questionId == qId
            }?.index ?: -1
            if (matchedIndex < 0 && qText.isNotEmpty()) {
                matchedIndex = normalizedAnswers.withIndex().firstOrNull { (ansIdx, ans) ->
                    ansIdx !in claimed && ans.question == qText
                }?.index ?: -1
            }
            if (matchedIndex < 0 && idx < normalizedAnswers.size && idx !in claimed && normalizedAnswers[idx].questionId.isEmpty()) {
                matchedIndex = idx
            }
            val matched = if (matchedIndex >= 0) {
                claimed.add(matchedIndex)
                normalizedAnswers[matchedIndex]
            } else {
                null
            }
            items += AnsweredAskUserItem(
                id = qId,
                question = qText.ifEmpty { matched?.question.orEmpty() }.ifEmpty { "问题 ${idx + 1}" },
                selected = matched?.selected.orEmpty(),
                customText = matched?.customText.orEmpty(),
            )
        }
    } else {
        normalizedAnswers.forEachIndexed { idx, ans ->
            items += AnsweredAskUserItem(
                id = ans.questionId.ifEmpty { "q${idx + 1}" },
                question = ans.question.ifEmpty { "问题 ${idx + 1}" },
                selected = ans.selected,
                customText = ans.customText,
            )
        }
    }

    return if (items.isNotEmpty()) AnsweredAskUserView(items) else null
}

/**
 * 已得到回答的 `ask_user` 问答卡片：直接展示全部问题与用户回答，视觉更显著。
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
internal fun AskUserAnsweredCard(
    view: AnsweredAskUserView,
    modifier: Modifier = Modifier,
) {
    val shape = RoundedCornerShape(12.dp)
    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .semantics { testTagsAsResourceId = true }
            .testTag("agent.askUser.answeredCard"),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Icon(
                imageVector = Icons.AutoMirrored.Outlined.LiveHelp,
                contentDescription = null,
                tint = TextSubtle,
                modifier = Modifier.size(16.dp),
            )
            Text(
                text = "${view.items.size} 个问题",
                style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.Medium,
                color = TextMuted,
            )
        }

        view.items.forEach { item ->
            HorizontalDivider(
                thickness = 1.dp,
                color = Border.copy(alpha = 0.75f),
            )
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    text = item.question,
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = TextPrimary,
                )
                val selectedText = item.selected.joinToString(" · ")
                val hasCustom = item.customText.isNotBlank()
                if (selectedText.isNotEmpty()) {
                    Text(
                        text = selectedText,
                        style = MaterialTheme.typography.bodyMedium,
                        color = TextMuted,
                    )
                }
                if (hasCustom) {
                    Text(
                        text = buildAnnotatedString {
                            append(item.customText)
                            withStyle(SpanStyle(color = TextSubtle)) {
                                append("（手填）")
                            }
                        },
                        style = MaterialTheme.typography.bodyMedium,
                        color = TextMuted,
                    )
                }
                if (selectedText.isEmpty() && !hasCustom) {
                    Text(
                        text = "未作答",
                        style = MaterialTheme.typography.bodySmall,
                        color = TextSubtle,
                    )
                }
            }
        }
    }
}
