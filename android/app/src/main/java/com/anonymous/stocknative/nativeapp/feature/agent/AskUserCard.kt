package com.anonymous.stocknative.nativeapp.feature.agent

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
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.core.agent.AgentPendingQuestion
import com.anonymous.stocknative.nativeapp.core.agent.AgentQuestionAnswer
import com.anonymous.stocknative.nativeapp.ui.BannerTone
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.Card
import com.anonymous.stocknative.nativeapp.ui.CardVariant
import com.anonymous.stocknative.nativeapp.ui.NoticeBanner
import com.anonymous.stocknative.nativeapp.ui.PageHorizontalPadding
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.PrimaryContainer
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.SpacingXs
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary
import com.anonymous.stocknative.nativeapp.ui.TextSubtle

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
                        CircularProgressIndicator(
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
