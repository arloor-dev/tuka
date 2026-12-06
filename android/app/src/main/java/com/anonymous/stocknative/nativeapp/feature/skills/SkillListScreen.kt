package com.anonymous.stocknative.nativeapp.feature.skills

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.pullrefresh.PullRefreshIndicator
import androidx.compose.material.pullrefresh.pullRefresh
import androidx.compose.material.pullrefresh.rememberPullRefreshState
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle as collectState
import com.anonymous.stocknative.nativeapp.core.agent.AgentSkillMetadata
import com.anonymous.stocknative.nativeapp.core.util.formatBytes
import com.anonymous.stocknative.nativeapp.core.util.formatDateTime
import com.anonymous.stocknative.nativeapp.ui.BannerTone
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.NoticeBanner
import com.anonymous.stocknative.nativeapp.ui.PageHorizontalPadding
import com.anonymous.stocknative.nativeapp.ui.PageTopBar
import com.anonymous.stocknative.nativeapp.ui.SectionCard
import com.anonymous.stocknative.nativeapp.ui.SpacingLg
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary

/** 自定义技能只读列表页。技能的新建、修改、删除仅在 Web 端提供。 */
@OptIn(ExperimentalMaterialApi::class, ExperimentalComposeUiApi::class)
@Composable
fun SkillListScreen(
    viewModel: SkillListViewModel,
    onBack: () -> Unit,
) {
    val uiState by viewModel.uiState.collectState()

    LaunchedEffect(Unit) { viewModel.load() }

    val pullRefreshState = rememberPullRefreshState(
        refreshing = uiState.loading && uiState.loaded,
        onRefresh = { viewModel.load(force = true) },
    )

    Column(
        modifier = Modifier
            .fillMaxSize()
            .semantics { testTagsAsResourceId = true },
    ) {
        PageTopBar(
            title = "自定义技能",
            onBack = onBack,
            backTestTag = "skills.back",
        )

        Box(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .pullRefresh(pullRefreshState),
        ) {
            LazyColumn(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(horizontal = PageHorizontalPadding),
                contentPadding = PaddingValues(top = SpacingMd, bottom = SpacingLg),
                verticalArrangement = Arrangement.spacedBy(SpacingMd),
            ) {
                item {
                    Text(
                        "技能扩展 AI 助手的专项能力，会话中自动按需加载。新建、修改和删除请在 Web 端「自定义技能」页面完成。",
                        style = MaterialTheme.typography.bodySmall,
                        color = TextMuted,
                    )
                }

                if (!uiState.error.isNullOrBlank()) {
                    item {
                        Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                            NoticeBanner(text = uiState.error.orEmpty(), tone = BannerTone.Error)
                            OutlinedButton(onClick = { viewModel.load(force = true) }) {
                                Text("重试")
                            }
                        }
                    }
                }

                if (uiState.loading && uiState.skills.isEmpty()) {
                    item {
                        NoticeBanner(text = "正在加载技能列表…", tone = BannerTone.Info)
                    }
                }

                if (uiState.loaded && uiState.skills.isEmpty() && uiState.error.isNullOrBlank()) {
                    item {
                        SectionCard {
                            Text(
                                "还没有自定义技能。请在 Web 端上传 ADK 格式的技能文件夹。",
                                style = MaterialTheme.typography.bodyMedium,
                                color = TextMuted,
                            )
                        }
                    }
                }

                items(uiState.skills.size) { index ->
                    val skill = uiState.skills[index]
                    SkillCard(
                        skill = skill,
                        expanded = uiState.expandedName == skill.name,
                        uiState = uiState,
                        onToggle = { viewModel.toggleDetail(skill.name) },
                    )
                }
            }

            PullRefreshIndicator(
                refreshing = uiState.loading && uiState.loaded,
                state = pullRefreshState,
                modifier = Modifier.align(Alignment.TopCenter),
            )
        }
    }
}

@Composable
private fun SkillCard(
    skill: AgentSkillMetadata,
    expanded: Boolean,
    uiState: SkillListUiState,
    onToggle: () -> Unit,
) {
    SectionCard {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clickable(onClick = onToggle),
            verticalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = skill.name,
                    style = MaterialTheme.typography.titleSmall.copy(
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                    ),
                    color = TextPrimary,
                )
                Text(
                    text = "${skill.resourceCount} 个资源",
                    style = MaterialTheme.typography.bodySmall,
                    color = TextMuted,
                )
            }
            Text(
                text = skill.description,
                style = MaterialTheme.typography.bodyMedium,
                color = TextPrimary,
            )
            if (!skill.updatedAt.isNullOrBlank()) {
                Text(
                    text = "更新于 ${formatDateTime(skill.updatedAt)}",
                    style = MaterialTheme.typography.bodySmall,
                    color = TextMuted,
                )
            }

            if (expanded) {
                HorizontalDivider(color = Border)
                val detail = uiState.details[skill.name]
                when {
                    detail == null && !uiState.detailError.isNullOrBlank() -> {
                        NoticeBanner(text = uiState.detailError.orEmpty(), tone = BannerTone.Error)
                    }

                    detail == null -> {
                        Text("详情加载中…", style = MaterialTheme.typography.bodySmall, color = TextMuted)
                    }

                    else -> {
                        if (!detail.license.isNullOrBlank()) {
                            Text(
                                "许可证：${detail.license}",
                                style = MaterialTheme.typography.bodySmall,
                                color = TextMuted,
                            )
                        }
                        if (!detail.compatibility.isNullOrBlank()) {
                            Text(
                                "兼容性：${detail.compatibility}",
                                style = MaterialTheme.typography.bodySmall,
                                color = TextMuted,
                            )
                        }
                        if (detail.resources.isNotEmpty()) {
                            Text("资源文件", style = MaterialTheme.typography.titleSmall, color = TextPrimary)
                            detail.resources.forEach { resource ->
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        text = resource.path,
                                        style = MaterialTheme.typography.bodySmall.copy(
                                            fontFamily = FontFamily.Monospace,
                                        ),
                                        color = TextPrimary,
                                        modifier = Modifier.weight(1f, fill = false),
                                    )
                                    Text(
                                        text = formatBytes(resource.size),
                                        style = MaterialTheme.typography.bodySmall,
                                        color = TextMuted,
                                    )
                                }
                            }
                        }
                        Text("指令预览", style = MaterialTheme.typography.titleSmall, color = TextPrimary)
                        Text(
                            text = detail.instructions.take(1200) +
                                if (detail.instructions.length > 1200) "…" else "",
                            style = MaterialTheme.typography.bodySmall.copy(
                                fontFamily = FontFamily.Monospace,
                            ),
                            color = TextMuted,
                        )
                    }
                }
            }
        }
    }
}
